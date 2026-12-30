//! End-to-end contracts of the `schema`, `rules`, `init`, `check`, `lint-rubric`, `models`,
//! and `auth` commands.

use std::fs;
#[cfg(feature = "semantic")]
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
#[cfg(feature = "semantic")]
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(feature = "semantic")]
use std::process::Stdio;
use std::process::{Command, Output};
#[cfg(feature = "semantic")]
use std::time::Duration;

use serde_json::Value;

#[cfg(feature = "semantic")]
#[path = "../src/testutil/http.rs"]
mod http;

#[cfg(feature = "semantic")]
use http::{MockServer, Reply};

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
        // Keep fixture Git discovery inside Cargo's temporary directory. The outer
        // checkout may ignore the entire target directory.
        .env("GIT_CEILING_DIRECTORIES", env!("CARGO_TARGET_TMPDIR"))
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

/// Asserts a failure with exit code 3 and empty stdout, returning stderr.
fn failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

/// Asserts a failure under `--format json`: exit code 3, and one object on stdout with the
/// message that stderr shows. Returns stderr.
fn json_failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(3));
    let err = String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr");
    let message = match err.strip_prefix("doclint: error: ") {
        Some(message) => message.strip_suffix('\n').expect("a complete line"),
        // The argument parser writes its own prefix.
        None => &err,
    };
    let object: Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
    assert_eq!(object, serde_json::json!({ "error": message }));
    err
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

/// Short commit of the Git checkout this package is the top level of, or `None` for a
/// build from a published crate, a source archive, or a copy inside another repository.
fn checkout_commit() -> Option<String> {
    let rev_parse = |args: &[&str]| {
        let output = Command::new("git")
            .arg("rev-parse")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        output.status.success().then(|| text.trim().to_owned())
    };
    let commit = || rev_parse(&["--verify", "--short=8", "HEAD"]);
    rev_parse(&["--show-prefix"])?.is_empty().then(commit)?
}

/// Runs `doclint` with its standard output connected to a pipe that nobody reads.
fn doclint_closed_stdout(dir: &Path, args: &[&str]) -> Output {
    let (reader, writer) = std::io::pipe().expect("create pipe");
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_doclint"))
        .args(args)
        .current_dir(dir)
        .stdout(writer)
        .output()
        .expect("run doclint")
}

#[test]
fn version_is_reported_and_usage_errors_exit_three() {
    let dir = workdir("version");
    // A build from this package's own checkout names its commit; any other build is plain.
    let package = doclint::VERSION;
    let expected = match checkout_commit() {
        Some(commit) => format!("doclint {package} ({commit})\n"),
        None => format!("doclint {package}\n"),
    };
    assert_eq!(stdout(&doclint(&dir, &["--version"])), expected);
    assert!(failure(&doclint(&dir, &["frobnicate"])).contains("unrecognized subcommand"));
    assert!(failure(&doclint(&dir, &["schema", "--format", "yaml"])).contains("yaml"));
}

#[test]
fn a_command_that_cannot_run_reports_one_json_object() {
    let dir = workdir("json-failures");
    fs::write(dir.join("a.md"), "Fine.\n").expect("write document");
    for (args, needle) in [
        (&["check", "--file", "nope.md"][..], "does not name a file"),
        (&["check", "--nope"], "unexpected argument '--nope'"),
        (&["check", "--file"], "a value is required for '--file"),
        (&["check", "--config", "absent.toml"], "cannot read config"),
        (&["frobnicate"], "unrecognized subcommand"),
    ] {
        for format in [&["--format", "json"][..], &["--format=json"]] {
            // Before the rest too: a flag without its value ends the invocation.
            let args = [&args[..1], format, &args[1..]].concat();
            let err = json_failure(&doclint(&dir, &args));
            assert!(err.contains(needle), "{args:?} → {err}");
        }
    }

    // Only a `--format` that is an option, and only the last one, asks for JSON.
    for args in [
        &["check", "--nope", "--format", "text"][..],
        &["check", "--format=json", "--format=yaml"],
        &["check", "absent", "--", "--format", "json"],
        &["check", "--format"],
    ] {
        failure(&doclint(&dir, args));
    }

    fs::write(dir.join("doclint.toml"), "[settings]\nnope = 1\n").expect("write config");
    for command in ["check", "rules"] {
        let err = json_failure(&doclint(&dir, &[command, "--format", "json"]));
        assert!(err.contains("unknown field `nope`"), "{err}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_write_of_the_output_exits_three_without_json() {
    let dir = workdir("full-stdout");
    for args in [&["schema", "--format", "json"][..], &["--help"]] {
        let full = fs::File::options().write(true).open("/dev/full");
        let output = Command::new(env!("CARGO_BIN_EXE_doclint"))
            .args(args)
            .current_dir(&dir)
            .stdout(full.expect("open /dev/full"))
            .output()
            .expect("run doclint");
        let err = failure(&output);
        assert!(
            err.starts_with("doclint: error: cannot write the output: "),
            "{err}"
        );
    }
}

#[test]
fn a_closed_output_pipe_keeps_the_exit_status_and_stays_quiet() {
    let dir = workdir("closed-pipe");
    let quiet = |args: &[&str], code: i32| {
        let output = doclint_closed_stdout(&dir, args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "", "{args:?}");
    };
    fs::write(dir.join("b.md"), "Fine.\n").expect("write document");
    quiet(&["check"], 0);
    quiet(&["schema", "--format", "json"], 0);
    quiet(&["--help"], 0);
    quiet(&["--version"], 0);

    // The verdict's status survives: warnings only, then an error.
    fs::write(dir.join("b.md"), "##\n").expect("write document");
    quiet(&["check"], 2);
    quiet(&["check", "--deny-warnings", "--summary"], 1);
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    quiet(&["check", "--format", "json"], 1);
}

#[test]
fn schema_prints_text_sections_and_json_schema() {
    let dir = workdir("schema");
    let overview = stdout(&doclint(&dir, &["schema"]));
    assert!(overview.contains("rules.semantic"));
    assert!(overview.contains("doclint schema <section>"));

    let settings = stdout(&doclint(&dir, &["schema", "settings"]));
    assert!(settings.contains("  extend_external_schemes  (list of strings; default [])"));
    assert!(settings.contains("  \"file://wsl$/Distro/home/me/vault\" = \".\""));

    assert!(settings.contains("duplicate_heading_slugs  (suffix | error; default \"suffix\")"));
    assert!(settings.contains("admonition_tab_files"));
    assert!(settings.contains("jsx_component_files"));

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

    let all = stdout(&doclint(&dir, &["schema", "--all"]));
    assert!(all.contains("\n[settings] — "));
    assert!(all.contains("\n[[rules.pattern]] — "));
    assert_eq!(
        stdout(&doclint(&dir, &["schema", "--all", "--format", "json"])),
        stdout(&doclint(&dir, &["schema", "--format", "json"]))
    );
    let err = failure(&doclint(&dir, &["schema", "--all", "settings"]));
    assert!(err.contains("cannot be used with"), "{err}");

    let err = failure(&doclint(&dir, &["schema", "nope"]));
    assert!(err.contains("doclint: error: unknown schema section `nope`"));
}

#[test]
fn rules_reports_effective_state_and_rejects_bad_configs() {
    let dir = workdir("rules");
    let zero_config = stdout(&doclint(&dir, &["rules"]));
    let rows: Vec<Value> =
        serde_json::from_str(&stdout(&doclint(&dir, &["rules", "--format", "json"])))
            .expect("rules JSON");
    assert_eq!(zero_config.lines().count(), rows.len());
    for (line, row) in zero_config.lines().zip(rows) {
        assert_eq!(line.split_whitespace().next(), row["id"].as_str());
    }
    assert!(zero_config.contains("Duplicate heading ID or reserved layout ID collision"));
    assert!(zero_config.contains("LNK001  tier2  error    on "));
    for id in ["LNK005", "LNK006"] {
        let off = format!("{id}  tier2  error    off (opt-in; add it to select)");
        assert!(zero_config.contains(&off), "{zero_config}");
    }
    assert!(zero_config.contains("scheme:// link outside settings.external_schemes"));
    assert!(zero_config.contains(
        "file:// link below no settings.file_url_roots mount and no settings.ignore_unmounted_file_urls prefix"
    ));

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

    // A `file:` URL prefix that no link could match unambiguously fails the config load.
    fs::write(
        dir.join("doclint.toml"),
        "[settings.file_url_roots]\n'//server/share' = '.'\n",
    )
    .expect("write config");
    let malformed = failure(&doclint(&dir, &["rules"]));
    assert!(
        malformed.contains(
            "invalid config at settings.file_url_roots.\"//server/share\": `//server/share` starts with two path separators, which is ambiguous; write `file://host/share`"
        ),
        "{malformed}"
    );

    fs::write(dir.join("doclint.toml"), "[settings\n").expect("write config");
    assert!(failure(&doclint(&dir, &["rules"])).contains("TOML parse error at line 1"));
}

#[test]
fn a_config_for_a_newer_release_names_the_version_to_upgrade_to() {
    let dir = workdir("min-version");
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nmin_version = '999.0.0'\nnew_key = 1\n",
    )
    .expect("write config");
    let too_new = failure(&doclint(&dir, &["check"]));
    let expected = format!(
        "this config needs doclint 999.0.0 or later; this is {}; upgrade doclint\n",
        doclint::VERSION
    );
    assert!(too_new.ends_with(&expected), "{too_new}");
}

#[test]
fn init_creates_a_usable_config_and_never_overwrites() {
    let dir = workdir("init");
    let before = stdout(&doclint(&dir, &["rules"]));
    let created = stdout(&doclint(&dir, &["init"]));
    assert!(created.starts_with("Created doclint.toml."));
    let config = dir.join("doclint.toml");
    assert_eq!(stdout(&doclint(&dir, &["rules"])), before);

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
    fs::write(dir.join("a.md"), "Fine.\n").expect("write document");
    assert_eq!(
        report(&doclint(&dir, &["check"]), 0),
        "verdict: pass (1 file, 0 errors, 0 warnings)\n"
    );
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    fs::write(dir.join("b.md"), "##\n").expect("write document");

    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        "error[LNK001] a.md:1:1: link `gone.md` points at `gone.md`, which does not exist\n  \
         remedy: fix the link path, or create `gone.md`\n\n\
         warning[STR002] b.md:1:1: empty `##` heading renders no text\n  \
         remedy: add the heading text, or delete the empty heading line\n\n\
         verdict: fail (2 files, 1 error, 1 warning)\n"
    );
    // Warnings alone exit 2, or 1 under `--deny-warnings`, with the verdict unchanged.
    let warn = "verdict: warn (1 file, 0 errors, 1 warning)\n";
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
        serde_json::json!({ "verdict": "fail", "files": 2, "errors": 1, "warnings": 1 })
    );

    assert!(
        failure(&doclint(&dir, &["check", "missing-root"])).contains("cannot lint `missing-root`")
    );
    assert!(
        failure(&doclint(&dir, &["check", "--file", "nope.md"])).contains("does not name a file")
    );
}

#[test]
fn published_and_malformed_links_keep_written_identities() {
    let dir = workdir("published-identities");
    fs::write(dir.join("doclint.toml"), "[settings]\nlink_extension_aliases = { '.html' = ['.md'] }\ngenerated_targets = ['future.md']").expect("config");
    fs::write(dir.join("about.md"), "## Career\n").expect("source");
    fs::write(
        dir.join("a.md"),
        "[bad](<(https://example.org)>)\n[html](/about.html?q=1#carer)\n[future](future.md#soon)\n",
    )
    .expect("links");
    let text = report(&doclint(&dir, &["check"]), 1);
    assert!(text.contains("link `(https://example.org)` contains a malformed URL"));
    assert!(text.contains("remove stray delimiters around the URL"));
    assert!(!text.contains("create"));
    assert!(text.contains("anchor `#carer` does not exist in `about.md`"));
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("JSON");
    assert_eq!(json["errors"], 2);
    assert_eq!(
        json["findings"][0]["identity"],
        "link:(https%3A//example.org)"
    );
    assert_eq!(
        json["findings"][1]["identity"],
        "link:/about.html?q=1#carer"
    );
}

#[cfg(unix)]
#[test]
fn exempted_paths_that_exist_start_no_git_process() {
    use std::os::unix::fs::PermissionsExt;
    let dir = workdir("exempted-paths-git");
    let git = dir.join("git");
    fs::write(&git, "#!/bin/sh\necho \"$*\" >> calls\nexit 128\n").expect("git shim");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("executable");
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nrespect_gitignore = false\n\n[[rules.path_refs]]\nid = 'paths'\n\
         check_dirs = true\nignore_paths = ['ops/**']\n",
    )
    .expect("config");
    fs::create_dir(dir.join("ops")).expect("create directory");
    fs::write(dir.join("ops/run.sh"), "").expect("write file");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").expect("PATH"));
    let calls = dir.join("calls");
    for (text, asks) in [("`ops/run.sh` `ops/`", false), ("`ops/gone.sh`", true)] {
        fs::write(dir.join("a.md"), text).expect("write document");
        stdout(&doclint_env(&dir, &["check"], &[("PATH", &path)]));
        assert_eq!(calls.exists(), asks, "{text}");
    }
}

#[cfg(unix)]
#[test]
fn link_ignore_evidence_is_optional_and_batched_once_across_targets() {
    use std::os::unix::fs::PermissionsExt;
    let dir = workdir("link-git-batch");
    let git = dir.join("git");
    fs::write(
        &git,
        r#"#!/bin/sh
echo "$*" >> calls
case "$1" in
  rev-parse) echo true ;;
  ls-files) exit 0 ;;
  check-ignore)
    cat > queries
    if [ "$FAIL" = yes ]; then exit 128; fi
    printf './out/page.md\000./api/\000' ;;
  *) exit 2 ;;
esac
"#,
    )
    .expect("git shim");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("executable");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").expect("PATH"));
    let check = |fail, exit| {
        report(
            &doclint_env(&dir, &["check"], &[("PATH", &path), ("FAIL", fail)]),
            exit,
        )
    };
    let config = dir.join("doclint.toml");
    let a = dir.join("a.md");
    let calls = dir.join("calls");
    fs::write(&a, "[self](a.md) [web](https://example.org)").expect("clean");
    check("no", 0);
    fs::write(&config, "[settings]\ngenerated_targets = ['out/**']").expect("config");
    fs::write(&a, "[generated](out/page.md)").expect("generated");
    check("no", 0);
    fs::write(
        &config,
        "[[kinds]]\nname = 'quiet'\nfiles = ['a.md']\nignore_rules = ['LNK001']",
    )
    .expect("disabled");
    check("no", 0);
    assert!(!calls.exists());

    fs::write(&config, "[settings]\nfile_url_roots = { '/repo' = '.' }").expect("config");
    fs::write(&a, "[a](out/page.md) [b](out/./page.md#x) [dir](api/)").expect("repeated");
    fs::write(
        dir.join("b.md"),
        "![i](/out/page.md) [file](file:///repo/api/) [other](api)",
    )
    .expect("second");
    let text = check("no", 1);
    assert_eq!(text.matches("Git ignores this path").count(), 5, "{text}");
    assert_eq!(text.matches("error[LNK001]").count(), 6);
    assert_eq!(
        fs::read_to_string(&calls).expect("calls"),
        "rev-parse --is-inside-work-tree\nls-files --stage -z\ncheck-ignore --stdin -z\n"
    );
    assert_eq!(
        fs::read(dir.join("queries")).expect("queries"),
        b"./api\0./api/\0./out/page.md\0"
    );
    let unavailable = check("yes", 1);
    assert!(!unavailable.contains("Git ignores"));
    assert_eq!(unavailable.matches("error[LNK001]").count(), 6);
}

