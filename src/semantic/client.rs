//! Decision-model wire client: the public pricing catalog, one-shot inference, and
//! failures that are safe to print.
//!
//! Every request uses a fresh agent with no redirects, no connection reuse, and no
//! retries. Errors carry fixed text and a status code at most: never a URL, header, body,
//! state, credential, or an underlying transport or parser message.

use std::error::Error;
use std::fmt::{self, Write as _};
use std::num::NonZeroU64;
use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use ureq::Agent;
use ureq::config::Config;

use super::{DecisionRequest, Endpoint, EndpointError, EndpointKind, ModelId, ModelRejection};
use super::{QUESTION_TYPE, Score};
use crate::diagnostic::{IncompleteReason, SemanticOutcome};

/// Environment variable holding the OpenRouter API key.
pub const API_KEY_ENV: &str = "OPENROUTER_API_KEY";
const DECISIONS_ROUTE: &str = "/api/alpha/decisions";
const CATALOG_ROUTE: &str = "/api/v1/models?output_modalities=decisions";
/// End-to-end budget of one request, from name lookup to the last body byte.
const TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DECISION_BYTES: u64 = 1 << 20;
const MAX_CATALOG_BYTES: u64 = 16 << 20;

/// OpenRouter API key; its `Debug` output never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// Accepts a non-blank key made of printable ASCII, trimmed; anything else is no key.
    pub fn new(value: &str) -> Option<Self> {
        let value = value.trim();
        let printable = value.bytes().all(|byte| byte.is_ascii_graphic());
        (!value.is_empty() && printable).then(|| Self(value.to_owned()))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

/// How far a request got when it failed, which decides whether it may have been billed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Rejected locally; nothing was sent.
    Preflight,
    /// The free, public catalog read failed.
    Catalog,
    /// The inference `POST` was dispatched and produced no trustworthy result.
    Inference,
}

/// What went wrong, as fixed vocabulary that is always safe to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The model ID failed the non-subscription guard.
    Model(ModelRejection),
    /// The endpoint origin was rejected.
    Endpoint(EndpointError),
    /// OpenRouter inference needs an API key and none is set.
    MissingApiKey,
    /// The request exceeded its time budget.
    Timeout,
    /// The connection could not be made, broke, or spoke invalid HTTP.
    Transport,
    /// The server answered with a status outside `2xx`; redirects are never followed.
    Status(u16),
    /// The response is larger than the client accepts.
    ResponseTooLarge,
    /// A `2xx` response did not hold a valid payload.
    MalformedResponse,
}

/// Failed catalog read or inference: the stage it reached and a safe description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientError {
    /// How far the request got.
    pub stage: Stage,
    /// What went wrong.
    pub failure: Failure,
}

impl ClientError {
    /// Typed cause for an incomplete semantic run.
    pub const fn reason(&self) -> IncompleteReason {
        match self.failure {
            Failure::Model(_) | Failure::Endpoint(_) | Failure::MissingApiKey => {
                IncompleteReason::PreconditionFailed
            }
            Failure::Timeout | Failure::Transport => IncompleteReason::TransportError,
            Failure::Status(_) | Failure::ResponseTooLarge | Failure::MalformedResponse => {
                IncompleteReason::UpstreamError
            }
        }
    }

    /// `true` once an inference request was dispatched: whatever failed afterwards, the
    /// provider may have accepted and billed it.
    pub const fn billing_uncertain(&self) -> bool {
        matches!(self.stage, Stage::Inference)
    }

    /// The fail-closed outcome this error gives a semantic run.
    pub fn outcome(&self) -> SemanticOutcome {
        SemanticOutcome::Incomplete {
            reason: self.reason(),
            detail: self.to_string(),
            billing_uncertain: self.billing_uncertain(),
        }
    }
}

impl From<ModelRejection> for ClientError {
    fn from(rejection: ModelRejection) -> Self {
        Self {
            stage: Stage::Preflight,
            failure: Failure::Model(rejection),
        }
    }
}

