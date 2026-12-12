//! Decision-model catalog: guarded models, exact prices, and checked cost bounds.

use std::error::Error;
use std::fmt::{self, Write as _};
use std::num::NonZeroU64;

use serde::{Serialize, Serializer};
use serde_json::Value;

use super::ModelId;
use super::client::DECISIONS_ROUTE;

/// Non-negative USD amount in picodollars (`1e-12` USD), exact for nine-decimal token rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Picodollars(pub u128);

impl Picodollars {
    /// Fractional decimal digits of one US dollar that a picodollar keeps.
    const SCALE: i64 = 12;

    /// Parses a non-negative decimal such as `0.000000042` or `4.2e-8`. A value finer
    /// than one picodollar is rounded up, so the amount never understates a charge.
    pub fn parse(text: &str) -> Option<Self> {
        let (amount, inexact) = Self::decimal(text)?;
        Some(Self(amount + u128::from(inexact)))
    }

    /// Parses a spending limit: the same decimals as [`Self::parse`], except that a value
    /// finer than one picodollar is rejected, because a limit is never rounded up.
    pub fn parse_exact(text: &str) -> Option<Self> {
        match Self::decimal(text)? {
            (amount, false) => Some(Self(amount)),
            (_, true) => None,
        }
    }

    /// Whole picodollars of a decimal, and whether a remainder was cut off.
    fn decimal(text: &str) -> Option<(u128, bool)> {
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (whole, fraction) = match mantissa.split_once('.') {
            Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction),
            Some(_) => return None,
            None => (mantissa, ""),
        };
        if whole.is_empty() {
            return None;
        }
        let mut digits: u128 = 0;
        for byte in whole.bytes().chain(fraction.bytes()) {
            let digit = char::from(byte).to_digit(10)?;
            digits = digits.checked_mul(10)?.checked_add(u128::from(digit))?;
        }
        let shift = Self::SCALE + i64::from(exponent) - i64::try_from(fraction.len()).ok()?;
        let power = |shift: i64| {
            u32::try_from(shift)
                .ok()
                .and_then(|n| 10_u128.checked_pow(n))
        };
        if shift >= 0 {
            return Some((digits.checked_mul(power(shift)?)?, false));
        }
        Some(match power(-shift) {
            Some(divisor) => (digits / divisor, !digits.is_multiple_of(divisor)),
            // Smaller than any representable divisor: only zero is exact.
            None => (0, digits != 0),
        })
    }

    /// Reads an amount written as a JSON string or number.
    pub(super) fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => Self::parse(text),
            Value::Number(number) => Self::parse(&number.to_string()),
            _ => None,
        }
    }
}

/// Exact decimal USD without trailing zeros, such as `0.000000042`.
impl fmt::Display for Picodollars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNIT: u128 = 1_000_000_000_000;
        let fraction = format!("{:012}", self.0 % UNIT);
        write!(f, "{}", self.0 / UNIT)?;
        match fraction.trim_end_matches('0') {
            "" => Ok(()),
            fraction => write!(f, ".{fraction}"),
        }
    }
}

impl Serialize for Picodollars {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Why a catalog entry has no price a budget can rely on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PricingGap {
    /// The entry has no pricing table.
    NoPricing,
    /// A required rate is absent.
    MissingRate(&'static str),
    /// A rate is not a non-negative decimal amount, such as a `-1` sentinel.
    InvalidRate(String),
    /// A charge the upper-bound quote does not cover is priced above zero.
    UnsupportedCharge(String),
}

impl fmt::Display for PricingGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPricing => f.write_str("the catalog lists no pricing"),
            Self::MissingRate(key) => write!(f, "the `{key}` rate is missing"),
            // Debug formatting escapes whatever the catalog put in a key.
            Self::InvalidRate(key) => write!(f, "the {key:?} rate is not a non-negative amount"),
            Self::UnsupportedCharge(key) => {
                write!(f, "the {key:?} charge is not covered by a cost bound")
            }
        }
    }
}

