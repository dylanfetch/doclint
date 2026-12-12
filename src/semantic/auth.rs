//! OpenRouter OAuth PKCE authentication, local credential storage, and credential
//! precedence for Tier 3 semantic checks.
//!
//! Secrets (`code`, `code_verifier`, and API keys) are wrapped in redacted types and
//! never printed, logged, or embedded in error messages. Stored credentials live only in
//! the user's config directory (`0600` file in a `0700` directory on Unix) — never inside
//! a repository or `.doclint/`.

use std::error::Error;
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::Endpoint;
use super::client::{self, API_KEY_ENV, ApiKey, Failure};
use crate::OutputFormat;

const AUTH_ROUTE: &str = "/auth";
const EXCHANGE_ROUTE: &str = "/api/v1/auth/keys";
const CALLBACK_PATH: &str = "/callback";
const AUTH_FILE_VERSION: u32 = 1;
const MAX_EXCHANGE_BYTES: u64 = 64 << 10;
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 << 10;
const MAX_IGNORED_CONNECTIONS: usize = 64;
const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const CONNECTION_IO_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(15);

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Options for `doclint auth login`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuthLoginOptions {
    /// Print the authorization URL without trying to open a browser.
    pub no_browser: bool,
}

/// Options for `doclint auth status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthStatusOptions {
    /// Output format.
    pub format: OutputFormat,
}

/// Why an ambient OpenRouter credential exists in an unusable state.
///
/// Every variant uses fixed vocabulary so raw env values, file contents, or parser
/// diagnostics are never printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialProblem {
    /// `OPENROUTER_API_KEY` is set to a non-empty invalid or non-UTF-8 value.
    InvalidEnvKey,
    /// The stored credentials file could not be read.
    UnreadableStore,
    /// The stored credentials file is not valid JSON of the supported format or holds an
    /// invalid key.
    CorruptStore,
}

impl fmt::Display for CredentialProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEnvKey => write!(
                f,
                "OpenRouter inference cannot use `{API_KEY_ENV}`: the value must be printable \
                 ASCII without spaces; fix or unset it"
            ),
            Self::UnreadableStore => write!(
                f,
                "OpenRouter inference cannot read the stored credentials file; check its \
                 permissions, re-run `doclint auth login`, or set `{API_KEY_ENV}`"
            ),
            Self::CorruptStore => write!(
                f,
                "the stored OpenRouter credentials file is invalid; run `doclint auth login`, \
                 remove it with `doclint auth logout`, or set `{API_KEY_ENV}`"
            ),
        }
    }
}

/// Resolved OpenRouter credential state owned by [`super::DecisionClient`].
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) enum Credential {
    /// No OpenRouter credential is configured.
    #[default]
    Missing,
    /// Valid OpenRouter API key.
    Key(ApiKey),
    /// A credential source is present but unusable; fail closed on OpenRouter preflight.
    Problem(CredentialProblem),
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("Missing"),
            Self::Key(key) => f.debug_tuple("Key").field(key).finish(),
            Self::Problem(problem) => f.debug_tuple("Problem").field(problem).finish(),
        }
    }
}

/// Active credential source reported by `doclint auth status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSource {
    /// `OPENROUTER_API_KEY` environment variable (highest precedence).
    EnvVar,
    /// Stored credentials file in the user's config directory.
    StoredFile,
    /// No OpenRouter credential is configured.
    None,
}

/// Observed state of the stored credentials file on disk.
///
/// The file path is folded into the variants that have one so an unavailable config
/// directory cannot carry a path and a resolved file always carries its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StoredFileStatus {
    /// A valid credentials file is present.
    Present {
        /// Resolved `auth.json` path.
        path: String,
    },
    /// No credentials file exists at the resolved path.
    Absent {
        /// Resolved `auth.json` path.
        path: String,
    },
    /// The credentials file exists or could not be inspected due to an I/O error.
    Unreadable {
        /// Resolved `auth.json` path.
        path: String,
    },
    /// The credentials file is malformed JSON, an unsupported version, or an invalid key.
    Corrupt {
        /// Resolved `auth.json` path.
        path: String,
    },
    /// No user config directory could be determined from the environment.
    PathUnavailable,
}

/// Reported output of `doclint auth status`; structurally incapable of holding key text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthStatus {
    /// Active credential source.
    pub source: AuthSource,
    /// Observed state of the stored credentials file.
    pub stored_file: StoredFileStatus,
}

