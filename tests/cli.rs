//! End-to-end contracts of the `schema`, `rules`, `init`, `check`, and `models` commands.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Fresh, empty working directory for one test.
fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create test directory");
    dir
}

fn doclint(dir: &Path, args: &[&str]) -> Output {
    doclint_env(dir, args, &[])
}

/// Runs `doclint` with extra environment variables that only the child process sees.
fn doclint_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doclint"))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .output()
        .expect("run doclint")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "expected success, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

/// Asserts a failure with exit code 1 and empty stdout, returning stderr.
fn failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

/// Asserts a finished lint with exit status `code` and empty stderr, returning the report
/// on stdout; unlike [`failure`], a failed lint still prints its report.
fn report(output: &Output, code: i32) -> String {
    assert_eq!(output.status.code(), Some(code));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

/// Runs a fixture `git` command in `dir` with a fixed identity.
fn git(dir: &Path, args: &[&str]) {
    let identity = [
        "-c",
        "user.name=doclint",
        "-c",
        "user.email=doclint@example.com",
    ];
    let status = Command::new("git")
        .args(identity)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.no-hooks",
        ])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("run git fixture command");
    assert!(status.success(), "git {args:?} failed");
}

const BROKEN_LINK: &str = "[gone](gone.md)\n";

#[test]
fn version_is_reported_and_usage_errors_exit_one() {
    let dir = workdir("version");
    assert_eq!(
        stdout(&doclint(&dir, &["--version"])),
        format!("doclint {}\n", doclint::VERSION)
    );
    assert!(failure(&doclint(&dir, &["frobnicate"])).contains("unrecognized subcommand"));
    assert!(failure(&doclint(&dir, &["schema", "--format", "yaml"])).contains("yaml"));
}

#[test]
fn schema_prints_text_sections_and_json_schema() {
    let dir = workdir("schema");
    let overview = stdout(&doclint(&dir, &["schema"]));
    assert!(overview.contains("rules.semantic"));
    assert!(overview.contains("doclint schema <section>"));

    let pattern = stdout(&doclint(&dir, &["schema", "rules.pattern"]));
    assert!(pattern.starts_with("[[rules.pattern]] — "));
    assert!(pattern.contains("exclude_urls  (bool; default true)"));

    let root: Value =
        serde_json::from_str(&stdout(&doclint(&dir, &["schema", "--format", "json"])))
            .expect("JSON Schema");
    assert_eq!(root["title"], "doclint.toml");
    assert!(root["properties"]["rules"]["properties"]["facts"].is_object());

    let kinds: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["schema", "kinds", "--format", "json"],
    )))
    .expect("section JSON Schema");
    assert_eq!(kinds["properties"]["name"]["type"], "string");

    let err = failure(&doclint(&dir, &["schema", "nope"]));
    assert!(err.contains("doclint: error: unknown schema section `nope`"));
}