impl From<EndpointError> for ClientError {
    fn from(error: EndpointError) -> Self {
        Self {
            stage: Stage::Preflight,
            failure: Failure::Endpoint(error),
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.stage {
            Stage::Preflight => "decision request not sent: ",
            Stage::Catalog => "cannot read the model catalog: ",
            Stage::Inference => "decision request failed after dispatch: ",
        })?;
        match self.failure {
            Failure::Model(rejection) => rejection.fmt(f)?,
            Failure::Endpoint(error) => error.fmt(f)?,
            Failure::MissingApiKey => write!(
                f,
                "OpenRouter inference needs an API key; set `{API_KEY_ENV}`"
            )?,
            Failure::Timeout => write!(
                f,
                "no complete response within {} seconds; check the endpoint and try again",
                TIMEOUT.as_secs()
            )?,
            Failure::Transport => f.write_str(
                "the connection failed; check the network, proxy settings, and the endpoint",
            )?,
            Failure::Status(status) => write!(
                f,
                "the server answered HTTP {status}; check the endpoint, model, and credentials"
            )?,
            Failure::ResponseTooLarge => {
                f.write_str("the response is larger than doclint accepts; check the endpoint")?;
            }
            Failure::MalformedResponse => f.write_str(
                "the response is not a valid payload; check that the endpoint serves this API",
            )?,
        }
        if self.billing_uncertain() {
            f.write_str(" (it was not retried and may have been billed)")?;
        }
        Ok(())
    }
}

impl Error for ClientError {}

/// One HTTP exchange, fully decided before anything is sent.
#[derive(Debug)]
struct Outbound<'a> {
    url: String,
    /// Bearer credential; present only for OpenRouter inference.
    bearer: Option<&'a ApiKey>,
    /// JSON body of a `POST`; `None` sends a `GET`.
    body: Option<String>,
}

/// Sends decision requests; the API key is its only state.
#[derive(Debug, Clone, Default)]
pub struct DecisionClient {
    api_key: Option<ApiKey>,
}

impl DecisionClient {
    /// A client that offers `api_key` to OpenRouter inference and to nothing else.
    pub const fn new(api_key: Option<ApiKey>) -> Self {
        Self { api_key }
    }

    /// A client using the ambient [`API_KEY_ENV`] key, when one is set.
    pub fn from_env() -> Self {
        let ambient = std::env::var(API_KEY_ENV).ok();
        Self::new(ambient.and_then(|value| ApiKey::new(&value)))
    }

    /// Reads the public catalog of decision models. The request carries no credentials.
    pub fn catalog(endpoint: &Endpoint) -> Result<Catalog, ClientError> {
        let fail = |failure| ClientError {
            stage: Stage::Catalog,
            failure,
        };
        let outbound = Outbound {
            url: endpoint.url(CATALOG_ROUTE),
            bearer: None,
            body: None,
        };
        let body = send(endpoint, &outbound, MAX_CATALOG_BYTES).map_err(fail)?;
        Catalog::decode(&body).ok_or_else(|| fail(Failure::MalformedResponse))
    }

    /// Sends `request` exactly once and validates the answer.
    ///
    /// The caller replays the cache and proves its budget first. Any failure after
    /// dispatch is [`Stage::Inference`], which reports uncertain billing.
    pub fn decide(&self, request: &DecisionRequest<'_>) -> Result<Decision, ClientError> {
        let outbound = self.inference(request).map_err(|failure| ClientError {
            stage: Stage::Preflight,
            failure,
        })?;
        let fail = |failure| ClientError {
            stage: Stage::Inference,
            failure,
        };
        let body = send(request.endpoint(), &outbound, MAX_DECISION_BYTES).map_err(fail)?;
        Decision::decode(&body).ok_or_else(|| fail(Failure::MalformedResponse))
    }