#[test]
fn undeclared_schemes_and_unmounted_file_urls_are_reported_as_written_until_declared() {
    let dir = workdir("check-url-settings");
    fs::write(
        dir.join("a.md"),
        "[web](https://example.com/guide)\n[app](App://Open/Guide.md?tab=1#Top)\n\n[share](file://Offline/Share/a.md)\n",
    )
    .expect("write document");

    // The URL keeps its case, query, and fragment: nothing is collapsed into a path.
    let scheme = "link `App://Open/Guide.md?tab=1#Top` uses the URL scheme `app`, which is not an external scheme";
    let extend = "correct the scheme, or add `app` to `settings.extend_external_schemes`";
    let host = "link `file://Offline/Share/a.md` names the unmounted host `offline`: no `settings.file_url_roots` prefix covers `file://offline/Share/a.md`";
    let mount = "map a directory prefix of `file://offline/Share/a.md` in `settings.file_url_roots` so the link is checked, or list a prefix that is not mounted on this machine in `settings.ignore_unmounted_file_urls` so it is skipped";
    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        format!(
            "error[LNK001] a.md:2:1: {scheme}\n  remedy: {extend}\n\n\
             error[LNK003] a.md:4:1: {host}\n  remedy: {mount}\n\n\
             verdict: fail (1 file, 2 errors, 0 warnings)\n"
        )
    );
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("report JSON");
    let first = &json["findings"][0];
    assert_eq!(
        (&first["code"], &first["message"], &first["remedy"]),
        (&"LNK001".into(), &scheme.into(), &extend.into())
    );
    assert_eq!(first["identity"], "link:App%3A//Open/Guide.md?tab=1#Top");
    assert_eq!(json["findings"][1]["message"], host);
    assert_eq!(
        json["findings"][1]["identity"],
        "link:file%3A//Offline/Share/a.md"
    );

    // Declaring both clears the report, and `https` is still one of the default schemes.
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nextend_external_schemes = ['app']\nignore_unmounted_file_urls = ['file://offline']\n",
    )
    .expect("write config");
    assert_eq!(
        report(&doclint(&dir, &["check"]), 0),
        "verdict: pass (1 file, 0 errors, 0 warnings, 1 link skipped)\n"
    );
    // Replacing the schemes instead drops the defaults.
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nexternal_schemes = ['app']\nignore_unmounted_file_urls = ['file://offline']\n",
    )
    .expect("write config");
    let replaced = report(&doclint(&dir, &["check"]), 1);
    assert!(
        replaced.starts_with(
            "error[LNK001] a.md:1:1: link `https://example.com/guide` uses the URL scheme `https`"
        ),
        "{replaced}"
    );
}

#[test]
fn a_file_given_as_root_names_the_flags_that_take_one() {
    let dir = workdir("file-as-root");
    fs::write(dir.join("a.md"), "Fine.\n").expect("write document");
    fs::write(dir.join("doclint.toml"), "").expect("write config");
    // An explicit config must not hide the mistake behind an empty, passing run.
    for args in [
        &["check", "a.md"][..],
        &["check", "a.md", "--config", "doclint.toml"],
    ] {
        assert_eq!(
            failure(&doclint(&dir, args)),
            "doclint: error: ROOT `a.md` is a file; pass the directory to lint as ROOT and the \
             file with `--file PATH`, relative to it\n"
        );
    }
    #[cfg(feature = "semantic")]
    {
        let rubric = "lint-rubric a.md --rule r --pass a.md --fail b.md --model local/free";
        let args: Vec<&str> = rubric.split(' ').collect();
        let err = failure(&doclint(&dir, &args));
        assert!(err.contains("`--pass PATH` or `--fail PATH`"), "{err}");
    }
}

#[test]
fn a_whole_tree_check_that_selects_no_file_fails() {
    let dir = workdir("check-no-targets");
    git(&dir, &["init", "--quiet"]);
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    let config = "[settings]\ninclude = ['dcs/**/*.md', 'guide/*.md']\n";
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    git(&dir, &["add", "--all"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);

    let whole: [&[&str]; 3] = [&[], &["--summary"], &["--format", "json"]];
    for extra in whole {
        let output = doclint(&dir, &[&["check"][..], extra].concat());
        let refused = if extra.contains(&"json") {
            json_failure(&output)
        } else {
            failure(&output)
        };
        assert_eq!(
            refused,
            "doclint: error: nothing to lint: no file that is not ignored matches \
             `settings.include` (`dcs/**/*.md`, `guide/*.md`); correct the globs, or see whether \
             `settings.ignore`, `settings.extend_ignore`, or `settings.respect_gitignore` leaves \
             the files out\n",
            "{extra:?}"
        );
    }

    // Files that match but are all ignored by Git get an error that names that reason.
    fs::write(dir.join(".git/info/exclude"), "a.md\n").expect("write info exclude");
    let ignored = "[settings]\ninclude = ['*.md']\n";
    fs::write(dir.join("ignored.toml"), ignored).expect("write config");
    for mode in [&[][..], &["--unused-config"]] {
        let args = [&["check", "--config", "ignored.toml"][..], mode].concat();
        assert_eq!(
            failure(&doclint(&dir, &args)),
            "doclint: error: nothing to lint: Git ignores every file that `[settings]` would \
             otherwise select (`include`: `*.md`); set `respect_gitignore = false` under \
             `[settings]` to lint them\n",
            "{mode:?}"
        );
    }
    // While Git ignores a file `include` does not match, the globs are still the mistake.
    let err = failure(&doclint(&dir, &["check"]));
    assert!(err.contains("no file that is not ignored matches"), "{err}");
    fs::write(dir.join(".git/info/exclude"), "").expect("clear info exclude");

    // Inspection shows what the config selects, and a scoped run may have nothing to do.
    assert_eq!(stdout(&doclint(&dir, &["check", "--list-files"])), "");
    let explained = stdout(&doclint(&dir, &["check", "--explain"]));
    assert!(explained.starts_with("targets: 0 file(s)\n"), "{explained}");
    for scope in [["--file", "a.md"], ["--diff-base", "HEAD"]] {
        assert_eq!(
            report(&doclint(&dir, &["check", scope[0], scope[1]]), 0),
            "verdict: pass (0 files, 0 errors, 0 warnings)\n"
        );
    }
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
    assert!(text.ends_with("\n\nverdict: fail (1 file, 1 error, 0 warnings)\n"));
    assert_eq!(text.matches("error[").count(), 1, "{text}");

    let bad_base = failure(&doclint(&dir, &["check", "--diff-base", "no-such-rev"]));
    assert!(
        bad_base.contains("`no-such-rev` does not name a commit"),
        "{bad_base}"
    );
}

#[test]
fn a_changed_source_runs_its_registry_rule_on_an_unchanged_index() {
    let dir = workdir("check-registry-diff");
    git(&dir, &["init", "--quiet"]);
    fs::write(
        dir.join("doclint.toml"),
        "[[rules.registry]]\nid = 'index'\nindex = 'README.md'\nsource_glob = 'docs/*.md'\n\
         exclude = ['docs/draft.md']\n",
    )
    .expect("write config");
    fs::create_dir(dir.join("docs")).expect("create directory");
    fs::write(dir.join("README.md"), "[a](docs/a.md)\n").expect("write index");
    fs::write(dir.join("docs/a.md"), "Fine.\n").expect("write document");
    git(&dir, &["add", "--all"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("docs/b.md"), "Fine.\n").expect("add document");
    fs::write(dir.join("docs/draft.md"), "Fine.\n").expect("add excluded document");

    // The index did not change and is no lint target, yet the new document it does not
    // list is reported on it; the excluded draft is owed no link.
    let diff = ["check", "--diff-base", "HEAD"];
    let unlisted = |files: &str| {
        format!(
            "error[index] README.md: `docs/b.md` matches `docs/*.md` but this index does not link to it\n  \
             remedy: add a link to `docs/b.md`, or remove the file\n\n\
             verdict: fail ({files}, 1 error, 0 warnings)\n"
        )
    };
    assert_eq!(report(&doclint(&dir, &diff), 1), unlisted("2 files"));
    let listed = stdout(&doclint(&dir, &[&diff[..], &["--list-files"]].concat()));
    assert_eq!(listed, "docs/b.md\ndocs/draft.md\n");

    // `--explain` names the index the rule runs on, and `--file` bounds where a finding
    // may land: the changed document alone cannot reach the index.
    let row = |scope: &[&str]| {
        let args = [
            &diff[..],
            &["--explain", "--list-files", "--format", "json"],
            scope,
        ]
        .concat();
        let explained: Value = serde_json::from_str(&stdout(&doclint(&dir, &args))).expect("JSON");
        let rows = explained["rules"].as_array().expect("rules");
        let row = rows.iter().find(|row| row["id"] == "index").expect("row");
        (
            row["files"].clone(),
            row["paths"].clone(),
            row["detail"].clone(),
        )
    };
    let detail = "index: README.md; exclude: docs/draft.md";
    assert_eq!(
        row(&[]),
        (1.into(), serde_json::json!(["README.md"]), detail.into())
    );
    let source_only = ["--file", "docs/b.md"];
    assert_eq!(
        row(&source_only),
        (0.into(), serde_json::json!([]), detail.into())
    );
    let scoped = doclint(&dir, &[&diff[..], &source_only].concat());
    assert_eq!(
        report(&scoped, 0),
        "verdict: pass (1 file, 0 errors, 0 warnings)\n"
    );
    let index_only = [&diff[..], &["--file", "README.md"]].concat();
    assert_eq!(report(&doclint(&dir, &index_only), 1), unlisted("0 files"));

    fs::write(dir.join("README.md"), "[a](docs/a.md) [b](docs/b.md)\n").expect("repair index");
    assert_eq!(
        report(&doclint(&dir, &diff), 0),
        "verdict: pass (3 files, 0 errors, 0 warnings)\n"
    );
}

#[cfg(unix)]
#[test]
fn an_unresolved_link_is_selected_and_fails_only_the_runs_that_read_it() {
    use std::os::unix::fs::symlink;

    let dir = workdir("check-unresolved-link");
    git(&dir, &["init", "--quiet"]);
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'doc'\nfiles = ['*.md']\n",
    )
    .expect("write config");
    fs::write(dir.join("a.md"), "Fine.\n").expect("write document");
    // A link to itself cannot be examined, even by root.
    symlink("loop.md", dir.join("loop.md")).expect("symlink");
    git(&dir, &["add", "--all"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("a.md"), "Still fine.\n").expect("edit document");

    let pass = "verdict: pass (1 file, 0 errors, 0 warnings)\n";
    let unreadable = |args: &[&str]| {
        let err = failure(&doclint(&dir, args));
        assert!(
            err.contains("cannot read") && err.contains("loop.md"),
            "{err}"
        );
    };
    // The link is a target like any other: a scope that leaves it out does not read it.
    let listed = doclint(&dir, &["check", "--list-files"]);
    assert_eq!(stdout(&listed), "a.md\nloop.md\n");
    unreadable(&["check"]);
    for scope in [["--file", "a.md"], ["--diff-base", "HEAD"]] {
        let scoped = doclint(&dir, &["check", scope[0], scope[1]]);
        assert_eq!(report(&scoped, 0), pass);
    }
    unreadable(&["check", "--file", "loop.md"]);
    unreadable(&["check", "--file", "loop.md", "--list-files"]);

    // As a registry index it still counts as the file the rule runs on.
    fs::write(
        dir.join("doclint.toml"),
        "[[rules.registry]]\nid = 'index'\nindex = 'loop.md'\nsource_glob = 'docs/*.md'\n",
    )
    .expect("write config");
    let args = ["check", "--explain", "--list-files", "--format", "json"];
    let explained: Value = serde_json::from_str(&stdout(&doclint(&dir, &args))).expect("JSON");
    let rows = explained["rules"].as_array().expect("rules");
    let row = rows.iter().find(|row| row["id"] == "index").expect("row");
    assert_eq!(row["files"], 1);
    assert_eq!(row["paths"], serde_json::json!(["loop.md"]));
    unreadable(&["check"]);
    // A scope that does not select the rule leaves the index alone; a changed source does.
    for scope in [["--file", "a.md"], ["--diff-base", "HEAD"]] {
        let scoped = doclint(&dir, &["check", scope[0], scope[1]]);
        assert_eq!(report(&scoped, 0), pass);
    }
    fs::create_dir(dir.join("docs")).expect("create directory");
    fs::write(dir.join("docs/new.md"), "New.\n").expect("write source");
    unreadable(&["check", "--diff-base", "HEAD"]);
}

/// Runs `check` in `dir` while its directory `locked` cannot be read; `None` where the user
/// can read it anyway, as root can.
#[cfg(unix)]
fn while_locked<T>(dir: &Path, check: impl FnOnce() -> T) -> Option<T> {
    use std::os::unix::fs::PermissionsExt;

    let locked = dir.join("locked");
    let set_mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode));
    set_mode(0o000).expect("lock directory");
    let observable = fs::read_dir(&locked).is_err();
    let checked = check();
    set_mode(0o755).expect("unlock directory");
    observable.then_some(checked)
}

