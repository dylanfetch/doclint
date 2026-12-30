#!/usr/bin/env python3
"""Transparent CLI telemetry shim for doclint evaluations.

Environment variables:
  DOCLINT_REAL_BIN       Absolute path or command name of the real doclint binary
                         (default: "doclint").
  DOCLINT_TRACE_LOG      JSONL file path to append one record per invocation.
  DOCLINT_EXPECTED_CWD   Optional expected working directory for the evaluated repo;
                         when unset, `wrong_cwd` is recorded as null.
"""

from __future__ import annotations

import functools
import hashlib
import json
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

CONFIG_SUBCOMMANDS = frozenset({"check", "lint-rubric", "rules", "models"})
ROOT_SUBCOMMANDS = frozenset({"check", "lint-rubric"})
VALUE_FLAGS = frozenset(
    {
        "--config",
        "--format",
        "--diff-base",
        "--file",
        "--model",
        "--max-cost",
        "--endpoint",
        "--rule",
        "--pass",
        "--fail",
        "--cases",
        "--repeat",
        "--path",
    }
)

# `check` flags whose output is no lint result, whatever a config value in it looks like.
INSPECT_FLAGS = frozenset({"--explain", "--list-files", "--unused-config"})

# `check` flags with which a call decides about Tier 3 itself.
TIER3_FLAGS = frozenset({"--semantic", "--no-semantic", "--model", "--max-cost", "--endpoint"})

TEXT_VERDICT_RE = re.compile(
    # Builds before 0.3.0 print no file count.
    r"verdict:\s+(\w+)\s+\((?:\d+\s+files?,\s+)?(\d+)\s+errors?,\s+(\d+)\s+warnings?"
    r"(?:,\s+(\d+)\s+excused)?"
    r"(?:,\s+(\d+)\s+links?\s+skipped)?"
    r"(?:,\s+(\d+)\s+paths?\s+exempted)?"
    r"(?:,\s+(\d+)\s+semantic\s+rules?\s+skipped)?\)"
)


class ProbeError(Exception):
    """`check --help` gave no answer on whether the binary can be kept offline."""


@functools.lru_cache(maxsize=None)
def offline_flags(doclint_bin: str, cwd: Path) -> tuple[str, ...]:
    """Flags that keep `check` in `cwd` offline whatever its config enables.

    Asks the binary, never the config: a call can name another `--config`, and an older
    build rejects the flag. Asks in `cwd`, because a wrapper may pick its binary there.
    """
    cmd = [doclint_bin, "check", "--help"]
    try:
        proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    except OSError as exc:
        raise ProbeError(f"cannot run `{doclint_bin}`: {exc}") from exc
    if proc.returncode != 0:
        raise ProbeError(f"`check --help` failed, so no check was run: {proc.stderr.strip()}")
    # A wrapper may keep stdout for reports and print the help on stderr.
    help_text = proc.stdout + proc.stderr
    if "--no-semantic" in help_text:
        return ("--no-semantic",)
    # Only the help of an older build proves that the flag is missing.
    if "--format" not in help_text:
        raise ProbeError("`check --help` printed no help, so no check was run")
    return ()


def offline_argv(doclint_bin: str, cwd: Path, argv: list[str]) -> list[str]:
    """`argv` with the offline flag, unless it is no check or has a Tier 3 flag itself."""
    if not argv or argv[0] != "check":
        return argv
    own = argv[1 : argv.index("--")] if "--" in argv else argv[1:]
    if any(arg.split("=", 1)[0] in TIER3_FLAGS for arg in own):
        return argv
    return ["check", *offline_flags(doclint_bin, cwd), *argv[1:]]


def resolve_config_path(cwd: Path, argv: list[str]) -> Path | None:
    """Resolve the config file doclint reads for this invocation, or None if unused."""
    if not argv or argv[0] not in CONFIG_SUBCOMMANDS:
        return None
    subcmd = argv[0]
    rest = argv[1:]
    if any(a in ("-h", "--help", "-V", "--version") for a in rest):
        return None

    explicit_cfg: str | None = None
    positional_root: str | None = None
    after_double_dash = False
    i = 0
    while i < len(rest):
        arg = rest[i]
        if after_double_dash:
            if positional_root is None:
                positional_root = arg
            i += 1
            continue
        if arg == "--":
            after_double_dash = True
            i += 1
            continue
        if arg == "--config" and i + 1 < len(rest):
            explicit_cfg = rest[i + 1]
            i += 2
            continue
        if arg.startswith("--config="):
            explicit_cfg = arg.split("=", 1)[1]
            i += 1
            continue
        if arg in VALUE_FLAGS and i + 1 < len(rest):
            i += 2
            continue
        if arg.startswith("-"):
            i += 1
            continue
        if positional_root is None:
            positional_root = arg
        i += 1

    if explicit_cfg is not None:
        cfg = Path(explicit_cfg)
        return cfg if cfg.is_absolute() else (cwd / cfg)

    if subcmd in ROOT_SUBCOMMANDS and positional_root is not None:
        root = Path(positional_root)
        base = root if root.is_absolute() else (cwd / root)
        return base / "doclint.toml"

    return cwd / "doclint.toml"


def hash_file_or_none(path: Path | None) -> str | None:
    if path is None or not path.is_file():
        return None
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()[:12]
    except OSError:
        return None