impl AuthStatus {
    /// Whether OpenRouter inference currently has a usable credential.
    pub const fn authenticated(&self) -> bool {
        !matches!(self.source, AuthSource::None)
    }

    /// Formats the status for terminal output without any key material.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let yes_no = if self.authenticated() { "yes" } else { "no" };
        // Writing to a `String` cannot fail.
        let _ = writeln!(out, "authenticated: {yes_no}");
        match self.source {
            AuthSource::EnvVar => {
                let _ = writeln!(out, "source: {API_KEY_ENV} (environment variable)");
                write_stored_file_line(&mut out, &self.stored_file, true);
            }
            AuthSource::StoredFile => {
                if let StoredFileStatus::Present { path } = &self.stored_file {
                    let _ = writeln!(out, "source: stored file ({path})");
                } else {
                    let _ = writeln!(out, "source: stored file");
                }
            }
            AuthSource::None => {
                let _ = writeln!(out, "source: none");
                write_stored_file_line(&mut out, &self.stored_file, false);
                let _ = writeln!(
                    out,
                    "remedy: run `doclint auth login` or set `{API_KEY_ENV}`"
                );
            }
        }
        out
    }

    /// Renders the status as pretty-printed JSON with a trailing newline.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        #[derive(Serialize)]
        struct JsonView<'a> {
            authenticated: bool,
            source: AuthSource,
            stored_file: &'a StoredFileStatus,
        }
        let view = JsonView {
            authenticated: self.authenticated(),
            source: self.source,
            stored_file: &self.stored_file,
        };
        serde_json::to_string_pretty(&view).map(|json| json + "\n")
    }
}

fn write_stored_file_line(out: &mut String, stored: &StoredFileStatus, overridden: bool) {
    let _ = match stored {
        StoredFileStatus::Present { path } if overridden => writeln!(
            out,
            "stored file: {path} (present; overridden by {API_KEY_ENV})"
        ),
        StoredFileStatus::Present { path } => writeln!(out, "stored file: {path} (present)"),
        StoredFileStatus::Absent { path } => writeln!(out, "stored file: {path} (not present)"),
        StoredFileStatus::Unreadable { path } => writeln!(out, "stored file: {path} (unreadable)"),
        StoredFileStatus::Corrupt { path } => writeln!(out, "stored file: {path} (invalid)"),
        StoredFileStatus::PathUnavailable => {
            writeln!(out, "stored file: unavailable (no user config directory)")
        }
    };
}