/// A Git repository whose `include` is `docs/**`, with `extra` config, one committed
/// document, and an untracked file in the directory `locked`.
#[cfg(unix)]
fn narrow_repo(name: &str, extra: &str) -> PathBuf {
    let dir = workdir(name);
    git(&dir, &["init", "--quiet"]);
    let config = format!("[settings]\ninclude = ['docs/**']\n{extra}");
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    fs::create_dir(dir.join("docs")).expect("create directory");
    fs::write(dir.join("docs/a.md"), "Fine.\n").expect("write document");
    git(&dir, &["add", "--all"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::create_dir(dir.join("locked")).expect("create directory");
    fs::write(dir.join("locked/new.md"), "New.\n").expect("write file");
    dir
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_outside_include_fails_only_the_runs_that_need_every_file() {
    let dir = narrow_repo("narrow-locked", "");
    let run = |args: &[&str]| while_locked(&dir, || doclint(&dir, args));
    let Some(plain) = run(&["check"]) else {
        return;
    };
    let pass = "verdict: pass (1 file, 0 errors, 0 warnings)\n";
    assert_eq!(report(&plain, 0), pass);
    let unused = failure(&run(&["check", "--unused-config"]).expect("locked"));
    assert!(unused.contains("locked"), "{unused}");

    fs::write(dir.join("docs/a.md"), BROKEN_LINK).expect("break document");
    let broken = failure(&run(&["check"]).expect("locked"));
    assert!(
        broken.starts_with("doclint: error: cannot walk the lint root: "),
        "{broken}"
    );
    assert!(broken.contains("locked"), "{broken}");

    // Git does not name the untracked source it cannot see, so the rule must not pass.
    let registry =
        "\n[[rules.registry]]\nid = 'r'\nindex = 'docs/a.md'\nsource_glob = 'locked/*.md'\n";
    let dir = narrow_repo("narrow-locked-registry", registry);
    let diff = || doclint(&dir, &["check", "--diff-base", "HEAD"]);
    let err = failure(&while_locked(&dir, diff).expect("locked"));
    assert!(err.contains("locked"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_diff_needs_the_git_evidence_of_changes_outside_include() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = narrow_repo("narrow-diff-evidence", "");
    let diff = ["check", "--diff-base", "HEAD"];
    let pass = |files| format!("verdict: pass ({files}, 0 errors, 0 warnings)\n");
    assert_eq!(report(&doclint(&dir, &diff), 0), pass("0 files"));

    let ignore = dir.join("locked/.gitignore");
    fs::write(&ignore, "{a\n").expect("write malformed rules");
    assert_eq!(report(&doclint(&dir, &["check"]), 0), pass("1 file"));
    let err = failure(&doclint(&dir, &diff));
    assert!(err.contains(".gitignore"), "{err}");
    fs::remove_file(ignore).expect("remove rules");

    let name = dir.join("locked").join(OsStr::from_bytes(b"\xff.txt"));
    // Some file systems reject such a name.
    if fs::write(name, "").is_ok() {
        assert_eq!(report(&doclint(&dir, &["check"]), 0), pass("1 file"));
        failure(&doclint(&dir, &diff));
    }
}

#[cfg(all(unix, feature = "semantic"))]
#[test]
fn a_semantic_diff_that_follows_links_sends_nothing_when_the_tree_cannot_be_listed() {
    let rule = "\n[settings.semantic]\nenabled = true\nmodel = 'local/free'\nmax_cost = '0'\n\n\
         [[rules.semantic]]\nid = 'pair'\nmode = 'linked_pair'\n\
         criteria = { true = 'Contradicts.', false = 'Consistent.' }\n";
    let dir = narrow_repo("narrow-locked-pair", rule);
    fs::write(dir.join("docs/b.md"), "[a](a.md)\n").expect("write document");
    let (listener, origin) = listener();
    let diff = || check_at(&dir, &origin, &["--diff-base", "HEAD"]);
    let Some(checked) = while_locked(&dir, diff) else {
        return;
    };
    let err = failure(&checked);
    assert!(err.contains("locked"), "{err}");
    assert_untouched(&listener);
}

#[cfg(all(unix, feature = "semantic"))]
#[test]
fn a_semantic_rule_that_does_not_run_never_needs_every_file() {
    let config = |settings: &str, rule: &str| {
        format!(
            "{settings}\n[settings.semantic]\nenabled = true\nmodel = 'local/free'\nmax_cost = '0'\n\n\
             [[rules.semantic]]\nid = 's'\n{rule}\n\
             criteria = {{ true = 'Bad.', false = 'Good.' }}\n"
        )
    };
    let changed = |name: &str, extra: &str| {
        let dir = narrow_repo(name, extra);
        fs::write(dir.join("docs/b.md"), "[x](../archive/x.md)\n").expect("write document");
        fs::create_dir(dir.join("archive")).expect("create directory");
        fs::write(dir.join("archive/x.md"), "Old.\n").expect("write document");
        dir
    };
    let (listener, origin) = listener();
    let diff = ["--diff-base", "HEAD"];

    let dir = changed("narrow-pair", &config("", "mode = 'linked_pair'"));
    let run = |flag: &str| while_locked(&dir, || check_at_diff(&dir, flag));
    let Some(offline) = run("--no-semantic") else {
        return;
    };
    assert_eq!(
        report(&offline, 0),
        "verdict: pass (1 file, 0 errors, 0 warnings, 1 semantic rule skipped)\n"
    );
    assert_eq!(stdout(&run("--list-files").expect("locked")), "docs/b.md\n");
    let explained = stdout(&run("--explain").expect("locked"));
    let row = explained.lines().find(|line| line.starts_with("  s "));
    assert!(
        row.is_some_and(|row| row.contains("2 file(s)")),
        "{explained}"
    );

    let off = config("ignore_rules = ['s']\n", "mode = 'linked_pair'");
    let unselected = config(
        "",
        "mode = 'shared_entity_pair'\nentity_field = 'topic'\nfiles = ['specs/**']",
    );
    for (name, extra) in [("narrow-pair-off", off), ("narrow-entity", unselected)] {
        let dir = changed(name, &extra);
        let checked = while_locked(&dir, || check_at(&dir, &origin, &diff)).expect("locked");
        assert_eq!(
            report(&checked, 0).lines().last(),
            Some("verdict: pass (1 file, 0 errors, 0 warnings)"),
            "{name}"
        );
    }
    assert_untouched(&listener);
}

#[cfg(all(unix, feature = "semantic"))]
#[test]
fn lint_rubric_needs_every_file_only_when_a_check_would() {
    let rules = "\n[[rules.semantic]]\nid = 'whole'\ncriteria = { true = 'Bad.', false = 'Good.' }\n\
         [[rules.semantic]]\nid = 'hunk'\nmode = 'diff'\ncriteria = { true = 'Bad.', false = 'Good.' }\n";
    let registry =
        "\n[[rules.registry]]\nid = 'r'\nindex = 'docs/a.md'\nsource_glob = 'locked/*.md'\n";
    let calibrate = |dir: &Path, origin: &str, extra: &[&str]| {
        let args = ["lint-rubric", "--model", "local/free", "--max-cost", "0"];
        let args = [&args[..], &["--endpoint", origin], extra].concat();
        while_locked(dir, || doclint(dir, &args))
    };
    let whole = [
        "--rule",
        "whole",
        "--pass",
        "docs/a.md",
        "--fail",
        "docs/b.md",
    ];
    let hunk = ["--rule", "hunk", "--diff-base", "HEAD"];
    let hunk = [&hunk[..], &["--pass", "docs/b.md", "--fail", "docs/c.md"]].concat();
    let answers = || vec![Reply::json(DECIDERS), verdict("0.1"), verdict("0.9")];
    let server = MockServer::start(answers());

    let dir = narrow_repo("narrow-rubric", rules);
    fs::write(dir.join("docs/b.md"), "Bad.\n").expect("write document");
    let Some(calibrated) = calibrate(&dir, &server.origin(), &whole) else {
        return;
    };
    report(&calibrated, 0);
    let sent = server.requests().len();
    // A wikilink of a case needs the list, before anything is sent.
    fs::write(dir.join("docs/b.md"), "[[a]]\n").expect("write document");
    let err = failure(&calibrate(&dir, &server.origin(), &whole).expect("locked"));
    assert!(err.contains("cannot walk the lint root"), "{err}");
    assert_eq!(server.requests().len(), sent);

    // A registry rule whose index is no case plays no part, also under a diff base.
    let dir = narrow_repo("narrow-rubric-registry", &format!("{rules}{registry}"));
    for (file, text) in [("docs/b.md", "New.\n"), ("docs/c.md", "Newer.\n")] {
        fs::write(dir.join(file), text).expect("write document");
    }
    let server = MockServer::start(answers());
    let calibrated = calibrate(&dir, &server.origin(), &hunk).expect("locked");
    report(&calibrated, 0);
}

/// Runs `check --diff-base HEAD` with one more `flag`.
#[cfg(all(unix, feature = "semantic"))]
fn check_at_diff(dir: &Path, flag: &str) -> Output {
    doclint(dir, &["check", "--diff-base", "HEAD", flag])
}

#[test]
fn explain_lists_every_index_a_registry_rule_runs_on() {
    let dir = workdir("explain-registry-indexes");
    let config = "[[rules.registry]]\nid = 'sections'\nindex_glob = 'docs/*/index.md'\nsource_glob = '*.md'\n";
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    for section in ["docs/a", "docs/b"] {
        fs::create_dir_all(dir.join(section)).expect("create directory");
        fs::write(dir.join(section).join("index.md"), "").expect("write index");
    }
    let args = ["check", "--explain", "--list-files", "--format", "json"];
    let row = || {
        let explained: Value = serde_json::from_str(&stdout(&doclint(&dir, &args))).expect("JSON");
        let rows = explained["rules"].as_array().expect("rules");
        let row = rows.iter().find(|row| row["id"] == "sections");
        row.expect("row").clone()
    };
    assert_eq!(row()["files"], 2);
    assert_eq!(
        row()["paths"],
        serde_json::json!(["docs/a/index.md", "docs/b/index.md"])
    );
    // A glob that matches nothing fails the lint, but not a description of the run.
    fs::write(
        dir.join("doclint.toml"),
        config.replace("docs/*", "guides/*"),
    )
    .expect("write config");
    assert_eq!(row()["files"], 0);
    stdout(&doclint(&dir, &["check", "--list-files"]));
    let err = failure(&doclint(&dir, &["check"]));
    assert!(err.contains("(`sections`).index_glob"), "{err}");
}

#[test]
fn duplicate_heading_and_container_findings_are_reported_with_their_identities() {
    let dir = workdir("heading-identities");
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nduplicate_heading_slugs = 'error'\nadmonition_tab_files = ['a.md']",
    )
    .expect("config");
    fs::write(
        dir.join("a.md"),
        "## History\n## History\n## History\n!!! tip\n\n    [gone](#history-1)\n",
    )
    .expect("source");
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("report");
    for i in 0..2 {
        assert_eq!(
            json["findings"][i]["message"],
            "duplicate heading ID `history`, first used on line 1"
        );
    }
    let identities = ["heading:history", "heading:history", "link:#history-1"];
    for (i, identity) in identities.into_iter().enumerate() {
        assert_eq!(json["findings"][i]["identity"], identity);
    }
}

#[test]
fn removed_baseline_key_and_flag_are_rejected_as_unknown() {
    let dir = workdir("removed-baseline");
    fs::write(dir.join("a.md"), BROKEN_LINK).expect("write document");
    let flag = failure(&doclint(&dir, &["check", "--baseline", "accepted.txt"]));
    assert!(
        flag.contains("unexpected argument '--baseline' found"),
        "{flag}"
    );
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nbaseline = 'accepted.txt'\n",
    )
    .expect("write config");
    let key = failure(&doclint(&dir, &["check"]));
    assert!(key.contains("unknown field `baseline`"), "{key}");
}

#[test]
fn inspection_flags_reject_report_flags() {
    let dir = workdir("check-flag-conflicts");
    for conflict in [["--list-files", "--summary"], ["--explain", "--summary"]] {
        let rejected = failure(&doclint(&dir, &[&["check"][..], &conflict].concat()));
        assert!(
            rejected.contains("cannot be used with"),
            "{conflict:?}: {rejected}"
        );
    }
}

#[test]
fn inline_exceptions_are_counted_and_excuse_only_the_next_line() {
    let dir = workdir("check-inline-exceptions");
    let check = |extra: &[&str]| doclint(&dir, &[&["check"][..], extra].concat());
    let json = |extra: &[&str], code: i32| -> Value {
        let output = check(&[&["--format", "json"][..], extra].concat());
        serde_json::from_str(&report(&output, code)).expect("report JSON")
    };
    let exception = "<!-- doclint-disable-next-line LNK001 -- published by the release job -->\n";
    let excused = format!("{exception}[Changelog](CHANGELOG.md)\n");
    fs::write(dir.join("a.md"), &excused).expect("write document");
    let pass = "verdict: pass (1 file, 0 errors, 0 warnings, 1 excused)\n";
    assert_eq!(report(&check(&[]), 0), pass);
    assert_eq!(report(&check(&["--summary", "--deny-warnings"]), 0), pass);
    assert_eq!(
        json(&["--summary"], 0),
        serde_json::json!({ "verdict": "pass", "files": 1, "errors": 0, "warnings": 0, "excused": 1 })
    );

    // An exception that excuses nothing is a warning, and nothing is counted.
    fs::write(dir.join("a.md"), format!("{exception}Text.\n")).expect("edit document");
    assert_eq!(
        report(&check(&[]), 2),
        "warning[EXC001] a.md:1:1: exception for `LNK001` excuses nothing on line 2\n  \
         remedy: delete it, or move it to the line above the finding\n\n\
         verdict: warn (1 file, 0 errors, 1 warning)\n"
    );
    report(&check(&["--deny-warnings"]), 1);
    assert_eq!(json(&["--summary"], 2).get("excused"), None);

    // A second identical finding elsewhere in the document is still reported.
    let both = format!("{excused}\n[Changelog](CHANGELOG.md)\n");
    fs::write(dir.join("a.md"), &both).expect("edit document");
    let reported = json(&[], 1);
    assert_eq!(
        (&reported["errors"], &reported["excused"]),
        (&1.into(), &1.into())
    );
    assert_eq!(reported["findings"][0]["line"], 4);
}

#[test]
fn explain_names_the_unchanged_sources_of_a_changed_link_target() {
    let dir = workdir("explain-link-sources");
    let rule = |id: &str, target: &str| {
        format!(
            "[[rules.semantic]]\nid = '{id}'\nmode = 'linked_pair'\ntargets = ['{target}']\n\
             criteria = {{ true = 'DEFECT', false = 'CLEAN' }}\n"
        )
    };
    let config = rule("hit", "b.md") + &rule("miss", "c.md");
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    fs::write(dir.join("a.md"), "[b](b.md)\n").expect("write source");
    fs::write(dir.join("b.md"), "Limit 5.\n").expect("write target");
    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("b.md"), "Limit 9.\n").expect("edit target");

    let since = ["check", "--diff-base", "HEAD", "--list-files"];
    assert_eq!(stdout(&doclint(&dir, &since)), "b.md\n");
    let args = [&since[..], &["--explain", "--format", "json"]].concat();
    let explained: Value = serde_json::from_str(&stdout(&doclint(&dir, &args))).expect("JSON");
    let paths = |id: &str| {
        let rows = explained["rules"].as_array().expect("rules");
        let row = rows.iter().find(|row| row["id"] == id).expect("row");
        row["paths"].clone()
    };
    assert_eq!(paths("hit"), serde_json::json!(["a.md", "b.md"]));
    assert_eq!(paths("miss"), serde_json::json!(["b.md"]));
}

#[test]
fn a_rule_for_new_text_runs_only_with_a_diff_base() {
    let dir = workdir("check-new-text");
    let config = "[[rules.pattern]]\nid = 'strict'\npattern = '(?i)never'\nonly_new_text = true\n\
                  severity = 'warning'\nmessage = 'A new rule'\nremedy = 'Ask first.'\n";
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    fs::write(dir.join("a.md"), "Never push.\n").expect("write document");
    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("a.md"), "Never push. Never pull.\n").expect("write document");
    let since = ["check", "--diff-base", "HEAD"];

    assert_eq!(
        report(&doclint(&dir, &since), 2),
        "warning[strict] a.md:1:13: A new rule: \"Never pull.\"\n  matched: Never\n  remedy: Ask first.\n\n\
         verdict: warn (1 file, 0 errors, 1 warning)\n"
    );
    report(&doclint(&dir, &["check", "--deny-warnings"]), 0);
    let json = |args: &[&str]| -> Value {
        let output = doclint(&dir, &[args, &["--format", "json"]].concat());
        serde_json::from_str(&report(&output, 2)).expect("report JSON")
    };
    assert_eq!(
        json(&since)["findings"][0],
        serde_json::json!({
            "code": "strict",
            "severity": "warning",
            "file": "a.md",
            "line": 1,
            "col": 13,
            "message": "A new rule: \"Never pull.\"",
            "remedy": "Ask first.",
            "identity": "match:Never pull.",
            "matched": "Never",
        })
    );
    // An ordinary pattern finding already names its match and gets no such field.
    let ordinary = config.replace("only_new_text = true\n", "");
    fs::write(dir.join("ordinary.toml"), ordinary).expect("write config");
    let ordinary = json(&["check", "--config", "ordinary.toml"]);
    let findings = ordinary["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 2);
    assert!(findings.iter().all(|it| it.get("matched").is_none()));

    let explained = stdout(&doclint(&dir, &["check", "--explain"]));
    let row = explained.lines().find(|row| row.contains("strict"));
    let row = row.expect("rule row");
    assert!(row.contains("conditional (requires --diff-base)"), "{row}");
    assert!(row.ends_with("matches 1 file(s); not run without --diff-base"));
    let explained = stdout(&doclint(&dir, &[&since[..], &["--explain"]].concat()));
    let row = explained.lines().find(|row| row.contains("strict"));
    assert!(row.is_some_and(|row| row.ends_with("runs on 1 file(s)")));
}

#[test]
fn a_long_match_across_sentences_is_shortened_in_text_and_whole_in_json() {
    let dir = workdir("check-new-text-long");
    let config = "[[rules.pattern]]\nid = 'span'\npattern = 'begin.*finish'\n\
                  only_new_text = true\nmessage = 'Mine.'\nremedy = 'Fix.'\n";
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    fs::write(dir.join("a.md"), "Text.\n").expect("write document");
    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    let ends = format!("begin{}.", " one".repeat(20));
    let starts = format!("{}finish", "Two ".repeat(20));
    let first = format!("{}{ends}", "word ".repeat(52));
    let second = format!("{starts}{}.", " tail".repeat(50));
    fs::write(dir.join("a.md"), format!("{first} {second}\n")).expect("write document");

    let since = ["check", "--diff-base", "HEAD"];
    let quotes = [
        format!("Mine: \"…{}\"", &first[first.len() - 200..]),
        format!("Mine: \"{}…\"", &second[..200]),
    ];
    assert_eq!(
        report(&doclint(&dir, &since), 1),
        format!(
            "error[span] a.md:1:261: {}\n  matched: {}…\n  remedy: Fix.\n\n\
             error[span] a.md:1:{}: {}\n  matched: {}…\n  remedy: Fix.\n\n\
             verdict: fail (1 file, 2 errors, 0 warnings)\n",
            quotes[0],
            &ends[..60],
            first.len() + 2,
            quotes[1],
            &starts[..60],
        )
    );
    let output = doclint(&dir, &[&since[..], &["--format", "json"]].concat());
    let json: Value = serde_json::from_str(&report(&output, 1)).expect("report JSON");
    for (finding, (quote, matched)) in [(&quotes[0], ends), (&quotes[1], starts)]
        .into_iter()
        .enumerate()
        .map(|(at, expected)| (&json["findings"][at], expected))
    {
        assert_eq!(finding["message"], *quote);
        assert_eq!(finding["matched"], matched);
    }
}

#[test]
fn config_flag_reads_an_alternate_config_without_moving_the_lint_root() {
    // The working directory, the lint root, and the config live in three places.
    let dir = workdir("config-flag-check");
    for sub in ["cwd", "root", "configs"] {
        fs::create_dir(dir.join(sub)).expect("create directory");
    }
    let cwd = dir.join("cwd");
    fs::write(dir.join("root/a.md"), "TODO later.\n").expect("write document");
    let rule = "[[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\n";
    fs::write(dir.join("configs/alt.toml"), rule).expect("write config");
    let check = |extra: &[&str]| doclint(&cwd, &[&["check", "../root"][..], extra].concat());
    let alt = ["--config", "../configs/alt.toml"];

    // A broken default config does not matter once another file is named; lint and
    // inspection both use the alternate rules on the unchanged root.
    fs::write(dir.join("root/doclint.toml"), "[settings\n").expect("write config");
    assert!(failure(&check(&[])).contains("TOML parse error at line 1"));
    let linted = report(&check(&alt), 1);
    assert!(
        linted.starts_with("error[no-todo] a.md:1:1: ")
            && linted.ends_with("verdict: fail (1 file, 1 error, 0 warnings)\n"),
        "{linted}"
    );
    assert_eq!(
        stdout(&check(&[&alt[..], &["--list-files"]].concat())),
        "a.md\n"
    );
    let explained = stdout(&check(&[&alt[..], &["--explain"]].concat()));
    assert!(explained.contains("  no-todo  on  "), "{explained}");

    // Reversed: a valid default never stands in for a broken or missing explicit file.
    fs::write(dir.join("root/doclint.toml"), "").expect("write config");
    fs::write(dir.join("configs/broken.toml"), "[settings\n").expect("write config");
    assert_eq!(
        report(&check(&[]), 0),
        "verdict: pass (1 file, 0 errors, 0 warnings)\n"
    );
    let broken = failure(&check(&["--config", "../configs/broken.toml"]));
    assert!(broken.contains("TOML parse error at line 1"), "{broken}");
    for inspect in [&[][..], &["--list-files"], &["--explain"]] {
        let missing = [&["--config", "../configs/missing.toml"][..], inspect].concat();
        let err = failure(&check(&missing));
        assert!(
            err.contains("cannot read config `../configs/missing.toml`"),
            "{err}"
        );
    }
}

#[test]
fn check_lists_and_explains_without_linting() {
    let dir = workdir("check-explain");
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'legal'\nfiles = ['legal/**']\nscope = 'frozen'\n\n\
         [[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\n\n\
         [[rules.path_refs]]\nid = 'paths'\n\n\
         [[rules.path_refs]]\nid = 'exempt'\nignore_paths = ['ops/**']\n",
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
        "  STR003   off (opt-in; add it to select)                        runs on 0 file(s)",
        "  LNK001   on                                                    runs on 2 file(s)",
        "  FMT001   on                                                    runs on 2 file(s)",
        "  FMT002   off (no kind declares frontmatter field constraints)  runs on 0 file(s)",
        "  KND001   off (no kind declares `required_headings`)            runs on 0 file(s)",
        "  FRZ001   conditional (kinds: legal)                            not run without --diff-base",
        "  no-todo  on                                                    runs on 2 file(s)",
        "  paths    on                                                    runs on 2 file(s)",
        "  exempt   on                                                    runs on 2 file(s); a check counts what `ignore_paths` hides",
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
    let mut rules = explained["rules"].as_array().expect("rules").iter();
    let frozen = rules.find(|rule| rule["id"] == "FRZ001").expect("FRZ001");
    assert_eq!(frozen["execution"], "needs_diff_base");
}

#[test]
fn unused_config_is_reported_with_its_own_exit_status() {
    let dir = workdir("unused-config");
    let rule = "[[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\nfiles = ";
    fs::write(
        dir.join("doclint.toml"),
        format!("{rule}['*.md', 'doc/*.md']\n"),
    )
    .expect("write config");
    fs::write(dir.join("notes.md"), BROKEN_LINK).expect("write document");

    let check = ["check", "--unused-config"];
    assert_eq!(
        report(&doclint(&dir, &check), 2),
        "rules.pattern.files (no-todo): `doc/*.md`: matches no linted document\n  \
         remedy: correct the glob, or remove it; `dir/**` covers a directory, `dir` does not\n\
         unused config: 1 entry (1 file)\n"
    );
    let json = report(
        &doclint(&dir, &[&check[..], &["--format", "json"]].concat()),
        2,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&json).expect("JSON"),
        serde_json::json!({"targets": 1, "unused": [{
            "key": "rules.pattern.files",
            "name": "no-todo",
            "value": "doc/*.md",
            "reason": "matches no linted document",
            "remedy": "correct the glob, or remove it; `dir/**` covers a directory, `dir` does not",
        }]})
    );

    for (extra, needle) in [
        (&["--file", "notes.md"][..], "`--file` cannot be combined"),
        (&["--diff-base", "HEAD"], "`--diff-base` cannot be combined"),
        (&["--list-files"], "cannot be used with"),
        (&["--explain"], "cannot be used with"),
        (&["--summary"], "cannot be used with"),
        (&["--deny-warnings"], "cannot be used with"),
        #[cfg(feature = "semantic")]
        (&["--semantic"], "`--semantic` cannot be combined"),
        #[cfg(feature = "semantic")]
        (&["--model", "local/free"], "`--model` cannot be combined"),
        #[cfg(feature = "semantic")]
        (&["--max-cost", "1"], "`--max-cost` cannot be combined"),
        #[cfg(feature = "semantic")]
        (
            &["--endpoint", "http://localhost"],
            "`--endpoint` cannot be combined",
        ),
    ] {
        let err = failure(&doclint(&dir, &[&check[..], extra].concat()));
        assert!(err.contains(needle), "{extra:?}: {err}");
    }

    fs::write(dir.join("doclint.toml"), format!("{rule}['*.md']\n")).expect("write config");
    assert_eq!(
        stdout(&doclint(&dir, &check)),
        "unused config: 0 entries (1 file)\n"
    );
    fs::remove_file(dir.join("notes.md")).expect("remove document");
    assert!(failure(&doclint(&dir, &check)).contains("nothing to lint"));
}

#[test]
fn unused_config_checks_the_documents_to_judge_ignored_rules() {
    let dir = workdir("unused-ignored-rules");
    fs::write(
        dir.join("doclint.toml"),
        "[settings]\nignore_rules = ['LNK001', 'LNK003']\n",
    )
    .expect("write config");
    fs::write(dir.join("notes.md"), BROKEN_LINK).expect("write document");

    let check = ["check", "--unused-config"];
    let json = [&check[..], &["--format", "json"]].concat();
    let remedy = "remove it together with every other `ignore_rules` entry listed as unused, \
                  so that the rules check new text, or keep it if they are off on purpose";
    assert_eq!(
        report(&doclint(&dir, &check), 2),
        format!(
            "settings.ignore_rules: `LNK003`: the rules it turns off would report nothing\n  \
             remedy: {remedy}\nunused config: 1 entry (1 file)\n"
        )
    );
    assert_eq!(
        serde_json::from_str::<Value>(&report(&doclint(&dir, &json), 2)).expect("JSON"),
        serde_json::json!({"targets": 1, "unused": [{
            "key": "settings.ignore_rules",
            "value": "LNK003",
            "reason": "the rules it turns off would report nothing",
            "remedy": remedy,
        }]})
    );

    // A document that cannot be read leaves the entries unjudged and fails nothing.
    fs::write(dir.join("binary.md"), b"\xff\xfe").expect("write invalid document");
    let text = stdout(&doclint(&dir, &check));
    let prefix = "settings.ignore_rules: `LNK001`: not checked: the check without it failed: ";
    assert!(
        text.starts_with(prefix) && text.contains("binary.md"),
        "{text}"
    );
    assert!(
        text.ends_with("\nunused config: 0 entries (2 files)\n"),
        "{text}"
    );
    let json: Value = serde_json::from_str(&stdout(&doclint(&dir, &json))).expect("JSON");
    assert_eq!(json["unused"], serde_json::json!([]));
    assert_eq!(json["unchecked"].as_array().map(Vec::len), Some(2));
}

#[test]
fn explain_and_rules_report_kind_configured_applicability() {
    let dir = workdir("explain-kind-applicability");
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'guide'\nfiles = ['guides/**']\nrequired_headings = ['Overview']\n\n\
         [[kinds]]\nname = 'reference'\nfiles = ['ref/**']\n",
    )
    .expect("write config");
    for file in [
        "guides/a.md",
        "guides/b.md",
        "guides/c.md",
        "ref/1.md",
        "ref/2.md",
        "ref/3.md",
        "ref/4.md",
        "README.md",
        "notes.md",
    ] {
        if let Some(parent) = dir.join(file).parent() {
            fs::create_dir_all(parent).expect("create directory");
        }
        fs::write(dir.join(file), "## Overview\n").expect("write document");
    }

    let rules_json: Value =
        serde_json::from_str(&stdout(&doclint(&dir, &["rules", "--format", "json"])))
            .expect("rules JSON");
    let rules_row = |id: &str| {
        rules_json
            .as_array()
            .expect("rules array")
            .iter()
            .find(|row| row["id"] == id)
            .expect("rule row")
    };
    assert_eq!(rules_row("FMT001")["state"], "on");
    assert_eq!(rules_row("KND001")["state"], "conditional");
    assert_eq!(rules_row("KND001")["detail"], "kinds: guide");
    assert_eq!(rules_row("KND002")["state"], "off");
    assert_eq!(
        rules_row("KND002")["reason"],
        "no kind declares `required_phrases`"
    );
    for code in ["FMT002", "FMT003", "FMT004", "FMT005"] {
        assert_eq!(rules_row(code)["state"], "off", "{code}");
    }

    let explained_text = stdout(&doclint(&dir, &["check", "--explain"]));
    for line in [
        "  FMT001  on                                                    runs on 9 file(s)",
        "  FMT002  off (no kind declares frontmatter field constraints)  runs on 0 file(s)",
        "  FMT003  off (no kind sets `allow_unknown = false`)            runs on 0 file(s)",
        "  FMT004  off (no kind declares aliases or deprecated fields)   runs on 0 file(s)",
        "  FMT005  off (no kind configures filename or date checks)      runs on 0 file(s)",
        "  KND001  conditional (kinds: guide)                            runs on 3 file(s)",
        "  KND002  off (no kind declares `required_phrases`)             runs on 0 file(s)",
    ] {
        assert!(
            explained_text.lines().any(|row| row == line),
            "missing `{line}` in:\n{explained_text}"
        );
    }

    let explained_json: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["check", "--explain", "--list-files", "--format", "json"],
    )))
    .expect("explain JSON");
    let explain_row = |id: &str| {
        explained_json["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .find(|row| row["id"] == id)
            .expect("rule row")
    };
    assert_eq!(explain_row("FMT001")["files"], 9);
    assert_eq!(explain_row("KND001")["files"], 3);
    assert_eq!(
        explain_row("KND001")["paths"],
        serde_json::json!(["guides/a.md", "guides/b.md", "guides/c.md"])
    );
    for code in ["FMT002", "FMT003", "FMT004", "FMT005", "KND002"] {
        assert_eq!(explain_row(code)["files"], 0, "{code}");
    }

    // Diagnostic behavior is unchanged: `FMT001` still flags malformed YAML on unclassified
    // documents and `KND001` flags missing required headings on matching kinds only.
    fs::write(dir.join("notes.md"), "---\nstatus: [unclosed\n---\n").expect("write bad yaml");
    fs::write(dir.join("guides/a.md"), "## Other\n").expect("write missing heading");
    let check_out = report(&doclint(&dir, &["check"]), 1);
    assert!(check_out.contains("error[FMT001] notes.md:"), "{check_out}");
    assert!(
        check_out.contains("error[KND001] guides/a.md:"),
        "{check_out}"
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
         verdict: fail (4 files, 2 errors, 2 warnings, 1 semantic rule skipped)\n"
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
        narrowed
            .ends_with("verdict: fail (2 files, 1 error, 2 warnings, 1 semantic rule skipped)\n"),
        "{narrowed}"
    );
    let explained = stdout(&doclint(
        &dir,
        &[&["check", "--explain"][..], &scoped].concat(),
    ));
    for line in [
        "  no-todo  conditional (live docs except kinds: drafts)          runs on 1 file(s)",
        "  index    conditional (index: README.md)                        runs on 0 file(s)",
        "  tone     conditional (requires --semantic)                     matches 2 file(s); not run without --semantic",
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
}

#[test]
fn a_field_severity_decides_the_verdict_and_filename_dates_have_their_own_identity() {
    let dir = workdir("field-severity");
    fs::write(
        dir.join("doclint.toml"),
        "[[kinds]]\nname = 'log'\nfiles = ['log/**']\n\n\
         [kinds.frontmatter]\ndir_date_matches = 'date'\nfilename_date_matches = 'date'\n\
         conditionals = [{ field = 'status', equals = ['done'], require = ['closed'] }]\n\n\
         [kinds.frontmatter.fields.date]\nrequired = true\ntype = 'date'\naliases = ['when']\n\
         severity = 'warning'\n\n\
         [kinds.frontmatter.fields.closed]\nseverity = 'warning'\n\n\
         [kinds.frontmatter.fields.status]\nrequired = true\nenum = ['open', 'done']\n\n\
         [kinds.frontmatter.fields.owner]\ndeprecated = true\nseverity = 'error'\n",
    )
    .expect("write config");
    let dated = "log/2024-03-01-x/2024-03-02-a.md";
    fs::create_dir_all(dir.join("log/2024-03-01-x")).expect("create directory");
    let write = |file: &str, frontmatter: &str| {
        fs::write(dir.join(file), format!("---\n{frontmatter}---\n")).expect("write document");
    };
    write(dated, "status: done\nwhen: 2024-03-02\nowner: ann\n");
    write("log/2024-03-01-x/2024-03-01-b.md", "status: closed\n");

    // A field's severity replaces the default of every rule that reports on it, in both
    // directions; a field without one keeps the defaults, and so does `doclint rules`.
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 1))
            .expect("report JSON");
    let found: Vec<(&str, &str, &str)> = json["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|finding| {
            let text = |key: &str| finding[key].as_str().expect("string");
            (text("code"), text("identity"), text("severity"))
        })
        .collect();
    assert_eq!(
        found,
        [
            ("FMT002", "frontmatter:date", "warning"),
            ("FMT002", "frontmatter:status", "error"),
            ("FMT002", "frontmatter:closed", "warning"),
            ("FMT004", "frontmatter:when", "warning"),
            ("FMT005", "frontmatter:date", "warning"),
            ("FMT004", "frontmatter:owner", "error"),
        ]
    );
    let rules = stdout(&doclint(&dir, &["rules"]));
    let listed = |code: &str, severity: &str| {
        let row = format!("{code}  tier1  {severity}");
        assert!(rules.lines().any(|line| line.starts_with(&row)), "{rules}");
    };
    listed("FMT002", "error");
    listed("FMT004", "warning");
    listed("FMT005", "error");

    // Warnings alone exit 2, or 1 under `--deny-warnings`.
    write(dated, "status: done\nwhen: 2024-03-02\n");
    write("log/2024-03-01-x/2024-03-01-b.md", "status: open\n");
    let warned = report(&doclint(&dir, &["check"]), 2);
    assert!(
        warned.ends_with("verdict: warn (2 files, 0 errors, 4 warnings)\n"),
        "{warned}"
    );
    assert_eq!(
        doclint(&dir, &["check", "--deny-warnings"]).status.code(),
        Some(1)
    );

    // The directory and the file name mismatch of one field are two findings.
    write(dated, "status: done\nwhen: 2024-03-03\n");
    let json: Value =
        serde_json::from_str(&report(&doclint(&dir, &["check", "--format", "json"]), 2))
            .expect("report JSON");
    let mismatches: Vec<_> = json["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["code"] == "FMT005" && finding["file"] == dated)
        .map(|finding| (&finding["identity"], &finding["remedy"]))
        .collect();
    assert_eq!(
        mismatches,
        [
            (&"frontmatter:date".into(), &"set `when: 2024-03-01`".into()),
            (
                &"filename_date:date".into(),
                &"set `when: 2024-03-02`".into()
            ),
        ]
    );

    fs::remove_dir_all(dir.join("log")).expect("remove seeded documents");
    fs::create_dir_all(dir.join("log/2024-03-01-x")).expect("create directory");
    write(
        "log/2024-03-01-x/2024-03-01-a.md",
        "status: done\ndate: 2024-03-01\nclosed: 2024-03-04\n",
    );
    assert_eq!(
        report(&doclint(&dir, &["check"]), 0),
        "verdict: pass (1 file, 0 errors, 0 warnings)\n"
    );
}

