//! End-to-end contracts of the `schema`, `rules`, and `init` commands.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// Fresh, empty working directory for one test.
fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create test directory");
    dir
}

fn doclint(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doclint"))
        .args(args)
        .current_dir(dir)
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