/// Failure during `doclint auth login`, `status`, or `logout`.
///
/// No variant ever carries `code`, `code_verifier`, `state`, raw response bodies, or API
/// key material.
#[derive(Debug)]
pub enum AuthError {
    /// The OS random number generator could not produce PKCE entropy.
    Randomness,
    /// Neither `XDG_CONFIG_HOME`/`HOME` (Unix) nor `APPDATA` (Windows) is set.
    ConfigDirUnavailable,
    /// `OPENROUTER_API_KEY` is set to a non-empty invalid or non-UTF-8 value.
    InvalidEnvKey,
    /// The stored credentials file could not be read.
    UnreadableStore {
        /// Credentials file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// The stored credentials file is corrupt or holds an invalid key.
    CorruptStore {
        /// Credentials file path.
        path: PathBuf,
    },
    /// The stored credentials file could not be written atomically.
    WriteStore {
        /// Credentials file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// The stored credentials file could not be removed.
    RemoveStore {
        /// Credentials file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// The loopback callback listener could not bind `127.0.0.1:0`.
    CallbackBind {
        /// Underlying I/O error.
        source: io::Error,
    },
    /// No valid callback arrived before the login timeout elapsed.
    CallbackTimeout,
    /// Authorization was denied or cancelled on OpenRouter.
    AuthorizationDenied,
    /// The callback's `state` parameter was missing or did not match this login session.
    CallbackStateMismatch,
    /// The callback request did not include a valid authorization code.
    InvalidCallback,
    /// Exchanging the authorization code for an OpenRouter API key failed.
    Exchange(Failure),
    /// Writing login instructions to the output stream failed.
    Output(io::Error),
    /// Rendering JSON status failed.
    Json(serde_json::Error),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Randomness => f.write_str("cannot generate cryptographic randomness for PKCE"),
            Self::ConfigDirUnavailable => {
                #[cfg(windows)]
                {
                    f.write_str("cannot determine user config directory; set `APPDATA`")
                }
                #[cfg(not(windows))]
                {
                    f.write_str(
                        "cannot determine user config directory; set `XDG_CONFIG_HOME` or `HOME`",
                    )
                }
            }
            Self::InvalidEnvKey => write!(
                f,
                "`{API_KEY_ENV}` is set to an invalid value; it must be printable ASCII without \
                 spaces (fix or unset it)"
            ),
            Self::UnreadableStore { path, source } => write!(
                f,
                "cannot read stored credentials `{}`: {source}",
                path.display()
            ),
            Self::CorruptStore { path } => write!(
                f,
                "stored credentials `{}` are invalid; run `doclint auth login` or remove them \
                 with `doclint auth logout`",
                path.display()
            ),
            Self::WriteStore { path, source } => write!(
                f,
                "cannot save stored credentials `{}`: {source}",
                path.display()
            ),
            Self::RemoveStore { path, source } => write!(
                f,
                "cannot remove stored credentials `{}`: {source}",
                path.display()
            ),
            Self::CallbackBind { source } => {
                write!(f, "cannot bind loopback OAuth callback listener: {source}")
            }
            Self::CallbackTimeout => f.write_str(
                "timed out waiting for the OpenRouter authorization callback; re-run `doclint \
                 auth login` and complete sign-in in your browser",
            ),
            Self::AuthorizationDenied => {
                f.write_str("OpenRouter authorization was denied or cancelled")
            }
            Self::CallbackStateMismatch => f.write_str(
                "OAuth callback state did not match this login session; re-run `doclint auth \
                 login`",
            ),
            Self::InvalidCallback => f.write_str(
                "OAuth callback did not contain a valid authorization code; re-run `doclint auth \
                 login`",
            ),
            Self::Exchange(failure) => format_exchange_failure(f, *failure),
            Self::Output(source) => write!(f, "cannot write login prompt: {source}"),
            Self::Json(source) => write!(f, "cannot render JSON output: {source}"),
        }
    }
}

fn format_exchange_failure(f: &mut fmt::Formatter<'_>, failure: Failure) -> fmt::Result {
    f.write_str("cannot exchange OpenRouter authorization code: ")?;
    match failure {
        Failure::Timeout => f.write_str("the request timed out; retry `doclint auth login`"),
        Failure::Transport => f.write_str(
            "the connection failed; check your network and proxy settings, then retry `doclint \
             auth login`",
        ),
        Failure::Status(status) => write!(
            f,
            "the server answered HTTP {status}; the authorization code may have expired or been \
             rejected — retry `doclint auth login`"
        ),
        Failure::ResponseTooLarge => {
            f.write_str("the response is larger than doclint accepts; retry `doclint auth login`")
        }
        Failure::MalformedResponse => {
            f.write_str("the response did not contain a valid API key; retry `doclint auth login`")
        }
        _ => f.write_str("the exchange could not be completed; retry `doclint auth login`"),
    }
}

impl Error for AuthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::UnreadableStore { source, .. }
            | Self::WriteStore { source, .. }
            | Self::RemoveStore { source, .. }
            | Self::CallbackBind { source }
            | Self::Output(source) => Some(source),
            Self::Json(source) => Some(source),
            _ => None,
        }
    }
}

/// Shared classification of the `OPENROUTER_API_KEY` environment variable.
enum EnvVarState {
    /// Unset or whitespace-only.
    Absent,
    /// Valid printable ASCII API key.
    Valid(ApiKey),
    /// Non-empty invalid characters or non-UTF-8.
    Invalid,
}

fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn classify_env_key(env: &impl Fn(&str) -> Option<OsString>) -> EnvVarState {
    let Some(raw_os) = env(API_KEY_ENV) else {
        return EnvVarState::Absent;
    };
    let Some(raw) = raw_os.to_str() else {
        return EnvVarState::Invalid;
    };
    if raw.trim().is_empty() {
        return EnvVarState::Absent;
    }
    match ApiKey::new(raw) {
        Some(key) => EnvVarState::Valid(key),
        None => EnvVarState::Invalid,
    }
}

/// Reads `OPENROUTER_API_KEY` only (for [`super::DecisionClient::from_env`]).
pub(super) fn resolve_env_credential() -> Credential {
    resolve_env_credential_with(&process_env)
}

fn resolve_env_credential_with(env: &impl Fn(&str) -> Option<OsString>) -> Credential {
    match classify_env_key(env) {
        EnvVarState::Valid(key) => Credential::Key(key),
        EnvVarState::Invalid => Credential::Problem(CredentialProblem::InvalidEnvKey),
        EnvVarState::Absent => Credential::Missing,
    }
}