#[test]
fn rules_reports_effective_state_and_rejects_bad_configs() {
    let dir = workdir("rules");
    let zero_config = stdout(&doclint(&dir, &["rules"]));
    assert_eq!(
        zero_config.lines().count(),
        doclint::rules::BUILTIN_RULES.len()
    );
    assert!(zero_config.contains("LNK001  tier2  error    on "));

    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nignore_rules = ['LNK003']\n\n[[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\nseverity = 'warning'\n",
    )
    .expect("write config");
    let rows: Value = serde_json::from_str(&stdout(&doclint(&dir, &["rules", "--format", "json"])))
        .expect("rules JSON");
    let row = |id: &str| {
        let rows = rows.as_array().expect("array of rules");
        rows.iter()
            .find(|row| row["id"] == id)
            .expect("rule row")
            .clone()
    };
    assert_eq!(row("LNK003")["state"], "off");
    assert_eq!(row("LNK003")["reason"], "listed in settings.ignore_rules");
    assert_eq!(row("no-todo")["state"], "on");
    assert_eq!(row("no-todo")["severity"], "warning");

    fs::write(dir.join("other.toml"), "[settings]\nselect = ['STR']\n").expect("write config");
    let explicit = stdout(&doclint(&dir, &["rules", "--config", "other.toml"]));
    assert!(explicit.contains("off (not in settings.select)"));
    assert!(!explicit.contains("no-todo"));

    let missing = failure(&doclint(&dir, &["rules", "--config", "missing.toml"]));
    assert!(missing.contains("cannot read config `missing.toml`"));

    fs::write(dir.join("doclint.toml"), "[settings]\nselect = ['NOPE']\n").expect("write config");
    let invalid = failure(&doclint(&dir, &["rules"]));
    assert!(invalid.contains("invalid config at settings.select: selector `NOPE` matches no"));

    fs::write(dir.join("doclint.toml"), "[settings\n").expect("write config");
    assert!(failure(&doclint(&dir, &["rules"])).contains("TOML parse error at line 1"));
}

#[test]
fn init_creates_a_usable_config_and_never_overwrites() {
    let dir = workdir("init");
    let created = stdout(&doclint(&dir, &["init"]));
    assert!(created.starts_with("Created doclint.toml."));
    let config = dir.join("doclint.toml");
    assert_eq!(
        fs::read_to_string(&config).expect("read config"),
        doclint::init::STARTER_CONFIG
    );
    assert_eq!(
        stdout(&doclint(&dir, &["rules"])).lines().count(),
        doclint::rules::BUILTIN_RULES.len()
    );

    fs::write(&config, "# edited by hand\n").expect("edit config");
    let refused = failure(&doclint(&dir, &["init"]));
    assert!(refused.contains("`doclint.toml` already exists; not overwriting it"));
    assert_eq!(
        fs::read_to_string(&config).expect("read config"),
        "# edited by hand\n"
    );

    stdout(&doclint(&dir, &["init", "--path", "custom.toml"]));
    assert!(dir.join("custom.toml").is_file());
}

#[test]
fn check_reports_text_and_json_with_verdict_exit_codes() {
    let dir = workdir("check-report");
    assert_eq!(
        report(&doclint(&dir, &["check"]), 0),
        "verdict: pass (0 errors, 0 warnings)\n"
    );
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    fs::write(dir.join("b.md"), "##\n").expect("write document");

    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        "error[LNK001] a.md:1:1: link `gone.md` points at `gone.md`, which does not exist\n  \
         remedy: fix the link path, or create `gone.md`\n\n\
         warning[STR002] b.md:1:1: empty `##` heading renders no text\n  \
         remedy: add the heading text, or delete the empty heading line\n\n\
         verdict: fail (1 error, 1 warning)\n"
    );
    // Warnings alone exit 2, or 1 under `--deny-warnings`, with the verdict unchanged.
    let warn = "verdict: warn (0 errors, 1 warning)\n";
    let only_b = ["check", ".", "--file", "b.md", "--summary"];
    assert_eq!(report(&doclint(&dir, &only_b), 2), warn);
    let denied = [&only_b[..], &["--deny-warnings"]].concat();
    assert_eq!(report(&doclint(&dir, &denied), 1), warn);

    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("report JSON");
    assert_eq!(json["verdict"], "fail");
    assert_eq!((&json["errors"], &json["warnings"]), (&1.into(), &1.into()));
    let first = &json["findings"][0];
    assert_eq!(first["code"], "LNK001");
    assert_eq!(
        (&first["file"], &first["line"], &first["col"]),
        (&"a.md".into(), &1.into(), &1.into())
    );
    assert_eq!(first["identity"], "link:gone.md");
    let summary: Value = serde_json::from_str(&report(
        &doclint(&dir, &["check", "--format", "json", "--summary"]),
        1,
    ))
    .expect("summary JSON");
    assert_eq!(
        summary,
        serde_json::json!({ "verdict": "fail", "errors": 1, "warnings": 1 })
    );

    assert!(
        failure(&doclint(&dir, &["check", "missing-root"])).contains("cannot lint `missing-root`")
    );
    assert!(
        failure(&doclint(&dir, &["check", "--file", "nope.md"])).contains("does not name a file")
    );
}

