//! Hard spending cap (`--max-cost`): the worst-case price of a request is reserved before it is
//! dispatched and settled against what the answer metered.
//!
//! Nothing is estimated from text length. A request is priced from the catalog alone: the
//! model's whole context window for input and again for output, plus the request fee. A
//! reservation that does not fit the remaining budget stops the run before any `POST`.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;

use serde::Serialize;

use super::catalog::Catalog;
use super::{
    ClientError, Decision, DecisionClient, DecisionRequest, ModelId, Picodollars, QuoteError, Rates,
};
use super::{ModelPricing, SemanticSetup, Stop, Usage};
use crate::diagnostic::IncompleteReason;

/// What the provider said the fresh requests of a run cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReportedCost {
    /// No request was answered, so there was nothing to report.
    NoFreshCalls,
    /// Every answered request reported its cost.
    Complete {
        /// Sum of the reported costs.
        total_usd: Picodollars,
    },
    /// At least one answered request reported no cost, which is not a cost of zero.
    Partial {
        /// Sum of the costs that were reported.
        total_usd: Picodollars,
        /// Answered requests that reported no cost.
        omitted_responses: u64,
    },
}

/// Cost evidence of one Tier 3 run, in exact decimal USD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Accounting {
    /// The spending cap: `--max-cost`, or `max_cost` in `[settings.semantic]`.
    pub max_cost_usd: Picodollars,
    /// Decisions replayed from the cache, which cost nothing.
    pub replayed: u64,
    /// Inference requests answered with a validated decision.
    pub fresh: u64,
    /// Cost of the fresh requests at catalog rates for the tokens they metered.
    pub catalog_cost_usd: Picodollars,
    /// Cost of the fresh requests as the provider reported it.
    pub reported_cost: ReportedCost,
    /// Charged against the cap: per request, the greater of its catalog and reported cost.
    pub settled_usd: Picodollars,
    /// Reservation of a dispatched request that produced no trustworthy result and may
    /// have been billed; `None` when every dispatched request was settled.
    pub unresolved_reservation_usd: Option<Picodollars>,
}

impl Accounting {
    fn new(cap: Picodollars) -> Self {
        Self {
            max_cost_usd: cap,
            replayed: 0,
            fresh: 0,
            catalog_cost_usd: Picodollars(0),
            reported_cost: ReportedCost::NoFreshCalls,
            settled_usd: Picodollars(0),
            unresolved_reservation_usd: None,
        }
    }
}

/// One line: request counts, what was charged against the cap, and its evidence.
impl fmt::Display for Accounting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} fresh, {} replayed; settled {} USD of --max-cost {} USD (catalog {} USD; ",
            self.fresh, self.replayed, self.settled_usd, self.max_cost_usd, self.catalog_cost_usd
        )?;
        match self.reported_cost {
            ReportedCost::NoFreshCalls => f.write_str("nothing reported)")?,
            ReportedCost::Complete { total_usd } => write!(f, "reported {total_usd} USD)")?,
            ReportedCost::Partial {
                total_usd,
                omitted_responses,
            } => write!(
                f,
                "reported {total_usd} USD, {omitted_responses} response(s) reported no cost)"
            )?,
        }
        match self.unresolved_reservation_usd {
            Some(reserved) => write!(
                f,
                "; {reserved} USD stays reserved for a request that may have been billed"
            ),
            None => Ok(()),
        }
    }
}

/// Catalog facts that bound one request to a model.
#[derive(Debug, Clone, Copy)]
struct Price {
    rates: Rates,
    /// Context window; `None` only for a model without per-token charges.
    window: Option<NonZeroU64>,
    /// Worst case of one request: what is reserved before dispatch.
    reserve: Picodollars,
}

impl Price {
    /// Bounds a request from the catalog entry, or says why no bound exists.
    fn of(catalog: &Catalog, model: &ModelId) -> Result<Self, Stop> {
        let unpriced =
            |error: QuoteError| Stop::precondition(format!("decision request not sent: {error}"));
        let model = catalog.find(model).map_err(unpriced)?;
        let rates = match &model.pricing {
            ModelPricing::Quotable(rates) => *rates,
            ModelPricing::Unavailable { reason } => {
                return Err(unpriced(QuoteError::Unavailable(reason.clone())));
            }
        };
        let metered = rates.prompt != Picodollars(0) || rates.completion != Picodollars(0);
        if metered && model.context_length.is_none() {
            return Err(Stop::precondition(
                "decision request not sent: the catalog gives this per-token model no context \
                 length, so no request to it has a cost bound; pick another model from \
                 `doclint models`"
                    .to_owned(),
            ));
        }
        let tokens = model.context_length.map_or(0, NonZeroU64::get);
        Ok(Self {
            rates,
            window: model.context_length,
            reserve: rates.quote(tokens, tokens).map_err(unpriced)?,
        })
    }

    /// Catalog cost of `usage` and the amount to charge for it, or `None` when the
    /// answer contradicts the bound that was reserved.
    fn charge(&self, usage: &Usage) -> Option<(Picodollars, Picodollars)> {
        let window = self.window.map_or(u64::MAX, NonZeroU64::get);
        if usage.input_tokens > window || usage.output_tokens > window {
            return None;
        }
        let quoted = self.rates.quote(usage.input_tokens, usage.output_tokens);
        let catalog = quoted.ok()?;
        let charge = catalog.max(usage.cost.unwrap_or_default());
        (charge <= self.reserve).then_some((catalog, charge))
    }
}