def classify_outcome(
    argv: list[str],
    returncode: int,
    stdout_text: str,
    stderr_text: str,
) -> dict[str, Any]:
    subcmd = argv[0] if argv else ""
    out: dict[str, Any] = {
        "subcommand": subcmd,
        "kind": "ok",
        "verdict": None,
        "errors": None,
        "warnings": None,
        "excused": None,
        "skipped_links": None,
        "exempted_paths": None,
        "skipped_semantic_rules": None,
    }

    lint_output = subcmd == "check" and INSPECT_FLAGS.isdisjoint(argv)
    if lint_output:
        stripped = stdout_text.strip()
        if stripped.startswith("{"):
            try:
                parsed = json.loads(stripped)
                if isinstance(parsed, dict) and "verdict" not in parsed:
                    # A failure under `--format json`; its message may look like a verdict.
                    lint_output = False
                elif isinstance(parsed, dict):
                    out["kind"] = "lint_result"
                    out["verdict"] = parsed.get("verdict")
                    out["errors"] = parsed.get("errors")
                    out["warnings"] = parsed.get("warnings")
                    # doclint leaves these counts out at zero.
                    out["excused"] = parsed.get("excused", 0)
                    out["skipped_links"] = parsed.get("skipped_links", 0)
                    out["exempted_paths"] = parsed.get("exempted_paths", 0)
                    out["skipped_semantic_rules"] = parsed.get("skipped_semantic_rules", 0)
                    return out
            except json.JSONDecodeError:
                pass
        match = TEXT_VERDICT_RE.search(stdout_text) if lint_output else None
        if match:
            out["kind"] = "lint_result"
            out["verdict"] = match.group(1)
            out["errors"] = int(match.group(2))
            out["warnings"] = int(match.group(3))
            out["excused"] = int(match.group(4) or 0)
            out["skipped_links"] = int(match.group(5) or 0)
            out["exempted_paths"] = int(match.group(6) or 0)
            out["skipped_semantic_rules"] = int(match.group(7) or 0)
            return out

    if returncode != 0 and stderr_text.strip():
        low = stderr_text.lower()
        if any(
            token in low
            for token in (
                "doclint.toml",
                "invalid config",
                "this config needs doclint",
                "toml parse error",
                "unknown field",
                "cannot read config",
            )
        ):
            out["kind"] = "config_error"
        elif any(
            token in low
            for token in ("usage:", "unexpected argument", "unrecognized", "invalid value")
        ):
            out["kind"] = "cli_usage_error"
        else:
            out["kind"] = "runtime_error"

    return out


def compute_wrong_cwd(cwd: Path, expected_raw: str | None) -> bool | None:
    if not expected_raw:
        return None
    try:
        actual = cwd.resolve()
        expected = Path(expected_raw).resolve()
    except OSError:
        return None
    return actual != expected and expected not in actual.parents


def pump_stream(pipe: Any, target: Any, buf: bytearray) -> None:
    """Forward child pipe bytes immediately to target while buffering for telemetry."""
    broken = False
    fd = pipe.fileno()
    try:
        while True:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            buf.extend(chunk)
            if not broken:
                try:
                    target.write(chunk)
                    target.flush()
                except BrokenPipeError:
                    broken = True
                    # Preserve doclint's closed-pipe contract without Python stderr noise.
                    try:
                        devnull = os.open(os.devnull, os.O_WRONLY)
                        os.dup2(devnull, target.fileno())
                        os.close(devnull)
                    except OSError:
                        pass
    finally:
        pipe.close()


def run_child(cmd: list[str]) -> tuple[int, bytearray, bytearray]:
    """Run `cmd`, streaming its output through, and return its status and that output."""
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert proc.stdout is not None and proc.stderr is not None
    stdout_buf = bytearray()
    stderr_buf = bytearray()
    t_out = threading.Thread(target=pump_stream, args=(proc.stdout, sys.stdout.buffer, stdout_buf))
    t_err = threading.Thread(target=pump_stream, args=(proc.stderr, sys.stderr.buffer, stderr_buf))
    t_out.start()
    t_err.start()
    returncode = proc.wait()
    t_out.join()
    t_err.join()
    return returncode, stdout_buf, stderr_buf


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    real_bin = os.environ.get("DOCLINT_REAL_BIN", "doclint")
    trace_log = os.environ.get("DOCLINT_TRACE_LOG", "")
    expected_cwd = os.environ.get("DOCLINT_EXPECTED_CWD")

    cwd = Path.cwd()
    cfg_path = resolve_config_path(cwd, args)

    t0 = time.monotonic()
    try:
        real_args = offline_argv(real_bin, cwd, args)
    except ProbeError as exc:
        # The call could start Tier 3, so it is refused.
        message = f"doclint trace shim: {exc}\n"
        sys.stderr.write(message)
        returncode, stdout_buf, stderr_buf = 3, bytearray(), bytearray(message.encode())
    else:
        t0 = time.monotonic()
        returncode, stdout_buf, stderr_buf = run_child([real_bin, *real_args])
    duration_ms = round((time.monotonic() - t0) * 1000.0, 2)

    if trace_log:
        stdout_text = stdout_buf.decode("utf-8", errors="replace")
        stderr_text = stderr_buf.decode("utf-8", errors="replace")
        record = {
            "ts": round(time.time(), 3),
            "argv": args,
            "cwd": str(cwd),
            "wrong_cwd": compute_wrong_cwd(cwd, expected_cwd),
            "exit_code": returncode,
            "duration_ms": duration_ms,
            "config_sha": hash_file_or_none(cfg_path),
            "stdout_bytes": len(stdout_buf),
            "stderr_excerpt": stderr_text[:600] if stderr_text else "",
            **classify_outcome(args, returncode, stdout_text, stderr_text),
        }
        log_path = Path(trace_log)
        log_path.parent.mkdir(parents=True, exist_ok=True)
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(record) + "\n")

    return returncode


if __name__ == "__main__":
    raise SystemExit(main())