#[test]
fn a_rule_description_summarizes_a_rule_without_replacing_finding_details() {
    let dir = workdir("rule-description");
    fs::write(
        dir.join("doclint.toml"),
        "[[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\ndescription = 'No unfinished work'\n\
         message = 'Unfinished work belongs in an issue'\nremedy = 'Move the TODO to an issue'\n\n\
         [[rules.pattern]]\nid = 'legacy'\npattern = 'FIXME'\nmessage = 'One text for both'\n\n\
         [[rules.registry]]\nid = 'index'\ndescription = 'Every guide is listed in the README'\n\
         index = 'README.md'\nsource_glob = 'docs/*.md'\n\n\
         [[rules.facts]]\nid = 'dated'\ndate_order = ['created', 'updated']\n\n\
         [[rules.facts]]\nid = 'hub'\nfiles = ['README.md']\nallow_links_to = ['docs/*.md']\n",
    )
    .expect("write config");
    fs::create_dir(dir.join("docs")).expect("create directory");
    fs::write(dir.join("docs/a.md"), "Fine.\n").expect("write document");
    fs::write(dir.join("README.md"), "TODO list.\n").expect("write document");

    // `rules` and `--explain` show the description, else the message, else a summary
    // generated from the rule's keys.
    let summaries = [
        ("no-todo", "No unfinished work"),
        ("legacy", "One text for both"),
        ("index", "Every guide is listed in the README"),
        ("dated", "Order dates `created` ≤ `updated`"),
        ("hub", "Allow links only to `docs/*.md`"),
    ];
    let text = stdout(&doclint(&dir, &["rules"]));
    let rules: Value =
        serde_json::from_str(&stdout(&doclint(&dir, &["rules", "--format", "json"])))
            .expect("rules JSON");
    let explained: Value = serde_json::from_str(&stdout(&doclint(
        &dir,
        &["check", "--explain", "--format", "json"],
    )))
    .expect("explain JSON");
    for (id, summary) in summaries {
        let listed = |line: &str| line.starts_with(id) && line.ends_with(&format!("  {summary}"));
        assert!(text.lines().any(listed), "missing `{id}` in:\n{text}");
        for rows in [&rules, &explained["rules"]] {
            let rows = rows.as_array().expect("rule rows");
            let row = rows.iter().find(|row| row["id"] == id).expect("rule row");
            assert_eq!(row["summary"], summary, "{id}");
        }
    }

    // A description never reaches a finding: without `message` the registry still names
    // the missing file and how to fix it, and `message` and `remedy` still override.
    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        "error[index] README.md: `docs/a.md` matches `docs/*.md` but this index does not link to it\n  \
         remedy: add a link to `docs/a.md`, or remove the file\n\n\
         error[no-todo] README.md:1:1: Unfinished work belongs in an issue\n  \
         remedy: Move the TODO to an issue\n\n\
         verdict: fail (2 files, 2 errors, 0 warnings)\n"
    );
    fs::write(dir.join("README.md"), "[a](docs/a.md)\n").expect("repair document");
    assert_eq!(
        report(&doclint(&dir, &["check"]), 0),
        "verdict: pass (2 files, 0 errors, 0 warnings)\n"
    );

    // A generated summary describes the rule; its findings name the offending link.
    fs::write(
        dir.join("README.md"),
        "[a](docs/a.md) [config](doclint.toml)\n",
    )
    .expect("edit document");
    assert_eq!(
        report(&doclint(&dir, &["check"]), 1),
        "error[hub] README.md:1:16: links to `doclint.toml`, which is outside the allowed `docs/*.md`\n  \
         remedy: remove the link, or link to a file matching `docs/*.md`\n\n\
         verdict: fail (2 files, 1 error, 0 warnings)\n"
    );
}