/// Remaining budget and accounting of one sequential run.
///
/// The catalog is read once, on the first cache miss, after the credential check: a run
/// answered entirely from the cache needs neither.
#[derive(Debug)]
pub(crate) struct Budget<'a> {
    client: &'a DecisionClient,
    setup: &'a SemanticSetup,
    /// Read once per run, whatever models it uses.
    catalog: Option<Catalog>,
    prices: BTreeMap<ModelId, Price>,
    remaining: Picodollars,
    accounting: Accounting,
}

impl<'a> Budget<'a> {
    pub(crate) fn new(client: &'a DecisionClient, setup: &'a SemanticSetup) -> Self {
        Self {
            client,
            setup,
            catalog: None,
            prices: BTreeMap::new(),
            remaining: setup.cap,
            accounting: Accounting::new(setup.cap),
        }
    }

    /// Counts a decision replayed from the cache.
    pub(crate) fn replayed(&mut self) {
        self.accounting.replayed += 1;
    }

    /// Evidence gathered so far.
    pub(crate) const fn accounting(&self) -> Accounting {
        self.accounting
    }

    /// Price of `model`, from the catalog this run reads at the first request.
    fn price_of(&mut self, model: &ModelId) -> Result<Price, Stop> {
        if let Some(price) = self.prices.get(model) {
            return Ok(*price);
        }
        let catalog = if let Some(catalog) = &self.catalog {
            catalog
        } else {
            let endpoint = &self.setup.endpoint;
            self.client.preflight(endpoint).map_err(ClientError::stop)?;
            let catalog = DecisionClient::catalog(endpoint).map_err(ClientError::stop)?;
            self.catalog.insert(catalog)
        };
        let price = Price::of(catalog, model)?;
        self.prices.insert(model.clone(), price);
        Ok(price)
    }

    /// Cache-miss path: reserves the worst case, sends `request` once, and settles.
    ///
    /// A request whose reservation exceeds the remaining budget is never sent. A failure
    /// after dispatch keeps its reservation, because the provider may have billed it.
    pub(crate) fn decide(&mut self, request: &DecisionRequest<'_>) -> Result<Decision, Stop> {
        let price = self.price_of(request.model())?;
        let Some(left) = self.remaining.0.checked_sub(price.reserve.0) else {
            return Err(Stop {
                reason: IncompleteReason::BudgetExhausted,
                detail: format!(
                    "the next request may cost up to {} USD, but {} USD of `--max-cost {}` is \
                     left; raise `--max-cost`, or `max_cost` in `[settings.semantic]`, to \
                     finish",
                    price.reserve, self.remaining, self.accounting.max_cost_usd
                ),
                billing_uncertain: false,
                failed_item: None,
                remaining_items: None,
            });
        };
        self.remaining = Picodollars(left);
        let decision = match self.client.decide(request) {
            Ok(decision) => decision,
            Err(error) => {
                if error.billing_uncertain() {
                    self.accounting.unresolved_reservation_usd = Some(price.reserve);
                } else {
                    self.remaining = Picodollars(left + price.reserve.0);
                }
                return Err(error.stop());
            }
        };
        let Some((catalog, charge)) = price.charge(&decision.usage) else {
            self.accounting.unresolved_reservation_usd = Some(price.reserve);
            return Err(Stop {
                reason: IncompleteReason::UpstreamError,
                detail: format!(
                    "the answer metered more than the {} USD the catalog bounds one request \
                     to; it was not cached and nothing more was sent",
                    price.reserve
                ),
                billing_uncertain: true,
                failed_item: None,
                remaining_items: None,
            });
        };
        self.settle(price.reserve, catalog, charge, decision.usage.cost);
        Ok(decision)
    }

    /// Releases the proven surplus of a reservation and records the evidence.
    fn settle(
        &mut self,
        reserved: Picodollars,
        catalog: Picodollars,
        charge: Picodollars,
        reported: Option<Picodollars>,
    ) {
        // `charge <= reserved`, and every sum below is bounded by the cap.
        self.remaining.0 += reserved.0 - charge.0;
        let accounting = &mut self.accounting;
        accounting.fresh += 1;
        accounting.catalog_cost_usd.0 += catalog.0;
        accounting.settled_usd.0 += charge.0;
        let (total, omitted) = match accounting.reported_cost {
            ReportedCost::NoFreshCalls => (0, 0),
            ReportedCost::Complete { total_usd } => (total_usd.0, 0),
            ReportedCost::Partial {
                total_usd,
                omitted_responses,
            } => (total_usd.0, omitted_responses),
        };
        let total_usd = Picodollars(total + reported.map_or(0, |cost| cost.0));
        let omitted_responses = omitted + u64::from(reported.is_none());
        accounting.reported_cost = if omitted_responses == 0 {
            ReportedCost::Complete { total_usd }
        } else {
            ReportedCost::Partial {
                total_usd,
                omitted_responses,
            }
        };
    }
}