impl Serialize for PricingGap {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Rates that bound the cost of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Rates {
    /// USD per input token.
    #[serde(rename = "prompt_usd_per_token")]
    pub prompt: Picodollars,
    /// USD per output token.
    #[serde(rename = "completion_usd_per_token")]
    pub completion: Picodollars,
    /// Flat USD fee per request.
    #[serde(rename = "request_usd")]
    pub request: Picodollars,
}

impl Rates {
    /// Upper bound of one request that uses at most the given token counts.
    pub fn quote(&self, input_tokens: u64, output_tokens: u64) -> Result<Picodollars, QuoteError> {
        let metered = |rate: Picodollars, tokens: u64| rate.0.checked_mul(u128::from(tokens));
        metered(self.prompt, input_tokens)
            .zip(metered(self.completion, output_tokens))
            .and_then(|(input, output)| input.checked_add(output))
            .and_then(|tokens| tokens.checked_add(self.request.0))
            .map(Picodollars)
            .ok_or(QuoteError::Overflow)
    }

    /// Compiles a catalog `pricing` table.
    ///
    /// `prompt` and `completion` are required and `request` defaults to zero only when
    /// omitted (an explicit `null` is treated as an unknown/invalid rate). Any other
    /// non-null key must be zero, except a cache-read rate no higher than `prompt` (a
    /// discount) and `web_search`, which is never requested.
    fn from_wire(pricing: Option<&Value>) -> Result<Self, PricingGap> {
        let Some(Value::Object(table)) = pricing else {
            return Err(PricingGap::NoPricing);
        };
        let amount = |key: &str, value: &Value| {
            Picodollars::from_json(value).ok_or_else(|| PricingGap::InvalidRate(key.to_owned()))
        };
        let rate = |wanted: &'static str| {
            table
                .get(wanted)
                .map(|value| amount(wanted, value))
                .transpose()
        };
        let prompt = rate("prompt")?.ok_or(PricingGap::MissingRate("prompt"))?;
        let completion = rate("completion")?.ok_or(PricingGap::MissingRate("completion"))?;
        let request = rate("request")?.unwrap_or_default();
        for (key, value) in table.iter().filter(|(_, value)| !value.is_null()) {
            if matches!(
                key.as_str(),
                "prompt" | "completion" | "request" | "web_search"
            ) {
                continue;
            }
            let extra = amount(key, value)?;
            let discount = key == "input_cache_read" && extra <= prompt;
            if extra != Picodollars::default() && !discount {
                return Err(PricingGap::UnsupportedCharge(key.clone()));
            }
        }
        Ok(Self {
            prompt,
            completion,
            request,
        })
    }
}

/// Pricing state of one catalog model; an unquotable model never hides the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ModelPricing {
    /// The rates bound a request's cost.
    Quotable(Rates),
    /// No bound can be computed, so the model cannot authorize a paid call.
    Unavailable {
        /// What is missing or unsupported.
        reason: PricingGap,
    },
}

/// Why no upper cost bound exists for a model and token bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuoteError {
    /// The catalog does not list the model.
    UnknownModel,
    /// The catalog lists the model ID more than once.
    AmbiguousModel,
    /// The model's pricing cannot bound a request.
    Unavailable(PricingGap),
    /// The bound does not fit the amount type.
    Overflow,
}

impl fmt::Display for QuoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModel => {
                f.write_str("the catalog does not list this model; see `doclint models`")
            }
            Self::AmbiguousModel => f.write_str("the catalog lists this model ID more than once"),
            Self::Unavailable(gap) => write!(f, "the model has no usable price: {gap}"),
            Self::Overflow => f.write_str("the cost bound is too large to represent"),
        }
    }
}

impl Error for QuoteError {}

/// One decision model of the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogModel {
    /// Guarded model ID.
    pub id: ModelId,
    /// Context window in tokens; `None` when the catalog gives none or zero.
    pub context_length: Option<NonZeroU64>,
    /// Whether and how the model is priced.
    pub pricing: ModelPricing,
}