const TONE_RULE: &str = "[[rules.semantic]]\nid = 'tone'\n\
     criteria = { true = 'The tone is hostile.', false = 'The tone is neutral.' }\n\n\
     [[rules.semantic]]\nid = 'churn'\nmode = 'diff'\n\
     criteria = { true = 'The change is noise.', false = 'The change is meaningful.' }\n";

#[test]
fn an_ordinary_check_counts_the_semantic_rules_the_flag_alone_would_run() {
    let dir = workdir("skipped-semantic");
    let rule = |id: &str, keys: &str| {
        format!(
            "[[rules.semantic]]\nid = '{id}'\n{keys}\n\
             criteria = {{ true = 'DEFECT', false = 'CLEAN' }}\n"
        )
    };
    let config = [
        "[settings]\nignore_rules = ['off']\n\
         [[kinds]]\nname = 'legal'\nfiles = ['legal/**']\nscope = 'frozen'\n"
            .to_owned(),
        rule("tone", "files = ['guides/**']"),
        rule(
            "pairs",
            "files = ['a.md']\nmode = 'linked_pair'\ntargets = ['guides/**']",
        ),
        rule("churn", "mode = 'diff'"),
        rule("off", ""),
        rule("frozen", "files = ['legal/**']"),
    ];
    fs::write(dir.join("doclint.toml"), config.concat()).expect("write config");
    for folder in ["guides", "legal"] {
        fs::create_dir(dir.join(folder)).expect("create directory");
    }
    fs::write(dir.join("a.md"), "[b](guides/b.md)\n").expect("write document");
    fs::write(dir.join("guides/b.md"), "Limit 5.\n").expect("write document");
    fs::write(dir.join("c.md"), "Text.\n").expect("write document");
    fs::write(dir.join("legal/terms.md"), "Terms.\n").expect("write document");

    let check = |extra: &[&str]| report(&doclint(&dir, &[&["check"][..], extra].concat()), 0);
    let clean = |files: &str, skipped: &str| {
        format!("verdict: pass ({files}, 0 errors, 0 warnings{skipped})\n")
    };
    // `tone` and `pairs`: the other rules need a diff base, are off, or have no live document.
    let two = clean("4 files", ", 2 semantic rules skipped");
    assert_eq!(check(&[]), two);
    assert_eq!(check(&["--summary", "--deny-warnings"]), two);
    let one = clean("1 file", ", 1 semantic rule skipped");
    assert_eq!(check(&["--file", "a.md"]), one);
    assert_eq!(check(&["--file", "c.md"]), clean("1 file", ""));
    let json: Value =
        serde_json::from_str(&check(&["--format", "json", "--summary"])).expect("report JSON");
    assert_eq!(
        json,
        serde_json::json!({
            "verdict": "pass", "files": 4, "errors": 0, "warnings": 0, "skipped_semantic_rules": 2,
        })
    );

    let explained = check(&["--explain"]);
    let row = explained.lines().find(|row| row.contains("  churn "));
    assert!(
        row.is_some_and(
            |row| row.ends_with("matches 3 file(s); not run without --semantic and --diff-base")
        ),
        "{explained}"
    );
    let explained: Value =
        serde_json::from_str(&check(&["--explain", "--format", "json"])).expect("explain JSON");
    let rows = explained["rules"].as_array().expect("rules");
    let row = rows.iter().find(|row| row["id"] == "churn").expect("row");
    assert_eq!(row["execution"], "not_executed");

    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    let since = ["--diff-base", "HEAD"];
    assert_eq!(check(&since), clean("0 files", ""));
    fs::write(dir.join("c.md"), "New text.\n").expect("edit document");
    assert_eq!(check(&since), one);
    // A changed link target also brings in the rule of the unchanged document linking to it.
    fs::write(dir.join("guides/b.md"), "Limit 9.\n").expect("edit document");
    assert_eq!(
        check(&since),
        clean("2 files", ", 3 semantic rules skipped")
    );
}

#[cfg(feature = "semantic")]
#[test]
fn an_ordinary_check_with_semantic_rules_stays_offline() {
    let dir = semantic_dir("semantic-offline", TONE_RULE);
    let (listener, origin) = listener();
    let env = [
        ("OPENROUTER_API_KEY", "sk-or-v1-SECRET"),
        ("ALL_PROXY", &origin),
        ("HTTPS_PROXY", &origin),
        // An inherited bypass would hide a request from the listener.
        ("NO_PROXY", ""),
        ("no_proxy", ""),
    ];
    assert_eq!(
        report(&doclint_env(&dir, &["check"], &env), 0),
        "verdict: pass (2 files, 0 errors, 0 warnings, 1 semantic rule skipped)\n"
    );
    assert_untouched(&listener);
    assert!(!dir.join(".doclint").exists());
}

#[cfg(not(feature = "semantic"))]
#[test]
fn unavailable_commands_and_flags_are_hidden_and_rejected_before_io() {
    let dir = workdir("no-semantic");
    fs::write(dir.join("doclint.toml"), "[broken").expect("write invalid config");
    let commands = stdout(&doclint(&dir, &["--help"]));
    for command in ["lint-rubric", "models", "auth"] {
        assert!(!commands.contains(command), "{commands}");
    }
    let help = stdout(&doclint(&dir, &["check", "--help"]));
    for flag in ["--semantic", "--model", "--max-cost", "--endpoint"] {
        assert!(!help.contains(flag), "{help}");
    }

    for args in [
        &["check", "--semantic"][..],
        &["check", "--explain", "--semantic"],
        &["check", "--model", "SECRET"],
        &["check", "--max-cost=SECRET"],
        &["check", "--endpoint=SECRET"],
        &["lint-rubric"],
        &["lint-rubric", "--endpoint=SECRET"],
        &["models", "--format=SECRET"],
        &["auth"],
        &["auth", "login", "--help", "SECRET"],
        &["help", "lint-rubric"],
        &["help", "models"],
        &["help", "auth"],
        &["models", "--", "--format", "json"],
    ] {
        let error = failure(&doclint(&dir, args));
        assert_eq!(
            error,
            "doclint: error: Tier 3 is unavailable in this build. Rebuild doclint with `--features semantic`.\n",
            "{args:?}"
        );
    }
    for args in [
        &["check", "--endpoint=SECRET", "--format=json"][..],
        &["lint-rubric", "--endpoint=SECRET", "--format", "json"],
        &["models", "--format", "json"],
        &["auth", "status", "--format=json"],
    ] {
        let error = json_failure(&doclint(&dir, args));
        assert!(
            error.contains("Tier 3 is unavailable"),
            "{args:?} → {error}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let output = Command::new(env!("CARGO_BIN_EXE_doclint"))
            .current_dir(&dir)
            .arg("auth")
            .arg(std::ffi::OsStr::from_bytes(b"--SECRET\xff"))
            .output()
            .expect("run auth with a non-UTF-8 argument");
        assert_eq!(failure(&output), failure(&doclint(&dir, &["auth"])));
    }
    assert!(!dir.join(".doclint").exists());

    // A config that enables the rules is refused, not checked without them.
    let config = "[settings.semantic]\nenabled = true\nmodel = 'acme/judge'\nmax_cost = '1'\n\n";
    fs::write(dir.join("doclint.toml"), config.to_owned() + TONE_RULE).expect("write config");
    fs::write(dir.join("a.md"), "Fine.\n").expect("write document");
    let error = failure(&doclint(&dir, &["check"]));
    assert!(
        error.contains("Tier 3 is unavailable") && error.contains("`--no-semantic`"),
        "{error}"
    );
    assert_eq!(
        stdout(&doclint(&dir, &["check", "--no-semantic"])),
        "verdict: pass (1 file, 0 errors, 0 warnings, 1 semantic rule skipped)\n"
    );
    let explained = stdout(&doclint(&dir, &["check", "--explain"]));
    assert!(
        explained.contains("matches 1 file(s); not run by a build without Tier 3"),
        "{explained}"
    );
    let rules = stdout(&doclint(&dir, &["rules"]));
    for condition in [
        "conditional (requires a build with Tier 3) ",
        "conditional (requires a build with Tier 3 and --diff-base) ",
    ] {
        assert!(rules.contains(condition), "{rules}");
    }
    fs::remove_file(dir.join("a.md")).expect("remove document");

    let path = dir.join("--semantic");
    fs::create_dir(&path).expect("create root named like a flag");
    fs::write(path.join("a.md"), "Fine.\n").expect("write document");
    assert_eq!(
        stdout(&doclint(&dir, &["check", "--", "--semantic"])),
        "verdict: pass (1 file, 0 errors, 0 warnings)\n"
    );
}

#[cfg(feature = "semantic")]
const MODELS_ORIGIN: &str = "DOCLINT_MODELS_ORIGIN";

/// Loopback listener that never blocks, with its `http://` origin.
#[cfg(feature = "semantic")]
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
#[cfg(feature = "semantic")]
fn assert_untouched(listener: &TcpListener) {
    let attempt = listener.accept().map(|_| ());
    assert_eq!(
        attempt.map_err(|err| err.kind()),
        Err(ErrorKind::WouldBlock)
    );
}

#[cfg(feature = "semantic")]
const CATALOG: &str = r#"{"data":[
    {"id":"typesafe/jev-1.13","context_length":32768,
     "architecture":{"output_modalities":["decisions"]},"endpoints":["/api/v1/decisions"],
     "pricing":{"prompt":"0.000000042","completion":"0.000000002","request":"0.0001"}},
    {"id":"nace-ai/drex-max","context_length":0,
     "architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0.000001","input_cache_write":"0.00000125"}},
    {"id":"cloudflare/clairic","architecture":{"output_modalities":["decisions"]},
     "endpoints":["/api/alpha/extractions"],"pricing":{"prompt":"0","completion":"0"}}
]}"#;

#[cfg(feature = "semantic")]
#[test]
fn models_lists_the_catalog_without_credentials_proxies_or_side_effects() {
    let dir = workdir("models");
    let server = MockServer::start(vec![Reply::json(CATALOG), Reply::json(CATALOG)]);
    let origin = server.origin();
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

    let requests = server.requests();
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

#[cfg(feature = "semantic")]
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

    let replies = vec![
        Reply::status(503, "upstream SECRETSENTINEL"),
        Reply::json("{}"),
    ];
    let server = MockServer::start(replies);
    let origin = server.origin();
    let env = [(MODELS_ORIGIN, origin.as_str())];
    assert_eq!(
        failure(&doclint_env(&dir, &["models"], &env)),
        "doclint: error: cannot read the model catalog: the server answered HTTP 503; upstream \
         server error; try again later\n"
    );
    assert_eq!(
        json_failure(&doclint_env(&dir, &["models", "--format", "json"], &env)),
        "doclint: error: cannot read the model catalog: the response is not a valid payload; \
         check that the endpoint serves this API\n"
    );
    assert_eq!(server.requests().len(), 2);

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

#[cfg(feature = "semantic")]
#[test]
fn models_and_lint_rubric_read_an_alternate_config_before_any_request() {
    let dir = workdir("config-flag-tier3");
    for sub in ["cwd", "root", "configs"] {
        fs::create_dir(dir.join(sub)).expect("create directory");
    }
    let cwd = dir.join("cwd");
    fs::write(dir.join("root/bad.md"), "Shut up.\n").expect("write document");
    fs::write(dir.join("root/good.md"), "Welcome.\n").expect("write document");
    fs::write(dir.join("configs/alt.toml"), TONE_RULE).expect("write config");
    fs::write(dir.join("configs/broken.toml"), "[settings\n").expect("write config");
    let alt = ["--config", "../configs/alt.toml"];
    let server = MockServer::start(vec![
        Reply::json(CATALOG),
        Reply::json(DECIDERS),
        verdict("0.9"),
        verdict("0.1"),
    ]);
    let origin = server.origin();

    // `models` validates the named file instead of a broken `./doclint.toml`.
    fs::write(cwd.join("doclint.toml"), "[settings\n").expect("write config");
    let env = [(MODELS_ORIGIN, origin.as_str())];
    assert!(failure(&doclint_env(&cwd, &["models"], &env)).contains("TOML parse error"));
    let listed = stdout(&doclint_env(&cwd, &[&["models"][..], &alt].concat(), &env));
    assert!(listed.starts_with("nace-ai/drex-max "), "{listed}");
    assert_eq!(server.requests().len(), 1);

    // `lint-rubric` calibrates a rule that only the alternate config declares, on the
    // unchanged lint root.
    let rubric = |extra: &[&str], endpoint: &str| {
        let cases = ["lint-rubric", "../root", "--rule", "tone"];
        let labels = ["--pass", "good.md", "--fail", "bad.md"];
        let model = ["--model", "local/free", "--endpoint", endpoint];
        doclint(&cwd, &[&cases[..], &labels[..], &model[..], extra].concat())
    };
    let calibrated = stdout(&rubric(&alt, &origin));
    assert!(
        calibrated
            .ends_with("verdict: pass (rule `tone`: 2 matched, 0 mismatched, 0 unfinished)\n"),
        "{calibrated}"
    );
    assert_eq!(server.requests().len(), 4);
    assert!(dir.join("root/.doclint/cache/decisions.jsonl").is_file());

    // The default config, a broken file, and a missing file all fail before a request.
    let (idle, idle_origin) = listener();
    let unknown = failure(&rubric(&[], &idle_origin));
    assert!(unknown.contains("no rule has the ID `tone`"), "{unknown}");
    for (config, needle) in [
        ("../configs/broken.toml", "TOML parse error at line 1"),
        (
            "../configs/missing.toml",
            "cannot read config `../configs/missing.toml`",
        ),
    ] {
        let explicit = ["--config", config];
        let err = failure(&rubric(&explicit, &idle_origin));
        assert!(err.contains(needle), "{err}");
        let env = [(MODELS_ORIGIN, idle_origin.as_str())];
        let args = [&["models"][..], &explicit].concat();
        let err = failure(&doclint_env(&cwd, &args, &env));
        assert!(err.contains(needle), "{err}");
    }
    assert_untouched(&idle);
}

/// A free model without a context length, and a per-token model whose 1000-token window
/// bounds one request at 1000 × 0.000001 + 1000 × 0.000002 + 0.0001 = 0.0031 USD.
#[cfg(feature = "semantic")]
const DECIDERS: &str = r#"{"data":[
    {"id":"local/free","architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0","completion":"0"}},
    {"id":"local/paid","context_length":1000,"architecture":{"output_modalities":["decisions"]},
     "pricing":{"prompt":"0.000001","completion":"0.000002","request":"0.0001"}}
]}"#;