#[test]
fn check_scopes_repeated_files_by_a_real_diff() {
    let dir = workdir("check-diff");
    git(&dir, &["init", "--quiet"]);
    for name in ["a.md", "b.md", "c.md"] {
        fs::write(dir.join(name), "Fine.\n").expect("write document");
    }
    git(&dir, &["add", "--all"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("edit document");
    fs::write(dir.join("b.md"), BROKEN_LINK).expect("edit document");

    // `--file` values are deduplicated and intersected with what changed since the base.
    let scoped = [
        "--diff-base",
        "HEAD",
        "--file",
        "a.md",
        "--file",
        "./a.md",
        "--file",
        "c.md",
    ];
    let targets = doclint(&dir, &[&["check", "--list-files"][..], &scoped].concat());
    assert_eq!(stdout(&targets), "a.md\n");
    let text = report(&doclint(&dir, &[&["check"][..], &scoped].concat()), 1);
    assert!(text.starts_with("error[LNK001] a.md:1:1"), "{text}");
    assert!(text.ends_with("\n\nverdict: fail (1 error, 0 warnings)\n"));
    assert_eq!(text.matches("error[").count(), 1, "{text}");

    let bad_base = failure(&doclint(&dir, &["check", "--diff-base", "no-such-rev"]));
    assert!(
        bad_base.contains("`no-such-rev` does not name a commit"),
        "{bad_base}"
    );
}

#[test]
fn check_writes_and_reads_occurrence_counted_baselines() {
    let dir = workdir("check-baseline");
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    let written = stdout(&doclint(
        &dir,
        &["check", "--write-baseline", "accepted.txt"],
    ));
    assert_eq!(
        written,
        "Wrote baseline `accepted.txt` accepting 1 finding(s).\n"
    );
    let records = fs::read_to_string(dir.join("accepted.txt")).expect("read baseline");
    assert_eq!(records, "LNK001|a.md|link:gone.md\n");

    let accepted = ["check", "--baseline", "accepted.txt"];
    assert!(report(&doclint(&dir, &accepted), 0).starts_with("verdict: pass"));
    // The record moves with its line, and hides only one of two occurrences.
    fs::write(
        dir.join("a.md"),
        format!("Intro.\n\n{BROKEN_LINK}{BROKEN_LINK}"),
    )
    .expect("edit");
    let regressed = report(&doclint(&dir, &accepted), 1);
    assert!(
        regressed.starts_with("error[LNK001] a.md:4:1"),
        "{regressed}"
    );
    assert!(regressed.ends_with("verdict: fail (1 error, 0 warnings)\n"));

    // A malformed baseline is rejected before any document is read: the unreadable
    // document below would otherwise be the reported error.
    fs::write(dir.join("binary.md"), [0xff, 0xfe]).expect("write invalid UTF-8");
    assert!(failure(&doclint(&dir, &["check"])).contains("cannot read"));
    fs::write(dir.join("accepted.txt"), "LNK001|a.md\n").expect("corrupt baseline");
    let malformed = failure(&doclint(&dir, &accepted));
    assert!(
        malformed.contains("malformed baseline `accepted.txt`, record 1"),
        "{malformed}"
    );
    assert!(
        failure(&doclint(&dir, &["check", "--baseline", "absent.txt"]))
            .contains("cannot read baseline")
    );

    for conflict in [
        &["--baseline", "x", "--write-baseline", "y"][..],
        &["--list-files", "--baseline", "x"],
        &["--explain", "--write-baseline", "y"],
        &["--list-files", "--summary"],
    ] {
        let rejected = failure(&doclint(&dir, &[&["check"][..], conflict].concat()));
        assert!(
            rejected.contains("cannot be used with"),
            "{conflict:?}: {rejected}"
        );
    }
    assert!(!dir.join("y").exists());
}

#[test]
fn check_lists_and_explains_without_linting() {
    let dir = workdir("check-explain");
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'legal'\nfiles = ['legal/**']\nscope = 'frozen'\n\n\
         [[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\n",
    )
    .expect("write config");
    fs::create_dir(dir.join("legal")).expect("create directory");
    fs::write(dir.join("legal/terms.md"), "Terms.\n").expect("write document");
    fs::write(dir.join("notes.md"), BROKEN_LINK).expect("write document");
    // Listing never parses, so a document that is not UTF-8 is listed like any other.
    fs::write(dir.join("binary.md"), [0xff, 0xfe]).expect("write invalid UTF-8");

    let listed = stdout(&doclint(&dir, &["check", "--list-files"]));
    assert_eq!(listed, "binary.md\nlegal/terms.md\nnotes.md\n");
    let json: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["check", "--list-files", "--format", "json"],
    )))
    .expect("list JSON");
    assert_eq!(
        json,
        serde_json::json!(["binary.md", "legal/terms.md", "notes.md"])
    );

    let compact = stdout(&doclint(&dir, &["check", "--explain"]));
    for line in [
        "targets: 3 file(s)",
        "  legal           frozen   1 file(s)",
        "  (unclassified)  live     2 file(s)",
        "  STR003   off (opt-in; add it to select)  runs on 0 file(s)",
        "  LNK001   on                              runs on 2 file(s)",
        "  FRZ001   conditional (kinds: legal)      not run without --diff-base",
        "  no-todo  on                              runs on 2 file(s)",
    ] {
        assert!(
            compact.lines().any(|row| row == line),
            "missing `{line}` in:\n{compact}"
        );
    }
    assert!(!compact.contains("notes.md"), "paths need `--list-files`");

    let expanded = stdout(&doclint(&dir, &["check", "--explain", "--list-files"]));
    assert!(expanded.contains("  legal           frozen   1 file(s)\n      legal/terms.md\n"));
    let explained: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["check", "--explain", "--list-files", "--format", "json"],
    )))
    .expect("explain JSON");
    assert_eq!(explained["kinds"][1]["kind"], Value::Null);
    assert_eq!(
        explained["kinds"][1]["paths"],
        serde_json::json!(["binary.md", "notes.md"])
    );
    let frozen = &explained["rules"].as_array().expect("rules")[16];
    assert_eq!(
        (&frozen["id"], &frozen["execution"]),
        (&"FRZ001".into(), &"needs_diff_base".into())
    );
}