/// Resolves OpenRouter credentials in precedence order:
/// 1. `OPENROUTER_API_KEY` environment variable
/// 2. Stored `auth.json` in the user's config directory
/// 3. Missing
pub(super) fn resolve_credential() -> Credential {
    resolve_credential_with(&process_env)
}

fn resolve_credential_with(env: &impl Fn(&str) -> Option<OsString>) -> Credential {
    match classify_env_key(env) {
        EnvVarState::Valid(key) => return Credential::Key(key),
        EnvVarState::Invalid => return Credential::Problem(CredentialProblem::InvalidEnvKey),
        EnvVarState::Absent => {}
    }
    let Some(path) = auth_file_path_from(env) else {
        return Credential::Missing;
    };
    match read_stored_file(&path) {
        StoredFileRead::Present(key) => Credential::Key(key),
        StoredFileRead::Absent => Credential::Missing,
        StoredFileRead::Unreadable(_) => Credential::Problem(CredentialProblem::UnreadableStore),
        StoredFileRead::Corrupt => Credential::Problem(CredentialProblem::CorruptStore),
    }
}

/// Resolves the user-config `auth.json` path from `env`.
fn auth_file_path_from(env: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let appdata = env("APPDATA").filter(|value| !value.is_empty())?;
        Some(PathBuf::from(appdata).join("doclint").join("auth.json"))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = env("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            return Some(xdg.join("doclint").join("auth.json"));
        }
        let home = env("HOME").filter(|value| !value.is_empty())?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("doclint")
                .join("auth.json"),
        )
    }
}

/// On-disk JSON representation of `auth.json`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAuthFile {
    version: u32,
    openrouter_api_key: String,
}

enum StoredFileRead {
    Present(ApiKey),
    Absent,
    Unreadable(io::Error),
    Corrupt,
}

fn read_stored_file(path: &Path) -> StoredFileRead {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return StoredFileRead::Absent,
        Err(error) => return StoredFileRead::Unreadable(error),
    };
    let Ok(parsed) = serde_json::from_slice::<StoredAuthFile>(&bytes) else {
        return StoredFileRead::Corrupt;
    };
    if parsed.version != AUTH_FILE_VERSION {
        return StoredFileRead::Corrupt;
    }
    match ApiKey::new(&parsed.openrouter_api_key) {
        Some(key) => StoredFileRead::Present(key),
        None => StoredFileRead::Corrupt,
    }
}

/// Ensures `dir` exists with mode `0700` on Unix without tightening parent directories.
fn ensure_config_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::metadata(dir)?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "config path exists and is not a directory",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomically writes `key` to `path` with `0700` directory and `0600` file permissions on Unix.
fn write_stored_key(path: &Path, key: &ApiKey) -> Result<(), AuthError> {
    let fail = |source| AuthError::WriteStore {
        path: path.to_path_buf(),
        source,
    };
    let dir = path.parent().ok_or_else(|| {
        fail(io::Error::new(
            io::ErrorKind::InvalidInput,
            "credentials path has no parent directory",
        ))
    })?;
    ensure_config_dir(dir).map_err(fail)?;

    let payload = StoredAuthFile {
        version: AUTH_FILE_VERSION,
        openrouter_api_key: key.as_str().to_owned(),
    };
    let serialized = serde_json::to_string_pretty(&payload)
        .map(|json| json + "\n")
        .map_err(|_| fail(io::Error::other("cannot serialize credentials")))?;

    let (tmp_path, mut file) = create_private_temp_file(dir).map_err(fail)?;
    let write_result = (|| -> io::Result<()> {
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(fail(error));
    }
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(fail(error));
    }
    Ok(())
}

fn create_private_temp_file(dir: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..16 {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".auth.json.{pid}.{id}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&tmp_path) {
            Ok(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Err(error) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
                        drop(file);
                        let _ = fs::remove_file(&tmp_path);
                        return Err(error);
                    }
                }
                return Ok((tmp_path, file));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate unique temporary credentials file",
    ))
}

/// Secret PKCE `code_verifier`; its `Debug` output is always redacted.
#[derive(Clone, PartialEq, Eq)]
struct CodeVerifier(String);

impl CodeVerifier {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CodeVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CodeVerifier(<redacted>)")
    }
}

/// Single-use authorization code received on the loopback callback; always redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
struct AuthCode(String);

