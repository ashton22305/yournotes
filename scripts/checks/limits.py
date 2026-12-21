#!/usr/bin/env python3
"""No limit is written in code: every number that is not 0, 1 or 2 must be listed with a reason in
scripts/checks/allowed-numbers.txt, or live in config/yournotes.toml.

Also checks that the config file and the Limits struct list the same keys, and that every value in
the config file appears in the limits table of docs/contracts.md (or is exempt, below).
Run from the repository root.
"""
import glob
import re
import sys

ALLOW = "scripts/checks/allowed-numbers.txt"
# Test fixtures never ship in a release image.
SKIP = {"src/bin/fake_provider.rs"}
SMALL = {"0", "1", "2", "0.0", "1.0"}


def blank_rust(text):
    """Removes comments and the inside of strings and chars, keeping line numbers."""
    out, i, n = [], 0, len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append("\n" * text.count("\n", i, j))
            i = j
        elif c == "r" and re.match(r'r#*"', text[i:i + 8]) and not (i and (text[i - 1].isalnum() or text[i - 1] == "_")):
            hashes = len(re.match(r"r(#*)", text[i:]).group(1))
            end = '"' + "#" * hashes
            j = text.find(end, i + 2 + hashes)
            j = n if j < 0 else j + len(end)
            out.append('""' + "\n" * text.count("\n", i, j))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            out.append('""' + "\n" * text.count("\n", i, j))
            i = j + 1
        elif c == "'":
            m = re.match(r"'(\\u\{[0-9a-fA-F_]+\}|\\.|[^\\'])'", text[i:])
            if m:
                out.append("' '")
                i += m.end()
            else:  # a lifetime
                out.append(c)
                i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


def blank_js(text):
    text = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), text, flags=re.S)
    text = re.sub(r"(?m)(^|\s)//.*", r"\1", text)
    text = re.sub(r"<!--.*?-->", lambda m: "\n" * m.group(0).count("\n"), text, flags=re.S)
    return text


NUMBER = re.compile(r"(?<![\w.$#])(?<![A-Za-z]-)(\d[\d_]*(?:\.\d+)?(?:e\d+)?)(?:[iuf](?:8|16|32|64|128|size))?\b")


def numbers(code):
    for n, line in enumerate(code.split("\n"), 1):
        for m in NUMBER.finditer(line):
            if m.group(1).replace("_", "") not in SMALL:
                yield n, line
                break


def allowed():
    rules = []
    for raw in open(ALLOW):
        raw = raw.strip()
        if not raw or raw.startswith("#"):
            continue
        head, _, reason = raw.rpartition(" | ")
        file, _, text = head.partition(" | ")
        parts = [file.strip(), text.strip(), reason.strip()]
        if not all(parts):
            sys.exit(f"{ALLOW}: each line is `file | text on the line | reason`: {raw}")
        rules.append(parts)
    return rules


def sources():
    """(path, text with comments and strings blanked, original text) for every file that ships."""
    for path in sorted(glob.glob("src/**/*.rs", recursive=True) + glob.glob("crates/*/src/**/*.rs", recursive=True)):
        if path in SKIP:
            continue
        text = open(path).read()
        cut = re.search(r"#\[cfg\((all\()?test\b", text)  # tests close each file
        yield path, blank_rust(text[: cut.start()] if cut else text), text
    for path in sorted(glob.glob("web/src/**/*", recursive=True)) + glob.glob("web/scripts/*.mjs"):
        if not re.search(r"\.(ts|svelte|astro|mjs)$", path):
            continue
        text = open(path).read()
        code = text
        if path.endswith((".svelte", ".astro")):  # leave the style blocks to the stylesheet
            code = re.sub(r"<style.*?</style>", lambda m: "\n" * m.group(0).count("\n"), code, flags=re.S)
        yield path, blank_js(code), text


def scan():
    rules, used, found = allowed(), set(), []
    for path, code, original in sources():
        lines = original.split("\n")
        for n, _ in numbers(code):
            line = lines[n - 1].strip()
            hit = next((i for i, (f, t, _) in enumerate(rules) if f == path and t in line), None)
            if hit is None:
                found.append(f"{path}:{n}: a number in code: {line}")
            else:
                used.add(hit)
    found += [f"{ALLOW}: no longer matches anything, remove it: {' | '.join(r[:2])}" for i, r in enumerate(rules) if i not in used]
    return found


def config_keys():
    keys = {}
    for line in open("config/yournotes.toml"):
        m = re.match(r"([a-z_0-9]+)\s*=\s*(.+?)\s*(#.*)?$", line)
        if m:
            keys[m.group(1)] = m.group(2)
    return keys


def struct_keys():
    text = open("crates/core/src/config.rs").read()
    body = re.search(r"pub struct Limits \{(.*?)\n\}", text, re.S).group(1)
    return re.findall(r"pub ([a-z_0-9]+):", body)


# Config keys whose value is not shown as a number in the contracts table, with where it is described.
NOT_IN_TABLE = {
    "max_file_mb": "shown as `100 MB`",
}


def docs():
    problems = []
    keys, fields = config_keys(), struct_keys()
    for k in sorted(set(keys) - set(fields)):
        problems.append(f"config/yournotes.toml has `{k}`, which Limits does not read")
    for k in sorted(set(fields) - set(keys)):
        problems.append(f"Limits reads `{k}`, which config/yournotes.toml does not set")
    text = open("docs/contracts.md").read()
    table = text[text.index("## Limits and timeouts"): text.index("## Configuration")]
    flat = table.replace(",", "").replace("_", "")
    for k, v in sorted(keys.items()):
        if not re.fullmatch(r"[\d_]+", v) or k in NOT_IN_TABLE:
            continue
        number = v.replace("_", "")
        if not re.search(rf"(?<![\d.]){number}(?![\d.])", flat):
            problems.append(f"docs/contracts.md limits table does not show {k} = {v}")
    return problems


if __name__ == "__main__":
    problems = scan() + docs()
    print("\n".join(problems) if problems else "limits: ok")
    sys.exit(1 if problems else 0)