#[test]
fn check_runs_custom_rules_beside_built_ins() {
    let dir = workdir("check-custom");
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'drafts'\nfiles = ['drafts/**']\nignore_rules = ['no-todo']\n\n\
         [[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\nseverity = 'warning'\n\
         message = 'Unfinished work belongs in an issue'\nremedy = 'Move the TODO to an issue'\n\n\
         [[rules.registry]]\nid = 'index'\nindex = 'README.md'\nsource_glob = 'docs/*.md'\n\n\
         [[rules.semantic]]\nid = 'tone'\nmode = 'doc'\n\
         criteria = { true = 'The tone is hostile.', false = 'The tone is neutral.' }\n",
    )
    .expect("write config");
    for (file, text) in [
        ("README.md", "[a](docs/a.md)\n"),
        ("docs/a.md", "TODO one, TODO two.\n[gone](gone.md)\n"),
        ("docs/b.md", "Fine.\n"),
        ("drafts/wip.md", "TODO draft\n"),
    ] {
        fs::create_dir_all(dir.join(file).parent().expect("parent")).expect("create directory");
        fs::write(dir.join(file), text).expect("write document");
    }

    // Custom and built-in findings share one sorted report; the header's severity,
    // message, and remedy replace the family's own; a kind can switch a custom rule off.
    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        "error[index] README.md: `docs/b.md` matches `docs/*.md` but this index does not link to it\n  \
         remedy: add a link to `docs/b.md`, or remove the file\n\n\
         warning[no-todo] docs/a.md:1:1: Unfinished work belongs in an issue\n  \
         remedy: Move the TODO to an issue\n\n\
         warning[no-todo] docs/a.md:1:11: Unfinished work belongs in an issue\n  \
         remedy: Move the TODO to an issue\n\n\
         error[LNK001] docs/a.md:2:1: link `gone.md` points at `docs/gone.md`, which does not exist\n  \
         remedy: fix the link path, or create `docs/gone.md`\n\n\
         verdict: fail (2 errors, 2 warnings)\n"
    );
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("report JSON");
    assert_eq!(
        json["findings"][1],
        serde_json::json!({
            "code": "no-todo",
            "severity": "warning",
            "file": "docs/a.md",
            "line": 1,
            "col": 1,
            "message": "Unfinished work belongs in an issue",
            "remedy": "Move the TODO to an issue",
            "identity": "match:TODO",
        })
    );

    // An index outside the selection is still read but receives no findings, and
    // `--explain` counts exactly the files each rule runs on.
    let scoped = ["--file", "docs/a.md", "--file", "drafts/wip.md"];
    let narrowed = report(&doclint(&dir, &[&["check"][..], &scoped].concat()), 1);
    assert!(!narrowed.contains("[index]"), "{narrowed}");
    assert!(
        narrowed.ends_with("verdict: fail (1 error, 2 warnings)\n"),
        "{narrowed}"
    );
    let explained = stdout(&doclint(
        &dir,
        &[&["check", "--explain"][..], &scoped].concat(),
    ));
    for line in [
        "  no-todo  conditional (live docs except kinds: drafts)  runs on 1 file(s)",
        "  index    conditional (index: README.md)                runs on 0 file(s)",
        "  tone     conditional (requires --semantic)             matches 2 file(s); semantic rules are not executed yet",
    ] {
        assert!(
            explained.lines().any(|row| row == line),
            "missing `{line}` in:\n{explained}"
        );
    }
    let rows: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["check", "--explain", "--list-files", "--format", "json"],
    )))
    .expect("explain JSON");
    let row = |id: &str| {
        let rows = rows["rules"].as_array().expect("rules");
        rows.iter()
            .find(|row| row["id"] == id)
            .expect("rule row")
            .clone()
    };
    assert_eq!(row("index")["execution"], "runs");
    assert_eq!(row("index")["paths"], serde_json::json!(["README.md"]));
    assert_eq!(row("tone")["execution"], "not_executed");

    // Baselines count custom findings per occurrence: a third TODO is one new warning.
    stdout(&doclint(
        &dir,
        &["check", "--write-baseline", "accepted.txt"],
    ));
    let records = fs::read_to_string(dir.join("accepted.txt")).expect("read baseline");
    assert_eq!(
        records,
        "index|README.md|registry:docs/b.md\nno-todo|docs/a.md|match:TODO\n\
         no-todo|docs/a.md|match:TODO\nLNK001|docs/a.md|link:gone.md\n"
    );
    let accepted = ["check", "--baseline", "accepted.txt"];
    assert!(report(&doclint(&dir, &accepted), 0).starts_with("verdict: pass"));
    fs::write(
        dir.join("docs/a.md"),
        "TODO one, TODO two, TODO three.\n[gone](gone.md)\n",
    )
    .expect("edit document");
    let regressed = report(&doclint(&dir, &accepted), 2);
    assert!(
        regressed.starts_with("warning[no-todo] docs/a.md:1:21"),
        "{regressed}"
    );
    assert!(
        regressed.ends_with("verdict: warn (0 errors, 1 warning)\n"),
        "{regressed}"
    );
    let denied = [&accepted[..], &["--deny-warnings"]].concat();
    assert_eq!(doclint(&dir, &denied).status.code(), Some(1));
}

