//! Tier 3 decision-model boundary: guarded model IDs, validated endpoints, prepared
//! requests with their replay key, the wire client, and the replay cache.
//!
//! Nothing here assembles context, interprets a score, or enforces a budget. A caller
//! prepares a [`DecisionRequest`], replays it from the [`DecisionCache`], and dispatches
//! it only on a miss; [`resolve`] owns that order.

use std::error::Error;
use std::fmt;

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use ureq::http::Uri;

use crate::config::Criteria;

mod cache;
mod client;

pub use cache::{CACHE_FILE, CacheError, DecisionCache};
pub use client::{
    API_KEY_ENV, ApiKey, Catalog, CatalogModel, ClientError, Decision, DecisionClient, Failure,
    ModelPricing, Picodollars, PricingGap, QuoteError, Rates, Stage, Usage,
};

/// Provider namespaces that bill a subscription seat or exist only inside an agent
/// product, so no catalog price can bound their cost.
const BLOCKED_NAMESPACES: [&str; 9] = [
    "chatgpt",
    "claude-code",
    "claude-max",
    "codex-cli",
    "copilot",
    "cursor",
    "gemini-cli",
    "github-copilot",
    "openai-codex",
];

/// Markers of subscription or agent-only models. A marker only matches whole
/// delimiter-separated tokens, so `subscriptions` or a `-max` family never match.
const BLOCKED_MARKERS: [&str; 5] = [
    "agent-only",
    "claude-code",
    "codex-cli",
    "gemini-cli",
    "subscription",
];

/// Why a model ID is not accepted for catalog rows, lookups, or inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRejection {
    /// The ID is empty or whitespace.
    Blank,
    /// The ID holds whitespace, control, or non-ASCII characters.
    Malformed,
    /// The ID names a subscription or agent-only model.
    Blocked {
        /// Blocklist entry that matched.
        marker: &'static str,
    },
}

impl fmt::Display for ModelRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blank => f.write_str("the model ID is blank")?,
            Self::Malformed => {
                f.write_str("the model ID must be printable ASCII without spaces")?;
            }
            Self::Blocked { marker } => write!(
                f,
                "the model ID matches the subscription or agent-only marker `{marker}`"
            )?,
        }
        f.write_str("; pick a pay-as-you-go decision model listed by `doclint models`")
    }
}

impl Error for ModelRejection {}

/// Model ID that passed the non-subscription guard; [`ModelId::parse`] is its only
/// constructor, so holding one proves the guard ran.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ModelId(String);

impl ModelId {
    /// Validates `id` against the case-normalized subscription and agent-only blocklist.
    pub fn parse(id: &str) -> Result<Self, ModelRejection> {
        if id.trim().is_empty() {
            return Err(ModelRejection::Blank);
        }
        if !id.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ModelRejection::Malformed);
        }
        let lower = id.to_ascii_lowercase();
        // `~provider/model` is an alias of a provider's model, not another namespace.
        let lower = lower.strip_prefix('~').unwrap_or(&lower);
        let namespace = lower.split_once('/').map(|(namespace, _)| namespace);
        let tokens: Vec<&str> = lower.split(['/', ':', '-', '_', '.']).collect();
        let in_tokens = |marker: &str| {
            let needle: Vec<&str> = marker.split('-').collect();
            tokens.windows(needle.len()).any(|run| run == needle)
        };
        let blocked = BLOCKED_NAMESPACES
            .into_iter()
            .find(|blocked| namespace == Some(*blocked))
            .or_else(|| BLOCKED_MARKERS.into_iter().find(|marker| in_tokens(marker)));
        match blocked {
            Some(marker) => Err(ModelRejection::Blocked { marker }),
            None => Ok(Self(id.to_owned())),
        }
    }

    /// The ID as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why an origin is not accepted as a decision endpoint. No variant carries the