/// Decision models offered by an endpoint, sorted by ID; the one source for display,
/// lookup, and quotes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalog {
    models: Vec<CatalogModel>,
}

impl Catalog {
    /// Decodes `{"data": [...]}`, keeping entries that produce decisions on the decisions
    /// route and pass the model guard.
    pub(super) fn decode(body: &[u8]) -> Option<Self> {
        let root: Value = serde_json::from_slice(body).ok()?;
        let mut models = Vec::new();
        for entry in root.get("data")?.as_array()? {
            let id = entry.get("id")?.as_str()?;
            let modalities = entry.pointer("/architecture/output_modalities");
            let lists = |values: &Value, wanted: &str| {
                let values = values.as_array();
                values.is_some_and(|values| values.iter().any(|value| value == wanted))
            };
            // An entry that lists its routes must list this one; a minimal local catalog
            // may omit the list.
            let routed = match entry.get("endpoints") {
                None | Some(Value::Null) => true,
                Some(routes) => lists(routes, DECISIONS_ROUTE),
            };
            let decides = modalities.is_some_and(|values| lists(values, "decisions"));
            let (true, true, Ok(id)) = (decides, routed, ModelId::parse(id)) else {
                continue;
            };
            let context_length = entry.get("context_length").and_then(Value::as_u64);
            models.push(CatalogModel {
                id,
                context_length: context_length.and_then(NonZeroU64::new),
                pricing: match Rates::from_wire(entry.get("pricing")) {
                    Ok(rates) => ModelPricing::Quotable(rates),
                    Err(reason) => ModelPricing::Unavailable { reason },
                },
            });
        }
        models.sort_by(|left, right| left.id.cmp(&right.id));
        Some(Self { models })
    }

    /// The models, sorted by ID.
    pub fn models(&self) -> &[CatalogModel] {
        &self.models
    }

    /// Finds the model with exactly this ID.
    pub fn find(&self, id: &ModelId) -> Result<&CatalogModel, QuoteError> {
        let mut matches = self.models.iter().filter(|model| model.id == *id);
        match (matches.next(), matches.next()) {
            (Some(model), None) => Ok(model),
            (Some(_), Some(_)) => Err(QuoteError::AmbiguousModel),
            (None, _) => Err(QuoteError::UnknownModel),
        }
    }