const MODELS_ORIGIN: &str = "DOCLINT_MODELS_ORIGIN";

/// Loopback listener that never blocks, with its `http://` origin.
fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let origin = format!(
        "http://{}",
        listener.local_addr().expect("listener address")
    );
    (listener, origin)
}

/// Asserts that nothing ever connected to `listener`.
fn assert_untouched(listener: &TcpListener) {
    let attempt = listener.accept().map(|_| ());
    assert_eq!(
        attempt.map_err(|err| err.kind()),
        Err(ErrorKind::WouldBlock)
    );
}

/// Serves one HTTP response per entry of `responses` (status, body) on a loopback port,
/// returning the origin and a handle that yields the head of every request received.
fn serve(responses: Vec<(u16, &'static str)>) -> (String, JoinHandle<Vec<String>>) {
    let (listener, origin) = listener();
    let served = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut requests = Vec::new();
        for (status, body) in responses {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                    Err(_) => return requests,
                }
            };
            stream.set_nonblocking(false).expect("blocking stream");
            let (mut head, mut chunk) = (Vec::new(), [0; 1024]);
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(read) if read > 0 => head.extend_from_slice(&chunk[..read]),
                    _ => break,
                }
            }
            requests.push(String::from_utf8_lossy(&head).into_owned());
            let length = body.len();
            let response = format!(
                "HTTP/1.1 {status} Status\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        }
        requests
    });
    (origin, served)
}

const CATALOG: &str = r#"{"data":[
    {"id":"typesafe/jev-1.13","context_length":32768,
     "architecture":{"output_modalities":["decisions"]},"endpoints":["/api/alpha/decisions"],
     "pricing":{"prompt":"0.000000042","completion":"0.000000002","request":"0.0001"}},
    {"id":"nace-ai/drex-max","context_length":0,
     "architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0.000001","input_cache_write":"0.00000125"}},
    {"id":"cloudflare/clairic","architecture":{"output_modalities":["decisions"]},
     "endpoints":["/api/alpha/extractions"],"pricing":{"prompt":"0","completion":"0"}}
]}"#;

