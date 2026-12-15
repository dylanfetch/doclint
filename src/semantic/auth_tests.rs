use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use serde_json::Value;

use super::*;
use crate::diagnostic::IncompleteReason;
use crate::semantic::{DecisionClient, client::Stage};
use crate::testutil::{MockServer, Reply, TempTree};

const CODE_SENTINEL: &str = "or-code-CODESENTINEL";
const ENV_KEY: &str = "sk-or-test-ENVSENTINEL";
const FILE_KEY: &str = "sk-or-test-FILESENTINEL";

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let map: HashMap<String, OsString> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
        .collect();
    move |name: &str| map.get(name).cloned()
}

fn send_raw_http(addr: &str, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to callback listener");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream.write_all(request.as_bytes()).expect("write request");
    stream.flush().expect("flush request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    response
}

fn callback_addr(callback_url: &str) -> String {
    callback_url
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix(CALLBACK_PATH))
        .expect("loopback callback url")
        .to_owned()
}

#[test]
fn pkce_s256_matches_rfc7636_vector_and_redacts_secrets() {
    // RFC 7636 Appendix B test vector.
    let entropy: [u8; 32] = [
        116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212, 37,
        77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
    ];
    let pkce = PkcePair::from_entropy(entropy);
    assert_eq!(
        pkce.code_verifier.as_str(),
        "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"
    );
    assert_eq!(
        pkce.code_challenge,
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    assert_eq!(base64url_encode(b""), "");
    assert_eq!(base64url_encode(b"f"), "Zg");
    assert_eq!(base64url_encode(b"fo"), "Zm8");
    assert_eq!(base64url_encode(b"foo"), "Zm9v");

    let first = PkcePair::generate().expect("pkce 1");
    let second = PkcePair::generate().expect("pkce 2");
    assert_eq!(first.code_verifier.as_str().len(), 43);
    assert_eq!(first.code_challenge.len(), 43);
    assert_ne!(first.code_verifier, second.code_verifier);
    assert!(!first.code_verifier.as_str().contains('='));
    assert!(!first.code_challenge.contains('='));

    let state_a = OAuthState::generate().expect("state 1");
    let state_b = OAuthState::generate().expect("state 2");
    assert_eq!(state_a.as_str().len(), 22);
    assert_ne!(state_a, state_b);
    assert!(state_a.matches(state_a.as_str()));
    assert!(!state_a.matches(state_b.as_str()));

    let code = AuthCode::new(CODE_SENTINEL).expect("valid code");
    let debug = format!("{pkce:?} {code:?} {state_a:?}");
    assert!(!debug.contains(pkce.code_verifier.as_str()), "{debug}");
    assert!(!debug.contains(CODE_SENTINEL), "{debug}");
    assert!(!debug.contains(state_a.as_str()), "{debug}");

    let url = authorization_url(
        &Endpoint::openrouter(),
        "http://127.0.0.1:54321/callback",
        &pkce,
        &state_a,
    );
    assert_eq!(
        url,
        format!(
            "https://openrouter.ai/auth?callback_url=http%3A%2F%2F127.0.0.1%3A54321%2Fcallback\
             &code_challenge={}&code_challenge_method=S256&state={}&key_label=doclint",
            pkce.code_challenge,
            state_a.as_str()
        )
    );
    assert!(!url.contains(pkce.code_verifier.as_str()));
}

#[test]
fn callback_server_accepts_valid_callback_ignoring_browser_noise() {
    let server = CallbackServer::bind().expect("bind callback server");
    let addr = callback_addr(server.callback_url());
    let expected_state = OAuthState("STATESENTINEL012345678".to_owned());
    let state_for_client = expected_state.as_str().to_owned();

    let client = thread::spawn(move || {
        // Browser speculative preconnect: opens TCP and closes with 0 bytes.
        drop(TcpStream::connect(&addr).expect("preconnect"));

        let favicon = send_raw_http(
            &addr,
            "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(
            favicon.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{favicon}"
        );

        let wrong_path = send_raw_http(
            &addr,
            "GET /other?code=nope HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(
            wrong_path.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{wrong_path}"
        );

        let wrong_method = send_raw_http(
            &addr,
            &format!(
                "POST /callback?code={CODE_SENTINEL}&state={state_for_client} HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\n\r\n"
            ),
        );
        assert!(
            wrong_method.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{wrong_method}"
        );
        assert!(wrong_method.to_ascii_lowercase().contains("allow: get"));

        send_raw_http(
            &addr,
            &format!(
                "GET /callback?code={CODE_SENTINEL}&state={state_for_client}&extra=1 HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\n\r\n"
            ),
        )
    });

    let pending = server
        .accept_callback(Duration::from_secs(5), &expected_state)
        .expect("accepted callback");
    assert_eq!(pending.code.as_str(), CODE_SENTINEL);
    pending.respond_ok();

    let ok_response = client.join().expect("client thread");
    assert!(
        ok_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{ok_response}"
    );
    let lower = ok_response.to_ascii_lowercase();
    assert!(lower.contains("cache-control: no-store"));
    assert!(lower.contains("referrer-policy: no-referrer"));
    assert!(lower.contains("content-type: text/html"));
    assert!(ok_response.contains("Authenticated with OpenRouter"));
    assert!(!ok_response.contains(CODE_SENTINEL));
    assert!(!ok_response.contains(expected_state.as_str()));
}

#[test]
fn callback_server_rejects_denial_bad_queries_and_timeouts_safely() {
    #[derive(Clone, Copy)]
    enum Rejection {
        Denied,
        StateMismatch,
        Invalid,
    }

    let state = OAuthState("STATESENTINEL012345678".to_owned());

    // Timeout with no callback.
    let idle = CallbackServer::bind().expect("bind");
    let err = idle
        .accept_callback(Duration::from_millis(40), &state)
        .expect_err("timeout");
    assert!(matches!(err, AuthError::CallbackTimeout));

    // Idle preconnect that never sends bytes must not hang past timeout.
    let stalled = CallbackServer::bind().expect("bind");
    let addr = callback_addr(stalled.callback_url());
    let hold = TcpStream::connect(&addr).expect("idle socket");
    let err = stalled
        .accept_callback(Duration::from_millis(80), &state)
        .expect_err("stalled timeout");
    drop(hold);
    assert!(matches!(err, AuthError::CallbackTimeout));

    let expected = state.as_str();
    let cases = [
        // OpenRouter omits `state` when the user denies access.
        ("error=ERRSENTINEL".to_owned(), Rejection::Denied),
        (
            "error=ERRSENTINEL&state=wrong".to_owned(),
            Rejection::Denied,
        ),
        (String::new(), Rejection::StateMismatch),
        (
            "code=or-code-CODESENTINEL".to_owned(),
            Rejection::StateMismatch,
        ),
        (
            "code=or-code-CODESENTINEL&state=wrong-STATESENTINEL".to_owned(),
            Rejection::StateMismatch,
        ),
        (format!("state={expected}"), Rejection::Invalid),
        (format!("code=&state={expected}"), Rejection::Invalid),
        (
            format!("code=bad%20code&state={expected}"),
            Rejection::Invalid,
        ),
        (
            format!("code=a&code=b&state={expected}"),
            Rejection::Invalid,
        ),
        (
            format!("code=a&state={expected}&state={expected}"),
            Rejection::Invalid,
        ),
        (format!("code=%ZZ&state={expected}"), Rejection::Invalid),
    ];

    for (query, rejection) in cases {
        let server = CallbackServer::bind().expect("bind");
        let addr = callback_addr(server.callback_url());
        let request = format!("GET /callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let client = thread::spawn(move || send_raw_http(&addr, &request));
        let error = server
            .accept_callback(Duration::from_secs(5), &state)
            .expect_err(&query);
        let matched = match rejection {
            Rejection::Denied => matches!(error, AuthError::AuthorizationDenied),
            Rejection::StateMismatch => matches!(error, AuthError::CallbackStateMismatch),
            Rejection::Invalid => matches!(error, AuthError::InvalidCallback),
        };
        assert!(matched, "{query} -> {error:?}");
        let shown = format!("{error} {error:?}");
        for secret in [CODE_SENTINEL, "STATESENTINEL", "ERRSENTINEL"] {
            assert!(!shown.contains(secret), "{query} leaked {secret}: {shown}");
        }
        let response = client.join().expect("client thread");
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{query} -> {response}"
        );
    }
}

#[test]
fn exchange_code_validates_response_refuses_redirects_and_redacts_errors() {
    let pkce = PkcePair {
        code_verifier: CodeVerifier("VERIFIERSENTINEL_abcdefghijklmnopqrstuvwxyz".to_owned()),
        code_challenge: code_challenge_s256("VERIFIERSENTINEL_abcdefghijklmnopqrstuvwxyz"),
    };
    let code = AuthCode::new(CODE_SENTINEL).expect("code");

    // Success path with extra `user_id` field.
    let ok_server = MockServer::start(vec![Reply::json(&format!(
        r#"{{"key":"{FILE_KEY}","user_id":"user_123"}}"#
    ))]);
    let endpoint = Endpoint::parse_loopback(&ok_server.origin()).expect("loopback");
    let key = exchange_code(&endpoint, &code, &pkce).expect("exchanged key");
    assert_eq!(key.as_str(), FILE_KEY);

    let requests = ok_server.requests();
    assert_eq!(requests.len(), 1);
    let (head, body) = requests[0].split_once("\r\n\r\n").expect("request split");
    assert!(
        head.starts_with("POST /api/v1/auth/keys HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(!head.to_ascii_lowercase().contains("authorization"));
    let sent: Value = serde_json::from_str(body).expect("sent json");
    assert_eq!(
        sent,
        json!({
            "code": CODE_SENTINEL,
            "code_verifier": pkce.code_verifier.as_str(),
            "code_challenge_method": "S256",
        })
    );

    // Redirects are refused without contacting the target.
    let redirect_target = MockServer::start(vec![]);
    let location = format!(
        "location: {}/api/v1/auth/keys\r\n",
        redirect_target.origin()
    );
    let oversized = "x".repeat(usize::try_from(MAX_EXCHANGE_BYTES).expect("size") + 1);
    let echo_error = format!(
        r#"{{"error":"BODYSENTINEL {CODE_SENTINEL} {} {FILE_KEY}"}}"#,
        pkce.code_verifier.as_str()
    );
    let failures = [
        (Reply::status(400, &echo_error), Failure::Status(400)),
        (Reply::status(403, &echo_error), Failure::Status(403)),
        (Reply::status(500, &echo_error), Failure::Status(500)),
        (
            Reply::with_headers(302, &location, &echo_error),
            Failure::Status(302),
        ),
        (Reply::Disconnect, Failure::Transport),
        (Reply::json(&oversized), Failure::ResponseTooLarge),
        (
            Reply::json("not json BODYSENTINEL"),
            Failure::MalformedResponse,
        ),
        (
            Reply::json(r#"{"user_id":"only"}"#),
            Failure::MalformedResponse,
        ),
        (Reply::json(r#"{"key":"   "}"#), Failure::MalformedResponse),
        (
            Reply::json(r#"{"key":"sk-or-test\ninjected"}"#),
            Failure::MalformedResponse,
        ),
    ];

    for (reply, expected_failure) in failures {
        let server = MockServer::start(vec![reply]);
        let endpoint = Endpoint::parse_loopback(&server.origin()).expect("loopback");
        let error = exchange_code(&endpoint, &code, &pkce).expect_err("expected failure");
        assert!(
            matches!(error, AuthError::Exchange(f) if f == expected_failure),
            "expected {expected_failure:?}, got {error:?}"
        );
        let shown = format!("{error} {error:?}");
        for secret in [
            CODE_SENTINEL,
            pkce.code_verifier.as_str(),
            FILE_KEY,
            "BODYSENTINEL",
            "127.0.0.1",
        ] {
            assert!(!shown.contains(secret), "leaked {secret}: {shown}");
        }
        assert_eq!(server.requests().len(), 1);
    }
    assert_eq!(redirect_target.requests().len(), 0);
}

#[test]
fn login_flow_persists_0600_credentials_atomically() {
    let tree = TempTree::new("auth-login-flow");
    let cfg_dir = tree.path().join("xdg");
    let cfg_str = cfg_dir.to_str().expect("utf8 path").to_owned();

    let (reader, mut writer) = os_pipe_channel();
    let mock = MockServer::start(vec![Reply::json(&format!(r#"{{"key":"{FILE_KEY}"}}"#))]);
    let endpoint = Endpoint::parse_loopback(&mock.origin()).expect("loopback");
    let env = env_map(&[("XDG_CONFIG_HOME", &cfg_str), ("APPDATA", &cfg_str)]);

    let browser = thread::spawn(move || {
        let url = read_printed_auth_url(reader);
        let (addr, state) = parse_callback_and_state(&url);
        send_raw_http(
            &addr,
            &format!(
                "GET /callback?code={CODE_SENTINEL}&state={state} HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\n\r\n"
            ),
        )
    });

    login_with(
        &endpoint,
        AuthLoginOptions { no_browser: true },
        Duration::from_secs(5),
        &env,
        |_| unreachable!("--no-browser must not launch browser"),
        &mut writer,
    )
    .expect("login succeeds");
    let printed = writer.into_string();
    let browser_reply = browser.join().expect("browser thread");

    assert!(
        browser_reply.starts_with("HTTP/1.1 200 OK\r\n"),
        "{browser_reply}"
    );
    assert!(printed.contains("code_challenge_method=S256"), "{printed}");
    assert!(
        printed.contains("Authenticated with OpenRouter"),
        "{printed}"
    );
    assert!(!printed.contains(FILE_KEY), "{printed}");
    assert!(!printed.contains(CODE_SENTINEL), "{printed}");

    let auth_dir = cfg_dir.join("doclint");
    let auth_file = auth_dir.join("auth.json");
    assert!(auth_file.is_file());
    let entries: Vec<_> = fs::read_dir(&auth_dir)
        .expect("read auth dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(entries, vec![OsString::from("auth.json")]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!((mode(&auth_dir), mode(&auth_file)), (0o700, 0o600));

        // Re-writing tightens an existing loose directory back to 0700 and keeps 0600 file.
        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o755)).expect("loosen");
        write_stored_key(&auth_file, &ApiKey::new(ENV_KEY).expect("key")).expect("overwrite");
        assert_eq!((mode(&auth_dir), mode(&auth_file)), (0o700, 0o600));
    }
}

#[test]
fn login_flow_responds_500_and_writes_no_file_when_exchange_fails() {
    let tree = TempTree::new("auth-login-fail");
    let fail_cfg = tree.path().join("xdg-fail");
    let fail_cfg_str = fail_cfg.to_str().expect("utf8 path").to_owned();
    let fail_env = env_map(&[
        ("XDG_CONFIG_HOME", &fail_cfg_str),
        ("APPDATA", &fail_cfg_str),
    ]);
    let fail_mock = MockServer::start(vec![Reply::status(403, "expired")]);
    let fail_endpoint = Endpoint::parse_loopback(&fail_mock.origin()).expect("loopback");
    let (reader, mut writer) = os_pipe_channel();
    let browser = thread::spawn(move || {
        let url = read_printed_auth_url(reader);
        let (addr, state) = parse_callback_and_state(&url);
        send_raw_http(
            &addr,
            &format!(
                "GET /callback?code={CODE_SENTINEL}&state={state} HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\n\r\n"
            ),
        )
    });
    let err = login_with(
        &fail_endpoint,
        AuthLoginOptions { no_browser: false },
        Duration::from_secs(5),
        &fail_env,
        |_| false,
        &mut writer,
    )
    .expect_err("exchange failed");
    assert!(matches!(err, AuthError::Exchange(Failure::Status(403))));
    let browser_reply = browser.join().expect("browser thread");
    assert!(
        browser_reply.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{browser_reply}"
    );
    assert!(
        writer
            .into_string()
            .contains("Could not open a browser automatically")
    );
    assert!(!fail_cfg.join("doclint").join("auth.json").exists());
}

#[test]
fn credential_precedence_and_path_resolution_prefer_env_over_store() {
    let tree = TempTree::new("auth-precedence");
    let xdg = tree.path().join("xdg");
    let home = tree.path().join("home");
    let xdg_str = xdg.to_str().expect("xdg").to_owned();
    let home_str = home.to_str().expect("home").to_owned();

    #[cfg(not(windows))]
    {
        let env = env_map(&[("XDG_CONFIG_HOME", &xdg_str), ("HOME", &home_str)]);
        assert_eq!(
            auth_file_path_from(&env),
            Some(xdg.join("doclint/auth.json"))
        );
        for bad_xdg in ["", "relative/config"] {
            let env = env_map(&[("XDG_CONFIG_HOME", bad_xdg), ("HOME", &home_str)]);
            assert_eq!(
                auth_file_path_from(&env),
                Some(home.join(".config/doclint/auth.json"))
            );
        }
        assert_eq!(auth_file_path_from(&env_map(&[])), None);
    }

    let auth_path = xdg.join("doclint").join("auth.json");
    let base_env = env_map(&[("XDG_CONFIG_HOME", &xdg_str), ("APPDATA", &xdg_str)]);

    // Unauthenticated.
    assert_eq!(resolve_credential_with(&base_env), Credential::Missing);
    let unauth = status_with(&base_env).expect("unauthenticated status");
    assert!(!unauth.authenticated());
    assert_eq!(unauth.source, AuthSource::None);
    assert!(matches!(
        unauth.stored_file,
        StoredFileStatus::Absent { .. }
    ));
    assert!(unauth.to_text().contains("doclint auth login"));

    // Stored file only.
    write_stored_key(&auth_path, &ApiKey::new(FILE_KEY).expect("file key")).expect("write");
    assert_eq!(
        resolve_credential_with(&base_env),
        Credential::Key(ApiKey::new(FILE_KEY).expect("key"))
    );
    let stored_status = status_with(&base_env).expect("stored status");
    assert!(stored_status.authenticated());
    assert_eq!(stored_status.source, AuthSource::StoredFile);
    assert!(!stored_status.to_text().contains(FILE_KEY));
    let json: Value = serde_json::from_str(&stored_status.to_json().expect("json")).expect("parse");
    assert_eq!(json["authenticated"], true);
    assert_eq!(json["source"], "stored_file");
    assert_eq!(json["stored_file"]["state"], "present");

    // Blank OPENROUTER_API_KEY falls through to stored file.
    let blank_env = env_map(&[
        ("XDG_CONFIG_HOME", &xdg_str),
        ("APPDATA", &xdg_str),
        (API_KEY_ENV, "   "),
    ]);
    assert_eq!(
        resolve_credential_with(&blank_env),
        Credential::Key(ApiKey::new(FILE_KEY).expect("key"))
    );

    // Valid OPENROUTER_API_KEY overrides stored file.
    let both_env = env_map(&[
        ("XDG_CONFIG_HOME", &xdg_str),
        ("APPDATA", &xdg_str),
        (API_KEY_ENV, ENV_KEY),
    ]);
    assert_eq!(
        resolve_credential_with(&both_env),
        Credential::Key(ApiKey::new(ENV_KEY).expect("key"))
    );
    let both_status = status_with(&both_env).expect("both status");
    assert_eq!(both_status.source, AuthSource::EnvVar);
    assert!(
        both_status
            .to_text()
            .contains("overridden by OPENROUTER_API_KEY")
    );
    assert!(!both_status.to_text().contains(ENV_KEY));
    assert!(!both_status.to_text().contains(FILE_KEY));
}

#[test]
fn invalid_env_key_blocks_openrouter_without_falling_back() {
    let tree = TempTree::new("auth-invalid-env");
    let xdg = tree.path().join("xdg");
    let xdg_str = xdg.to_str().expect("xdg").to_owned();
    let auth_path = xdg.join("doclint").join("auth.json");
    let base_env = env_map(&[("XDG_CONFIG_HOME", &xdg_str), ("APPDATA", &xdg_str)]);
    write_stored_key(&auth_path, &ApiKey::new(FILE_KEY).expect("file key")).expect("write");

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8_env = |name: &str| {
            if name == API_KEY_ENV {
                Some(OsString::from_vec(vec![0xff, 0xfe]))
            } else {
                base_env(name)
            }
        };
        assert_eq!(
            resolve_credential_with(&non_utf8_env),
            Credential::Problem(CredentialProblem::InvalidEnvKey)
        );
        assert!(matches!(
            status_with(&non_utf8_env),
            Err(AuthError::InvalidEnvKey)
        ));
    }
    let invalid_env = env_map(&[
        ("XDG_CONFIG_HOME", &xdg_str),
        ("APPDATA", &xdg_str),
        (API_KEY_ENV, "sk-or-test\nnewline"),
    ]);
    assert_eq!(
        resolve_credential_with(&invalid_env),
        Credential::Problem(CredentialProblem::InvalidEnvKey)
    );
    assert!(matches!(
        status_with(&invalid_env),
        Err(AuthError::InvalidEnvKey)
    ));
    let bad_client = DecisionClient::from_credential(resolve_credential_with(&invalid_env));
    let preflight = bad_client
        .preflight(&Endpoint::openrouter())
        .expect_err("invalid env key blocks OpenRouter");
    assert_eq!(
        (preflight.stage, preflight.failure, preflight.reason()),
        (
            Stage::Preflight,
            Failure::Credential(CredentialProblem::InvalidEnvKey),
            IncompleteReason::PreconditionFailed,
        )
    );
    assert!(!preflight.billing_uncertain());
    assert_eq!(
        bad_client.preflight(&Endpoint::parse("http://127.0.0.1:8080").expect("loopback")),
        Ok(())
    );
}

#[test]
fn corrupt_and_unreadable_stores_fail_closed_and_logout_is_idempotent() {
    let tree = TempTree::new("auth-fail-closed");
    let xdg = tree.path().join("xdg");
    let xdg_str = xdg.to_str().expect("xdg").to_owned();
    let auth_path = xdg.join("doclint").join("auth.json");
    let base_env = env_map(&[("XDG_CONFIG_HOME", &xdg_str), ("APPDATA", &xdg_str)]);
    let both_env = env_map(&[
        ("XDG_CONFIG_HOME", &xdg_str),
        ("APPDATA", &xdg_str),
        (API_KEY_ENV, ENV_KEY),
    ]);
    write_stored_key(&auth_path, &ApiKey::new(FILE_KEY).expect("file key")).expect("write");

    // Corrupt auth.json fails closed when env is unset, but valid env still wins.
    for bad_json in [
        "{not json",
        r#"{"version":2,"openrouter_api_key":"sk-or-test-x"}"#,
        r#"{"version":1,"openrouter_api_key":"sk-or-test-x","extra":1}"#,
        r#"{"version":1,"openrouter_api_key":"   "}"#,
    ] {
        fs::write(&auth_path, bad_json).expect("write corrupt");
        assert_eq!(
            resolve_credential_with(&base_env),
            Credential::Problem(CredentialProblem::CorruptStore),
            "{bad_json}"
        );
        assert!(matches!(
            status_with(&base_env),
            Err(AuthError::CorruptStore { .. })
        ));
        assert_eq!(
            resolve_credential_with(&both_env),
            Credential::Key(ApiKey::new(ENV_KEY).expect("key"))
        );
        let env_over_corrupt = status_with(&both_env).expect("env wins over corrupt");
        assert_eq!(env_over_corrupt.source, AuthSource::EnvVar);
        assert!(matches!(
            env_over_corrupt.stored_file,
            StoredFileStatus::Corrupt { .. }
        ));
    }

    // Logout removes file and notes active env var; second logout is idempotent.
    let removed = logout_with(&both_env).expect("logout");
    assert!(removed.contains("Removed stored OpenRouter credentials"));
    assert!(removed.contains("OPENROUTER_API_KEY"));
    assert!(!auth_path.exists());
    let repeat = logout_with(&base_env).expect("idempotent logout");
    assert!(repeat.contains("Not logged in"));
    assert!(!repeat.contains("OPENROUTER_API_KEY"));

    // Unreadable store (directory at auth.json path) fails closed.
    fs::create_dir_all(&auth_path).expect("dir at auth path");
    assert_eq!(
        resolve_credential_with(&base_env),
        Credential::Problem(CredentialProblem::UnreadableStore)
    );
    assert!(matches!(
        status_with(&base_env),
        Err(AuthError::UnreadableStore { .. })
    ));
    assert!(matches!(
        logout_with(&base_env),
        Err(AuthError::RemoveStore { .. })
    ));

    // No config dir: status reports PathUnavailable, credential is Missing.
    let empty_env = env_map(&[]);
    assert_eq!(resolve_credential_with(&empty_env), Credential::Missing);
    let no_cfg = status_with(&empty_env).expect("no cfg status");
    assert_eq!(no_cfg.source, AuthSource::None);
    assert_eq!(no_cfg.stored_file, StoredFileStatus::PathUnavailable);
}

/// In-memory blocking line channel so `login_with` can stream the auth URL to a test thread.
struct TestPipeWriter {
    tx: std::sync::mpsc::Sender<Vec<u8>>,
    captured: Vec<u8>,
}

impl TestPipeWriter {
    fn into_string(self) -> String {
        String::from_utf8(self.captured).expect("utf8 output")
    }
}

impl Write for TestPipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.captured.extend_from_slice(buf);
        let _ = self.tx.send(buf.to_vec());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct TestPipeReader {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for TestPipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            let Ok(chunk) = self.rx.recv() else {
                return Ok(0);
            };
            self.buf = chunk;
            self.pos = 0;
        }
        let available = &self.buf[self.pos..];
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.pos += count;
        Ok(count)
    }
}

fn os_pipe_channel() -> (TestPipeReader, TestPipeWriter) {
    let (tx, rx) = std::sync::mpsc::channel();
    (
        TestPipeReader {
            rx,
            buf: Vec::new(),
            pos: 0,
        },
        TestPipeWriter {
            tx,
            captured: Vec::new(),
        },
    )
}

fn read_printed_auth_url(reader: TestPipeReader) -> String {
    let mut lines = BufReader::new(reader).lines();
    for line in lines.by_ref() {
        let line = line.expect("read prompt line");
        let trimmed = line.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return trimmed.to_owned();
        }
    }
    panic!("authorization URL was never printed");
}

fn parse_callback_and_state(auth_url: &str) -> (String, String) {
    let query = auth_url.split_once('?').expect("query").1;
    let mut callback = None;
    let mut state = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').expect("pair");
        match k {
            "callback_url" => callback = Some(percent_decode(v).expect("decode callback")),
            "state" => state = Some(percent_decode(v).expect("decode state")),
            _ => {}
        }
    }
    let addr = callback_addr(&callback.expect("callback_url"));
    (addr, state.expect("state"))
}
