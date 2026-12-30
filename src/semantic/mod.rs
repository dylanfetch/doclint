//! Tier 3 decision-model engine: guarded model IDs, validated endpoints, prepared
//! requests with their replay key, the wire client, the priced catalog, the replay cache,
//! and the budgeted run that `check` and `lint-rubric` share.
//!
//! A [`Session`] makes the decisions of one run: each is replayed from the
//! [`DecisionCache`] or, on a miss, dispatched once through the [`budget`] reservation.
//! [`execute`] drives the items [`context`] assembles through one, and the first item that
//! cannot finish stops the run fail-closed. [`check`] does the same and then looks for the
//! [`sections`] its defective pairs are about.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::num::NonZeroU32;
use std::path::Path;

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use ureq::http::Uri;

use crate::config::{Criteria, SemanticRule, SemanticSettings};
use crate::diagnostic::{
    IncompleteReason, Sections, SemanticFailureSite, SemanticOutcome, SemanticReport,
};

pub(crate) mod auth;
mod budget;
mod cache;
pub(crate) mod cases;
mod catalog;
mod client;
pub(crate) mod confine;
pub(crate) mod context;
pub(crate) mod rubric;
mod sections;

#[cfg(test)]
mod execution_tests;

pub use auth::{AuthError, AuthLoginOptions, AuthStatusOptions};
pub use budget::Accounting;
pub use cache::{CacheError, DecisionCache};
pub use catalog::{ModelPricing, Picodollars, QuoteError, Rates};
pub use client::{ClientError, Decision, DecisionClient, Usage};
pub use confine::ConfineError;
pub use rubric::RubricError;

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
///
/// `NaN` is rejected and `-0.0` is folded to `+0.0` at construction, so equality and
/// total ordering are canonical.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Score(f64);

impl Score {
    /// Accepts a finite value from 0 to 1 inclusive, folding `-0.0` to `+0.0`.
    pub fn new(value: f64) -> Option<Self> {
        (0.0..=1.0).contains(&value).then_some(Self(value + 0.0))
    }

    /// The probability.
    pub const fn get(self) -> f64 {
        self.0
    }

    /// `true` when this score reaches or exceeds the shared `0.5` defect threshold.
    pub const fn is_defect(self) -> bool {
        self.0 >= DEFECT_THRESHOLD
    }
}

impl Eq for Score {}

impl PartialOrd for Score {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Score {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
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

/// SHA-256 of `fields`, each prefixed with its length so that adjacent fields never
/// share a boundary.
fn framed_sha256(fields: &[&str]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for field in fields {
        hasher.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.finalize().into()
}

/// Lowercase hexadecimal [`framed_sha256`] of `fields`: a stable finding subject for an
/// item that has no shorter name.
pub(crate) fn digest(fields: &[&str]) -> String {
    InferenceKey(framed_sha256(fields)).to_string()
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

    /// Model that answers the request.
    pub const fn model(&self) -> &'a ModelId {
        self.model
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
        InferenceKey(framed_sha256(&[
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
        ]))
    }

    /// JSON body of `POST /api/v1/decisions`; [`Self::inference_key`] hashes the same fields.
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

/// How [`resolve_with`] obtained a score.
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

/// Cache-first resolver for the budgeted run: `on_miss` is called at
/// most once, only when `cache` has no score for `request`, and only its success is recorded.
fn resolve_with<E>(
    cache: &mut DecisionCache,
    request: &DecisionRequest<'_>,
    on_miss: impl FnOnce() -> Result<Decision, E>,
) -> Result<Resolution, E> {
    let key = request.inference_key();
    if let Some(score) = cache.lookup(&key) {
        return Ok(Resolution::Replayed(score));
    }
    let decision = on_miss()?;
    let cache_write = cache.record(key, decision.score);
    Ok(Resolution::Fresh {
        decision,
        cache_write,
    })
}

/// What a spending cap must look like, in the errors of `--max-cost` and of the config.
pub(crate) const MAX_COST_FORMAT: &str =
    "a non-negative decimal USD amount with at most 12 fractional digits, such as `0.01`";

/// Why a `--model`, `--endpoint`, or `--max-cost` value is rejected. No variant carries
/// the rejected text, which may hold credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupError {
    /// `--model` failed the non-subscription guard.
    Model(ModelRejection),
    /// `--endpoint` is not a loopback origin.
    Endpoint(EndpointError),
    /// `--max-cost` is not an exact, non-negative picodollar amount.
    MaxCost,
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(rejection) => write!(f, "invalid `--model`: {rejection}"),
            Self::Endpoint(error) => write!(f, "invalid `--endpoint`: {error}"),
            Self::MaxCost => write!(f, "invalid `--max-cost`: write {MAX_COST_FORMAT}"),
        }
    }
}