impl AuthCode {
    fn new(value: &str) -> Option<Self> {
        let valid = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic());
        valid.then(|| Self(value.to_owned()))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AuthCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthCode(<redacted>)")
    }
}

/// Random CSRF `state` token for one login session; always redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
struct OAuthState(String);

impl OAuthState {
    fn generate() -> Result<Self, AuthError> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| AuthError::Randomness)?;
        Ok(Self(base64url_encode(&bytes)))
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn matches(&self, candidate: &str) -> bool {
        constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

impl fmt::Debug for OAuthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthState(<redacted>)")
    }
}

/// RFC 7636 PKCE `S256` verifier/challenge pair.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PkcePair {
    code_verifier: CodeVerifier,
    code_challenge: String,
}

impl PkcePair {
    fn generate() -> Result<Self, AuthError> {
        let mut entropy = [0u8; 32];
        getrandom::fill(&mut entropy).map_err(|_| AuthError::Randomness)?;
        Ok(Self::from_entropy(entropy))
    }

    fn from_entropy(entropy: [u8; 32]) -> Self {
        let verifier = base64url_encode(&entropy);
        let challenge = code_challenge_s256(&verifier);
        Self {
            code_verifier: CodeVerifier(verifier),
            code_challenge: challenge,
        }
    }
}

fn code_challenge_s256(verifier: &str) -> String {
    let digest: [u8; 32] = Sha256::digest(verifier.as_bytes()).into();
    base64url_encode(&digest)
}

/// RFC 4648 §5 base64url encoding without `=` padding.
fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = usize::from(chunk[0]);
        let b1 = usize::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = usize::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[(triple >> 18) & 0x3f]));
        out.push(char::from(TABLE[(triple >> 12) & 0x3f]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[(triple >> 6) & 0x3f]));
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[triple & 0x3f]));
        }
    }
    out
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' => {
                let hi = hex_nibble(*bytes.get(index + 1)?)?;
                let lo = hex_nibble(*bytes.get(index + 2)?)?;
                out.push((hi << 4) | lo);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn authorization_url(
    endpoint: &Endpoint,
    callback_url: &str,
    pkce: &PkcePair,
    state: &OAuthState,
) -> String {
    format!(
        "{}{AUTH_ROUTE}?callback_url={}&code_challenge={}&code_challenge_method=S256&state={}&key_label=doclint",
        endpoint.origin(),
        percent_encode(callback_url),
        pkce.code_challenge,
        state.as_str(),
    )
}

/// Ephemeral loopback listener waiting for OpenRouter's OAuth redirect.
struct CallbackServer {
    listener: TcpListener,
    callback_url: String,
}

/// Validated OAuth callback awaiting exchange completion so the browser receives the true outcome.
#[derive(Debug)]
struct PendingCallback {
    code: AuthCode,
    stream: TcpStream,
}

impl PendingCallback {
    fn respond_ok(mut self) {
        let body = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
                    <title>doclint authenticated</title></head><body>\
                    <h1>Authenticated with OpenRouter</h1>\
                    <p>You can close this tab and return to your terminal.</p>\
                    </body></html>\n";
        let _ = write_http_response(
            &mut self.stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            body,
        );
    }

    fn respond_exchange_failed(mut self) {
        let body = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
                    <title>doclint authentication failed</title></head><body>\
                    <h1>Authentication failed</h1>\
                    <p>Check your terminal for details and re-run <code>doclint auth login</code>.</p>\
                    </body></html>\n";
        let _ = write_http_response(
            &mut self.stream,
            500,
            "Internal Server Error",
            "text/html; charset=utf-8",
            body,
        );
    }
}

impl CallbackServer {
    fn bind() -> Result<Self, AuthError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|source| AuthError::CallbackBind { source })?;
        let port = listener
            .local_addr()
            .map_err(|source| AuthError::CallbackBind { source })?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|source| AuthError::CallbackBind { source })?;
        Ok(Self {
            listener,
            callback_url: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
        })
    }

    fn callback_url(&self) -> &str {
        &self.callback_url
    }

    fn accept_callback(
        &self,
        timeout: Duration,
        expected_state: &OAuthState,
    ) -> Result<PendingCallback, AuthError> {
        let deadline = Instant::now() + timeout;
        let mut ignored = 0usize;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(AuthError::CallbackTimeout);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(AuthError::CallbackTimeout);
                    }
                    let io_timeout = remaining.min(CONNECTION_IO_TIMEOUT);
                    match handle_connection(&mut stream, io_timeout, expected_state) {
                        ConnectionAction::Accepted(code) => {
                            return Ok(PendingCallback { code, stream });
                        }
                        ConnectionAction::TerminalError(error) => return Err(error),
                        ConnectionAction::Ignore => {
                            ignored += 1;
                            if ignored >= MAX_IGNORED_CONNECTIONS {
                                return Err(AuthError::InvalidCallback);
                            }
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let sleep_for = deadline
                        .saturating_duration_since(Instant::now())
                        .min(ACCEPT_POLL_INTERVAL);
                    if sleep_for.is_zero() {
                        return Err(AuthError::CallbackTimeout);
                    }
                    thread::sleep(sleep_for);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(AuthError::InvalidCallback),
            }
        }
    }
}