/// rejected text, which may hold credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointError {
    /// Not a URL with a scheme and a host.
    Malformed,
    /// The scheme is neither `https` nor `http`.
    UnsupportedScheme,
    /// The origin embeds a user name or password.
    Credentials,
    /// The origin has a path, query, or fragment.
    NotBareOrigin,
    /// The port is not a number from 1 to 65535.
    InvalidPort,
    /// Plain `http` to a host other than the three loopback names.
    InsecureRemote,
    /// A loopback origin was required.
    NotLoopback,
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "the origin is not a URL; write it as `https://host[:port]`",
            Self::UnsupportedScheme => "the origin must start with `https://` or `http://`",
            Self::Credentials => "the origin must not embed a user name or password",
            Self::NotBareOrigin => {
                "the origin must be `scheme://host[:port]` without a path, query, or fragment"
            }
            Self::InvalidPort => "the origin's port must be a number from 1 to 65535",
            Self::InsecureRemote => {
                "plain `http://` is only allowed for `127.0.0.1`, `localhost`, and `[::1]`; \
                 use `https://`"
            }
            Self::NotLoopback => {
                "only `127.0.0.1`, `localhost`, and `[::1]` origins are allowed here"
            }
        })
    }
}

impl Error for EndpointError {}

/// Trust class of an [`Endpoint`], which decides credentials, privacy fields, and proxies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointKind {
    /// Exactly `https://openrouter.ai` on port 443: the only origin that receives the API key.
    OpenRouter,
    /// Any other HTTPS origin: never receives the API key.
    Remote,
    /// `127.0.0.1`, `localhost`, or `[::1]`: no API key, no proxy, plain HTTP allowed.
    Loopback,
}

/// Validated base origin of a decision server; every route is built from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    origin: String,
    kind: EndpointKind,
}

impl Endpoint {
    /// OpenRouter, the default endpoint.
    pub fn openrouter() -> Self {
        Self {
            origin: "https://openrouter.ai".to_owned(),
            kind: EndpointKind::OpenRouter,
        }
    }

    /// Parses `scheme://host[:port]`, requiring HTTPS for every host but the loopback names.
    pub fn parse(origin: &str) -> Result<Self, EndpointError> {
        // `Uri` silently drops a fragment, so it is refused before parsing.
        if origin.contains('#') {
            return Err(EndpointError::NotBareOrigin);
        }
        let uri: Uri = origin.parse().map_err(|_| EndpointError::Malformed)?;
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return Err(EndpointError::UnsupportedScheme),
        };
        let authority = uri.authority().ok_or(EndpointError::Malformed)?;
        if authority.as_str().contains('@') {
            return Err(EndpointError::Credentials);
        }
        if !matches!(uri.path(), "" | "/") || uri.query().is_some() {
            return Err(EndpointError::NotBareOrigin);
        }
        let host = authority.host().to_ascii_lowercase();
        // `Authority::port` reads an out-of-range port as absent, so the text is parsed here.
        let port = match authority.as_str().get(host.len()..) {
            Some("") => None,
            Some(rest) => match rest.strip_prefix(':').map(str::parse::<u16>) {
                Some(Ok(port)) if port != 0 => Some(port),
                _ => return Err(EndpointError::InvalidPort),
            },
            None => return Err(EndpointError::Malformed),
        };
        let default_port = if https { 443 } else { 80 };
        let kind = if matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
            EndpointKind::Loopback
        } else if !https {
            return Err(EndpointError::InsecureRemote);
        } else if host == "openrouter.ai" && port.unwrap_or(443) == 443 {
            EndpointKind::OpenRouter
        } else {
            EndpointKind::Remote
        };
        let scheme = if https { "https" } else { "http" };
        let origin = match port.filter(|port| *port != default_port) {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        };
        Ok(Self { origin, kind })
    }

    /// Parses an origin that must be one of the loopback names.
    pub fn parse_loopback(origin: &str) -> Result<Self, EndpointError> {
        let endpoint = Self::parse(origin)?;
        if endpoint.kind == EndpointKind::Loopback {
            Ok(endpoint)
        } else {
            Err(EndpointError::NotLoopback)
        }
    }

    /// Normalized `scheme://host[:port]`, lowercase and without a default port.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Trust class of the origin.
    pub const fn kind(&self) -> EndpointKind {
        self.kind
    }

    /// Absolute URL of a fixed route that starts with `/`.
    fn url(&self, route: &str) -> String {
        format!("{}{route}", self.origin)
    }
}