    /// Upper cost bound of one request to `id` within the given token bounds.
    pub fn quote(
        &self,
        id: &ModelId,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<Picodollars, QuoteError> {
        match &self.find(id)?.pricing {
            ModelPricing::Quotable(rates) => rates.quote(input_tokens, output_tokens),
            ModelPricing::Unavailable { reason } => Err(QuoteError::Unavailable(reason.clone())),
        }
    }

    /// One line per model: ID, context length, and rates with their units.
    pub fn to_text(&self) -> String {
        let width = self
            .models
            .iter()
            .map(|model| model.id.as_str().len())
            .max();
        let width = width.unwrap_or(0);
        let mut out = String::new();
        for model in &self.models {
            let context = match model.context_length {
                Some(tokens) => format!("{tokens} tokens"),
                None => "unknown".to_owned(),
            };
            // Writing to a `String` cannot fail.
            let _ = write!(out, "{:<width$}  context={context}  ", model.id.as_str());
            let _ = match &model.pricing {
                ModelPricing::Quotable(rates) => writeln!(
                    out,
                    "prompt={} USD/token  completion={} USD/token  request={} USD",
                    rates.prompt, rates.completion, rates.request
                ),
                ModelPricing::Unavailable { reason } => {
                    writeln!(out, "pricing=unavailable ({reason})")
                }
            };
        }
        out
    }

    /// Pretty-printed array of the same rows, with prices as decimal strings.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.models).map(|json| json + "\n")
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::model;
    use super::super::{DecisionClient, Endpoint};
    use super::*;
    use crate::testutil::{MockServer, Reply};

    const CATALOG: &str = r#"{"data":[
        {"id":"typesafe/jev-1.13","context_length":32768,
         "architecture":{"output_modalities":["decisions"]},"endpoints":["/api/alpha/decisions"],
         "pricing":{"prompt":"0.000000042","completion":"0.000000002","request":"0.0001",
                    "input_cache_read":"0.000000042","image":"0","web_search":"0.01","audio":null}},
        {"id":"respan/span-01","context_length":0,
         "architecture":{"output_modalities":["text","decisions"]},
         "pricing":{"prompt":4.2e-8,"completion":0}},
        {"id":"antdigital/lingdt-decision-fast-1.0:free","context_length":null,
         "architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0","completion":"0"}},
        {"id":"nace-ai/drex-max","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0.000001","completion":"0.000001","input_cache_write":"0.00000125"}},
        {"id":"acme/sentinel","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"-1","completion":"0"}},
        {"id":"acme/partial","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0.000001"}},
        {"id":"acme/null-request","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0","completion":"0","request":null}},
        {"id":"acme/pricey-cache","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0.000001","completion":"0","input_cache_read":"0.000002"}},
        {"id":"acme/unpriced","architecture":{"output_modalities":["decisions"]}},
        {"id":"acme/twin","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0","completion":"0"}},
        {"id":"acme/twin","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"1","completion":"1"}},
        {"id":"acme/huge","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"100000000","completion":"0"}},
        {"id":"cloudflare/clairic","architecture":{"output_modalities":["decisions"]},
         "endpoints":["/api/alpha/extractions"],"pricing":{"prompt":"0","completion":"0"}},
        {"id":"acme/chat","architecture":{"output_modalities":["text"]},
         "pricing":{"prompt":"0","completion":"0"}},
        {"id":"github-copilot/decider","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0","completion":"0"}}
    ]}"#;

    #[test]
    fn catalog_keeps_guarded_decision_models_and_isolates_unquotable_prices() {
        let server = MockServer::start(vec![Reply::json(CATALOG)]);
        let endpoint = Endpoint::parse(&server.origin()).expect("loopback");
        let catalog = DecisionClient::catalog(&endpoint).expect("catalog");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let expected = "GET /api/v1/models?output_modalities=decisions HTTP/1.1\r\n";
        assert!(requests[0].starts_with(expected), "{}", requests[0]);
        assert!(!requests[0].to_ascii_lowercase().contains("authorization"));

        // Sorted by ID; the extraction-only, chat-only, and subscription entries are gone.
        let ids: Vec<&str> = catalog.models().iter().map(|row| row.id.as_str()).collect();
        let listed = [
            "acme/huge",
            "acme/null-request",
            "acme/partial",
            "acme/pricey-cache",
            "acme/sentinel",
            "acme/twin",
            "acme/twin",
            "acme/unpriced",
            "antdigital/lingdt-decision-fast-1.0:free",
            "nace-ai/drex-max",
            "respan/span-01",
            "typesafe/jev-1.13",
        ];
        assert_eq!(ids, listed);

        let row = |id: &str| catalog.find(&model(id)).expect("listed model");
        let rates = Rates {
            prompt: Picodollars(42_000),
            completion: Picodollars(2_000),
            request: Picodollars(100_000_000),
        };
        let jev = row("typesafe/jev-1.13");
        assert_eq!(jev.context_length, NonZeroU64::new(32768));
        assert_eq!(jev.pricing, ModelPricing::Quotable(rates));
        assert_eq!(row("respan/span-01").context_length, None);
        assert_eq!(
            row("antdigital/lingdt-decision-fast-1.0:free").context_length,
            None
        );
        let gap = |id: &str| match &row(id).pricing {
            ModelPricing::Unavailable { reason } => reason.clone(),
            ModelPricing::Quotable(rates) => panic!("{id} is quotable: {rates:?}"),
        };
        let charge = |key: &str| PricingGap::UnsupportedCharge(key.to_owned());
        assert_eq!(gap("nace-ai/drex-max"), charge("input_cache_write"));
        assert_eq!(gap("acme/pricey-cache"), charge("input_cache_read"));
        assert_eq!(
            gap("acme/sentinel"),
            PricingGap::InvalidRate("prompt".to_owned())
        );
        assert_eq!(gap("acme/partial"), PricingGap::MissingRate("completion"));
        assert_eq!(
            gap("acme/null-request"),
            PricingGap::InvalidRate("request".to_owned())
        );
        assert_eq!(gap("acme/unpriced"), PricingGap::NoPricing);
        // Omitted `request` defaults to zero and remains quotable.
        assert_eq!(
            row("antdigital/lingdt-decision-fast-1.0:free").pricing,
            ModelPricing::Quotable(Rates {
                prompt: Picodollars(0),
                completion: Picodollars(0),
                request: Picodollars(0),
            })
        );

        let quote = |id: &str, input, output| catalog.quote(&model(id), input, output);
        // 1000 × 0.000000042 + 10 × 0.000000002 + 0.0001, exactly.
        assert_eq!(
            quote("typesafe/jev-1.13", 1000, 10),
            Ok(Picodollars(142_020_000))
        );
        assert_eq!(
            quote("respan/span-01", 2, u64::MAX),
            Ok(Picodollars(84_000))
        );
        let unavailable = QuoteError::Unavailable(PricingGap::MissingRate("completion"));
        assert_eq!(quote("acme/partial", 1, 1), Err(unavailable));
        assert_eq!(
            quote("acme/null-request", 1, 1),
            Err(QuoteError::Unavailable(PricingGap::InvalidRate(
                "request".to_owned()
            )))
        );
        assert_eq!(quote("acme/twin", 1, 1), Err(QuoteError::AmbiguousModel));
        assert_eq!(quote("acme/chat", 1, 1), Err(QuoteError::UnknownModel));
        assert_eq!(
            quote("cloudflare/clairic", 1, 1),
            Err(QuoteError::UnknownModel)
        );
        assert_eq!(quote("acme/huge", u64::MAX, 0), Err(QuoteError::Overflow));
        assert!(
            QuoteError::UnknownModel
                .to_string()
                .contains("doclint models")
        );
    }

    #[test]
    fn picodollars_parse_and_render_decimal_usd_exactly() {
        let parses = |text: &str, pico: u128, shown: &str| {
            let parsed = Picodollars::parse(text).expect(text);
            assert_eq!(
                (parsed, parsed.to_string().as_str()),
                (Picodollars(pico), shown)
            );
        };
        parses("0.000000042", 42_000, "0.000000042");
        parses("0.000000002", 2_000, "0.000000002");
        parses("4.2e-8", 42_000, "0.000000042");
        parses("1.5E+2", 150_000_000_000_000, "150");
        parses("0", 0, "0");
        parses("0.000", 0, "0");
        parses("007.50", 7_500_000_000_000, "7.5");
        parses("0.000000000001", 1, "0.000000000001");
        // Finer than a picodollar: rounded up, never down to free.
        parses("0.0000000000001", 1, "0.000000000001");
        parses("0.0000000000011", 2, "0.000000000002");
        parses("1e-400", 1, "0.000000000001");
        parses("0e-400", 0, "0");

        // A spending limit keeps exact amounts and refuses anything it would have to round.
        for (text, pico) in [
            ("0", 0),
            ("0.01", 10_000_000_000),
            ("1e-12", 1),
            ("2.50", 2_500_000_000_000),
        ] {
            assert_eq!(
                Picodollars::parse_exact(text),
                Some(Picodollars(pico)),
                "{text}"
            );
        }
        for inexact in ["0.0000000000001", "1e-13", "1e-400", "-1", "", "1e30"] {
            assert_eq!(Picodollars::parse_exact(inexact), None, "{inexact}");
        }

        let overflow = "9".repeat(40);
        let invalid = [
            "", "-1", "+1", "abc", ".5", "1.", "1e", "1e+", "0x10", " 1", "NaN",
        ];
        for invalid in invalid.into_iter().chain(["1e30", &overflow]) {
            assert_eq!(Picodollars::parse(invalid), None, "{invalid}");
        }
    }
}