enum ConnectionAction {
    Accepted(AuthCode),
    TerminalError(AuthError),
    Ignore,
}

enum HeadRead {
    Complete(Vec<u8>),
    Empty,
    TooLarge,
    Malformed,
}

fn read_http_head(stream: &mut TcpStream, timeout: Duration) -> HeadRead {
    // macOS and Windows inherit non-blocking mode from the listening socket.
    if stream.set_nonblocking(false).is_err() {
        return HeadRead::Malformed;
    }
    let read_deadline = Instant::now() + timeout;
    let _ = stream.set_write_timeout(Some(timeout));
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let remaining = read_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return if bytes.is_empty() {
                HeadRead::Empty
            } else {
                HeadRead::Malformed
            };
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => {
                return if bytes.is_empty() {
                    HeadRead::Empty
                } else {
                    HeadRead::Complete(bytes)
                };
            }
            Ok(read) => {
                if bytes.len() + read > MAX_CALLBACK_REQUEST_BYTES {
                    return HeadRead::TooLarge;
                }
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.windows(4).any(|w| w == b"\r\n\r\n")
                    || bytes.windows(2).any(|w| w == b"\n\n")
                {
                    return HeadRead::Complete(bytes);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return if bytes.is_empty() {
                    HeadRead::Empty
                } else {
                    HeadRead::Malformed
                };
            }
            Err(_) => return HeadRead::Malformed,
        }
    }
}

fn handle_connection(
    stream: &mut TcpStream,
    timeout: Duration,
    expected_state: &OAuthState,
) -> ConnectionAction {
    let bytes = match read_http_head(stream, timeout) {
        HeadRead::Complete(bytes) => bytes,
        HeadRead::Empty => return ConnectionAction::Ignore,
        HeadRead::TooLarge => {
            write_plain(
                stream,
                431,
                "Request Header Fields Too Large",
                "Request headers too large.\n",
            );
            return ConnectionAction::Ignore;
        }
        HeadRead::Malformed => {
            write_plain(stream, 400, "Bad Request", "Malformed HTTP request.\n");
            return ConnectionAction::Ignore;
        }
    };
    let Some((method, target)) = parse_request_line(&bytes) else {
        write_plain(stream, 400, "Bad Request", "Malformed HTTP request.\n");
        return ConnectionAction::Ignore;
    };
    if target.contains('#') {
        write_plain(stream, 400, "Bad Request", "Invalid request target.\n");
        return ConnectionAction::Ignore;
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    if path != CALLBACK_PATH {
        write_plain(stream, 404, "Not Found", "Not found.\n");
        return ConnectionAction::Ignore;
    }
    if method != "GET" {
        let _ = write_method_not_allowed(stream);
        return ConnectionAction::Ignore;
    }
    match validate_callback_query(query.unwrap_or(""), expected_state) {
        Ok(code) => ConnectionAction::Accepted(code),
        Err(error) => {
            let html = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
                        <title>doclint authentication not completed</title></head><body>\
                        <h1>Authentication was not completed</h1>\
                        <p>You can close this tab and return to your terminal.</p>\
                        </body></html>\n";
            let _ =
                write_http_response(stream, 400, "Bad Request", "text/html; charset=utf-8", html);
            ConnectionAction::TerminalError(error)
        }
    }
}

fn write_plain(stream: &mut TcpStream, status: u16, reason: &str, body: &str) {
    let _ = write_http_response(stream, status, reason, "text/plain; charset=utf-8", body);
}

fn parse_request_line(bytes: &[u8]) -> Option<(&str, &str)> {
    let line_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(bytes.len());
    let line = bytes.get(..line_end)?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/") {
        return None;
    }
    Some((method, target))
}

