#!/usr/bin/env python3
"""Fails on any switch-off of a check outside tests: Rust allow and expect attributes,
and in the web code eslint-disable, svelte-ignore and the TypeScript ignore comments.
A rule that is in the way is a sign the code should change, not the rule.
Test code (tests/ and #[cfg(test)] modules) may keep them. Run from the repository root."""
import pathlib
import re
import sys

RUST = re.compile(r"#!?\[\s*(allow|expect)\s*\(")
WEB = re.compile(r"eslint-disable|svelte-ignore|@ts-ignore|@ts-expect-error|@ts-nocheck")


def rust_files():
    for path in sorted([*pathlib.Path("src").rglob("*.rs"), *pathlib.Path("crates").rglob("*.rs")]):
        if path.exists():
            yield path


def web_files():
    for path in sorted(pathlib.Path("web/src").rglob("*")):
        if path.suffix in {".ts", ".js", ".svelte", ".astro", ".mjs"} and ".test." not in path.name:
            yield path


def test_start(lines):
    """The line where a #[cfg(test)] module starts, or none. Everything after it is test code."""
    for n, line in enumerate(lines):
        if re.match(r"\s*#\[cfg\(test\)\]", line):
            return n
    return len(lines)


def main():
    problems = []
    for path in rust_files():
        lines = path.read_text().split("\n")
        for n, line in enumerate(lines[: test_start(lines)], 1):
            if RUST.search(line):
                problems.append(f"{path}:{n}: {line.strip()}")
    for path in web_files():
        for n, line in enumerate(path.read_text().split("\n"), 1):
            if WEB.search(line):
                problems.append(f"{path}:{n}: {line.strip()}")
    for problem in problems:
        print(f"{problem}\n  not allowed outside tests: change the code, not the rule")
    if problems:
        sys.exit(1)
    print("exceptions: ok")


main()
