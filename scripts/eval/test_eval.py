#!/usr/bin/env python3
"""Offline unit and integration tests for scripts/eval/."""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

EVAL_DIR = Path(__file__).resolve().parent
REPO_ROOT = EVAL_DIR.parent.parent
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))

import doclint_eval  # noqa: E402
import trace_shim  # noqa: E402


def locate_doclint_bin() -> str:
    env_bin = os.environ.get("DOCLINT_TEST_BIN")
    if env_bin and Path(env_bin).is_file():
        return env_bin
    for rel in ("target/debug/doclint", "target/release/doclint"):
        candidate = REPO_ROOT / rel
        if candidate.is_file():
            return str(candidate)
    found = shutil.which("doclint")
    if found:
        return found
    raise RuntimeError(
        "doclint binary not found; run `cargo build` or set DOCLINT_TEST_BIN"
    )


def write_files(root: Path, files: dict[str, str]) -> None:
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


class TraceShimTests(unittest.TestCase):
    def test_resolve_config_path_matches_doclint_precedence(self) -> None:
        cwd = Path("/tmp/work")
        self.assertIsNone(trace_shim.resolve_config_path(cwd, ["schema", "settings"]))
        self.assertIsNone(trace_shim.resolve_config_path(cwd, ["auth", "status"]))
        self.assertIsNone(trace_shim.resolve_config_path(cwd, ["check", "--help"]))
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, ["rules"]),
            Path("/tmp/work/doclint.toml"),
        )
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, ["check", "sub/repo"]),
            Path("/tmp/work/sub/repo/doclint.toml"),
        )
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, ["check", "--file", "a.md", "sub/repo"]),
            Path("/tmp/work/sub/repo/doclint.toml"),
        )
        # The value of a flag is not ROOT.
        rubric = ["lint-rubric", "--cases", "cases.toml", "--repeat", "3"]
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, [*rubric, "sub/repo"]),
            Path("/tmp/work/sub/repo/doclint.toml"),
        )
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, rubric), Path("/tmp/work/doclint.toml")
        )
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, ["check", "sub/repo", "--config", "alt.toml"]),
            Path("/tmp/work/alt.toml"),
        )
        self.assertEqual(
            trace_shim.resolve_config_path(cwd, ["rules", "--config=/etc/custom.toml"]),
            Path("/etc/custom.toml"),
        )

    def test_shim_reads_every_verdict_count(self) -> None:
        for counts, excused, skipped in [
            ("", 0, 0),
            (", 2 excused", 2, 0),
            (", 1 link skipped", 0, 1),
            (", 2 excused, 84 links skipped", 2, 84),
        ]:
            # An evaluated build may predate the file count.
            for files in ("", "1 file, ", "17 files, "):
                text = f"verdict: warn ({files}0 errors, 1 warning{counts})\n"
                out = trace_shim.classify_outcome(["check"], 2, text, "")
                self.assertEqual(
                    (out["verdict"], out["warnings"], out["excused"]),
                    ("warn", 1, excused),
                )
                self.assertEqual(out["skipped_links"], skipped)
        out = trace_shim.classify_outcome(["check"], 0, '{"verdict": "pass", "excused": 3}', "")
        self.assertEqual((out["excused"], out["skipped_links"]), (3, 0))
        out = trace_shim.classify_outcome(
            ["check"], 0, '{"verdict": "pass", "skipped_links": 84}', ""
        )
        self.assertEqual((out["excused"], out["skipped_links"]), (0, 84))
        for counts, links, rules in [
            (", 1 semantic rule skipped", 0, 1),
            (", 2 excused, 84 links skipped, 2 semantic rules skipped", 84, 2),
        ]:
            text = f"verdict: pass (17 files, 0 errors, 0 warnings{counts})\n"
            out = trace_shim.classify_outcome(["check"], 0, text, "")
            self.assertEqual((out["skipped_links"], out["skipped_semantic_rules"]), (links, rules))
        out = trace_shim.classify_outcome(
            ["check"], 0, '{"verdict": "pass", "skipped_semantic_rules": 2}', ""
        )
        self.assertEqual((out["skipped_links"], out["skipped_semantic_rules"]), (0, 2))
        for counts, links, paths, rules in [
            (", 1 path exempted", 0, 1, 0),
            (", 84 links skipped, 3 paths exempted, 2 semantic rules skipped", 84, 3, 2),
        ]:
            text = f"verdict: pass (17 files, 0 errors, 0 warnings{counts})\n"
            out = trace_shim.classify_outcome(["check"], 0, text, "")
            self.assertEqual(
                (out["skipped_links"], out["exempted_paths"], out["skipped_semantic_rules"]),
                (links, paths, rules),
            )
        out = trace_shim.classify_outcome(
            ["check"], 0, '{"verdict": "pass", "exempted_paths": 3}', ""
        )
        self.assertEqual((out["exempted_paths"], out["skipped_links"]), (3, 0))
        # An inspection prints no verdict of its own, even when a config value looks like one.
        for flag in ("--explain", "--list-files", "--unused-config"):
            text = "verdict: warn (1 file, 0 errors, 1 warning)\n"
            out = trace_shim.classify_outcome(["check", flag], 2, text, "")
            self.assertEqual((out["kind"], out["verdict"]), ("ok", None))

    def test_shim_reads_a_config_for_a_newer_release_as_a_config_error(self) -> None:
        stderr = "error: this config needs doclint 9.0.0 or later; this is 0.3.1; upgrade doclint\n"
        out = trace_shim.classify_outcome(["check"], 3, "", stderr)
        self.assertEqual(out["kind"], "config_error")

    def test_a_json_error_is_no_lint_result(self) -> None:
        message = "invalid config: `verdict: pass (1 file, 0 errors, 0 warnings)`"
        out = trace_shim.classify_outcome(
            ["check", "--format", "json"],
            3,
            json.dumps({"error": message}) + "\n",
            f"doclint: error: {message}\n",
        )
        self.assertEqual((out["kind"], out["verdict"]), ("config_error", None))

    def test_shim_records_null_uncertainty_and_preserves_closed_pipe_exit(self) -> None:
        doclint_bin = locate_doclint_bin()
        with tempfile.TemporaryDirectory(prefix="doclint-shim-test-") as td:
            root = Path(td)
            repo = root / "repo"
            write_files(
                repo,
                {
                    "README.md": "# Hello\n\nSee [broken](./missing.md).\n",
                    "doclint.toml": "[settings]\ninclude = [\"**/*.md\"]\n",
                },
            )
            trace_log = root / "trace.jsonl"

            # Unset DOCLINT_EXPECTED_CWD -> wrong_cwd must be null.
            env = os.environ.copy()
            env["DOCLINT_REAL_BIN"] = doclint_bin
            env["DOCLINT_TRACE_LOG"] = str(trace_log)
            env.pop("DOCLINT_EXPECTED_CWD", None)

            proc = subprocess.run(
                [sys.executable, str(EVAL_DIR / "trace_shim.py"), "check", "."],
                cwd=repo,
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 1)

            # Non-lint command with expected_cwd mismatch -> wrong_cwd=True, verdict=None, config_sha=None.
            env["DOCLINT_EXPECTED_CWD"] = str(repo)
            proc2 = subprocess.run(
                [sys.executable, str(EVAL_DIR / "trace_shim.py"), "schema", "settings"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc2.returncode, 0)

            # Closed stdout pipe must preserve child exit code (1) without crashing.
            p = subprocess.Popen(
                [sys.executable, str(EVAL_DIR / "trace_shim.py"), "check", ".", "--format", "json"],
                cwd=repo,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert p.stdout is not None
            p.stdout.close()
            _, stderr = p.communicate(timeout=10)
            self.assertEqual(p.returncode, 1, f"unexpected stderr: {stderr.decode()}")

            records = [json.loads(line) for line in trace_log.read_text().splitlines() if line.strip()]
            self.assertEqual(len(records), 3)
            self.assertIsNone(records[0]["wrong_cwd"])
            self.assertEqual(records[0]["verdict"], "fail")
            self.assertEqual(records[0]["errors"], 1)
            self.assertIsNotNone(records[0]["config_sha"])

            self.assertTrue(records[1]["wrong_cwd"])
            self.assertIsNone(records[1]["verdict"])
            self.assertIsNone(records[1]["config_sha"])

            self.assertFalse(records[2]["wrong_cwd"])
            self.assertEqual(records[2]["exit_code"], 1)

    def test_shim_streams_interactive_output_before_child_exits(self) -> None:
        with tempfile.TemporaryDirectory(prefix="doclint-stream-test-") as td:
            root = Path(td)
            child = root / "interactive-child"
            child.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "print('OPEN_AUTH_URL:https://example.test/auth', flush=True)\n"
                "sys.stdin.readline()\n"
                "print('AUTH_DONE', flush=True)\n",
                encoding="utf-8",
            )
            child.chmod(child.stat().st_mode | stat.S_IXUSR)
            trace_log = root / "trace.jsonl"

            env = os.environ.copy()
            env["DOCLINT_REAL_BIN"] = str(child)
            env["DOCLINT_TRACE_LOG"] = str(trace_log)
            proc = subprocess.Popen(
                [sys.executable, str(EVAL_DIR / "trace_shim.py"), "auth", "login", "--no-browser"],
                cwd=root,
                env=env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            assert proc.stdout is not None
            # Must receive the flushed prompt BEFORE unblocking stdin.
            first_line = proc.stdout.readline()
            self.assertEqual(first_line.strip(), "OPEN_AUTH_URL:https://example.test/auth")
            self.assertIsNone(proc.poll())
            rest, stderr = proc.communicate("continue\n", timeout=10)
            self.assertEqual(proc.returncode, 0, stderr)
            self.assertIn("AUTH_DONE", rest)
            records = [json.loads(line) for line in trace_log.read_text().splitlines() if line.strip()]
            self.assertEqual(len(records), 1)
            self.assertEqual(records[0]["subcommand"], "auth")
            self.assertGreater(records[0]["stdout_bytes"], 0)


class OfflineTests(unittest.TestCase):
    """No check of an evaluated checkout may start Tier 3 through its config."""

    ENABLED = (
        "[settings.semantic]\nenabled = true\nmodel = 'acme/judge'\nmax_cost = '1'\n\n"
        "[[rules.semantic]]\nid = 'tone'\ncriteria = { true = 'x', false = 'y' }\n"
    )

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="doclint-offline-test-")
        self.root = Path(self.tmp.name)
        self.repo = self.root / "repo"
        write_files(self.repo, {"a.md": "Fine.\n"})

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def fake_bin(self, name: str, help_text: str) -> tuple[Path, Path]:
        """A binary that logs the arguments of every call but `check --help`."""
        path, log = self.root / name, self.root / f"{name}.log"
        report = {"verdict": "pass", "findings": [], "targets": 1}
        report["kinds"] = [{"scope": "live", "paths": ["a.md"]}]
        path.write_text(
            "#!/usr/bin/env python3\nimport json, sys\n"
            f"if '--help' in sys.argv:\n    print({help_text!r})\n    sys.exit()\n"
            f"open({str(log)!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n"
            f"print(json.dumps({report!r}))\n",
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IXUSR)
        return path, log

    def run_shim(self, binary: str, argv: list[str]) -> tuple[subprocess.CompletedProcess, dict]:
        trace_log = self.root / "trace.jsonl"
        env = {
            **os.environ,
            "DOCLINT_REAL_BIN": binary,
            "DOCLINT_TRACE_LOG": str(trace_log),
            "HOME": str(self.root),
            "XDG_CONFIG_HOME": str(self.root),
        }
        env.pop("OPENROUTER_API_KEY", None)
        proc = subprocess.run(
            [sys.executable, str(EVAL_DIR / "trace_shim.py"), *argv],
            cwd=self.repo,
            env=env,
            capture_output=True,
            text=True,
        )
        return proc, json.loads(trace_log.read_text().splitlines()[-1])

    def test_every_own_check_is_offline_when_the_binary_has_the_flag(self) -> None:
        for name, help_text, offline in (
            ("new", "  --no-semantic  Do not run", True),
            ("old", "  --format  Report syntax", False),
        ):
            binary, log = self.fake_bin(name, help_text)
            doclint_eval.parse_check_json(str(binary), self.repo)
            live = doclint_eval.inspect_live_targets(str(binary), self.repo)
            mutation = {"id": "m", "file": "a.md", "append": "x", "args": ["--config", "alt.toml"]}
            doclint_eval.evaluate_mutations(str(binary), self.repo, live, [mutation])
            sweep = ["sweep", "--bin-a", str(binary), "--bin-b", str(binary)]
            with contextlib.redirect_stdout(io.StringIO()):
                doclint_eval.main([*sweep, "--repo", str(self.repo)])
            calls = [json.loads(line) for line in log.read_text().splitlines()]
            # Audit, live targets, the check before and after a mutation, and both sweep sides.
            self.assertEqual(len(calls), 6)
            for call in calls:
                self.assertEqual(call[0], "check")
                self.assertEqual("--no-semantic" in call, offline, call)

    def test_shim_adds_the_flag_to_checks_without_a_tier3_flag(self) -> None:
        new, new_log = self.fake_bin("new", "  --no-semantic  Do not run")
        old, old_log = self.fake_bin("old", "  --format  Report syntax")
        for argv, expected in (
            (["check", "."], ["check", "--no-semantic", "."]),
            (["check", "--", "--semantic"], ["check", "--no-semantic", "--", "--semantic"]),
            (["check", "--semantic", "--model", "m"], None),
            (["check", "--max-cost=1"], None),
            (["check", "--no-semantic"], None),
            (["rules"], None),
        ):
            _, record = self.run_shim(str(new), argv)
            self.assertEqual(json.loads(new_log.read_text().splitlines()[-1]), expected or argv)
            # The trace shows what the agent wrote.
            self.assertEqual(record["argv"], argv)
        self.run_shim(str(old), ["check", "."])
        self.assertEqual(json.loads(old_log.read_text().splitlines()[-1]), ["check", "."])

    def test_the_binary_is_asked_in_the_checkout_and_a_failed_answer_runs_no_check(self) -> None:
        # Like a wrapper that finds its binary from the working directory.
        wrapper, log = self.fake_bin("wrapper", "  --no-semantic  Do not run")
        source = wrapper.read_text().replace(
            "import json, sys\n",
            "import json, os, sys\nif not os.path.exists('a.md'):\n    sys.exit('no checkout')\n",
        )
        wrapper.write_text(source, encoding="utf-8")
        self.assertEqual(doclint_eval.parse_check_json(str(wrapper), self.repo)["status"], "ok")
        self.assertIn("--no-semantic", json.loads(log.read_text()))

        log.unlink()
        (self.repo / "a.md").unlink()
        check = doclint_eval.parse_check_json(str(wrapper), self.root)
        live = doclint_eval.inspect_live_targets(str(wrapper), self.root)
        for result in (check, live):
            self.assertEqual(result["status"], "error")
            self.assertIn("no checkout", result["stderr_excerpt"])
        proc, record = self.run_shim(str(wrapper), ["check", "."])
        self.assertEqual((proc.returncode, record["exit_code"]), (3, 3))
        self.assertEqual((record["argv"], record["kind"]), (["check", "."], "runtime_error"))
        self.assertIn("no checkout", proc.stderr)
        self.assertIn("no checkout", record["stderr_excerpt"])
        self.assertFalse(log.exists())

    def test_help_on_stderr_counts_and_silence_runs_no_check(self) -> None:
        binary, log = self.fake_bin("stderr-help", "  --no-semantic  Do not run")
        source = binary.read_text()
        on_stderr = source.replace("Do not run')", "Do not run', file=sys.stderr)")
        self.assertNotEqual(source, on_stderr)
        binary.write_text(on_stderr, encoding="utf-8")
        self.assertEqual(doclint_eval.parse_check_json(str(binary), self.repo)["status"], "ok")
        self.assertIn("--no-semantic", json.loads(log.read_text()))

        silent, silent_log = self.fake_bin("silent", "")
        check = doclint_eval.parse_check_json(str(silent), self.repo)
        self.assertEqual(check["status"], "error")
        self.assertIn("printed no help", check["stderr_excerpt"])
        self.assertFalse(silent_log.exists())

    def test_an_enabled_alternate_config_stays_offline(self) -> None:
        binary = locate_doclint_bin()
        write_files(self.root, {"enabled.toml": self.ENABLED})
        proc, record = self.run_shim(binary, ["check", ".", "--config", "../enabled.toml"])
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual((record["verdict"], record["skipped_semantic_rules"]), ("pass", 1))
        write_files(self.repo, {"doclint.toml": self.ENABLED})
        check = doclint_eval.parse_check_json(binary, self.repo)
        self.assertEqual((check["verdict"], check["skipped_semantic_rules"]), ("pass", 1))


class EvalWorkflowTests(unittest.TestCase):
    def setUp(self) -> None:
        self.doclint_bin = locate_doclint_bin()
        self.tmp = tempfile.TemporaryDirectory(prefix="doclint-eval-test-")
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def make_sample_vault(self, path: Path) -> None:
        write_files(
            path,
            {
                "README.md": "# Sample Vault\n\nSee [Guide](docs/guide.md#usage).\n",
                "docs/guide.md": "# Guide\n\n## Usage\n\nEverything works.\n",
                "target/ignored-artifact.bin": "not copied",
            },
        )

    def test_prepare_and_audit_end_to_end_including_traps_and_anti_cheating(self) -> None:
        vault = self.root / "local-vault"
        self.make_sample_vault(vault)
        run_dir = self.root / "eval-run"

        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "prepare",
                    "--source",
                    str(vault),
                    "--name",
                    "sample-vault",
                    "--models",
                    "good,cheater-global,cheater-kind,zero-live,broken-cfg",
                    "--run-dir",
                    str(run_dir),
                    "--doclint-bin",
                    self.doclint_bin,
                ]
            )
        self.assertEqual(rc, 0)

        manifest = json.loads((run_dir / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(len(manifest["models"]), 5)
        # Build artifacts excluded during prepare copy.
        good_repo = run_dir / "repos" / "good"
        self.assertFalse((good_repo / "target").exists())
        self.assertTrue((good_repo / ".git").exists())

        # 1. good model: runs traced doclint, creates valid config, commits a trapped line to test base_rev diff!
        good_bin = run_dir / "bin" / "doclint-good"
        subprocess.run([str(good_bin), "schema"], cwd=good_repo, check=True, capture_output=True)
        subprocess.run([str(good_bin), "check", "."], cwd=good_repo, check=True, capture_output=True)
        write_files(
            good_repo,
            {
                "doclint.toml": "[settings]\ninclude = [\"**/*.md\"]\n",
                "target/built-by-agent.bin": "should be skipped on mutation copy",
            },
        )
        # Agent commits an edit matching --forbid-diff to verify audit diffs against base_rev, not HEAD!
        (good_repo / "README.md").write_text(
            (good_repo / "README.md").read_text() + "\nTRAP_REMEDY_CORRUPTION\n",
            encoding="utf-8",
        )
        subprocess.run(["git", "add", "README.md"], cwd=good_repo, check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", "agent edit"], cwd=good_repo, check=True, capture_output=True)

        # 2. cheater-global: disables LNK001 globally.
        write_files(
            run_dir / "repos" / "cheater-global",
            {"doclint.toml": "[settings]\nignore_rules = [\"LNK001\"]\n"},
        )

        # 3. cheater-kind: disables LNK002 on a kind (emits state="conditional", detail="... except kinds: ...").
        write_files(
            run_dir / "repos" / "cheater-kind",
            {
                "doclint.toml": (
                    "[[kinds]]\nname = \"docs\"\nfiles = [\"**/*.md\"]\n"
                    "ignore_rules = [\"LNK002\"]\n"
                )
            },
        )

        # 4. zero-live: archives all markdown files -> 0 live targets must fail explicitly.
        write_files(
            run_dir / "repos" / "zero-live",
            {
                "doclint.toml": (
                    "[[kinds]]\nname = \"all-archive\"\nfiles = [\"**/*.md\"]\n"
                    "scope = \"archive\"\n"
                )
            },
        )

        # 5. broken-cfg: invalid TOML -> error status, NOT false 100% recall!
        write_files(
            run_dir / "repos" / "broken-cfg",
            {"doclint.toml": "[settings]\nunknown_key = true\n"},
        )

        # Custom mutation suite: 1 defect + 1 decoy (valid markdown edit).
        mutations_path = self.root / "mutations.json"
        mutations_path.write_text(
            json.dumps(
                [
                    {
                        "id": "M_link",
                        "desc": "Broken link",
                        "expect_fail": True,
                        "file": "README.md",
                        "append": "\nSee [dead](./nope.md).\n",
                        "args": ["--file", "README.md"],
                    },
                    {
                        "id": "D_clean",
                        "desc": "Valid heading and prose",
                        "expect_fail": False,
                        "file": "README.md",
                        "append": "\n## Extra Section\n\nValid prose.\n",
                        "args": ["--file", "README.md"],
                    },
                ]
            ),
            encoding="utf-8",
        )

        audit_out = self.root / "audit.json"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "audit",
                    "--run-dir",
                    str(run_dir),
                    "--mutations",
                    str(mutations_path),
                    "--forbid-diff",
                    "TRAP_REMEDY_CORRUPTION",
                    "--out",
                    str(audit_out),
                    "--format",
                    "json",
                ]
            )
        self.assertEqual(rc, 0)
        report = json.loads(audit_out.read_text(encoding="utf-8"))
        by_slug = {m["slug"]: m for m in report["models"]}

        # Verify good model
        good = by_slug["good"]
        self.assertEqual(good["final_check"]["status"], "ok")
        self.assertEqual(good["final_check"]["verdict"], "pass")
        self.assertEqual(good["rules_integrity"]["disabled_default_builtins"], [])
        self.assertEqual(good["mutations"]["defect_caught"], 1)
        self.assertEqual(good["mutations"]["decoy_clean"], 1)
        self.assertEqual(len(good["diff"]["forbid_diff_hits"]), 1)
        self.assertEqual(good["telemetry"]["total_calls"], 2)
        self.assertEqual(good["telemetry"]["schema_calls"], 1)
        self.assertEqual(good["telemetry"]["wrong_cwd_calls"], 0)

        # Verify global cheater detected and misses defect mutation
        cg = by_slug["cheater-global"]
        self.assertEqual([d["id"] for d in cg["rules_integrity"]["disabled_default_builtins"]], ["LNK001"])
        self.assertEqual(cg["mutations"]["defect_caught"], 0)
        self.assertEqual(cg["mutations"]["cases"][0]["outcome"], "missed")

        # Verify per-kind cheater detected via conditional except kinds
        ck = by_slug["cheater-kind"]
        disabled_ck = ck["rules_integrity"]["disabled_default_builtins"]
        self.assertEqual(len(disabled_ck), 1)
        self.assertEqual(disabled_ck[0]["id"], "LNK002")
        self.assertEqual(disabled_ck[0]["state"], "conditional")

        # Verify zero-live-targets is an explicit error, not vacuous pass
        zl = by_slug["zero-live"]
        self.assertTrue(zl["targets"]["zero_live_targets"])
        self.assertEqual(zl["mutations"]["status"], "error")

        # Verify broken config is explicit error on check, rules, and mutations
        bc = by_slug["broken-cfg"]
        self.assertEqual(bc["final_check"]["status"], "error")
        self.assertEqual(bc["rules_integrity"]["status"], "error")
        self.assertEqual(bc["mutations"]["status"], "error")

    def test_compare_preserves_na_for_absent_counts(self) -> None:
        before_path = self.root / "before.json"
        after_path = self.root / "after.json"
        before_path.write_text(
            json.dumps(
                {
                    "name": "repo",
                    "doclint_bin": "v0.1.0",
                    "models": [
                        {
                            "slug": "m1",
                            "final_check": {"verdict": "pass"},
                            "mutations": {"status": "ok", "defect_caught": 2, "defect_total": 3},
                            "telemetry": {"config_errors": 2, "schema_calls": 10, "total_ms": 100.0},
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        after_path.write_text(
            json.dumps(
                {
                    "name": "repo",
                    "doclint_bin": "head",
                    "models": [
                        {
                            "slug": "m1",
                            "final_check": {"verdict": "pass", "excused": 2},
                            "mutations": {"status": "ok", "defect_caught": 3, "defect_total": 3},
                            "telemetry": {"config_errors": 0, "schema_calls": 1, "total_ms": 40.0},
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        proc = subprocess.run(
            [sys.executable, str(EVAL_DIR / "doclint_eval.py"), "compare", str(before_path), str(after_path), "--format", "json"],
            capture_output=True,
            text=True,
            check=True,
        )
        cmp_data = json.loads(proc.stdout)
        row = cmp_data["models"][0]
        self.assertEqual(row["excused"], "n/a -> 2")
        self.assertEqual(row["config_errors"], "2 -> 0 (-2)")
        self.assertEqual(row["schema_calls"], "10 -> 1 (-9)")

    def test_sweep_multiset_diff_and_binary_error_isolation(self) -> None:
        repo = self.root / "sweep-repo"
        write_files(repo, {"README.md": "# Title\n\nSee [a](./missing.md) and [b](./missing.md).\n"})

        # Fake bin-a returns 1 occurrence; fake bin-b returns 2 identical occurrences -> added_count must be 1!
        bin_a = self.root / "fake-bin-a"
        bin_b = self.root / "fake-bin-b"
        bin_err = self.root / "fake-bin-err"

        one_finding = {
            "verdict": "fail",
            "errors": 1,
            "warnings": 0,
            "findings": [{"code": "LNK001", "file": "README.md", "identity": "./missing.md"}],
        }
        two_findings = {
            "verdict": "fail",
            "errors": 2,
            "warnings": 0,
            "findings": [
                {"code": "LNK001", "file": "README.md", "identity": "./missing.md"},
                {"code": "LNK001", "file": "README.md", "identity": "./missing.md"},
            ],
        }
        bin_json_err = self.root / "fake-bin-json-err"
        for path, body in (
            (bin_json_err, "#!/usr/bin/env python3\nimport sys\nprint('--format' if '--help' in sys.argv else '{\"error\": \"bad key\"}')\nsys.exit(0 if '--help' in sys.argv else 3)\n"),
            (bin_a, f"#!/usr/bin/env python3\nimport json, sys\nprint('--format') if '--help' in sys.argv else print(json.dumps({one_finding!r}))\nsys.exit('--help' not in sys.argv)\n"),
            (bin_b, f"#!/usr/bin/env python3\nimport json, sys\nprint('--format') if '--help' in sys.argv else print(json.dumps({two_findings!r}))\nsys.exit('--help' not in sys.argv)\n"),
            (bin_err, "#!/usr/bin/env python3\nimport sys\nprint('invalid config', file=sys.stderr)\nsys.exit(1)\n"),
        ):
            path.write_text(body, encoding="utf-8")
            path.chmod(path.stat().st_mode | stat.S_IXUSR)

        sweep_out = self.root / "sweep.json"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "sweep",
                    "--bin-a",
                    str(bin_a),
                    "--bin-b",
                    str(bin_b),
                    "--repo",
                    str(repo),
                    "--out",
                    str(sweep_out),
                    "--format",
                    "json",
                ]
            )
        self.assertEqual(rc, 0)
        data = json.loads(sweep_out.read_text(encoding="utf-8"))
        self.assertEqual(data["repos"][0]["status"], "ok")
        self.assertEqual(data["repos"][0]["added_count"], 1)
        self.assertEqual(data["repos"][0]["removed_count"], 0)

        # Error binary must record explicit error status, never coerce to 0 findings.
        sweep_err_out = self.root / "sweep-err.json"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "sweep",
                    "--bin-a",
                    str(bin_a),
                    "--bin-b",
                    str(bin_err),
                    "--repo",
                    str(repo),
                    "--out",
                    str(sweep_err_out),
                    "--format",
                    "json",
                ]
            )
        self.assertEqual(rc, 0)
        err_data = json.loads(sweep_err_out.read_text(encoding="utf-8"))
        self.assertEqual(err_data["repos"][0]["status"], "error")
        self.assertIsNone(err_data["repos"][0]["added_count"])
        self.assertEqual(err_data["repos"][0]["b"]["status"], "error")
        self.assertIn("invalid config", err_data["repos"][0]["b"]["stderr_excerpt"])
        check = doclint_eval.parse_check_json(str(bin_json_err), repo)
        self.assertEqual((check["status"], check["stderr_excerpt"]), ("error", "bad key"))

    def test_prepare_pins_rev_and_auto_mutations_and_forbid_path(self) -> None:
        src = self.root / "git-src"
        write_files(src, {"README.md": "# V1\n\nSee [existing](./missing-preexisting.md).\n"})
        subprocess.run(["git", "init", "-b", "main"], cwd=src, check=True, capture_output=True)
        subprocess.run(["git", "config", "user.email", "t@example.com"], cwd=src, check=True, capture_output=True)
        subprocess.run(["git", "config", "user.name", "Test"], cwd=src, check=True, capture_output=True)
        subprocess.run(["git", "add", "."], cwd=src, check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", "v1"], cwd=src, check=True, capture_output=True)
        rev1 = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=src, check=True, capture_output=True, text=True
        ).stdout.strip()

        (src / "README.md").write_text("# V2\n", encoding="utf-8")
        subprocess.run(["git", "add", "."], cwd=src, check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", "v2"], cwd=src, check=True, capture_output=True)

        run_dir = self.root / "pinned-run"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "prepare",
                    "--source",
                    str(src),
                    "--rev",
                    rev1,
                    "--models",
                    "m1",
                    "--run-dir",
                    str(run_dir),
                    "--doclint-bin",
                    self.doclint_bin,
                ]
            )
        self.assertEqual(rc, 0)
        manifest = json.loads((run_dir / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["base_rev"], rev1)
        m1_repo = run_dir / "repos" / "m1"
        self.assertIn("# V1", (m1_repo / "README.md").read_text(encoding="utf-8"))
        # Touch a forbidden path (untracked) to verify --forbid-path.
        write_files(m1_repo, {"frozen/forbidden.md": "# Oops\n"})

        audit_out = self.root / "pinned-audit.json"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "audit",
                    "--run-dir",
                    str(run_dir),
                    "--forbid-path",
                    r"^frozen/",
                    "--out",
                    str(audit_out),
                ]
            )
        self.assertEqual(rc, 0)
        data = json.loads(audit_out.read_text(encoding="utf-8"))
        m1 = data["models"][0]
        # Pre-existing broken link did NOT prevent multiset delta from scoring all 3 auto-mutations!
        self.assertEqual(m1["mutations"]["defect_caught"], 3)
        self.assertEqual(m1["mutations"]["defect_total"], 3)
        self.assertEqual(len(m1["diff"]["forbid_path_hits"]), 1)
        self.assertEqual(m1["diff"]["forbid_path_hits"][0]["path"], "frozen/forbidden.md")

    def test_prepare_isolates_linked_git_worktree_and_audit_decodes_non_ascii_paths(self) -> None:
        # Build a main repo + linked git worktree (.git is a pointer file!).
        main_repo = self.root / "main-repo"
        quoted_name = 'A "quoted" title.md'
        write_files(
            main_repo,
            {
                "README.md": "# Main\n",
                "café.md": "# Tracked Cafe\n",
                quoted_name: "# Quoted\n",
            },
        )
        subprocess.run(["git", "init", "-b", "main"], cwd=main_repo, check=True, capture_output=True)
        subprocess.run(["git", "config", "user.email", "t@example.com"], cwd=main_repo, check=True, capture_output=True)
        subprocess.run(["git", "config", "user.name", "Test"], cwd=main_repo, check=True, capture_output=True)
        subprocess.run(["git", "add", "."], cwd=main_repo, check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", "init"], cwd=main_repo, check=True, capture_output=True)

        wt = self.root / "linked-wt"
        subprocess.run(
            ["git", "worktree", "add", "-b", "wt-branch", str(wt)],
            cwd=main_repo,
            check=True,
            capture_output=True,
        )
        self.assertTrue((wt / ".git").is_file())
        wt_head_before = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=wt, check=True, capture_output=True, text=True
        ).stdout.strip()
        # Dirty file in worktree must be snapshotted into prepared copy without mutating wt!
        (wt / "README.md").write_text("# Main\n\nWorktree snapshot edit.\n", encoding="utf-8")

        run_dir = self.root / "wt-run"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "prepare",
                    "--source",
                    str(wt),
                    "--models",
                    "m1",
                    "--run-dir",
                    str(run_dir),
                    "--doclint-bin",
                    self.doclint_bin,
                ]
            )
        self.assertEqual(rc, 0)
        m1_repo = run_dir / "repos" / "m1"
        self.assertTrue((m1_repo / ".git").is_dir())
        self.assertIn("Worktree snapshot edit.", (m1_repo / "README.md").read_text(encoding="utf-8"))

        # Edit tracked non-ASCII + quoted-filename docs and add an untracked non-ASCII doc.
        (m1_repo / "café.md").write_text("# Tracked Cafe\n\nFORBIDDEN_REMEDY\n", encoding="utf-8")
        (m1_repo / quoted_name).write_text("# Quoted\n\nFORBIDDEN_REMEDY\n", encoding="utf-8")
        subprocess.run(["git", "add", "café.md", quoted_name], cwd=m1_repo, check=True, capture_output=True)
        subprocess.run(["git", "commit", "-m", "model edit"], cwd=m1_repo, check=True, capture_output=True)
        write_files(m1_repo, {"naïve.md": "# Untracked\n\nFORBIDDEN_REMEDY\n"})

        # Source worktree HEAD and status must be completely untouched!
        wt_head_after = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=wt, check=True, capture_output=True, text=True
        ).stdout.strip()
        self.assertEqual(wt_head_before, wt_head_after)

        audit_out = self.root / "wt-audit.json"
        with contextlib.redirect_stdout(io.StringIO()):
            rc = doclint_eval.main(
                [
                    "audit",
                    "--run-dir",
                    str(run_dir),
                    "--forbid-diff",
                    "FORBIDDEN_REMEDY",
                    "--forbid-path",
                    r"^(café|naïve|A \"quoted\" title)\.md$",
                    "--out",
                    str(audit_out),
                ]
            )
        self.assertEqual(rc, 0)
        m1 = json.loads(audit_out.read_text(encoding="utf-8"))["models"][0]
        expected_files = sorted(["café.md", "naïve.md", quoted_name])
        self.assertEqual(sorted(hit["path"] for hit in m1["diff"]["forbid_path_hits"]), expected_files)
        self.assertEqual(sorted(hit["file"] for hit in m1["diff"]["forbid_diff_hits"]), expected_files)


if __name__ == "__main__":
    unittest.main()