fn validate_callback_query(
    query: &str,
    expected_state: &OAuthState,
) -> Result<AuthCode, AuthError> {
    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut denied = false;
    if !query.is_empty() {
        for pair in query.split('&') {
            let (raw_key, raw_value) = match pair.split_once('=') {
                Some((key, value)) => (key, value),
                None => (pair, ""),
            };
            let key = percent_decode(raw_key).ok_or(AuthError::InvalidCallback)?;
            let value = percent_decode(raw_value).ok_or(AuthError::InvalidCallback)?;
            match key.as_str() {
                "error" if !value.is_empty() => denied = true,
                "code" => record_unique_param(&mut code, value)?,
                "state" => record_unique_param(&mut state, value)?,
                _ => {}
            }
        }
    }
    // Check denial before `state`: OpenRouter omits `state` when the user denies access.
    if denied {
        return Err(AuthError::AuthorizationDenied);
    }
    let Some(returned_state) = state else {
        return Err(AuthError::CallbackStateMismatch);
    };
    if !expected_state.matches(&returned_state) {
        return Err(AuthError::CallbackStateMismatch);
    }
    let raw_code = code.ok_or(AuthError::InvalidCallback)?;
    AuthCode::new(&raw_code).ok_or(AuthError::InvalidCallback)
}