#[test]
fn models_lists_the_catalog_without_credentials_proxies_or_side_effects() {
    let dir = workdir("models");
    let (origin, served) = serve(vec![(200, CATALOG), (200, CATALOG)]);
    // A proxy and an API key are set, and neither may be used for a loopback catalog.
    let (proxy, proxy_origin) = listener();
    let env = [
        (MODELS_ORIGIN, origin.as_str()),
        ("OPENROUTER_API_KEY", "sk-or-test-KEYSENTINEL"),
        ("ALL_PROXY", proxy_origin.as_str()),
        ("HTTPS_PROXY", proxy_origin.as_str()),
        ("HTTP_PROXY", proxy_origin.as_str()),
        ("NO_PROXY", ""),
    ];

    assert_eq!(
        stdout(&doclint_env(&dir, &["models"], &env)),
        "nace-ai/drex-max   context=unknown  pricing=unavailable (the \"input_cache_write\" \
         charge is not covered by a cost bound)\n\
         typesafe/jev-1.13  context=32768 tokens  prompt=0.000000042 USD/token  \
         completion=0.000000002 USD/token  request=0.0001 USD\n"
    );
    let json = stdout(&doclint_env(&dir, &["models", "--format", "json"], &env));
    let rows: Value = serde_json::from_str(&json).expect("models JSON");
    let expected = serde_json::json!([
        {
            "id": "nace-ai/drex-max",
            "context_length": null,
            "pricing": {
                "status": "unavailable",
                "reason": "the \"input_cache_write\" charge is not covered by a cost bound",
            },
        },
        {
            "id": "typesafe/jev-1.13",
            "context_length": 32768,
            "pricing": {
                "status": "quotable",
                "prompt_usd_per_token": "0.000000042",
                "completion_usd_per_token": "0.000000002",
                "request_usd": "0.0001",
            },
        },
    ]);
    assert_eq!(rows, expected);

    let requests = served.join().expect("catalog server");
    assert_eq!(requests.len(), 2);
    for request in requests {
        let expected = "GET /api/v1/models?output_modalities=decisions HTTP/1.1\r\n";
        assert!(request.starts_with(expected), "{request}");
        assert!(!request.to_ascii_lowercase().contains("authorization"));
        assert!(!request.contains("KEYSENTINEL"));
    }
    assert_untouched(&proxy);
    assert!(!dir.join(".doclint").exists());
}

#[test]
fn models_fails_with_a_safe_remedy_and_validates_config_before_any_request() {
    let dir = workdir("models-failures");
    assert!(failure(&doclint(&dir, &["models", "--format", "yaml"])).contains("yaml"));

    // The override only ever reaches a loopback server, and a rejected value is not echoed.
    let remote = [(MODELS_ORIGIN, "https://user:SECRETSENTINEL@openrouter.ai")];
    assert_eq!(
        failure(&doclint_env(&dir, &["models"], &remote)),
        "doclint: error: invalid `DOCLINT_MODELS_ORIGIN`: the origin must not embed a user \
         name or password\n"
    );

    let (origin, served) = serve(vec![(503, "upstream SECRETSENTINEL"), (200, "{}")]);
    let env = [(MODELS_ORIGIN, origin.as_str())];
    assert_eq!(
        failure(&doclint_env(&dir, &["models"], &env)),
        "doclint: error: cannot read the model catalog: the server answered HTTP 503; check \
         the endpoint, model, and credentials\n"
    );
    assert_eq!(
        failure(&doclint_env(&dir, &["models", "--format", "json"], &env)),
        "doclint: error: cannot read the model catalog: the response is not a valid payload; \
         check that the endpoint serves this API\n"
    );
    assert_eq!(served.join().expect("catalog server").len(), 2);

    // A broken config is reported before the catalog is contacted.
    let (idle, origin) = listener();
    for (config, needle) in [
        ("[settings\n", "TOML parse error at line 1"),
        (
            "[[rules.semantic]]\nid = 's'\ncriteria = { true = 'x', false = 'y' }\n\
             targets = ['a/**']\n",
            "`targets` does not apply to mode `doc`",
        ),
    ] {
        fs::write(dir.join("doclint.toml"), config).expect("write config");
        let err = failure(&doclint_env(&dir, &["models"], &[(MODELS_ORIGIN, &origin)]));
        assert!(err.contains(needle), "{err}");
    }
    assert_untouched(&idle);
}