    /// Builds the inference exchange, attaching the key only for OpenRouter itself.
    fn inference(&self, request: &DecisionRequest<'_>) -> Result<Outbound<'_>, Failure> {
        let endpoint = request.endpoint();
        let bearer = match endpoint.kind() {
            EndpointKind::OpenRouter => Some(self.api_key.as_ref().ok_or(Failure::MissingApiKey)?),
            EndpointKind::Remote | EndpointKind::Loopback => None,
        };
        Ok(Outbound {
            url: endpoint.url(DECISIONS_ROUTE),
            bearer,
            body: Some(request.body()),
        })
    }
}

/// Transport policy for `endpoint`: bounded time, no redirects, no pooled connections,
/// and no proxy in front of a loopback server.
fn agent_config(endpoint: &Endpoint) -> Config {
    let loopback = endpoint.kind() == EndpointKind::Loopback;
    let builder = Agent::config_builder()
        .http_status_as_error(false)
        .https_only(!loopback)
        .max_redirects(0)
        .max_idle_connections(0)
        .timeout_global(Some(TIMEOUT))
        .user_agent(concat!("doclint/", env!("CARGO_PKG_VERSION")));
    if loopback {
        builder.proxy(None).build()
    } else {
        builder.build()
    }
}

/// Performs `outbound` once and returns the body of a `2xx` response of at most `limit` bytes.
fn send(endpoint: &Endpoint, outbound: &Outbound<'_>, limit: u64) -> Result<Vec<u8>, Failure> {
    let agent = Agent::new_with_config(agent_config(endpoint));
    let response = if let Some(body) = &outbound.body {
        let mut post = agent
            .post(&outbound.url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(key) = outbound.bearer {
            post = post.header("authorization", format!("Bearer {}", key.0));
        }
        post.send(body.as_str())
    } else {
        let get = agent.get(&outbound.url);
        get.header("accept", "application/json").call()
    };
    let mut response = response.map_err(|error| transport_failure(&error))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Failure::Status(status));
    }
    let body = response.body_mut().with_config().limit(limit);
    body.read_to_vec()
        .map_err(|error| transport_failure(&error))
}

/// Reduces a transport error to fixed vocabulary, dropping its message.
fn transport_failure(error: &ureq::Error) -> Failure {
    match error {
        ureq::Error::Timeout(_) => Failure::Timeout,
        ureq::Error::BodyExceedsLimit(_) | ureq::Error::LargeResponseHeader(..) => {
            Failure::ResponseTooLarge
        }
        _ => Failure::Transport,
    }
}

/// Validated answer to one decision request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    /// Probability that the defect is present.
    pub score: Score,
    /// What the provider metered for this request.
    pub usage: Usage,
}

/// Token usage reported with a fresh decision; a cache replay has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Input tokens metered by the provider.
    pub input_tokens: u64,
    /// Output tokens metered by the provider.
    pub output_tokens: u64,
    /// Cost the provider reported; `None` when it reported none, which is not zero.
    pub cost: Option<Picodollars>,
}

#[derive(Deserialize)]
struct WireResponse {
    answers: WireAnswers,
    usage: WireUsage,
}

#[derive(Deserialize)]
struct WireAnswers {
    defect: WireAnswer,
}

#[derive(Deserialize)]
struct WireAnswer {
    #[serde(rename = "type")]
    kind: String,
    noul: f64,
}

#[derive(Deserialize)]
struct WireUsage {
    input_tokens: u64,
    output_tokens: u64,
    #[serde(default)]
    cost: Option<Value>,
}

impl Decision {
    /// Decodes a response body, accepting only a `noul` answer with a score in `[0, 1]`
    /// and whole, non-negative token counts.
    fn decode(body: &[u8]) -> Option<Self> {
        let WireResponse { answers, usage } = serde_json::from_slice(body).ok()?;
        if answers.defect.kind != QUESTION_TYPE {
            return None;
        }
        let cost = match &usage.cost {
            None | Some(Value::Null) => None,
            Some(reported) => Some(Picodollars::from_json(reported)?),
        };
        Some(Self {
            score: Score::new(answers.defect.noul)?,
            usage: Usage {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cost,
            },
        })
    }
}