/// Calibrated probability in `[0, 1]` that the defect is present.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score(f64);

impl Score {
    /// Accepts a finite value from 0 to 1 inclusive.
    pub fn new(value: f64) -> Option<Self> {
        (0.0..=1.0).contains(&value).then_some(Self(value))
    }

    /// The probability.
    pub const fn get(self) -> f64 {
        self.0
    }
}

/// Version tag hashed into every [`InferenceKey`]; change it whenever the hashed fields
/// or the wire payload change meaning.
const INFERENCE_KEY_VERSION: &str = "doclint-inference-v1";
/// The one question every request asks.
const QUESTION_KEY: &str = "defect";
const QUESTION_TYPE: &str = "noul";

/// SHA-256 over everything that determines a decision: the endpoint and the exact
/// inference payload. Rule identity, severity, messages, thresholds, budgets, prices, and
/// credentials are not inputs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct InferenceKey([u8; 32]);

impl InferenceKey {
    /// Parses 64 lowercase hexadecimal digits.
    fn from_hex(hex: &str) -> Option<Self> {
        let lower_hex = |byte: &u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if hex.len() != 64 || !hex.bytes().all(|byte| lower_hex(&byte)) {
            return None;
        }
        let mut digest = [0; 32];
        for (index, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
        }
        Some(Self(digest))
    }
}

impl fmt::Display for InferenceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for InferenceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InferenceKey({self})")
    }
}

/// One binary defect question about one assembled state, ready to replay or dispatch.
///
/// Preparing a request and deriving its key need no I/O, credentials, or catalog.
#[derive(Clone, Copy)]
pub struct DecisionRequest<'a> {
    endpoint: &'a Endpoint,
    model: &'a ModelId,
    instructions: &'a str,
    criteria: &'a Criteria,
    state: &'a str,
}

impl<'a> DecisionRequest<'a> {
    /// Pairs the caller's `instructions` and assembled `state` with a rule's `criteria`.
    pub const fn new(
        endpoint: &'a Endpoint,
        model: &'a ModelId,
        instructions: &'a str,
        criteria: &'a Criteria,
        state: &'a str,
    ) -> Self {
        Self {
            endpoint,
            model,
            instructions,
            criteria,
            state,
        }
    }

    /// Endpoint the request is dispatched to.
    pub const fn endpoint(&self) -> &'a Endpoint {
        self.endpoint
    }

    /// `provider.data_collection` value; every endpoint but loopback must deny retention.
    fn data_collection(&self) -> Option<&'static str> {
        (self.endpoint.kind != EndpointKind::Loopback).then_some("deny")
    }

    /// Replay key; equal keys are the same inference.
    pub fn inference_key(&self) -> InferenceKey {
        let fields = [
            INFERENCE_KEY_VERSION,
            self.endpoint.origin(),
            self.model.as_str(),
            QUESTION_KEY,
            QUESTION_TYPE,
            self.instructions,
            &self.criteria.when_true,
            &self.criteria.when_false,
            self.state,
            self.data_collection().unwrap_or(""),
        ];
        let mut hasher = Sha256::new();
        // Length prefixes keep adjacent fields from sharing a boundary.
        for field in fields {
            hasher.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
            hasher.update(field.as_bytes());
        }
        InferenceKey(hasher.finalize().into())
    }

    /// JSON body of `POST /api/alpha/decisions`; [`Self::inference_key`] hashes the same fields.
    fn body(&self) -> String {
        let mut body = json!({
            "model": self.model.as_str(),
            "state": self.state,
            "questions": {
                QUESTION_KEY: {
                    "type": QUESTION_TYPE,
                    "instructions": self.instructions,
                    "criteria": {
                        "true": self.criteria.when_true,
                        "false": self.criteria.when_false,
                    },
                },
            },
        });
        if let Some(policy) = self.data_collection() {
            body["provider"] = json!({ "data_collection": policy });
        }
        body.to_string()
    }
}

/// Shows where a request goes, never the instructions, criteria, or state it carries.
impl fmt::Debug for DecisionRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionRequest")
            .field("endpoint", &self.endpoint.origin())
            .field("model", &self.model.as_str())
            .field("inference_key", &self.inference_key())
            .finish_non_exhaustive()
    }
}