impl Error for SetupError {}

/// Parsed `--model`, `--max-cost` and `--endpoint`; `None` for a flag that was not given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionFlags {
    endpoint: Option<Endpoint>,
    model: Option<ModelId>,
    cap: Option<Picodollars>,
}

impl ExecutionFlags {
    /// Validates the raw flag values without any I/O; an endpoint must be a loopback origin.
    pub fn parse(
        model: Option<&str>,
        max_cost: Option<&str>,
        endpoint: Option<&str>,
    ) -> Result<Self, SetupError> {
        let endpoint = endpoint.map(Endpoint::parse_loopback).transpose();
        let model = model.map(ModelId::parse).transpose();
        let parse_cap = |amount| Picodollars::parse_exact(amount).ok_or(SetupError::MaxCost);
        Ok(Self {
            endpoint: endpoint.map_err(SetupError::Endpoint)?,
            model: model.map_err(SetupError::Model)?,
            cap: max_cost.map(parse_cap).transpose()?,
        })
    }

    /// Endpoint and cap of a run: the flags, then `settings`.
    ///
    /// Without either, the cap is zero, so paid work needs an explicit allowance, and the
    /// endpoint is OpenRouter, which only a flag can change.
    pub fn setup(&self, settings: &SemanticSettings) -> SemanticSetup {
        SemanticSetup {
            endpoint: self.endpoint.clone().unwrap_or_else(Endpoint::openrouter),
            cap: self.cap.or(settings.max_cost).unwrap_or_default(),
        }
    }

    /// Model that judges the items of `rule`: `--model`, then the rule's own, then the one
    /// in `settings`.
    pub fn model_for<'a>(
        &'a self,
        rule: &'a SemanticRule,
        settings: &'a SemanticSettings,
    ) -> Option<&'a ModelId> {
        let configured = || rule.model.as_ref().or(settings.model.as_ref());
        self.model.as_ref().or_else(configured)
    }
}

/// Validated execution settings that every item of one Tier 3 run shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticSetup {
    /// Decision server: OpenRouter, or the loopback server `--endpoint` names.
    pub endpoint: Endpoint,
    /// Hard spending cap of the run, whatever models it uses.
    pub cap: Picodollars,
}

/// Fail-closed stop of a run: what [`SemanticOutcome::Incomplete`] carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// Typed category of the stop.
    pub reason: IncompleteReason,
    /// Safe description: fixed vocabulary, amounts, and local paths only.
    pub detail: String,
    /// `true` when a dispatched request may have been billed.
    pub billing_uncertain: bool,
    /// Redacted rule/document/item location where execution stopped, when tied to an item.
    pub failed_item: Option<Box<SemanticFailureSite>>,
    /// Number of scheduled items that remained unfinished when execution stopped.
    pub remaining_items: Option<usize>,
}

impl Stop {
    /// A stop before anything was sent, so nothing can have been billed.
    fn precondition(detail: String) -> Self {
        Self {
            reason: IncompleteReason::PreconditionFailed,
            detail,
            billing_uncertain: false,
            failed_item: None,
            remaining_items: None,
        }
    }

    /// A stop because a request state could not be serialized.
    fn unencodable() -> Self {
        Self::precondition("cannot encode the request state as JSON".to_owned())
    }

    /// Attaches the remaining unfinished item count for a run-level stop before any item.
    const fn with_remaining(mut self, remaining_items: usize) -> Self {
        self.remaining_items = Some(remaining_items);
        self
    }

    /// Attaches the failing item site and remaining unfinished item count.
    fn at_item(mut self, site: SemanticFailureSite, remaining_items: usize) -> Self {
        self.failed_item = Some(Box::new(site));
        self.remaining_items = Some(remaining_items);
        self
    }
}

impl From<Stop> for SemanticOutcome {
    fn from(stop: Stop) -> Self {
        Self::Incomplete {
            reason: stop.reason,
            detail: stop.detail,
            billing_uncertain: stop.billing_uncertain,
            failed_item: stop.failed_item.map(|site| *site),
            remaining_items: stop.remaining_items,
        }
    }
}

