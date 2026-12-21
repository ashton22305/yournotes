#!/usr/bin/env python3
"""docs/contracts.md and the code must describe the same service: the browser-facing routes, and the
error codes with their status and whether to retry. Run from the repository root."""
import glob
import re
import sys

METHODS = ("get", "post", "put", "patch", "delete")


def balanced(text, start):
    """The text inside the parentheses that open at text[start]."""
    depth = 0
    for i in range(start, len(text)):
        depth += text[i] == "("
        depth -= text[i] == ")"
        if depth == 0:
            return text[start + 1 : i]
    sys.exit("unbalanced parentheses")


def code_routes():
    found = set()
    for path in glob.glob("src/**/*.rs", recursive=True) + glob.glob("crates/*/src/**/*.rs", recursive=True):
        if path.endswith("fake_provider.rs"):
            continue
        text = open(path).read()
        tests = re.search(r"#\[cfg\((all\()?test\b", text)  # tests close each file
        text = text[: tests.start()] if tests else text
        for m in re.finditer(r"\.route\(", text):
            inner = balanced(text, m.end() - 1)
            route = re.match(r'\s*"([^"]+)"\s*,(.*)', inner, re.S)
            url, handlers = route.group(1), route.group(2)
            if url.startswith("/internal/") or url in ("/health", "/parse"):
                continue
            for method in re.findall(r"(?<![\w])(" + "|".join(METHODS) + r")\(", handlers):
                found.add((method.upper(), url))
    return found


def doc_routes(text):
    section = text[text.index("## Browser-facing HTTP"): text.index("## Shapes")]
    found = set()
    for line in section.splitlines():
        cell = re.match(r"\| (`[^|]*?`) \|", line)
        if not cell or "/" not in cell.group(1):
            continue
        cell = cell.group(1)
        url = re.search(r"(/[^\s`?]*)", cell).group(1)
        for method in re.findall(r"`?(GET|POST|PUT|PATCH|DELETE)\b", cell):
            found.add((method, url))
    return found


# The names of the statuses the error codes map to, as axum spells them.
HTTP = {
    "UNAUTHORIZED": 401,
    "FORBIDDEN": 403,
    "NOT_FOUND": 404,
    "CONFLICT": 409,
    "PAYLOAD_TOO_LARGE": 413,
    "UNPROCESSABLE_ENTITY": 422,
    "TOO_MANY_REQUESTS": 429,
    "INTERNAL_SERVER_ERROR": 500,
    "BAD_GATEWAY": 502,
    "SERVICE_UNAVAILABLE": 503,
}


def code_errors():
    text = open("crates/core/src/error.rs").read()
    names = {}
    status = re.search(r"pub fn status_code\(&self\) -> [\w:]+ \{(.*?)\n    \}", text, re.S).group(1)
    for arm in re.finditer(r"((?:Code::\w+\s*\|?\s*)+)=>\s*StatusCode::(\w+)", status):
        for variant in re.findall(r"Code::(\w+)", arm.group(1)):
            names[variant] = {"status": HTTP[arm.group(2)]}
    retry = re.search(r"retryable: matches!\(code, ([^)]*)\)", text).group(1)
    retryable = set(re.findall(r"Code::(\w+)", retry))
    snake = lambda s: re.sub(r"(?<!^)(?=[A-Z])", "_", s).lower()
    return {snake(v): (d["status"], v in retryable) for v, d in names.items()}


def doc_errors(text):
    section = text[text.index("## Errors"): text.index("## Browser-facing HTTP")]
    found = {}
    for m in re.finditer(r"\| `(\w+)` \| (\d+) \|.*\| (yes|no) \|$", section, re.M):
        found[m.group(1)] = (int(m.group(2)), m.group(3) == "yes")
    return found


def compare(kind, code, docs, problems):
    for item in sorted(code - docs if isinstance(code, set) else set(code) - set(docs)):
        problems.append(f"{kind} {item} is in the code but not in docs/contracts.md")
    for item in sorted(docs - code if isinstance(code, set) else set(docs) - set(code)):
        problems.append(f"{kind} {item} is in docs/contracts.md but not in the code")


def main():
    text = open("docs/contracts.md").read()
    problems = []
    code, docs = code_routes(), doc_routes(text)
    compare("route", code, docs, problems)
    code, docs = code_errors(), doc_errors(text)
    compare("error code", code, docs, problems)
    for name in sorted(set(code) & set(docs)):
        if code[name] != docs[name]:
            problems.append(f"error code {name}: the code says (status, retryable) {code[name]}, the docs say {docs[name]}")
    print("\n".join(problems) if problems else f"contracts: ok ({len(code)} error codes, {len(doc_routes(text))} routes)")
    sys.exit(1 if problems else 0)


main()
