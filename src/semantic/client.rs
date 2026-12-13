//! Decision-model wire client: the public catalog read, one-shot inference, and failures
//! that are safe to print.
//!
//! Every request uses a fresh agent with no redirects, no connection reuse, and no
//! retries. Errors carry fixed text and a status code at most: never a URL, header, body,
//! state, credential, or an underlying transport or parser message.

use std::error::Error;
use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use ureq::Agent;
use ureq::config::Config;

use super::auth::{self, Credential, CredentialProblem};
use super::catalog::{Catalog, Picodollars};
use super::{DecisionRequest, Endpoint, EndpointError, EndpointKind, ModelRejection};
use super::{QUESTION_TYPE, Score, Stop};
use crate::diagnostic::{IncompleteReason, SemanticOutcome};

/// Environment variable holding the OpenRouter API key.
pub const API_KEY_ENV: &str = "OPENROUTER_API_KEY";
pub(super) const DECISIONS_ROUTE: &str = "/api/alpha/decisions";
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

    pub(super) fn as_str(&self) -> &str {
        &self.0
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
    /// An OpenRouter credential source exists but is invalid or unreadable.
    Credential(CredentialProblem),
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
            Failure::Model(_)
            | Failure::Endpoint(_)
            | Failure::MissingApiKey
            | Failure::Credential(_) => IncompleteReason::PreconditionFailed,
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

    /// The fail-closed stop this error gives a semantic run.
    pub fn stop(&self) -> Stop {
        Stop {
            reason: self.reason(),
            detail: self.to_string(),
            billing_uncertain: self.billing_uncertain(),
            failed_item: None,
            remaining_items: None,
        }
    }

    /// The fail-closed outcome this error gives a semantic run.
    pub fn outcome(&self) -> SemanticOutcome {
        self.stop().into()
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
                "OpenRouter inference needs an API key; run `doclint auth login` or set \
                 `{API_KEY_ENV}`"
            )?,
            Failure::Credential(problem) => problem.fmt(f)?,
            Failure::Timeout => write!(
                f,
                "no complete response within {} seconds; check the endpoint and try again",
                TIMEOUT.as_secs()
            )?,
            Failure::Transport => f.write_str(
                "the connection failed; check the network, proxy settings, and the endpoint",
            )?,
            Failure::Status(status) => write_status_failure(f, self.stage, status)?,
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

/// Stage- and status-class guidance for non-2xx HTTP responses, using only fixed
/// vocabulary and the numeric status code.
fn write_status_failure(f: &mut fmt::Formatter<'_>, stage: Stage, status: u16) -> fmt::Result {
    write!(f, "the server answered HTTP {status}; ")?;
    match (stage, status) {
        (_, 300..=399) => f.write_str("redirects are not followed; check the endpoint"),
        (Stage::Catalog, 401 | 403) => f.write_str(
            "the public catalog endpoint rejected the unauthenticated request; check the endpoint",
        ),
        (_, 401 | 403) => write!(
            f,
            "authentication or authorization failed; check your credentials (`doclint auth \
             status` or `{API_KEY_ENV}`) and account access"
        ),
        (_, 408) => f.write_str("the server timed out waiting for the request; try again later"),
        (_, 429) => f.write_str("rate limited by the server; wait and try again later"),
        (Stage::Catalog, 400..=499) => {
            f.write_str("the catalog request was rejected; check the endpoint")
        }
        (_, 402) => {
            f.write_str("insufficient credits or payment required; check your provider balance")
        }
        (_, 400 | 404 | 422) => f.write_str(
            "the request was rejected; check the endpoint, model ID (`doclint models`), and \
             request",
        ),
        (_, 400..=499) => f.write_str("the request was rejected; check the endpoint and model"),
        (Stage::Catalog, 500..=599) => f.write_str("upstream server error; try again later"),
        (_, 500..=599) => f.write_str(
            "upstream provider or server error; try again later or pick another model from \
             `doclint models`",
        ),
        _ => f.write_str("unexpected HTTP status; check the endpoint"),
    }
}

/// One HTTP exchange, fully decided before anything is sent.
struct Outbound<'a> {
    url: String,
    /// Bearer credential; present only for OpenRouter inference.
    bearer: Option<&'a ApiKey>,
    /// JSON body of a `POST`; `None` sends a `GET`.
    body: Option<String>,
}

