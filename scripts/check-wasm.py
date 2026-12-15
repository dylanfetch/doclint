#!/usr/bin/env python3
"""Check the portable dependency boundary and build the standalone module offline."""

import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = "wasm32-unknown-unknown"
WASM = ("--target", TARGET)
PORTABLE = ("-p", "doclint", "--no-default-features")
ADAPTER = ("-p", "doclint-wasm")
SEMANTIC = r"ureq|rustls|webpki|aws-lc|ring|openssl|native-tls|getrandom|sha2"
NATIVE = (
    r"clap|ignore|walkdir|rayon|crossbeam|cc|cmake|find-msvc-tools|bindgen|"
    r"wasi\w*|wit-bindgen|wasm-bindgen|js-sys|web-sys"
)


def cargo(action: str, *args: str, capture: bool = False) -> str:
    cmd = ["cargo", action, "--locked", *args]
    print("+", *cmd, flush=True)
    env = {**os.environ, "CARGO_NET_OFFLINE": "true"}
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    path = env.get("PATH", "")
    if cargo_bin not in path.split(os.pathsep):
        env["PATH"] = f"{cargo_bin}{os.pathsep}{path}" if path else cargo_bin
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        check=True,
        text=True,
        env=env,
        stdout=subprocess.PIPE if capture else None,
    )
    return result.stdout or ""


def check_tree(*args: str, forbidden: str) -> None:
    tree = cargo("tree", *args, "-e", "normal,build", "--prefix", "none", capture=True)
    packages = {line.split()[0] for line in tree.splitlines() if line.strip()}
    if "doclint" not in packages:
        raise SystemExit("Missing doclint in dependency tree")
    unexpected = sorted(name for name in packages if re.match(rf"({forbidden})(?:[-_]|$)", name))
    if unexpected:
        raise SystemExit(f"Unexpected dependencies for {' '.join(args)}: {', '.join(unexpected)}")
    print("Checked", len(packages), "packages")


def main() -> None:
    cargo("check", *PORTABLE, *WASM)
    for package in (PORTABLE, ADAPTER):
        check_tree(*package, *WASM, forbidden=f"{NATIVE}|{SEMANTIC}")
    check_tree(*PORTABLE, "--features", "cli", forbidden=SEMANTIC)
    cargo("clippy", *ADAPTER, *WASM, "--", "-D", "warnings")
    cargo("build", *ADAPTER, "--release", *WASM)


if __name__ == "__main__":
    main()