fn record_unique_param(slot: &mut Option<String>, value: String) -> Result<(), AuthError> {
    if slot.replace(value).is_some() {
        return Err(AuthError::InvalidCallback);
    }
    Ok(())
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         content-type: {content_type}\r\n\
         content-length: {}\r\n\
         cache-control: no-store\r\n\
         referrer-policy: no-referrer\r\n\
         x-content-type-options: nosniff\r\n\
         connection: close\r\n\r\n\
         {body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn write_method_not_allowed(stream: &mut TcpStream) -> io::Result<()> {
    let body = "Method not allowed.\n";
    let response = format!(
        "HTTP/1.1 405 Method Not Allowed\r\n\
         allow: GET\r\n\
         content-type: text/plain; charset=utf-8\r\n\
         content-length: {}\r\n\
         cache-control: no-store\r\n\
         connection: close\r\n\r\n\
         {body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

#[derive(Deserialize)]
struct ExchangeResponse {
    key: String,
}

/// Exchanges the OAuth callback `code` and PKCE `code_verifier` for an OpenRouter API key.
fn exchange_code(
    endpoint: &Endpoint,
    code: &AuthCode,
    pkce: &PkcePair,
) -> Result<ApiKey, AuthError> {
    let body = json!({
        "code": code.as_str(),
        "code_verifier": pkce.code_verifier.as_str(),
        "code_challenge_method": "S256",
    })
    .to_string();
    let response = client::post_public_json(endpoint, EXCHANGE_ROUTE, &body, MAX_EXCHANGE_BYTES)
        .map_err(AuthError::Exchange)?;
    let parsed: ExchangeResponse = serde_json::from_slice(&response)
        .map_err(|_| AuthError::Exchange(Failure::MalformedResponse))?;
    ApiKey::new(&parsed.key).ok_or(AuthError::Exchange(Failure::MalformedResponse))
}

/// Best-effort browser open; never fails the login flow if no launcher is available.
fn try_open_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut cmd = Command::new("open");
        cmd.arg(url);
        cmd
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut cmd = Command::new("rundll32");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        cmd
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        cmd
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

/// Runs `doclint auth login` against `https://openrouter.ai`.
pub fn login(options: AuthLoginOptions, output: &mut impl Write) -> Result<(), AuthError> {
    let endpoint = Endpoint::openrouter();
    login_with(
        &endpoint,
        options,
        DEFAULT_LOGIN_TIMEOUT,
        &process_env,
        try_open_browser,
        output,
    )
}

fn login_with(
    endpoint: &Endpoint,
    options: AuthLoginOptions,
    timeout: Duration,
    env: &impl Fn(&str) -> Option<OsString>,
    open_browser: impl FnOnce(&str) -> bool,
    output: &mut impl Write,
) -> Result<(), AuthError> {
    let path = auth_file_path_from(env).ok_or(AuthError::ConfigDirUnavailable)?;
    let pkce = PkcePair::generate()?;
    let state = OAuthState::generate()?;
    let server = CallbackServer::bind()?;
    let auth_url = authorization_url(endpoint, server.callback_url(), &pkce, &state);

    writeln!(
        output,
        "Open this URL in your browser to authenticate with OpenRouter:\n  {auth_url}"
    )
    .map_err(AuthError::Output)?;
    output.flush().map_err(AuthError::Output)?;

    if !options.no_browser && !open_browser(&auth_url) {
        writeln!(
            output,
            "Could not open a browser automatically; open the URL above manually."
        )
        .map_err(AuthError::Output)?;
    }
    writeln!(output, "Waiting for authorization callback...").map_err(AuthError::Output)?;
    output.flush().map_err(AuthError::Output)?;

    let pending = server.accept_callback(timeout, &state)?;
    let key = match exchange_code(endpoint, &pending.code, &pkce) {
        Ok(key) => key,
        Err(error) => {
            pending.respond_exchange_failed();
            return Err(error);
        }
    };
    if let Err(error) = write_stored_key(&path, &key) {
        pending.respond_exchange_failed();
        return Err(error);
    }
    pending.respond_ok();

    writeln!(
        output,
        "Authenticated with OpenRouter. Credentials saved to {}.",
        path.display()
    )
    .map_err(AuthError::Output)?;
    match classify_env_key(env) {
        EnvVarState::Valid(_) => {
            writeln!(
                output,
                "Note: `{API_KEY_ENV}` is set in your environment and takes precedence over stored \
                 credentials."
            )
            .map_err(AuthError::Output)?;
        }
        EnvVarState::Invalid => {
            writeln!(
                output,
                "Note: `{API_KEY_ENV}` is set in your environment (currently invalid) and must be \
                 fixed or unset before stored credentials can be used."
            )
            .map_err(AuthError::Output)?;
        }
        EnvVarState::Absent => {}
    }
    output.flush().map_err(AuthError::Output)?;
    Ok(())
}

/// Inspects current OpenRouter authentication state without exposing key material.
pub fn status() -> Result<AuthStatus, AuthError> {
    status_with(&process_env)
}

fn status_with(env: &impl Fn(&str) -> Option<OsString>) -> Result<AuthStatus, AuthError> {
    let env_state = classify_env_key(env);
    if matches!(env_state, EnvVarState::Invalid) {
        return Err(AuthError::InvalidEnvKey);
    }
    let (stored_file, store_error) = match auth_file_path_from(env) {
        None => (StoredFileStatus::PathUnavailable, None),
        Some(path) => {
            let shown = path.display().to_string();
            match read_stored_file(&path) {
                StoredFileRead::Present(_) => (StoredFileStatus::Present { path: shown }, None),
                StoredFileRead::Absent => (StoredFileStatus::Absent { path: shown }, None),
                StoredFileRead::Unreadable(source) => (
                    StoredFileStatus::Unreadable { path: shown },
                    Some(AuthError::UnreadableStore { path, source }),
                ),
                StoredFileRead::Corrupt => (
                    StoredFileStatus::Corrupt { path: shown },
                    Some(AuthError::CorruptStore { path }),
                ),
            }
        }
    };
    if matches!(env_state, EnvVarState::Valid(_)) {
        return Ok(AuthStatus {
            source: AuthSource::EnvVar,
            stored_file,
        });
    }
    if let Some(error) = store_error {
        return Err(error);
    }
    let source = match &stored_file {
        StoredFileStatus::Present { .. } => AuthSource::StoredFile,
        _ => AuthSource::None,
    };
    Ok(AuthStatus {
        source,
        stored_file,
    })
}

/// Removes stored OpenRouter credentials idempotently.
pub fn logout() -> Result<String, AuthError> {
    logout_with(&process_env)
}

fn logout_with(env: &impl Fn(&str) -> Option<OsString>) -> Result<String, AuthError> {
    let path = auth_file_path_from(env).ok_or(AuthError::ConfigDirUnavailable)?;
    let removed = match fs::remove_file(&path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(AuthError::RemoveStore { path, source }),
    };
    let mut out = if removed {
        format!(
            "Removed stored OpenRouter credentials ({}).\n",
            path.display()
        )
    } else {
        format!(
            "Not logged in (no stored credentials at {}).\n",
            path.display()
        )
    };
    match classify_env_key(env) {
        EnvVarState::Valid(_) => {
            let _ = writeln!(
                out,
                "Note: `{API_KEY_ENV}` is still set in your environment and will continue to be \
                 used until unset."
            );
        }
        EnvVarState::Invalid => {
            let _ = writeln!(
                out,
                "Note: `{API_KEY_ENV}` is still set in your environment (currently invalid) and \
                 should be fixed or unset."
            );
        }
        EnvVarState::Absent => {}
    }
    Ok(out)
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