/// Decision boundary shared by `check --semantic` and `lint-rubric`: a score of at least
/// one half is the defect.
const DEFECT_THRESHOLD: f64 = 0.5;

/// One Tier 3 run: its setup, its budget, and the replay cache it uses, if any.
///
/// Every decision of a run goes through one session, so one cap bounds them all and one
/// report accounts for them.
#[derive(Debug)]
pub(crate) struct Session<'a> {
    setup: &'a SemanticSetup,
    budget: budget::Budget<'a>,
    cache: Option<DecisionCache>,
}

/// A decision that was obtained, by replay or by a request.
#[derive(Debug)]
pub(crate) struct Decided {
    /// The score, valid even when `unrecorded` is set.
    pub score: Score,
    /// Why the settled answer could not be cached. The caller must not decide anything more:
    /// sending more would pay for answers that cannot be replayed.
    pub unrecorded: Option<CacheError>,
}

impl<'a> Session<'a> {
    /// A session without a cache: until [`Self::open_cache`], every decision is requested
    /// and none is recorded.
    pub(crate) fn new(setup: &'a SemanticSetup, client: &'a DecisionClient) -> Self {
        Self {
            setup,
            budget: budget::Budget::new(client, setup),
            cache: None,
        }
    }

    /// Reads the cache below the lint root `root`, which later decisions replay and extend.
    /// Nothing is written before the first decision.
    pub(crate) fn open_cache(&mut self, root: &Path) -> Result<(), Stop> {
        let opened = DecisionCache::open(root);
        self.cache = Some(opened.map_err(|error| Stop::precondition(error.to_string()))?);
        Ok(())
    }

    /// Endpoint every request of the session must name.
    pub(crate) const fn endpoint(&self) -> &'a Endpoint {
        &self.setup.endpoint
    }

    /// Decides `request`: replays it, or reserves its worst case, sends it once, settles
    /// it, and records the score.
    ///
    /// An error means there is no decision; whether it may have been billed is in the
    /// [`Stop`]. The caller must send nothing more after an error or a [`Decided::unrecorded`].
    pub(crate) fn decide(&mut self, request: &DecisionRequest<'_>) -> Result<Decided, Stop> {
        let Self { budget, cache, .. } = self;
        let Some(cache) = cache else {
            let score = budget.decide(request)?.score;
            return Ok(Decided {
                score,
                unrecorded: None,
            });
        };
        let resolution = resolve_with(cache, request, || budget.decide(request))?;
        let score = resolution.score();
        let unrecorded = match resolution {
            Resolution::Replayed(_) => {
                budget.replayed();
                None
            }
            Resolution::Fresh { cache_write, .. } => cache_write.err(),
        };
        Ok(Decided { score, unrecorded })
    }

    /// Report of a run that ended as `ended`, with the cost of every decision so far.
    pub(crate) fn report(&self, ended: Result<(), Stop>) -> SemanticReport {
        SemanticReport {
            outcome: ended.map_or_else(Stop::into, |()| SemanticOutcome::Complete),
            unlocated: None,
            cost: self.budget.accounting(),
        }
    }
}

/// How often a run decides its items, and with that whether it uses the replay cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounds {
    /// Once, through the cache.
    Once,
    /// This many times, one whole round after the other. The cache is neither read nor
    /// written: a replay shows no variation, and a recorded score would be a random pick
    /// that `check` then replays.
    Repeated(NonZeroU32),
}

impl Rounds {
    /// Number of rounds.
    pub(crate) fn count(self) -> usize {
        match self {
            Self::Once => 1,
            Self::Repeated(times) => usize::try_from(times.get()).unwrap_or(usize::MAX),
        }
    }
}

/// What a run finished before it completed or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    /// Validated score of each finished decision, in dispatch order: with `n` items, the
    /// one of item `i` in round `r` is at `r * n + i`. A completed run has them all.
    pub scores: Vec<Score>,
    /// Completion and cost evidence.
    pub report: SemanticReport,
}