/// Shows destination and bearer presence, never the request body (which may hold document
/// text or OAuth `code` / `code_verifier` secrets).
impl fmt::Debug for Outbound<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outbound")
            .field("url", &self.url)
            .field("bearer", &self.bearer)
            .field("body", &self.body.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Sends decision requests; the OpenRouter credential state is its only state.
#[derive(Debug, Clone, Default)]
pub struct DecisionClient {
    credential: Credential,
}

impl DecisionClient {
    /// A client that offers `api_key` to OpenRouter inference and to nothing else.
    pub fn new(api_key: Option<ApiKey>) -> Self {
        let credential = match api_key {
            Some(key) => Credential::Key(key),
            None => Credential::Missing,
        };
        Self { credential }
    }

    pub(super) const fn from_credential(credential: Credential) -> Self {
        Self { credential }
    }

    /// A client using only the ambient [`API_KEY_ENV`] key, when one is set.
    pub fn from_env() -> Self {
        Self::from_credential(auth::resolve_env_credential())
    }

    /// A client using OpenRouter credentials in precedence order:
    /// 1. [`API_KEY_ENV`] environment variable
    /// 2. Stored credentials written by `doclint auth login`
    /// 3. None
    pub fn from_auth() -> Self {
        Self::from_credential(auth::resolve_credential())
    }

    /// Resolves OpenRouter credentials only when `endpoint` is [`EndpointKind::OpenRouter`];
    /// loopback and other origins never read ambient credentials or stored auth files.
    pub fn for_endpoint(endpoint: &Endpoint) -> Self {
        match endpoint.kind() {
            EndpointKind::OpenRouter => Self::from_auth(),
            EndpointKind::Remote | EndpointKind::Loopback => Self::new(None),
        }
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

    /// Proves, without sending anything, that inference at `endpoint` has the credential
    /// it needs, so a budgeted run fails before it reads the catalog or reserves money.
    pub fn preflight(&self, endpoint: &Endpoint) -> Result<(), ClientError> {
        let checked = self.bearer(endpoint).map(|_| ());
        checked.map_err(|failure| ClientError {
            stage: Stage::Preflight,
            failure,
        })
    }

    /// Credential of an inference request: the key for OpenRouter itself, nothing elsewhere.
    fn bearer(&self, endpoint: &Endpoint) -> Result<Option<&ApiKey>, Failure> {
        match endpoint.kind() {
            EndpointKind::OpenRouter => match &self.credential {
                Credential::Key(key) => Ok(Some(key)),
                Credential::Missing => Err(Failure::MissingApiKey),
                Credential::Problem(problem) => Err(Failure::Credential(*problem)),
            },
            EndpointKind::Remote | EndpointKind::Loopback => Ok(None),
        }
    }

    /// Builds the inference exchange with the credential its endpoint is entitled to.
    fn inference(&self, request: &DecisionRequest<'_>) -> Result<Outbound<'_>, Failure> {
        let endpoint = request.endpoint();
        Ok(Outbound {
            url: endpoint.url(DECISIONS_ROUTE),
            bearer: self.bearer(endpoint)?,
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

/// Sends a public `POST` with a JSON body (no bearer header) under the strict transport
/// policy of `endpoint`.
pub(super) fn post_public_json(
    endpoint: &Endpoint,
    route: &str,
    body: &str,
    limit: u64,
) -> Result<Vec<u8>, Failure> {
    let outbound = Outbound {
        url: endpoint.url(route),
        bearer: None,
        body: Some(body.to_owned()),
    };
    send(endpoint, &outbound, limit)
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{criteria, model};
    use super::*;
    use crate::testutil::{MockServer, Reply};

    const KEY: &str = "sk-or-test-KEYSENTINEL";
    const STATE: &str = "STATESENTINEL";

    fn client() -> DecisionClient {
        DecisionClient::new(ApiKey::new(KEY))
    }

    fn answer(noul: &str, usage: &str) -> Reply {
        Reply::json(&format!(
            r#"{{"answers":{{"defect":{{"type":"noul","noul":{noul}}}}},"usage":{usage}}}"#
        ))
    }

    /// Asks the standard question of the server at `origin` with the keyed client.
    fn decide(origin: &str) -> Result<Decision, ClientError> {
        let endpoint = Endpoint::parse(origin).expect("origin");
        let (model, criteria) = (model("typesafe/jev-1.13"), criteria());
        client().decide(&DecisionRequest::new(
            &endpoint, &model, "Judge.", &criteria, STATE,
        ))
    }

    #[test]
    fn decide_posts_the_question_once_and_validates_score_and_usage() {
        let tokens = r#""input_tokens":412,"output_tokens":1"#;
        let server = MockServer::start(vec![
            answer("0", &format!("{{{tokens}}}")),
            answer("1", &format!(r#"{{{tokens},"cost":4.2e-8}}"#)),
            answer(
                "0.25",
                &format!(r#"{{{tokens},"cost":"0.0000175","other":1}}"#),
            ),
            answer("1.0", &format!(r#"{{{tokens},"cost":null}}"#)),
        ]);
        let decided = |score: f64, cost: Option<u128>| {
            let decision = decide(&server.origin()).expect("decision");
            assert_eq!(Some(decision.score), Score::new(score));
            let usage = Usage {
                input_tokens: 412,
                output_tokens: 1,
                cost: cost.map(Picodollars),
            };
            assert_eq!(decision.usage, usage);
        };
        decided(0.0, None);
        decided(1.0, Some(42_000));
        decided(0.25, Some(17_500_000));
        decided(1.0, None);

        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        let (head, body) = requests[0].split_once("\r\n\r\n").expect("header end");
        assert!(
            head.starts_with("POST /api/alpha/decisions HTTP/1.1\r\n"),
            "{head}"
        );
        let head = head.to_ascii_lowercase();
        assert!(head.contains("\r\ncontent-type: application/json"));
        // A loopback server gets neither the key nor a provider policy.
        assert!(!head.contains("authorization") && !requests[0].contains(KEY));
        let expected = json!({
            "model": "typesafe/jev-1.13",
            "state": STATE,
            "questions": { "defect": {
                "type": "noul",
                "instructions": "Judge.",
                "criteria": {
                    "true": "The doc contradicts itself.",
                    "false": "The doc is consistent.",
                },
            } },
        });
        assert_eq!(
            serde_json::from_str::<Value>(body).expect("JSON body"),
            expected
        );
    }

    #[test]
    fn the_key_and_the_privacy_policy_follow_the_origin() {
        let (model, criteria) = (model("typesafe/jev-1.13"), criteria());
        let outbound = |client: &DecisionClient, origin: &str| {
            let endpoint = Endpoint::parse(origin).expect("origin");
            let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, STATE);
            let outbound = client.inference(&request)?;
            let body = outbound.body.as_deref().expect("POST body");
            let body: Value = serde_json::from_str(body).expect("JSON body");
            Ok::<_, Failure>((outbound.url, outbound.bearer.cloned(), body))
        };
        let deny = json!({ "data_collection": "deny" });

        let (url, bearer, body) = outbound(&client(), "https://openrouter.ai").expect("openrouter");
        assert_eq!(url, "https://openrouter.ai/api/alpha/decisions");
        assert_eq!((bearer, &body["provider"]), (ApiKey::new(KEY), &deny));
        // Any other origin, however similar, never sees the key and still must not retain.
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

        // Without a key, OpenRouter inference stops before anything is sent.
        let keyless = DecisionClient::new(None);
        assert!(outbound(&keyless, "https://decisions.example.com").is_ok());
        let endpoint = Endpoint::openrouter();
        let request = DecisionRequest::new(&endpoint, &model, "Judge.", &criteria, STATE);
        assert_eq!(
            keyless.preflight(&endpoint),
            keyless.decide(&request).map(|_| ())
        );
        assert_eq!(client().preflight(&endpoint), Ok(()));
        let error = keyless.decide(&request).expect_err("no key");
        let preflight = (Stage::Preflight, Failure::MissingApiKey);
        assert_eq!((error.stage, error.failure), preflight);
        assert_eq!(error.reason(), IncompleteReason::PreconditionFailed);
        assert!(!error.billing_uncertain());
        assert!(
            error
                .to_string()
                .contains("run `doclint auth login` or set `OPENROUTER_API_KEY`")
        );

        assert_eq!(ApiKey::new("  "), None);
        assert_eq!(ApiKey::new("sk-or\nx-injected: 1"), None);
        let debug = format!("{:?}", client());
        assert_eq!(
            debug,
            "DecisionClient { credential: Key(ApiKey(<redacted>)) }"
        );
        assert!(!debug.contains(KEY));

        // `Outbound` redacts both bearer credentials and POST bodies (including OAuth payloads).
        let key = ApiKey::new(KEY).expect("key");
        let auth_outbound = Outbound {
            url: "https://openrouter.ai/api/v1/auth/keys".to_owned(),
            bearer: Some(&key),
            body: Some(r#"{"code":"CODESENTINEL","code_verifier":"VERIFIERSENTINEL"}"#.to_owned()),
        };
        let outbound_debug = format!("{auth_outbound:?}");
        assert_eq!(
            outbound_debug,
            "Outbound { url: \"https://openrouter.ai/api/v1/auth/keys\", bearer: Some(ApiKey(<redacted>)), body: Some(\"<redacted>\") }"
        );
        for secret in [KEY, "CODESENTINEL", "VERIFIERSENTINEL"] {
            assert!(!outbound_debug.contains(secret), "{outbound_debug}");
        }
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
        let fails = |reply: Reply, failure: Failure| {
            let server = MockServer::start(vec![reply]);
            let error = decide(&server.origin()).expect_err("failed inference");
            assert_eq!((error.stage, error.failure), (Stage::Inference, failure));
            // A retry or a followed redirect would have reached the server again.
            assert_eq!(server.requests().len(), 1, "{failure:?}");
            let outcome = error.outcome();
            assert!(outcome.billing_uncertain(), "{failure:?}");
            let shown = format!("{error} {error:?} {outcome:?} {:?}", error.source());
            for secret in [LEAK, KEY, STATE, "127.0.0.1"] {
                assert!(!shown.contains(secret), "{shown}");
            }
            assert!(shown.contains("was not retried and may have been billed"));
            error.reason()
        };
        let echo = format!(r#"{{"error":"{LEAK} {KEY} {STATE}"}}"#);
        let transport = IncompleteReason::TransportError;
        assert_eq!(fails(Reply::Disconnect, Failure::Transport), transport);
        let garbage = Reply::Raw(format!("HTTP/1.1 {LEAK}\r\n\r\n"));
        assert_eq!(fails(garbage, Failure::Transport), transport);

        let upstream = IncompleteReason::UpstreamError;
        assert_eq!(
            fails(Reply::status(500, &echo), Failure::Status(500)),
            upstream
        );
        fails(Reply::status(401, &echo), Failure::Status(401));
        let elsewhere = MockServer::start(vec![]);
        let location = format!("location: {}/api/alpha/decisions\r\n", elsewhere.origin());
        for status in [301, 302, 307, 308] {
            fails(
                Reply::with_headers(status, &location, ""),
                Failure::Status(status),
            );
        }
        assert_eq!(elsewhere.requests().len(), 0);
        let oversized = "x".repeat(usize::try_from(MAX_DECISION_BYTES).expect("size") + 1);
        fails(Reply::json(&oversized), Failure::ResponseTooLarge);

        let malformed = |reply: Reply| fails(reply, Failure::MalformedResponse);
        assert_eq!(malformed(Reply::json(&echo)), upstream);
        malformed(Reply::status(204, ""));
        malformed(Reply::json(&format!("{LEAK} is not JSON")));
        let usage = r#"{"input_tokens":1,"output_tokens":1}"#;
        let answers = |answers: &str| {
            malformed(Reply::json(&format!(
                r#"{{"answers":{answers},"usage":{usage}}}"#
            )))
        };
        answers(r#"{"other":{"type":"noul","noul":0.5}}"#);
        answers(r#"{"defect":{"type":"boolean","noul":0.5}}"#);
        answers(r#"{"defect":{"type":"noul","noul":1.5}}"#);
        answers(r#"{"defect":{"type":"noul","noul":-0.1}}"#);
        answers(r#"{"defect":{"type":"noul","noul":"0.5"}}"#);
        malformed(answer("0.5", "null"));
        malformed(answer("0.5", r#"{"input_tokens":-1,"output_tokens":1}"#));
        malformed(answer("0.5", r#"{"input_tokens":1.5,"output_tokens":1}"#));
        malformed(answer(
            "0.5",
            r#"{"input_tokens":1,"output_tokens":1,"cost":-1}"#,
        ));
    }

    #[test]
    fn a_failed_catalog_read_is_never_billing_uncertain() {
        let fails = |reply: Reply, failure: Failure, reason: IncompleteReason| {
            let server = MockServer::start(vec![reply]);
            let endpoint = Endpoint::parse(&server.origin()).expect("loopback");
            let error = DecisionClient::catalog(&endpoint).expect_err("catalog failure");
            assert_eq!((error.stage, error.failure), (Stage::Catalog, failure));
            assert_eq!(error.reason(), reason);
            assert!(!error.billing_uncertain() && !error.outcome().billing_uncertain());
            let shown = error.to_string();
            assert!(
                shown.starts_with("cannot read the model catalog: "),
                "{shown}"
            );
            assert!(!shown.contains("KEYSENTINEL") && !shown.contains("billed"));
            assert_eq!(server.requests().len(), 1);
        };
        let upstream = IncompleteReason::UpstreamError;
        fails(
            Reply::Disconnect,
            Failure::Transport,
            IncompleteReason::TransportError,
        );
        fails(Reply::status(503, KEY), Failure::Status(503), upstream);
        fails(
            Reply::with_headers(302, "location: /x\r\n", ""),
            Failure::Status(302),
            upstream,
        );
        fails(Reply::json(KEY), Failure::MalformedResponse, upstream);
        fails(
            Reply::json(r#"{"data":{}}"#),
            Failure::MalformedResponse,
            upstream,
        );
        fails(
            Reply::json(r#"{"data":[{"name":"x"}]}"#),
            Failure::MalformedResponse,
            upstream,
        );

        // Local rejections convert to the same error type without reaching any server.
        let rejected: ClientError = ModelRejection::Blank.into();
        let outcome = SemanticOutcome::Incomplete {
            reason: IncompleteReason::PreconditionFailed,
            detail: format!("decision request not sent: {}", ModelRejection::Blank),
            billing_uncertain: false,
            failed_item: None,
            remaining_items: None,
        };
        assert_eq!(rejected.outcome(), outcome);
        let rejected: ClientError = EndpointError::InsecureRemote.into();
        assert_eq!(rejected.stage, Stage::Preflight);
        assert_eq!(rejected.reason(), IncompleteReason::PreconditionFailed);
    }

    #[test]
    fn http_status_wording_distinguishes_status_classes_and_stages() {
        let show = |stage: Stage, status: u16| {
            ClientError {
                stage,
                failure: Failure::Status(status),
            }
            .to_string()
        };

        // Inference 5xx blames upstream provider/server, never credentials.
        for status in [500, 502, 503, 504] {
            let msg = show(Stage::Inference, status);
            assert!(
                msg.contains(&format!("HTTP {status}"))
                    && msg.contains("upstream provider or server error")
                    && msg.contains("`doclint models`")
                    && !msg.contains("credential")
                    && !msg.contains(API_KEY_ENV),
                "{msg}"
            );
        }

        // Catalog 5xx blames upstream server and never tells `doclint models` to pick a model.
        let catalog_503 = show(Stage::Catalog, 503);
        assert!(
            catalog_503.contains("HTTP 503")
                && catalog_503.contains("upstream server error")
                && !catalog_503.contains("credential")
                && !catalog_503.contains("doclint models"),
            "{catalog_503}"
        );

        // Inference 401/403 blame credentials; Catalog 401/403 point at the unauthenticated endpoint.
        for status in [401, 403] {
            let inf = show(Stage::Inference, status);
            assert!(
                inf.contains("authentication or authorization failed")
                    && inf.contains("doclint auth status")
                    && inf.contains(API_KEY_ENV),
                "{inf}"
            );
            let cat = show(Stage::Catalog, status);
            assert!(
                cat.contains("public catalog endpoint rejected the unauthenticated request")
                    && !cat.contains(API_KEY_ENV),
                "{cat}"
            );
        }

        // Inference 402 reports payment/credits; Catalog 402 reports catalog endpoint rejection.
        let inf_402 = show(Stage::Inference, 402);
        assert!(inf_402.contains("insufficient credits"), "{inf_402}");
        let cat_402 = show(Stage::Catalog, 402);
        assert!(
            cat_402.contains("catalog request was rejected") && !cat_402.contains("credits"),
            "{cat_402}"
        );

        // 400/404/422 report endpoint/model/request without blaming credentials.
        for status in [400, 404, 422] {
            let inf = show(Stage::Inference, status);
            assert!(
                inf.contains("check the endpoint, model ID (`doclint models`), and request")
                    && !inf.contains("credential"),
                "{inf}"
            );
            let cat = show(Stage::Catalog, status);
            assert!(
                cat.contains("catalog request was rejected; check the endpoint")
                    && !cat.contains("model ID"),
                "{cat}"
            );
        }

        // 429 reports rate limiting; 3xx notes redirects are not followed.
        let rate_limited = show(Stage::Inference, 429);
        assert!(
            rate_limited.contains("rate limited") && !rate_limited.contains("credential"),
            "{rate_limited}"
        );
        let redirect = show(Stage::Inference, 302);
        assert!(
            redirect.contains("redirects are not followed") && !redirect.contains("credential"),
            "{redirect}"
        );
    }
}