/// How [`resolve`] obtained a score.
#[derive(Debug)]
pub enum Resolution {
    /// Replayed from the cache at no cost: nothing was sent and there is no fresh usage.
    Replayed(Score),
    /// Answered by one inference request.
    Fresh {
        /// The validated decision and its usage, kept even when `cache_write` failed.
        decision: Decision,
        /// Whether the score was persisted for replay.
        cache_write: Result<(), CacheError>,
    },
}

impl Resolution {
    /// The score, whichever way it was obtained.
    pub const fn score(&self) -> Score {
        match self {
            Self::Replayed(score) => *score,
            Self::Fresh { decision, .. } => decision.score,
        }
    }
}

/// Replays `request` from `cache`, or sends it once and records the validated score.
///
/// A failed inference is never recorded, and a failed cache write never repeats the
/// request: it is reported beside the decision it could not persist.
pub fn resolve(
    client: &DecisionClient,
    cache: &mut DecisionCache,
    request: &DecisionRequest<'_>,
) -> Result<Resolution, ClientError> {
    let key = request.inference_key();
    if let Some(score) = cache.lookup(&key) {
        return Ok(Resolution::Replayed(score));
    }
    let decision = client.decide(request)?;
    let cache_write = cache.record(key, decision.score);
    Ok(Resolution::Fresh {
        decision,
        cache_write,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{MockServer, Reply, TempTree};

    pub(super) fn criteria() -> Criteria {
        Criteria {
            when_true: "The doc contradicts itself.".to_owned(),
            when_false: "The doc is consistent.".to_owned(),
        }
    }

    pub(super) fn model(id: &str) -> ModelId {
        ModelId::parse(id).expect("allowed model ID")
    }

    #[test]
    fn model_guard_blocks_subscription_ids_but_not_near_matches() {
        for id in [
            "nace-ai/drex-max",
            "~typesafe/jev-latest",
            "antdigital/lingdt-decision-fast-1.0:free",
            "typesafe/jev-1.13",
            "openai/chatgpt-4o-latest",
            "acme/subscriptions-classifier",
            "acme/agent-only1",
            "local-model",
        ] {
            assert_eq!(model(id).as_str(), id);
        }
        for (id, marker) in [
            ("github-copilot/gpt-decider", "github-copilot"),
            ("ChatGPT/decider", "chatgpt"),
            ("~claude-max/decider", "claude-max"),
            ("acme/Claude-Code-decider", "claude-code"),
            ("acme/decider:subscription", "subscription"),
            ("acme/decider_agent.only", "agent-only"),
            ("codex-cli", "codex-cli"),
        ] {
            let rejection = ModelId::parse(id).expect_err("blocked model ID");
            assert_eq!(rejection, ModelRejection::Blocked { marker }, "{id}");
            assert!(
                rejection
                    .to_string()
                    .contains("pay-as-you-go decision model")
            );
        }
        for blank in ["", "  ", "\t\n"] {
            assert_eq!(ModelId::parse(blank), Err(ModelRejection::Blank));
        }
        for malformed in ["acme/de cider", "acme/decider\n", "acme/décider"] {
            assert_eq!(ModelId::parse(malformed), Err(ModelRejection::Malformed));
        }
    }

    #[test]
    fn endpoints_require_bare_https_or_loopback_origins() {
        for (origin, normalized, kind) in [
            (
                "https://openrouter.ai",
                "https://openrouter.ai",
                EndpointKind::OpenRouter,
            ),
            (
                "HTTPS://OpenRouter.ai:443/",
                "https://openrouter.ai",
                EndpointKind::OpenRouter,
            ),
            (
                "https://openrouter.ai:8443",
                "https://openrouter.ai:8443",
                EndpointKind::Remote,
            ),
            (
                "https://openrouter.ai.example.com",
                "https://openrouter.ai.example.com",
                EndpointKind::Remote,
            ),
            (
                "https://api.openrouter.ai",
                "https://api.openrouter.ai",
                EndpointKind::Remote,
            ),
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080",
                EndpointKind::Loopback,
            ),
            (
                "http://localhost:80",
                "http://localhost",
                EndpointKind::Loopback,
            ),
            (
                "http://[::1]:9000/",
                "http://[::1]:9000",
                EndpointKind::Loopback,
            ),
            (
                "https://localhost:8443",
                "https://localhost:8443",
                EndpointKind::Loopback,
            ),
        ] {
            let endpoint = Endpoint::parse(origin).expect(origin);
            assert_eq!((endpoint.origin(), endpoint.kind()), (normalized, kind));
        }
        assert_eq!(
            Endpoint::parse("https://openrouter.ai"),
            Ok(Endpoint::openrouter())
        );
        for (origin, error) in [
            ("http://openrouter.ai", EndpointError::InsecureRemote),
            ("http://127.0.0.2:8080", EndpointError::InsecureRemote),
            (
                "http://localhost.example.com",
                EndpointError::InsecureRemote,
            ),
            ("http://[::2]", EndpointError::InsecureRemote),
            (
                "https://key:secret@openrouter.ai",
                EndpointError::Credentials,
            ),
            ("http://secret@localhost", EndpointError::Credentials),
            ("https://openrouter.ai/api/v1", EndpointError::NotBareOrigin),
            (
                "https://openrouter.ai/?key=secret",
                EndpointError::NotBareOrigin,
            ),
            ("https://openrouter.ai#secret", EndpointError::NotBareOrigin),
            ("http://localhost:0", EndpointError::InvalidPort),
            ("http://localhost:65536", EndpointError::InvalidPort),
            ("http://localhost:", EndpointError::InvalidPort),
            ("ftp://localhost", EndpointError::UnsupportedScheme),
            ("openrouter.ai", EndpointError::UnsupportedScheme),
            ("", EndpointError::Malformed),
            ("https://", EndpointError::Malformed),
            ("http://local host", EndpointError::Malformed),
        ] {
            assert_eq!(Endpoint::parse(origin), Err(error), "{origin}");
            assert!(!error.to_string().contains("secret"));
        }
        assert_eq!(
            Endpoint::parse_loopback("https://openrouter.ai"),
            Err(EndpointError::NotLoopback)
        );
        assert!(Endpoint::parse_loopback("http://localhost:1234").is_ok());
    }

    #[test]
    fn inference_key_tracks_every_inference_input_and_nothing_else() {
        let (remote, local) = (
            Endpoint::openrouter(),
            Endpoint::parse("http://127.0.0.1:8080").expect("loopback"),
        );
        let (fast, slow) = (model("typesafe/jev-1.13"), model("nace-ai/drex-max"));
        let (criteria, other) = (
            criteria(),
            Criteria {
                when_true: "The doc is consistent.".to_owned(),
                when_false: "The doc contradicts itself.".to_owned(),
            },
        );
        let base = DecisionRequest::new(&remote, &fast, "Judge the doc.", &criteria, "# Title");
        let variants = [
            DecisionRequest::new(&local, &fast, "Judge the doc.", &criteria, "# Title"),
            DecisionRequest::new(&remote, &slow, "Judge the doc.", &criteria, "# Title"),
            DecisionRequest::new(&remote, &fast, "Judge the diff.", &criteria, "# Title"),
            DecisionRequest::new(&remote, &fast, "Judge the doc.", &other, "# Title"),
            DecisionRequest::new(&remote, &fast, "Judge the doc.", &criteria, "# Title\n"),
            // The same bytes split differently between two fields are another inference.
            DecisionRequest::new(&remote, &fast, "Judge the doc.#", &criteria, " Title"),
        ];
        let mut keys: Vec<String> = variants
            .iter()
            .map(|request| request.inference_key().to_string())
            .collect();
        keys.push(base.inference_key().to_string());
        let unique: std::collections::HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "{keys:?}");

        // Separately allocated but equal inputs replay, whatever rule or key asks.
        let (same_endpoint, same_model, same_criteria) = (
            Endpoint::openrouter(),
            model("typesafe/jev-1.13"),
            criteria.clone(),
        );
        let again = DecisionRequest::new(
            &same_endpoint,
            &same_model,
            "Judge the doc.",
            &same_criteria,
            "# Title",
        );
        assert_eq!(again.inference_key(), base.inference_key());
        let hex = base.inference_key().to_string();
        assert_eq!(InferenceKey::from_hex(&hex), Some(base.inference_key()));
        for bad in [
            &hex[1..],
            &hex.to_uppercase(),
            &hex.replace(&hex[..2], "+f"),
        ] {
            assert_eq!(InferenceKey::from_hex(bad), None, "{bad}");
        }
        let debug = format!("{base:?}");
        assert!(debug.contains(&hex) && !debug.contains("Title") && !debug.contains("Judge"));
    }

    #[test]
    fn scores_are_finite_probabilities() {
        for valid in [0.0, 0.5, 1.0] {
            assert!(
                Score::new(valid).is_some_and(|score| score.get().to_bits() == valid.to_bits())
            );
        }
        for invalid in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            assert_eq!(Score::new(invalid), None);
        }
    }

    const ANSWER: &str = r#"{"answers":{"defect":{"type":"noul","noul":0.75}},"usage":{"input_tokens":9,"output_tokens":1}}"#;

    #[test]
    fn resolve_replays_hits_without_dispatch_and_never_caches_failures() {
        let tree = TempTree::new("semantic-resolve");
        let server = MockServer::start(vec![Reply::status(503, ""), Reply::json(ANSWER)]);
        let (endpoint, model, criteria) = (
            Endpoint::parse(&server.origin()).expect("loopback"),
            model("typesafe/jev-1.13"),
            criteria(),
        );
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
        let client = DecisionClient::new(None);
        let mut cache = DecisionCache::open(tree.path()).expect("open");

        let failed = resolve(&client, &mut cache, &request).expect_err("upstream failure");
        assert_eq!(failed.failure, Failure::Status(503));
        assert_eq!(cache.lookup(&request.inference_key()), None);

        let fresh = resolve(&client, &mut cache, &request).expect("fresh");
        assert!(matches!(
            &fresh,
            Resolution::Fresh { decision, cache_write: Ok(()) } if decision.usage.input_tokens == 9
        ));
        let replayed = resolve(&client, &mut cache, &request).expect("replay");
        assert!(matches!(replayed, Resolution::Replayed(_)));
        assert_eq!(replayed.score(), fresh.score());
        assert_eq!(Some(fresh.score()), Score::new(0.75));

        let mut reopened = DecisionCache::open(tree.path()).expect("reopen");
        let replayed = resolve(&client, &mut reopened, &request).expect("replay after reopen");
        assert!(matches!(replayed, Resolution::Replayed(_)));
        // One failed and one successful POST; neither replay sent anything.
        assert_eq!(server.requests().len(), 2);
        let stored = std::fs::read_to_string(tree.path().join(CACHE_FILE)).expect("cache file");
        for plaintext in ["Judge", "state", "typesafe", "contradicts", "127.0.0.1"] {
            assert!(!stored.contains(plaintext), "{stored}");
        }
    }

    #[test]
    fn a_cache_write_failure_keeps_the_decision_and_sends_nothing_more() {
        let tree = TempTree::new("semantic-resolve-write-failure");
        let server = MockServer::start(vec![Reply::json(ANSWER)]);
        let (endpoint, model, criteria) = (
            Endpoint::parse(&server.origin()).expect("loopback"),
            model("typesafe/jev-1.13"),
            criteria(),
        );
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
        let mut cache = DecisionCache::open(tree.path()).expect("open");
        // A file where the cache directory belongs makes every write fail.
        tree.write(".doclint", "not a directory");

        let resolution = resolve(&DecisionClient::new(None), &mut cache, &request).expect("fresh");
        let Resolution::Fresh {
            decision,
            cache_write: Err(CacheError::Io { .. }),
        } = &resolution
        else {
            panic!("expected a kept decision with a failed cache write: {resolution:?}");
        };
        assert_eq!(Some(decision.score), Score::new(0.75));
        assert_eq!(decision.usage.output_tokens, 1);
        assert_eq!(cache.lookup(&request.inference_key()), None);
        assert_eq!(server.requests().len(), 1);
    }
}