/// A decision with this defect probability, metering 10 input tokens and 1 output token.
#[cfg(feature = "semantic")]
fn verdict(noul: &str) -> Reply {
    Reply::json(&format!(
        r#"{{"answers":{{"defect":{{"type":"noul","noul":{noul}}}}},"usage":{{"input_tokens":10,"output_tokens":1}}}}"#
    ))
}

#[cfg(feature = "semantic")]
const FREE_COST: &str = "settled 0 USD of --max-cost 0 USD (catalog 0 USD; ";

/// A lint root with a hostile and a friendly document under `config`.
#[cfg(feature = "semantic")]
fn semantic_dir(name: &str, config: &str) -> PathBuf {
    let dir = workdir(name);
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    fs::write(dir.join("bad.md"), "Shut up.\n").expect("write document");
    fs::write(dir.join("good.md"), "Welcome.\n").expect("write document");
    dir
}

#[cfg(feature = "semantic")]
#[test]
fn a_defective_pair_names_its_sections_or_says_why_it_cannot() {
    let config = "[[rules.semantic]]\nid = 'pairs'\nmode = 'linked_pair'\nmessage = 'They differ.'\n\
                  remedy = 'Fix one.'\ncriteria = { true = 'x', false = 'y' }\n";
    let dir = workdir("semantic-sections");
    fs::write(dir.join("doclint.toml"), config).expect("write config");
    let guide = "# Guide\n\n## Links\n\n[API](api.md)\n\n## Timeouts\nWait 5 s.\n";
    fs::write(dir.join("guide.md"), guide).expect("write document");
    fs::write(dir.join("api.md"), "Wait 9 s.\n").expect("write document");
    let server = MockServer::start(vec![
        Reply::json(DECIDERS),
        verdict("0.9"),
        Reply::Disconnect,
        Reply::json(DECIDERS),
        Reply::Disconnect,
        Reply::json(DECIDERS),
        verdict("0.31"),
        verdict("0.2"),
    ]);
    let origin = server.origin();
    let run = |extra: &[&str]| {
        let flags = ["check", "--semantic", "--model", "local/free"];
        doclint(
            &dir,
            &[&flags[..], &["--endpoint", &origin], extra].concat(),
        )
    };
    let head = "error[pairs] guide.md:5:1: They differ.\n  score: 0.9\n";

    // The search fails, which changes neither the finding nor the exit code.
    let stopped = report(&run(&[]), 1);
    assert!(
        stopped.starts_with(&format!(
            "{head}  remedy: Fix one.\n\nsemantic: complete\nsemantic sections: missing for \
             1 finding(s) (transport_error, billing uncertain): "
        )),
        "{stopped}"
    );

    let summary = report(&run(&["--format", "json", "--summary"]), 1);
    let json: Value = serde_json::from_str(&summary).expect("report JSON");
    assert_eq!(json.get("findings"), None);
    assert_eq!(json["semantic"]["status"], "complete");
    let mut unlocated = json["semantic"]["unlocated"].clone();
    let detail = unlocated["detail"].take();
    assert!(detail.as_str().is_some_and(|text| !text.is_empty()));
    assert_eq!(
        unlocated,
        serde_json::json!({
            "findings": 1, "reason": "transport_error", "detail": null, "billing_uncertain": true,
        })
    );

    let found = report(&run(&[]), 1);
    let sections = "  sections: guide.md:1-5 \"Guide\" (+1 more) and api.md:1 (score 0.31, \
                    below 0.5 on their own)\n";
    assert!(
        found.starts_with(&format!(
            "{head}{sections}  remedy: Fix one.\n\nsemantic: complete\nsemantic cost: "
        )),
        "{found}"
    );
    let json: Value =
        serde_json::from_str(&report(&run(&["--format", "json"]), 1)).expect("report JSON");
    let finding = &json["findings"][0];
    assert_eq!(finding["score"], 0.9);
    assert_eq!(
        finding["sections"],
        serde_json::json!({
            "source": { "file": "guide.md", "line": 1, "end_line": 5, "headings": ["Guide", "Links"] },
            "linked": { "file": "api.md", "line": 1, "end_line": 1, "headings": [] },
            "score": 0.31,
        })
    );
    assert_eq!(json["semantic"].get("unlocated"), None);
    assert_eq!(server.requests().len(), 8);
}

#[cfg(feature = "semantic")]
#[test]
fn semantic_check_reports_defects_with_cost_and_replays_them_without_requests() {
    let config = TONE_RULE.replacen("id = 'tone'", "id = 'tone'\nseverity = 'warning'", 1);
    let dir = semantic_dir("semantic-check", &config);
    let server = MockServer::start(vec![Reply::json(DECIDERS), verdict("0.9"), verdict("0.1")]);
    let origin = server.origin();
    let run = |extra: &[&str]| {
        let flags = ["check", "--semantic", "--model", "local/free"];
        doclint(
            &dir,
            &[&flags[..], &["--endpoint", &origin], extra].concat(),
        )
    };

    // Cold: one catalog read on the first miss, then one request per document. The
    // `diff` rule assembles nothing without `--diff-base`.
    let finding = "warning[tone] bad.md: semantic rule `tone` judged this document defective: \
                   The tone is hostile.\n  score: 0.9\n  \
                   remedy: Revise the document until this holds: The tone is neutral.\n\n";
    assert_eq!(
        report(&run(&[]), 2),
        format!(
            "{finding}semantic: complete\nsemantic cost: 2 fresh, 0 replayed; {FREE_COST}\
             reported 0 USD, 2 response(s) reported no cost)\n\
             verdict: warn (2 files, 0 errors, 1 warning)\n"
        )
    );
    assert_eq!(server.requests().len(), 3);

    // Warm: the same verdicts at no cost and with no request, in every output shape.
    let warm = run(&["--format", "json", "--summary", "--deny-warnings"]);
    let json: Value = serde_json::from_str(&report(&warm, 1)).expect("report JSON");
    let cost = serde_json::json!({
        "max_cost_usd": "0",
        "replayed": 2,
        "fresh": 0,
        "catalog_cost_usd": "0",
        "reported_cost": { "status": "no_fresh_calls" },
        "settled_usd": "0",
        "unresolved_reservation_usd": null,
    });
    let expected = serde_json::json!({
        "verdict": "warn",
        "files": 2,
        "errors": 0,
        "warnings": 1,
        "semantic": { "status": "complete", "cost": cost },
    });
    assert_eq!(json, expected);

    let warm = run(&["--format", "json"]);
    let json: Value = serde_json::from_str(&report(&warm, 2)).expect("report JSON");
    assert_eq!(json["findings"][0]["score"], 0.9);
    assert_eq!(json["findings"][0]["identity"], "semantic:doc:document");

    // Inspection counts a new document, which a run would send a request for.
    fs::write(dir.join("new.md"), "Unjudged.\n").expect("write document");

    // Inspection describes the run without a model, a budget, or a request.
    let explain = |extra: &[&str]| {
        let flags = ["check", "--semantic", "--explain"];
        stdout(&doclint(&dir, &[&flags[..], extra].concat()))
    };
    let explained = explain(&[]);
    for line in [
        "  tone    conditional (requires --semantic)                     runs on 3 file(s)",
        "  churn   conditional (requires --semantic and --diff-base)     matches 3 file(s); not run \
         without --diff-base",
    ] {
        assert!(
            explained.lines().any(|row| row == line),
            "missing `{line}` in:\n{explained}"
        );
    }
    let rows: Value = serde_json::from_str(&explain(&["--list-files", "--format", "json"]))
        .expect("explain JSON");
    let rows = rows["rules"].as_array().expect("rules");
    let row = |id: &str| rows.iter().find(|row| row["id"] == id).expect("rule row");
    assert_eq!(row("tone")["execution"], "runs");
    assert_eq!(row("churn")["execution"], "needs_diff_base");
    assert_eq!(
        row("churn")["paths"],
        serde_json::json!(["bad.md", "good.md", "new.md"])
    );
    assert_eq!(server.requests().len(), 3);
}

#[cfg(feature = "semantic")]
#[test]
fn tier3_flags_are_validated_before_anything_is_sent() {
    let dir = semantic_dir("semantic-flags", TONE_RULE);
    let rubric = ["lint-rubric", "--rule", "tone", "--pass", "good.md"];
    let rubric = [&rubric[..], &["--fail", "bad.md"]].concat();
    let secret = "https://user:SECRETSENTINEL@openrouter.ai";
    let model = ["--model", "local/free"];
    for (args, needle) in [
        (
            vec!["check", "--model", "local/free"],
            "`--model` needs `--semantic`",
        ),
        (
            vec!["check", "--max-cost", "1"],
            "`--max-cost` needs `--semantic`",
        ),
        (
            vec!["check", "--endpoint", "http://localhost"],
            "`--endpoint` needs `--semantic`",
        ),
        (
            vec!["check", "--endpoint", secret],
            "invalid `--endpoint`: the origin must not embed a user name or password",
        ),
        (
            vec!["check", "--semantic"],
            "`--semantic` needs `--model ID`",
        ),
        (
            vec!["check", "--semantic", "--list-files"],
            "`--semantic` cannot be combined with `--list-files` alone",
        ),
        (
            [&["check", "--semantic", "--explain"], &model[..]].concat(),
            "`--model` cannot be combined with `--list-files` or `--explain`",
        ),
        (
            [
                &["check", "--semantic", "--max-cost", "0.0000000000001"],
                &model[..],
            ]
            .concat(),
            "invalid `--max-cost`: write a non-negative decimal USD amount",
        ),
        (
            vec!["check", "--semantic", "--model", "copilot/judge"],
            "invalid `--model`: the model ID matches the subscription or agent-only marker",
        ),
        (
            [&["check", "--semantic", "--endpoint", secret], &model[..]].concat(),
            "invalid `--endpoint`: the origin must not embed a user name or password",
        ),
        (
            [
                &rubric[..],
                &model[..],
                &["--endpoint", "https://decisions.example.com"],
            ]
            .concat(),
            "invalid `--endpoint`: only `127.0.0.1`, `localhost`, and `[::1]` origins",
        ),
        (rubric.clone(), "`lint-rubric` needs `--model ID`"),
    ] {
        let err = failure(&doclint(&dir, &args));
        assert!(err.contains(needle), "{args:?} → {err}");
        // A rejected endpoint is never echoed, by doclint or by the argument parser.
        assert!(
            !err.contains("SECRETSENTINEL") && !err.contains("example.com"),
            "{err}"
        );
        // The object on stdout repeats exactly this text.
        let json = [&args[..], &["--format", "json"]].concat();
        assert_eq!(json_failure(&doclint(&dir, &json)), err);
    }
    for flags in [
        &["--semantic"][..],
        &["--model", "local/free"],
        &["--max-cost", "1"],
        &["--endpoint", secret],
    ] {
        let err = failure(&doclint(
            &dir,
            &[&["check", "--no-semantic"], flags].concat(),
        ));
        assert!(
            err.contains("cannot be used with") && !err.contains("SECRETSENTINEL"),
            "{err}"
        );
    }
    assert!(!dir.join(".doclint").exists());
}

/// [`TONE_RULE`] in a config that turns the semantic rules on.
#[cfg(feature = "semantic")]
fn enabled_config() -> String {
    "[settings.semantic]\nenabled = true\nmodel = 'local/free'\nmax_cost = '0.5'\n\n".to_owned()
        + TONE_RULE
}

/// Runs `check` against the loopback `origin`, away from the real login of the machine.
#[cfg(feature = "semantic")]
fn check_at(dir: &Path, origin: &str, extra: &[&str]) -> Output {
    let args = [&["check", "--endpoint", origin][..], extra].concat();
    doclint_auth(dir, &workdir("no-login"), &args, &[])
}