/// Decides `items` in order, `rounds` times, in one [`Session`] with the budget of `setup`.
///
/// The cache under `root` is opened only when there is work, and credentials, the catalog,
/// and a reservation are needed only on a miss. The first decision that cannot finish stops
/// the run; one that was obtained but could not be cached is kept and stops it as well, so
/// nothing is ever sent twice.
pub(crate) fn execute(
    root: &Path,
    setup: &SemanticSetup,
    client: &DecisionClient,
    items: &[context::Item<'_>],
    rounds: Rounds,
) -> Run {
    let mut session = Session::new(setup, client);
    let mut scores = Vec::with_capacity(items.len());
    let ended = drive(root, &mut session, items, rounds, &mut scores);
    Run {
        scores,
        report: session.report(ended),
    }
}

/// What a `check` decided about its items.
#[derive(Debug)]
pub(crate) struct Checked {
    /// Validated score of each finished item, in order.
    pub scores: Vec<Score>,
    /// Sections that the defective pairs are about, by the index of their item.
    pub sections: BTreeMap<usize, Sections>,
    /// Completion and cost evidence of both steps.
    pub report: SemanticReport,
}

/// Decides `items` once, as [`execute`] does, and then, only if all of them were decided,
/// finds the sections of the defective pairs with what is left of the budget.
///
/// A search that stops changes neither a score nor the outcome; the report counts what it
/// left out.
pub(crate) fn check<'a>(
    root: &Path,
    setup: &SemanticSetup,
    client: &DecisionClient,
    context: &'a context::Context<'_>,
    items: &[context::Item<'a>],
) -> Checked {
    let mut session = Session::new(setup, client);
    let mut scores = Vec::with_capacity(items.len());
    let ended = drive(root, &mut session, items, Rounds::Once, &mut scores);
    let located = if ended.is_ok() {
        sections::locate(&mut session, context, items, &scores)
    } else {
        sections::Located::default()
    };
    Checked {
        scores,
        sections: located.sections,
        report: SemanticReport {
            unlocated: located.unlocated,
            ..session.report(ended)
        },
    }
}

/// Body of [`execute`] and the first step of [`check`]: pushes one score per finished decision until one cannot finish.
fn drive(
    root: &Path,
    session: &mut Session<'_>,
    items: &[context::Item<'_>],
    rounds: Rounds,
    scores: &mut Vec<Score>,
) -> Result<(), Stop> {
    if items.is_empty() {
        return Ok(());
    }
    let scheduled = items.len().saturating_mul(rounds.count());
    if rounds == Rounds::Once {
        let opened = session.open_cache(root);
        opened.map_err(|stop| stop.with_remaining(scheduled))?;
    }
    for item in (0..rounds.count()).flat_map(|_| items) {
        let state = item.input.state().map_err(|_| {
            Stop::unencodable().at_item(item.failure_site(), scheduled - scores.len())
        })?;
        let request = DecisionRequest::new(
            session.endpoint(),
            item.model,
            item.input.instructions(),
            &item.rule.criteria,
            &state,
        );
        let decided = session
            .decide(&request)
            .map_err(|stop| stop.at_item(item.failure_site(), scheduled - scores.len()))?;
        scores.push(decided.score);
        if let Some(error) = decided.unrecorded {
            let stop = Stop::precondition(format!(
                "{error}; the decision was kept, and nothing more was sent because it could \
                 not be replayed"
            ));
            return Err(stop.at_item(item.failure_site(), scheduled - scores.len()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cache::CACHE_FILE;
    use super::client::Failure;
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
        let blocked = |id: &str, marker: &'static str| {
            let rejection = ModelId::parse(id).expect_err("blocked model ID");
            assert_eq!(rejection, ModelRejection::Blocked { marker }, "{id}");
            let shown = rejection.to_string();
            assert!(shown.contains(marker) && shown.contains("pay-as-you-go decision model"));
        };
        blocked("github-copilot/gpt-decider", "github-copilot");
        blocked("ChatGPT/decider", "chatgpt");
        blocked("~claude-max/decider", "claude-max");
        blocked("acme/Claude-Code-decider", "claude-code");
        blocked("acme/decider:subscription", "subscription");
        blocked("acme/decider_agent.only", "agent-only");
        blocked("codex-cli", "codex-cli");
        for blank in ["", "  ", "\t\n"] {
            assert_eq!(ModelId::parse(blank), Err(ModelRejection::Blank));
        }
        for malformed in ["acme/de cider", "acme/decider\n", "acme/décider"] {
            assert_eq!(ModelId::parse(malformed), Err(ModelRejection::Malformed));
        }
    }

    #[test]
    fn endpoints_require_bare_https_or_loopback_origins() {
        use EndpointError::{Credentials, InsecureRemote, InvalidPort, NotBareOrigin};
        use EndpointError::{Malformed, NotLoopback, UnsupportedScheme};
        use EndpointKind::{Loopback, OpenRouter, Remote};

        let accepts = |origin: &str, normalized: &str, kind: EndpointKind| {
            let endpoint = Endpoint::parse(origin).expect(origin);
            assert_eq!((endpoint.origin(), endpoint.kind()), (normalized, kind));
        };
        let openrouter = "https://openrouter.ai";
        accepts(openrouter, openrouter, OpenRouter);
        accepts("HTTPS://OpenRouter.ai:443/", openrouter, OpenRouter);
        assert_eq!(Endpoint::parse(openrouter), Ok(Endpoint::openrouter()));
        // Only the exact host on the HTTPS port is OpenRouter.
        accepts(
            "https://openrouter.ai:8443",
            "https://openrouter.ai:8443",
            Remote,
        );
        for remote in [
            "https://openrouter.ai.example.com",
            "https://api.openrouter.ai",
        ] {
            accepts(remote, remote, Remote);
        }
        accepts("http://127.0.0.1:8080", "http://127.0.0.1:8080", Loopback);
        accepts("http://localhost:80", "http://localhost", Loopback);
        accepts("http://[::1]:9000/", "http://[::1]:9000", Loopback);
        accepts("https://LOCALHOST:8443", "https://localhost:8443", Loopback);

        let rejects = |origin: &str, error: EndpointError| {
            assert_eq!(Endpoint::parse(origin), Err(error), "{origin}");
            assert!(!error.to_string().contains("secret"));
        };
        rejects("http://openrouter.ai", InsecureRemote);
        rejects("http://127.0.0.2:8080", InsecureRemote);
        rejects("http://localhost.example.com", InsecureRemote);
        rejects("http://[::2]", InsecureRemote);
        rejects("https://key:secret@openrouter.ai", Credentials);
        rejects("http://secret@localhost", Credentials);
        rejects("https://openrouter.ai/api/v1", NotBareOrigin);
        rejects("https://openrouter.ai/?key=secret", NotBareOrigin);
        rejects("https://openrouter.ai#secret", NotBareOrigin);
        rejects("http://localhost:0", InvalidPort);
        rejects("http://localhost:65536", InvalidPort);
        rejects("http://localhost:", InvalidPort);
        rejects("ftp://localhost", UnsupportedScheme);
        rejects("openrouter.ai", UnsupportedScheme);
        rejects("", Malformed);
        rejects("https://", Malformed);
        rejects("http://local host", Malformed);

        assert_eq!(Endpoint::parse_loopback(openrouter), Err(NotLoopback));
        assert!(Endpoint::parse_loopback("http://localhost:1234").is_ok());
    }

    #[test]
    fn inference_key_tracks_every_inference_input_and_nothing_else() {
        let remote = Endpoint::openrouter();
        let local = Endpoint::parse("http://127.0.0.1:8080").expect("loopback");
        let (fast, slow) = (model("typesafe/jev-1.13"), model("nace-ai/drex-max"));
        let criteria = criteria();
        let swapped = Criteria {
            when_true: criteria.when_false.clone(),
            when_false: criteria.when_true.clone(),
        };
        let key = |endpoint, model, instructions, criteria, state| {
            DecisionRequest::new(endpoint, model, instructions, criteria, state).inference_key()
        };
        let base = key(&remote, &fast, "Judge the doc.", &criteria, "# Title");
        let changed = [
            key(&local, &fast, "Judge the doc.", &criteria, "# Title"),
            key(&remote, &slow, "Judge the doc.", &criteria, "# Title"),
            key(&remote, &fast, "Judge the diff.", &criteria, "# Title"),
            key(&remote, &fast, "Judge the doc.", &swapped, "# Title"),
            key(&remote, &fast, "Judge the doc.", &criteria, "# Title\n"),
            // The same bytes split differently between two fields are another inference.
            key(&remote, &fast, "Judge the doc.#", &criteria, " Title"),
        ];
        let mut unique = std::collections::HashSet::from(changed);
        unique.insert(base);
        assert_eq!(unique.len(), changed.len() + 1);

        // Equal inputs replay whichever rule, client, or allocation asks.
        let same_endpoint = Endpoint::parse("https://OpenRouter.ai:443").expect("origin");
        let (same_model, same_criteria) = (model("typesafe/jev-1.13"), self::criteria());
        let instructions = String::from("Judge the doc.");
        let again = DecisionRequest::new(
            &same_endpoint,
            &same_model,
            &instructions,
            &same_criteria,
            "# Title",
        );
        assert_eq!(again.inference_key(), base);

        let hex = base.to_string();
        assert_eq!(InferenceKey::from_hex(&hex), Some(base));
        for bad in [&hex[1..], &hex.to_uppercase(), &format!("+{}", &hex[1..])] {
            assert_eq!(InferenceKey::from_hex(bad), None, "{bad}");
        }
        let debug = format!("{again:?}");
        assert!(debug.contains(&hex) && !debug.contains("Title") && !debug.contains("Judge"));
    }

    #[test]
    fn scores_are_finite_probabilities() {
        for valid in [0.0, 0.5, 1.0] {
            let score = Score::new(valid).expect("probability");
            assert_eq!(score.get().to_bits(), valid.to_bits());
        }
        // Negative zero folds to positive zero so equality, ordering, and display are canonical.
        let neg_zero = Score::new(-0.0).expect("-0.0");
        assert_eq!(neg_zero.get().to_bits(), 0.0_f64.to_bits());
        assert_eq!(neg_zero, Score::new(0.0).expect("0.0"));
        assert_eq!(neg_zero.to_string(), "0");

        let borderline_pass = Score::new(0.4999).expect("0.4999");
        let boundary = Score::new(0.5).expect("0.5");
        let borderline_fail = Score::new(0.5001).expect("0.5001");
        assert!(!borderline_pass.is_defect());
        assert!(boundary.is_defect());
        assert!(borderline_fail.is_defect());
        assert!(borderline_pass < boundary && boundary < borderline_fail);
        assert_eq!(borderline_pass.to_string(), "0.4999");
        assert_eq!(borderline_fail.to_string(), "0.5001");
        assert_eq!(
            serde_json::to_value(borderline_fail).expect("json"),
            json!(0.5001)
        );

        for invalid in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            assert_eq!(Score::new(invalid), None);
        }
    }

    const ANSWER: &str = r#"{"answers":{"defect":{"type":"noul","noul":0.75}},"usage":{"input_tokens":9,"output_tokens":1}}"#;

    #[test]
    fn resolve_replays_hits_without_dispatch_and_never_caches_failures() {
        let tree = TempTree::new("semantic-resolve");
        let server = MockServer::start(vec![Reply::status(503, ""), Reply::json(ANSWER)]);
        let endpoint = Endpoint::parse(&server.origin()).expect("loopback");
        let (model, criteria) = (model("typesafe/jev-1.13"), criteria());
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
        let client = DecisionClient::new(None);
        let mut cache = DecisionCache::open(tree.path()).expect("open");

        let failed = resolve_with(&mut cache, &request, || client.decide(&request))
            .expect_err("upstream failure");
        assert_eq!(failed.failure, Failure::Status(503));
        assert_eq!(cache.lookup(&request.inference_key()), None);

        let fresh = resolve_with(&mut cache, &request, || client.decide(&request)).expect("fresh");
        assert!(matches!(
            &fresh,
            Resolution::Fresh { decision, cache_write: Ok(()) } if decision.usage.input_tokens == 9
        ));
        assert_eq!(Some(fresh.score()), Score::new(0.75));
        let mut reopened = DecisionCache::open(tree.path()).expect("reopen");
        for cache in [&mut cache, &mut reopened] {
            let replayed =
                resolve_with(cache, &request, || client.decide(&request)).expect("replay");
            assert!(matches!(replayed, Resolution::Replayed(score) if score == fresh.score()));
        }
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
        let endpoint = Endpoint::parse(&server.origin()).expect("loopback");
        let (model, criteria) = (model("typesafe/jev-1.13"), criteria());
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, "state");
        let mut cache = DecisionCache::open(tree.path()).expect("open");
        // A file where the cache directory belongs makes every write fail.
        tree.write(".doclint", "not a directory");

        let resolution = resolve_with(&mut cache, &request, || {
            DecisionClient::new(None).decide(&request)
        })
        .expect("fresh");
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