/// Non-negative USD amount in picodollars (`1e-12` USD), exact for nine-decimal token rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Picodollars(pub u128);

impl Picodollars {
    /// Fractional decimal digits of one US dollar that a picodollar keeps.
    const SCALE: i64 = 12;

    /// Parses a non-negative decimal such as `0.000000042` or `4.2e-8`. A value finer
    /// than one picodollar is rounded up, so the amount never understates a charge.
    pub fn parse(text: &str) -> Option<Self> {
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
            return digits.checked_mul(power(shift)?).map(Self);
        }
        Some(Self(match power(-shift) {
            Some(divisor) => digits.div_ceil(divisor),
            // Smaller than any representable divisor: a positive amount still costs something.
            None => u128::from(digits != 0),
        }))
    }

    /// Reads an amount written as a JSON string or number.
    fn from_json(value: &Value) -> Option<Self> {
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
    /// `prompt` and `completion` are required and `request` defaults to zero when absent.
    /// Any other key must be zero, except a cache-read rate no higher than `prompt`
    /// (a discount) and `web_search`, which is never requested.
    fn from_wire(pricing: Option<&Value>) -> Result<Self, PricingGap> {
        let Some(Value::Object(table)) = pricing else {
            return Err(PricingGap::NoPricing);
        };
        let listed = || table.iter().filter(|(_, value)| !value.is_null());
        let amount = |key: &str, value: &Value| {
            Picodollars::from_json(value).ok_or_else(|| PricingGap::InvalidRate(key.to_owned()))
        };
        let rate = |wanted: &'static str| {
            let entry = listed().find(|(key, _)| key.as_str() == wanted);
            entry.map(|(key, value)| amount(key, value)).transpose()
        };
        let prompt = rate("prompt")?.ok_or(PricingGap::MissingRate("prompt"))?;
        let completion = rate("completion")?.ok_or(PricingGap::MissingRate("completion"))?;
        let request = rate("request")?.unwrap_or_default();
        for (key, value) in listed() {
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
    fn decode(body: &[u8]) -> Option<Self> {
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
    use serde_json::json;

    use super::super::tests::{criteria, model};
    use super::*;
    use crate::testutil::{MockServer, Reply};

    const KEY: &str = "sk-or-test-KEYSENTINEL";

    fn client() -> DecisionClient {
        DecisionClient::new(ApiKey::new(KEY))
    }

    fn loopback(server: &MockServer) -> Endpoint {
        Endpoint::parse(&server.origin()).expect("loopback origin")
    }

    fn answer(noul: &str, usage: &str) -> Reply {
        Reply::json(&format!(
            r#"{{"answers":{{"defect":{{"type":"noul","noul":{noul}}}}},"usage":{usage}}}"#
        ))
    }

    /// The JSON body of a captured request.
    fn body_of(request: &str) -> Value {
        let (_, body) = request.split_once("\r\n\r\n").expect("header end");
        serde_json::from_str(body).expect("JSON request body")
    }

    #[test]
    fn decide_posts_the_question_once_and_validates_score_and_usage() {
        let tokens = r#"{"input_tokens":412,"output_tokens":1"#;
        let server = MockServer::start(vec![
            answer("0", &format!("{tokens}}}")),
            answer("1", &format!(r#"{tokens},"cost":4.2e-8}}"#)),
            answer(
                "0.25",
                &format!(r#"{tokens},"cost":"0.0000175","extra":true}}"#),
            ),
            answer("1.0", &format!(r#"{tokens},"cost":null}}"#)),
        ]);
        let (endpoint, model, criteria) =
            (loopback(&server), model("typesafe/jev-1.13"), criteria());
        let request = DecisionRequest::new(&endpoint, &model, "Judge the doc.", &criteria, "# T");
        let expected = [
            (0.0, None),
            (1.0, Some(Picodollars(42_000))),
            (0.25, Some(Picodollars(17_500_000))),
            (1.0, None),
        ];
        for (score, cost) in expected {
            let decision = client().decide(&request).expect("decision");
            assert_eq!(Some(decision.score), Score::new(score));
            let usage = Usage {
                input_tokens: 412,
                output_tokens: 1,
                cost,
            };
            assert_eq!(decision.usage, usage);
        }

        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        let sent = &requests[0];
        assert!(
            sent.starts_with("POST /api/alpha/decisions HTTP/1.1\r\n"),
            "{sent}"
        );
        let lower = sent.to_ascii_lowercase();
        assert!(lower.contains("\r\ncontent-type: application/json\r\n"));
        // A loopback server gets neither the ambient key nor a provider policy.
        assert!(!lower.contains("authorization") && !sent.contains(KEY));
        assert_eq!(
            body_of(sent),
            json!({
                "model": "typesafe/jev-1.13",
                "state": "# T",
                "questions": { "defect": {
                    "type": "noul",
                    "instructions": "Judge the doc.",
                    "criteria": {
                        "true": "The doc contradicts itself.",
                        "false": "The doc is consistent.",
                    },
                } },
            })
        );
    }

    #[test]
    fn the_key_and_the_privacy_policy_follow_the_origin() {
        let (model, criteria) = (model("typesafe/jev-1.13"), criteria());
        let outbound = |client: &DecisionClient, origin: &str| {
            let endpoint = Endpoint::parse(origin).expect("origin");
            let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
            let outbound = client.inference(&request)?;
            let body: Value = serde_json::from_str(outbound.body.as_deref().expect("POST body"))
                .expect("JSON body");
            Ok::<_, Failure>((outbound.url, outbound.bearer.cloned(), body))
        };
        let deny = json!({ "data_collection": "deny" });

        let (url, bearer, body) = outbound(&client(), "https://openrouter.ai").expect("openrouter");
        assert_eq!(url, "https://openrouter.ai/api/alpha/decisions");
        assert_eq!(bearer, ApiKey::new(KEY));
        assert_eq!(body["provider"], deny);

        // Any other origin, however similar, never sees the key but still must not retain.
        for origin in [
            "https://openrouter.ai:8443",
            "https://openrouter.ai.example.com",
        ] {
            let (url, bearer, body) = outbound(&client(), origin).expect("remote");
            assert_eq!(url, format!("{origin}/api/alpha/decisions"));
            assert_eq!((bearer, &body["provider"]), (None, &deny));
        }
        let (_, bearer, body) = outbound(&client(), "http://localhost:8080").expect("loopback");
        assert_eq!((bearer, body.get("provider")), (None, None));

        // Without a key, OpenRouter inference stops before anything is built or sent.
        let keyless = DecisionClient::new(None);
        assert_eq!(
            outbound(&keyless, "https://openrouter.ai").expect_err("no key"),
            Failure::MissingApiKey
        );
        assert!(outbound(&keyless, "https://decisions.example.com").is_ok());
        let endpoint = Endpoint::openrouter();
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
        let error = keyless.decide(&request).expect_err("no key");
        assert_eq!(
            (error.stage, error.failure),
            (Stage::Preflight, Failure::MissingApiKey)
        );
        assert!(!error.billing_uncertain());
        assert_eq!(error.reason(), IncompleteReason::PreconditionFailed);
        assert!(error.to_string().contains("set `OPENROUTER_API_KEY`"));

        assert_eq!(ApiKey::new("  "), None);
        assert_eq!(ApiKey::new("sk-or\nx-injected: 1"), None);
        assert_eq!(
            format!("{:?}", client()),
            "DecisionClient { api_key: Some(ApiKey(<redacted>)) }"
        );
    }

    #[test]
    fn transport_policy_refuses_redirects_reuse_and_loopback_proxies() {
        let local = agent_config(&Endpoint::parse("http://[::1]:8080").expect("loopback"));
        let remote = agent_config(&Endpoint::openrouter());
        for config in [&local, &remote] {
            assert_eq!(config.max_redirects(), 0);
            assert_eq!(config.max_idle_connections(), 0);
            assert!(!config.http_status_as_error());
            assert_eq!(config.timeouts().global, Some(TIMEOUT));
        }
        assert!(local.proxy().is_none() && !local.https_only());
        assert!(remote.https_only());
    }

    #[test]
    fn a_failed_inference_is_sent_once_reported_safely_and_billing_uncertain() {
        const LEAK: &str = "BODYSENTINEL";
        let usage = r#"{"input_tokens":1,"output_tokens":1}"#;
        let echo = format!(r#"{{"error":"{LEAK} {KEY} STATESENTINEL"}}"#);
        let wrong =
            |answers: &str| Reply::json(&format!(r#"{{"answers":{answers},"usage":{usage}}}"#));
        let cases = [
            (Reply::Disconnect, Failure::Transport),
            (
                Reply::Raw(format!("HTTP/1.1 {LEAK}\r\n\r\n")),
                Failure::Transport,
            ),
            (Reply::status(500, &echo), Failure::Status(500)),
            (Reply::status(401, &echo), Failure::Status(401)),
            (Reply::status(204, ""), Failure::MalformedResponse),
            (Reply::json(&echo), Failure::MalformedResponse),
            (
                Reply::json(&format!("{LEAK} not json")),
                Failure::MalformedResponse,
            ),
            (
                wrong(r#"{"other":{"type":"noul","noul":0.5}}"#),
                Failure::MalformedResponse,
            ),
            (
                wrong(r#"{"defect":{"type":"boolean","noul":0.5}}"#),
                Failure::MalformedResponse,
            ),
            (
                wrong(r#"{"defect":{"type":"noul","noul":1.5}}"#),
                Failure::MalformedResponse,
            ),
            (
                wrong(r#"{"defect":{"type":"noul","noul":-0.1}}"#),
                Failure::MalformedResponse,
            ),
            (
                wrong(r#"{"defect":{"type":"noul","noul":"0.5"}}"#),
                Failure::MalformedResponse,
            ),
            (answer("0.5", "null"), Failure::MalformedResponse),
            (
                answer("0.5", r#"{"input_tokens":-1,"output_tokens":1}"#),
                Failure::MalformedResponse,
            ),
            (
                answer("0.5", r#"{"input_tokens":1.5,"output_tokens":1}"#),
                Failure::MalformedResponse,
            ),
            (
                answer("0.5", r#"{"input_tokens":1,"output_tokens":1,"cost":-1}"#),
                Failure::MalformedResponse,
            ),
            (
                Reply::json(&"x".repeat(usize::try_from(MAX_DECISION_BYTES).expect("size") + 1)),
                Failure::ResponseTooLarge,
            ),
        ];
        for (reply, failure) in cases {
            let server = MockServer::start(vec![reply]);
            let (endpoint, model, criteria) =
                (loopback(&server), model("typesafe/jev-1.13"), criteria());
            let request =
                DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "STATESENTINEL");
            let error = client().decide(&request).expect_err("failed inference");
            assert_eq!((error.stage, error.failure), (Stage::Inference, failure));
            // A retry would have reached the server as a second request.
            assert_eq!(server.requests().len(), 1, "{failure:?}");
            let outcome = error.outcome();
            assert!(outcome.billing_uncertain(), "{failure:?}");
            let shown = format!("{error} {error:?} {outcome:?} {:?}", error.source());
            for secret in [LEAK, KEY, "STATESENTINEL", "127.0.0.1"] {
                assert!(!shown.contains(secret), "{shown}");
            }
            assert!(shown.contains("was not retried and may have been billed"));
        }
    }

    #[test]
    fn a_redirect_is_refused_without_following_it() {
        let target = MockServer::start(vec![]);
        let location = format!("location: {}/api/alpha/decisions\r\n", target.origin());
        for status in [301, 302, 307, 308] {
            let server = MockServer::start(vec![Reply::with_headers(status, &location, "")]);
            let (endpoint, model, criteria) =
                (loopback(&server), model("typesafe/jev-1.13"), criteria());
            let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
            let error = client().decide(&request).expect_err("redirect");
            assert_eq!(error.failure, Failure::Status(status));
            assert_eq!(error.reason(), IncompleteReason::UpstreamError);
            assert!(error.billing_uncertain());
            assert_eq!(server.requests().len(), 1);

            let server = MockServer::start(vec![Reply::with_headers(status, &location, "")]);
            let error = DecisionClient::catalog(&loopback(&server)).expect_err("redirect");
            assert_eq!(
                (error.stage, error.failure),
                (Stage::Catalog, Failure::Status(status))
            );
            assert_eq!(server.requests().len(), 1);
        }
        assert_eq!(target.requests().len(), 0);
    }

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
        {"id":"nace-ai/drex-max",
         "architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0.000001","completion":"0.000001","input_cache_write":"0.00000125"}},
        {"id":"acme/sentinel","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"-1","completion":"0"}},
        {"id":"acme/partial","architecture":{"output_modalities":["decisions"]},
         "pricing":{"prompt":"0.000001"}},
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
        let catalog = DecisionClient::catalog(&loopback(&server)).expect("catalog");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert!(
            sent.starts_with("GET /api/v1/models?output_modalities=decisions HTTP/1.1\r\n"),
            "{sent}"
        );
        assert!(!sent.to_ascii_lowercase().contains("authorization"));

        let ids: Vec<&str> = catalog.models().iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "acme/huge",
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
            ]
        );
        let row = |id: &str| catalog.find(&model(id)).expect("listed model");
        let rates = Rates {
            prompt: Picodollars(42_000),
            completion: Picodollars(2_000),
            request: Picodollars(100_000_000),
        };
        let jev = row("typesafe/jev-1.13");
        assert_eq!(jev.context_length, NonZeroU64::new(32768));
        assert_eq!(jev.pricing, ModelPricing::Quotable(rates));
        for unknown_context in ["respan/span-01", "antdigital/lingdt-decision-fast-1.0:free"] {
            assert_eq!(row(unknown_context).context_length, None);
        }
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
        assert_eq!(gap("acme/unpriced"), PricingGap::NoPricing);

        // 1000 × 0.000000042 + 10 × 0.000000002 + 0.0001, exactly.
        let quote = |id: &str, input, output| catalog.quote(&model(id), input, output);
        assert_eq!(
            quote("typesafe/jev-1.13", 1000, 10),
            Ok(Picodollars(142_020_000))
        );
        assert_eq!(
            quote("respan/span-01", u64::MAX, u64::MAX).map(|bound| bound.0 > 0),
            Ok(true)
        );
        assert_eq!(
            quote("acme/partial", 1, 1),
            Err(QuoteError::Unavailable(PricingGap::MissingRate(
                "completion"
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
    fn catalog_renders_the_same_rows_as_text_and_json() {
        let catalog = Catalog::decode(CATALOG.as_bytes()).expect("catalog");
        let text = catalog.to_text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), catalog.models().len());
        assert_eq!(
            lines[10],
            "typesafe/jev-1.13                         context=32768 tokens  \
             prompt=0.000000042 USD/token  completion=0.000000002 USD/token  request=0.0001 USD"
        );
        assert_eq!(
            lines[7],
            "antdigital/lingdt-decision-fast-1.0:free  context=unknown  \
             prompt=0 USD/token  completion=0 USD/token  request=0 USD"
        );
        assert_eq!(
            lines[8],
            "nace-ai/drex-max                          context=unknown  \
             pricing=unavailable (the \"input_cache_write\" charge is not covered by a cost bound)"
        );

        let rows: Value = serde_json::from_str(&catalog.to_json().expect("JSON")).expect("rows");
        assert_eq!(
            rows[10],
            json!({
                "id": "typesafe/jev-1.13",
                "context_length": 32768,
                "pricing": {
                    "status": "quotable",
                    "prompt_usd_per_token": "0.000000042",
                    "completion_usd_per_token": "0.000000002",
                    "request_usd": "0.0001",
                },
            })
        );
        assert_eq!(
            rows[1],
            json!({
                "id": "acme/partial",
                "context_length": null,
                "pricing": { "status": "unavailable", "reason": "the `completion` rate is missing" },
            })
        );
        assert_eq!(
            (
                Catalog::default().to_text(),
                Catalog::default().to_json().ok()
            ),
            (String::new(), Some("[]\n".to_owned()))
        );
    }

    #[test]
    fn a_failed_catalog_read_is_never_billing_uncertain() {
        let cases = [
            (
                Reply::Disconnect,
                Failure::Transport,
                IncompleteReason::TransportError,
            ),
            (
                Reply::status(503, "KEYSENTINEL"),
                Failure::Status(503),
                IncompleteReason::UpstreamError,
            ),
            (
                Reply::json(r#"{"data":{}}"#),
                Failure::MalformedResponse,
                IncompleteReason::UpstreamError,
            ),
            (
                Reply::json(r#"{"data":[{"name":"x"}]}"#),
                Failure::MalformedResponse,
                IncompleteReason::UpstreamError,
            ),
            (
                Reply::json("KEYSENTINEL"),
                Failure::MalformedResponse,
                IncompleteReason::UpstreamError,
            ),
        ];
        for (reply, failure, reason) in cases {
            let server = MockServer::start(vec![reply]);
            let error = DecisionClient::catalog(&loopback(&server)).expect_err("catalog failure");
            assert_eq!(
                (error.stage, error.failure, error.reason()),
                (Stage::Catalog, failure, reason)
            );
            assert!(!error.billing_uncertain() && !error.outcome().billing_uncertain());
            let shown = error.to_string();
            assert!(
                shown.starts_with("cannot read the model catalog: "),
                "{shown}"
            );
            assert!(!shown.contains("KEYSENTINEL") && !shown.contains("billed"));
            assert_eq!(server.requests().len(), 1);
        }
        let rejected: ClientError = ModelRejection::Blank.into();
        assert_eq!(
            rejected.outcome(),
            SemanticOutcome::Incomplete {
                reason: IncompleteReason::PreconditionFailed,
                detail: format!("decision request not sent: {}", ModelRejection::Blank),
                billing_uncertain: false,
            }
        );
        let rejected: ClientError = EndpointError::InsecureRemote.into();
        assert_eq!(
            (rejected.stage, rejected.reason()),
            (Stage::Preflight, IncompleteReason::PreconditionFailed)
        );
    }

    #[test]
    fn picodollars_parse_and_render_decimal_usd_exactly() {
        for (text, pico, shown) in [
            ("0.000000042", 42_000, "0.000000042"),
            ("0.000000002", 2_000, "0.000000002"),
            ("4.2e-8", 42_000, "0.000000042"),
            ("1.5E+2", 150_000_000_000_000, "150"),
            ("0", 0, "0"),
            ("0.000", 0, "0"),
            ("007.50", 7_500_000_000_000, "7.5"),
            ("0.000000000001", 1, "0.000000000001"),
            // Finer than a picodollar: rounded up, never down to free.
            ("0.0000000000001", 1, "0.000000000001"),
            ("0.0000000000011", 2, "0.000000000002"),
            ("1e-400", 1, "0.000000000001"),
            ("0e-400", 0, "0"),
        ] {
            let parsed = Picodollars::parse(text).expect(text);
            assert_eq!(
                (parsed, parsed.to_string().as_str()),
                (Picodollars(pico), shown),
                "{text}"
            );
        }
        let overflow = "9".repeat(40);
        for invalid in [
            "", "-1", "+1", "abc", ".5", "1.", "1e", "1e+", "0x10", " 1", "1 ", "NaN", "1e30",
            &overflow,
        ] {
            assert_eq!(Picodollars::parse(invalid), None, "{invalid}");
        }
    }
}