#[cfg(feature = "semantic")]
#[test]
fn an_enabled_config_makes_a_plain_check_run_the_semantic_rules() {
    let dir = semantic_dir("semantic-enabled", &enabled_config());
    let login = workdir("semantic-enabled-login");
    let plain = |extra: &[&str]| {
        let args = [&["check"][..], extra].concat();
        doclint_auth(&dir, &login, &args, &[])
    };

    // Without a key or login the run starts, sends nothing, and is no pass.
    let text = report(&plain(&[]), 75);
    assert!(
        text.contains("OpenRouter inference needs an API key"),
        "{text}"
    );
    assert!(text.contains("of --max-cost 0.5 USD"), "{text}");
    assert!(!dir.join(".doclint").exists());

    // `--no-semantic` and the inspections need neither, and send nothing.
    assert_eq!(
        report(&plain(&["--no-semantic"]), 0),
        "verdict: pass (2 files, 0 errors, 0 warnings, 1 semantic rule skipped)\n"
    );
    assert_eq!(stdout(&plain(&["--list-files"])), "bad.md\ngood.md\n");
    assert_eq!(
        stdout(&plain(&["--unused-config"])),
        "unused config: 0 entries (2 files)\n"
    );
    let rows = |extra: &[&str]| -> Vec<String> {
        let text = stdout(&plain(&[&["--explain"][..], extra].concat()));
        let rows = text.lines().filter(|row| {
            let id = row.split_whitespace().next();
            matches!(id, Some("tone" | "churn"))
        });
        rows.map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(
        rows(&[]),
        [
            "tone on runs on 2 file(s)",
            "churn conditional (requires --diff-base) matches 2 file(s); not run without \
             --diff-base",
        ]
    );
    assert_eq!(
        rows(&["--no-semantic"]),
        [
            "tone on matches 2 file(s); not run with --no-semantic",
            "churn conditional (requires --diff-base) matches 2 file(s); not run with \
             --no-semantic",
        ]
    );
    assert!(!dir.join(".doclint").exists());

    let server = MockServer::start(vec![
        Reply::json(DECIDERS),
        verdict("0.9"),
        verdict("0.1"),
        Reply::json(DECIDERS),
        verdict("0.9"),
        verdict("0.1"),
    ]);
    let origin = server.origin();
    let text = report(&check_at(&dir, &origin, &[]), 1);
    assert!(
        text.contains("2 fresh, 0 replayed")
            && text.ends_with("verdict: fail (2 files, 1 error, 0 warnings)\n"),
        "{text}"
    );
    assert_eq!(server.requests().len(), 3);

    // Flags win over the config: another model is another inference, under another cap.
    let paid = check_at(&dir, &origin, &["--model", "local/paid", "--max-cost", "1"]);
    let text = report(&paid, 1);
    assert!(
        text.contains("2 fresh, 0 replayed") && text.contains("of --max-cost 1 USD"),
        "{text}"
    );
    assert_eq!(server.requests().len(), 6);
}

#[cfg(feature = "semantic")]
#[test]
fn lint_rubric_takes_its_model_and_cap_from_the_config() {
    let config = "[settings.semantic]\nmodel = 'local/free'\nmax_cost = '0.5'\n\n".to_owned()
        + &TONE_RULE.replacen("id = 'tone'", "id = 'tone'\nmodel = 'local/paid'", 1);
    let dir = semantic_dir("rubric-config", &config);
    let server = MockServer::start(vec![Reply::json(DECIDERS), verdict("0.9"), verdict("0.1")]);
    let origin = server.origin();
    let cases = ["lint-rubric", "--rule", "tone", "--pass", "good.md"];
    let cases = [&cases[..], &["--fail", "bad.md", "--endpoint", &origin]].concat();
    let text = stdout(&doclint(&dir, &cases));
    assert!(
        text.contains("settled 0.000224 USD of --max-cost 0.5 USD"),
        "{text}"
    );
    let posts = server.requests();
    assert!(posts[1].contains(r#""model":"local/paid""#), "{}", posts[1]);

    let capped = doclint(&dir, &[&cases[..], &["--model", "local/free"]].concat());
    // The free model has no cached decision, and the server has no answer left.
    assert!(report(&capped, 75).contains("0 fresh, 0 replayed"));
}

#[cfg(feature = "semantic")]
#[test]
fn a_decision_cached_by_an_earlier_release_is_replayed() {
    let dir = semantic_dir("semantic-old-cache", &enabled_config());
    fs::create_dir_all(dir.join(".doclint/cache")).expect("create cache directory");
    // Written by the release before models could come from the config, for `bad.md`.
    let digest = "22c5a01fa258895c0fc156c12275a3d6165d9f9be85eca9c4694dcbe029281b2";
    fs::write(
        dir.join(".doclint/cache/decisions.jsonl"),
        format!("{{\"v\":1,\"inference_sha256\":\"{digest}\",\"noul\":0.9}}\n"),
    )
    .expect("write cache");
    let run = check_at(&dir, "http://127.0.0.1:9", &["--file", "bad.md"]);
    let text = report(&run, 1);
    assert!(text.contains("0 fresh, 1 replayed"), "{text}");
}

#[cfg(all(feature = "semantic", unix))]
#[test]
fn a_semantic_run_never_sends_a_file_from_outside_the_lint_root() {
    use std::os::unix::fs::symlink;

    let linked = "\n[[rules.semantic]]\nid = 'pair'\nfiles = ['from.md']\nmode = 'linked_pair'\n\
                  criteria = { true = 'x', false = 'y' }\n";
    let dir = semantic_dir("semantic-outside", &(enabled_config() + linked));
    let outside = workdir("semantic-outside-target");
    fs::write(outside.join("secret.md"), "SECRETSENTINEL\n").expect("write outside file");
    fs::write(dir.join("from.md"), "[peer](peer.md)\n").expect("write document");
    symlink(outside.join("secret.md"), dir.join("peer.md")).expect("create link");

    let (idle, origin) = listener();
    // As a selected document and as a linked peer, for the opt-in and for the flag.
    for extra in [
        &["--file", "peer.md"][..],
        &["--file", "peer.md", "--semantic"],
        &["--file", "from.md"],
    ] {
        let err = failure(&check_at(&dir, &origin, extra));
        assert!(
            err.contains("nothing was sent: `peer.md` leads to a file outside the lint root"),
            "{extra:?} → {err}"
        );
    }
    assert_untouched(&idle);
    assert!(!dir.join(".doclint").exists());
    let offline = report(&doclint(&dir, &["check", "--no-semantic"]), 0);
    assert!(offline.contains("4 files"), "{offline}");

    // A link to a file inside the root is a document like any other, also when the root
    // itself is reached through a link.
    fs::remove_file(dir.join("peer.md")).expect("remove link");
    symlink("bad.md", dir.join("peer.md")).expect("create link");
    let root = outside.join("root");
    symlink(&dir, &root).expect("link the root");
    let server = MockServer::start(vec![Reply::json(DECIDERS), verdict("0.9")]);
    let sent = check_at(&root, &server.origin(), &["--file", "peer.md"]);
    assert!(report(&sent, 1).contains("1 fresh"));
}

#[cfg(all(feature = "semantic", unix))]
#[test]
fn a_semantic_run_never_uses_a_cache_behind_a_link() {
    use std::os::unix::fs::symlink;

    const CACHE: &str = ".doclint/cache/decisions.jsonl";
    let outside = workdir("semantic-cache-target");
    // A usable cache without these decisions: a run that opened it would send, then append
    // to it, and would first cut the torn record.
    let digest = "a".repeat(64);
    let whole = format!("{{\"v\":1,\"inference_sha256\":\"{digest}\",\"noul\":0.5}}\n");
    let torn = format!("{whole}no final newline");
    for (name, text) in [("whole", &whole), ("torn", &torn)] {
        for link in [".doclint", ".doclint/cache", CACHE] {
            let slug = format!("semantic-cache-{name}-{}", link.matches('/').count());
            let dir = semantic_dir(&slug, &enabled_config());
            let target = outside.join(&slug);
            let file = if link == CACHE {
                target.clone()
            } else {
                target.join(Path::new(CACHE).strip_prefix(link).expect("below link"))
            };
            fs::create_dir_all(file.parent().expect("parent")).expect("create target");
            let link = dir.join(link);
            fs::create_dir_all(link.parent().expect("parent")).expect("create link directory");
            fs::write(&file, text).expect("write outside file");
            symlink(&target, &link).expect("create link");

            let answers = [Reply::json(DECIDERS), verdict("0.9"), verdict("0.1")];
            let server = MockServer::start(answers.into());
            let origin = server.origin();
            let rubric = ["lint-rubric", "--rule", "tone", "--pass", "good.md"];
            let rubric = [&rubric[..], &["--fail", "bad.md", "--endpoint", &origin]].concat();
            for run in [
                check_at(&dir, &origin, &[]),
                check_at(&dir, &origin, &["--semantic"]),
                doclint(&dir, &rubric),
            ] {
                let err = failure(&run);
                assert!(err.contains("is a symbolic link"), "{slug} → {err}");
            }
            assert_eq!(server.requests().len(), 0);
            assert_eq!(&fs::read_to_string(&file).expect("outside file"), text);
        }
    }
}

#[cfg(feature = "semantic")]
#[test]
fn an_incomplete_semantic_run_exits_75_and_keeps_what_it_finished() {
    let dir = semantic_dir("semantic-incomplete", TONE_RULE);
    let server = MockServer::start(vec![
        Reply::json(DECIDERS),
        verdict("0.9"),
        Reply::Disconnect,
        Reply::json(DECIDERS),
        Reply::json(DECIDERS),
    ]);
    let origin = server.origin();
    let run = |extra: &[&str]| {
        let flags = ["check", "--semantic", "--model", "local/paid"];
        doclint(
            &dir,
            &[&flags[..], &["--endpoint", &origin], extra].concat(),
        )
    };

    // The second request is dropped: sent once, possibly billed, and the run stops with
    // its first finding.
    let dropped = run(&["--max-cost", "1"]);
    assert_eq!(
        report(&dropped, 75),
        "error[tone] bad.md: semantic rule `tone` judged this document defective: The tone is \
         hostile.\n  score: 0.9\n  remedy: Revise the document until this holds: The tone is neutral.\n\n\
         semantic: incomplete (transport_error, billing uncertain): decision request failed \
         after dispatch: the connection failed; check the network, proxy settings, and the \
         endpoint (it was not retried and may have been billed)\n\
         semantic stopped: rule `tone` on good.md (1 item(s) remaining)\n\
         semantic cost: 1 fresh, 0 replayed; settled 0.000112 USD of --max-cost 1 USD (catalog \
         0.000112 USD; reported 0 USD, 1 response(s) reported no cost); 0.0031 USD stays \
         reserved for a request that may have been billed\n\
         verdict: incomplete (2 files, 1 error, 0 warnings)\n"
    );
    assert_eq!(server.requests().len(), 3);

    // Under the default zero cap the cached verdict replays and the other document is
    // not sent. `--deny-warnings` does not change exit 75.
    let flags = ["--deny-warnings"];
    let capped = run(&[&flags[..], &["--format", "json"]].concat());
    let json: Value = serde_json::from_str(&report(&capped, 75)).expect("report JSON");
    assert_eq!(
        (&json["verdict"], &json["errors"]),
        (&"incomplete".into(), &1.into())
    );
    let semantic = &json["semantic"];
    assert_eq!(
        (&semantic["status"], &semantic["reason"]),
        (&"incomplete".into(), &"budget_exhausted".into())
    );
    assert_eq!(semantic["billing_uncertain"], false);
    assert_eq!(
        semantic["failed_item"],
        serde_json::json!({
            "rule": "tone",
            "file": "good.md",
            "mode": "doc",
            "subject": "document",
        })
    );
    assert_eq!(semantic["remaining_items"], 1);
    assert_eq!(
        semantic["detail"],
        "the next request may cost up to 0.0031 USD, but 0 USD of `--max-cost 0` is left; raise \
         `--max-cost`, or `max_cost` in `[settings.semantic]`, to finish"
    );
    assert_eq!(
        (&semantic["cost"]["replayed"], &semantic["cost"]["fresh"]),
        (&1.into(), &0.into())
    );
    // One more catalog read and no further inference request.
    assert_eq!(server.requests().len(), 4);
    let text = report(&run(&[&flags[..], &["--summary"]].concat()), 75);
    assert!(
        text.starts_with("semantic: incomplete (budget_exhausted): ")
            && text.contains("\nsemantic stopped: rule `tone` on good.md (1 item(s) remaining)\n")
            && text.ends_with("\nverdict: incomplete (2 files, 1 error, 0 warnings)\n"),
        "{text}"
    );
    assert_eq!(server.requests().len(), 5);
}

#[cfg(feature = "semantic")]
#[test]
fn semantic_http_502_names_failing_item_without_blaming_credentials() {
    let dir = semantic_dir("semantic-http-502", TONE_RULE);
    let server = MockServer::start(vec![
        Reply::json(DECIDERS),
        Reply::status(502, "upstream BODYSENTINEL"),
    ]);
    let origin = server.origin();
    let output = doclint(
        &dir,
        &[
            "check",
            "--semantic",
            "--model",
            "local/free",
            "--endpoint",
            &origin,
        ],
    );
    let text = report(&output, 75);
    assert!(
        text.contains("HTTP 502; upstream provider or server error")
            && text.contains("\nsemantic stopped: rule `tone` on bad.md (2 item(s) remaining)\n")
            && !text.contains("credential")
            && !text.contains("BODYSENTINEL"),
        "{text}"
    );
}

#[cfg(feature = "semantic")]
#[test]
fn lint_rubric_compares_labels_with_what_the_rule_decides() {
    let config = TONE_RULE.to_owned()
        + "\n[[rules.semantic]]\nid = 'guides'\nfiles = ['guides/**']\n\
           criteria = { true = 'x', false = 'y' }\n\n\
           [[rules.semantic]]\nid = 'pairs'\nmode = 'linked_pair'\n\
           criteria = { true = 'x', false = 'y' }\n\n\
           [[rules.pattern]]\nid = 'no-todo'\npattern = 'TODO'\n";
    let dir = semantic_dir("lint-rubric", &config);
    fs::write(dir.join("notes.txt"), "Not a document.\n").expect("write file");
    let server = MockServer::start(vec![
        Reply::json(DECIDERS),
        verdict("0.9"),
        verdict("0.1"),
        Reply::json(DECIDERS),
    ]);
    let origin = server.origin();
    let rubric = |rule: &str, pass: &str, fail: &str, extra: &[&str]| {
        let cases = [
            "lint-rubric",
            "--rule",
            rule,
            "--pass",
            pass,
            "--fail",
            fail,
        ];
        let model = ["--model", "local/free", "--endpoint", &origin];
        doclint(&dir, &[&cases[..], &model[..], extra].concat())
    };

    // Calibrated: the criteria decide both documents as labeled.
    assert_eq!(
        stdout(&rubric("tone", "good.md", "bad.md", &[])),
        format!(
            "match       bad.md: expected fail, observed fail (1 of 1 item(s) defective; score \
             0.9)\n\
             match       good.md: expected pass, observed pass (0 of 1 item(s) defective; score \
             0.1)\n\
             semantic: complete\nsemantic cost: 2 fresh, 0 replayed; {FREE_COST}reported 0 USD, \
             2 response(s) reported no cost)\n\
             verdict: pass (rule `tone`: 2 matched, 0 mismatched, 0 unfinished)\n"
        )
    );

    // Miscalibrated: the same decisions replay against inverted labels and exit 1,
    // although the rule's findings would be errors or warnings either way.
    let inverted = rubric("tone", "bad.md", "good.md", &["--format", "json"]);
    let json: Value = serde_json::from_str(&report(&inverted, 1)).expect("rubric JSON");
    assert_eq!(
        (&json["verdict"], &json["rule"], &json["mismatched"]),
        (&"fail".into(), &"tone".into(), &2.into())
    );
    let case = serde_json::json!({
        "path": "bad.md",
        "expected": "pass",
        "observed": "fail",
        "items": 1,
        "defects": 1,
        "max_score": 0.9,
        "min_score": 0.9,
        "scores": [0.9],
    });
    assert_eq!(json["cases"][0], case);
    assert_eq!(json["semantic"]["cost"]["replayed"], 2);

    // Every case is validated before the cache is read or a request is sent.
    for (rule, pass, fail, extra, needle) in [
        (
            "nope",
            "good.md",
            "bad.md",
            &[][..],
            "no rule has the ID `nope`",
        ),
        (
            "no-todo",
            "good.md",
            "bad.md",
            &[],
            "`no-todo` is not a `[[rules.semantic]]` rule",
        ),
        (
            "tone",
            "good.md",
            "./good.md",
            &[],
            "case `good.md` is given more than once",
        ),
        (
            "tone",
            "good.md",
            "../bad.md",
            &[],
            "invalid case `../bad.md`",
        ),
        (
            "tone",
            "good.md",
            "gone.md",
            &[],
            "case `gone.md` is not a lint target",
        ),
        (
            "tone",
            "good.md",
            "notes.txt",
            &[],
            "case `notes.txt` is not a lint target",
        ),
        (
            "guides",
            "good.md",
            "bad.md",
            &[],
            "the rule does not apply to case `bad.md`",
        ),
        (
            "pairs",
            "good.md",
            "bad.md",
            &[],
            "gives a `linked_pair` rule nothing to judge",
        ),
        (
            "churn",
            "good.md",
            "bad.md",
            &[],
            "add `--diff-base REV` to calibrate it",
        ),
        (
            "tone",
            "good.md",
            "bad.md",
            &["--diff-base", "HEAD"],
            "`--diff-base` only applies to a `diff` rule, and this rule has mode `doc`",
        ),
    ] {
        let err = failure(&rubric(rule, pass, fail, extra));
        assert!(err.contains(needle), "{rule} {pass} {fail} → {err}");
    }
    assert_eq!(server.requests().len(), 3);

    // A calibration that cannot finish is incomplete, and its cases are not passes.
    let paid = [
        "lint-rubric",
        "--rule",
        "tone",
        "--pass",
        "good.md",
        "--fail",
        "bad.md",
    ];
    let paid = [&paid[..], &["--model", "local/paid", "--endpoint", &origin]].concat();
    let unfinished = report(&doclint(&dir, &paid), 75);
    assert!(
        unfinished.starts_with(
            "unfinished  bad.md: expected fail, observed unfinished (0 of 1 item(s) defective)\n"
        ) && unfinished
            .contains("\nsemantic stopped: rule `tone` on bad.md (2 item(s) remaining)\n"),
        "{unfinished}"
    );
    assert!(
        unfinished.contains("semantic: incomplete (budget_exhausted): the next request may cost")
            && unfinished.ends_with(
                "verdict: incomplete (rule `tone`: 0 matched, 0 mismatched, 2 unfinished)\n"
            ),
        "{unfinished}"
    );
    assert_eq!(server.requests().len(), 4);
}

#[cfg(feature = "semantic")]
#[test]
fn lint_rubric_judges_a_case_file_in_repeated_rounds() {
    let dir = semantic_dir("rubric-cases", TONE_RULE);
    let below = dir.join("rubrics");
    let temp = dir.join("tmp");
    fs::create_dir(&below).expect("create directory");
    fs::create_dir(&temp).expect("create directory");
    let case = |name: &str, expect: &str, new: &str| {
        format!(
            "[[cases]]\nname = '{name}'\nexpect = '{expect}'\npath = 'docs/cli.md'\n\
             old = ''\nnew = '{new}'\n"
        )
    };
    let text = case("plain note", "pass", "One.") + &case("borderline note", "fail", "Two.");
    fs::write(below.join("churn.toml"), text).expect("write cases");
    let answers = ["0.1", "0.52", "0.1", "0.27", "0.1", "0.3"].map(verdict);
    let catalog = [Reply::json(DECIDERS)];
    let server = MockServer::start(catalog.into_iter().chain(answers).collect());
    let origin = server.origin();
    // The case file is found from the working directory, not from ROOT.
    let run = |extra: &[&str]| {
        let args = ["lint-rubric", "..", "--rule", "churn", "--model"];
        Command::new(env!("CARGO_BIN_EXE_doclint"))
            .args([&args[..], &["local/free", "--endpoint", &origin], extra].concat())
            .current_dir(&below)
            .env("TMPDIR", &temp)
            .output()
            .expect("run doclint")
    };

    let text = report(&run(&["--cases", "churn.toml", "--repeat", "3"]), 1);
    assert_eq!(
        text,
        format!(
            "match       plain note: expected pass, observed pass (0 of 3 decision(s) \
             defective; max score 0.1, min 0.1, spread 0)\n\
             MISMATCH    borderline note: expected fail, observed mixed (1 of 3 decision(s) \
             defective; max score 0.52, min 0.27, spread 0.25)\n\
             semantic: complete\nsemantic cost: 6 fresh, 0 replayed; {FREE_COST}reported 0 \
             USD, 6 response(s) reported no cost)\n\
             verdict: fail (rule `churn`: 1 matched, 1 mismatched, 0 unfinished)\n"
        )
    );
    assert_eq!(server.requests().len(), 7);

    for (args, needle) in [
        (
            &["--cases", "churn.toml", "--repeat", "1"][..],
            "invalid `--repeat`",
        ),
        (
            &["--cases", "churn.toml", "--pass", "good.md"],
            "cannot be used with",
        ),
        (
            &["--cases", "churn.toml", "--diff-base", "HEAD"],
            "cannot be used with",
        ),
        (&["--repeat", "2"], "required arguments were not provided"),
        (&["--cases", "../churn.toml"], "the file cannot be read"),
    ] {
        let err = failure(&run(args));
        assert!(err.contains(needle), "{args:?} → {err}");
    }
    let config = dir.join("doclint.toml");
    let config = config.to_str().expect("UTF-8 path");
    let gone = [
        "lint-rubric",
        "gone",
        "--rule",
        "churn",
        "--model",
        "local/free",
    ];
    let cases = [
        "--config",
        config,
        "--cases",
        "churn.toml",
        "--endpoint",
        &origin,
    ];
    let err = failure(&doclint(&below, &[gone, cases].concat()));
    assert!(err.contains("cannot lint `gone`"), "{err}");
    assert!(!below.join("gone").exists());
    // Git fails after the texts were written; they are gone all the same.
    git(&dir, &["init", "--quiet"]);
    fs::write(dir.join(".git/config"), "[broken\n").expect("break the repository");
    let err = failure(&run(&["--cases", "churn.toml"]));
    assert!(err.contains("--no-index"), "{err}");
    #[cfg(unix)]
    assert_eq!(fs::read_dir(&temp).expect("list").count(), 0);
    assert!(!dir.join(".doclint").exists());
    assert_eq!(server.requests().len(), 7);
}

/// Runs `doclint` with isolated user config directories (`XDG_CONFIG_HOME`, `HOME`,
/// `APPDATA`) and `OPENROUTER_API_KEY` removed unless overridden in `env`.
#[cfg(feature = "semantic")]
fn doclint_auth_cmd(dir: &Path, cfg_root: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
    let home = cfg_root.join("home");
    let _ = fs::create_dir_all(&home);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_doclint"));
    cmd.args(args)
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", cfg_root)
        .env("HOME", &home)
        .env("APPDATA", cfg_root)
        .env_remove("OPENROUTER_API_KEY")
        .envs(env.iter().copied());
    cmd
}

#[cfg(feature = "semantic")]
fn doclint_auth(dir: &Path, cfg_root: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    doclint_auth_cmd(dir, cfg_root, args, env)
        .output()
        .expect("run doclint auth")
}

#[cfg(feature = "semantic")]
#[test]
fn auth_status_and_logout_report_sources_without_leaking_keys() {
    let dir = workdir("auth-status-logout");
    let cfg = dir.join("user-config");
    fs::create_dir_all(&cfg).expect("create isolated config dir");
    // Auth commands must ignore repository `doclint.toml` (even a broken one) and never
    // create `.doclint/` inside the working directory.
    fs::write(dir.join("doclint.toml"), "[broken\n").expect("write broken config");

    // 1. Unauthenticated (text & JSON).
    let unauth_text = stdout(&doclint_auth(&dir, &cfg, &["auth", "status"], &[]));
    assert!(unauth_text.contains("authenticated: no"), "{unauth_text}");
    assert!(unauth_text.contains("source: none"), "{unauth_text}");
    assert!(unauth_text.contains("doclint auth login"), "{unauth_text}");

    let unauth_json: Value = serde_json::from_str(&stdout(&doclint_auth(
        &dir,
        &cfg,
        &["auth", "status", "--format", "json"],
        &[],
    )))
    .expect("unauth json");
    assert_eq!(unauth_json["authenticated"], false);
    assert_eq!(unauth_json["source"], "none");
    assert_eq!(unauth_json["stored_file"]["state"], "absent");

    // 2. Stored credentials file.
    let auth_file = cfg.join("doclint").join("auth.json");
    fs::create_dir_all(auth_file.parent().expect("parent")).expect("create doclint cfg");
    let file_key = "sk-or-test-CLIFILESENTINEL";
    fs::write(
        &auth_file,
        format!("{{\"version\":1,\"openrouter_api_key\":\"{file_key}\"}}\n"),
    )
    .expect("write auth.json");

    let stored_text = stdout(&doclint_auth(&dir, &cfg, &["auth", "status"], &[]));
    assert!(stored_text.contains("authenticated: yes"), "{stored_text}");
    assert!(stored_text.contains("source: stored file"), "{stored_text}");
    assert!(!stored_text.contains(file_key), "{stored_text}");

    let stored_json: Value = serde_json::from_str(&stdout(&doclint_auth(
        &dir,
        &cfg,
        &["auth", "status", "--format", "json"],
        &[],
    )))
    .expect("stored json");
    assert_eq!(stored_json["authenticated"], true);
    assert_eq!(stored_json["source"], "stored_file");
    assert_eq!(stored_json["stored_file"]["state"], "present");
    assert!(!stored_json.to_string().contains(file_key));

    // 3. `OPENROUTER_API_KEY` overrides stored file without leaking either key.
    let env_key = "sk-or-test-CLIENVSENTINEL";
    let env_override = [("OPENROUTER_API_KEY", env_key)];
    let env_text = stdout(&doclint_auth(
        &dir,
        &cfg,
        &["auth", "status"],
        &env_override,
    ));
    assert!(env_text.contains("authenticated: yes"), "{env_text}");
    assert!(
        env_text.contains("source: OPENROUTER_API_KEY (environment variable)"),
        "{env_text}"
    );
    assert!(
        env_text.contains("overridden by OPENROUTER_API_KEY"),
        "{env_text}"
    );
    assert!(!env_text.contains(env_key) && !env_text.contains(file_key));

    let env_json: Value = serde_json::from_str(&stdout(&doclint_auth(
        &dir,
        &cfg,
        &["auth", "status", "--format", "json"],
        &env_override,
    )))
    .expect("env json");
    assert_eq!(env_json["authenticated"], true);
    assert_eq!(env_json["source"], "env_var");
    assert_eq!(env_json["stored_file"]["state"], "present");
    assert!(!env_json.to_string().contains(env_key));
    assert!(!env_json.to_string().contains(file_key));

    // 4. `auth logout` removes stored file, notes env var, and is idempotent.
    let logged_out = stdout(&doclint_auth(
        &dir,
        &cfg,
        &["auth", "logout"],
        &env_override,
    ));
    assert!(
        logged_out.contains("Removed stored OpenRouter credentials"),
        "{logged_out}"
    );
    assert!(logged_out.contains("OPENROUTER_API_KEY"), "{logged_out}");
    assert!(!logged_out.contains(env_key) && !logged_out.contains(file_key));
    assert!(!auth_file.exists());

    let repeat = stdout(&doclint_auth(&dir, &cfg, &["auth", "logout"], &[]));
    assert!(repeat.contains("Not logged in"), "{repeat}");

    // 5. Corrupt stored file and invalid env var fail closed on stderr without leaking values.
    fs::write(&auth_file, "{corrupt CORRUPTSENTINEL").expect("write corrupt");
    let corrupt_err = failure(&doclint_auth(&dir, &cfg, &["auth", "status"], &[]));
    assert!(corrupt_err.contains("are invalid"), "{corrupt_err}");
    assert!(!corrupt_err.contains("CORRUPTSENTINEL"), "{corrupt_err}");

    let invalid_env = [("OPENROUTER_API_KEY", "sk-or-test\nBADENVSENTINEL")];
    let bad_env_err = failure(&doclint_auth(&dir, &cfg, &["auth", "status"], &invalid_env));
    assert!(bad_env_err.contains("OPENROUTER_API_KEY"), "{bad_env_err}");
    assert!(!bad_env_err.contains("BADENVSENTINEL"), "{bad_env_err}");

    assert!(!dir.join(".doclint").exists());
}

#[cfg(feature = "semantic")]
#[test]
fn auth_login_no_browser_prints_openrouter_url_and_rejects_denied_callback_offline() {
    let dir = workdir("auth-login-offline");
    let cfg = dir.join("user-config");
    fs::create_dir_all(&cfg).expect("create isolated config dir");

    let mut child = doclint_auth_cmd(&dir, &cfg, &["auth", "login", "--no-browser"], &[])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn doclint auth login");

    let child_stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(child_stdout);
    let mut auth_url = None;
    let mut line = String::new();
    while reader.read_line(&mut line).expect("read stdout line") > 0 {
        let trimmed = line.trim();
        if trimmed.starts_with("https://openrouter.ai/auth?") {
            auth_url = Some(trimmed.to_owned());
        }
        if trimmed.starts_with("Waiting for authorization callback") {
            break;
        }
        line.clear();
    }

    let url = auth_url.expect("printed OpenRouter auth URL");
    assert!(
        url.contains("callback_url=http%3A%2F%2F127.0.0.1%3A"),
        "{url}"
    );
    assert!(url.contains("%2Fcallback&"), "{url}");
    assert!(url.contains("&code_challenge="), "{url}");
    assert!(url.contains("&code_challenge_method=S256&"), "{url}");
    assert!(url.contains("&state="), "{url}");
    assert!(url.contains("&key_label=doclint"), "{url}");

    // Extract the ephemeral loopback port and simulate OpenRouter's denial redirect.
    let port_start =
        url.find("127.0.0.1%3A").expect("encoded loopback host") + "127.0.0.1%3A".len();
    let port_end = url[port_start..]
        .find("%2Fcallback")
        .expect("encoded callback path")
        + port_start;
    let port: u16 = url[port_start..port_end].parse().expect("callback port");

    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("connect to CLI callback server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream
        .write_all(b"GET /callback?error=access_denied HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .expect("send denial callback");
    stream.flush().expect("flush");
    let mut http_reply = String::new();
    stream
        .read_to_string(&mut http_reply)
        .expect("read HTTP 400");
    assert!(
        http_reply.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "{http_reply}"
    );

    let status = child.wait().expect("wait for doclint auth login");
    assert_eq!(status.code(), Some(3));
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    assert!(
        stderr.contains("OpenRouter authorization was denied or cancelled"),
        "{stderr}"
    );
    assert!(!cfg.join("doclint").join("auth.json").exists());
}

#[cfg(feature = "semantic")]
#[test]
fn semantic_check_missing_credentials_guides_to_auth_login_and_env_var() {
    let dir = semantic_dir("semantic-missing-auth", TONE_RULE);
    let cfg = dir.join("empty-config");
    fs::create_dir_all(&cfg).expect("create isolated config dir");

    let output = doclint_auth(
        &dir,
        &cfg,
        &["check", "--semantic", "--model", "local/free"],
        &[],
    );
    let text = report(&output, 75);
    assert!(
        text.contains("OpenRouter inference needs an API key; run `doclint auth login` or set `OPENROUTER_API_KEY`"),
        "{text}"
    );
    assert!(!text.contains("billing uncertain"), "{text}");
}

#[test]
fn respect_gitignore_cli_honors_info_exclude_global_excludes_and_relative_links() {
    let dir = workdir("respect-gitignore-cli");
    let home = workdir("respect-gitignore-home");
    let xdg = home.join("xdg");
    let global_ignore = xdg.join("git/ignore");
    fs::create_dir_all(global_ignore.parent().expect("git dir")).expect("mkdir xdg");
    fs::write(&global_ignore, "*.local.md\n/root-only.md\n/docs/skip.md\n")
        .expect("write global ignore");
    let empty_gitconfig = home.join("empty.gitconfig");
    fs::write(&empty_gitconfig, "").expect("write empty gitconfig");

    git(&dir, &["init", "--quiet"]);
    let cfg = "";
    fs::write(dir.join("doclint.toml"), cfg).expect("write config");
    fs::write(dir.join(".git/info/exclude"), "/local-scratch/\n").expect("write info exclude");
    fs::create_dir_all(dir.join("local-scratch")).expect("mkdir local-scratch");
    fs::create_dir_all(dir.join("docs")).expect("mkdir docs");
    fs::write(dir.join("docs/doclint.toml"), cfg).expect("write sub config");
    fs::write(dir.join("local-scratch/note.md"), BROKEN_LINK).expect("write excluded note");
    fs::write(dir.join("notes.local.md"), BROKEN_LINK).expect("write globally ignored note");
    fs::write(dir.join("root-only.md"), BROKEN_LINK).expect("write root-only note");
    fs::write(dir.join("docs/root-only.md"), "# Keep\n").expect("write sub root-only");
    fs::write(dir.join("docs/skip.md"), BROKEN_LINK).expect("write sub skip");
    fs::write(dir.join("docs/keep.md"), "# Keep\n").expect("write sub keep");
    fs::write(
        dir.join("README.md"),
        "# Project\n\nSee [scratch](local-scratch/note.md).\n",
    )
    .expect("write readme");

    let env = [
        ("HOME", home.to_str().expect("home")),
        ("XDG_CONFIG_HOME", xdg.to_str().expect("xdg")),
        ("GIT_CONFIG_GLOBAL", empty_gitconfig.to_str().expect("cfg")),
        ("GIT_CONFIG_SYSTEM", empty_gitconfig.to_str().expect("sys")),
    ];
    let listed = stdout(&doclint_env(&dir, &["check", "--list-files"], &env));
    assert_eq!(listed, "README.md\ndocs/keep.md\ndocs/root-only.md\n");

    // Anchored global Git excludes stay anchored to the Git worktree root when linting a
    // subdirectory, whether invoked as `doclint check docs` or `doclint check .` inside it.
    let sub_listed = stdout(&doclint_env(&dir, &["check", "docs", "--list-files"], &env));
    assert_eq!(sub_listed, "keep.md\nroot-only.md\n");
    let cwd_sub = stdout(&doclint_env(
        &dir.join("docs"),
        &["check", ".", "--list-files"],
        &env,
    ));
    assert_eq!(cwd_sub, "keep.md\nroot-only.md\n");

    let checked = report(&doclint_env(&dir, &["check"], &env), 0);
    assert!(
        checked.contains("verdict: pass (3 files, 0 errors, 0 warnings)"),
        "{checked}"
    );
    let sub_checked = report(&doclint_env(&dir, &["check", "docs"], &env), 0);
    assert!(
        sub_checked.contains("verdict: pass (2 files, 0 errors, 0 warnings)"),
        "{sub_checked}"
    );
}
