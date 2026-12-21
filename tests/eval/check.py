#!/usr/bin/env python3
"""Checks the evaluation without a stack or a model: the questions' counts, that each quoted passage
is in its document, and the scoring and retrying on made-up answers. The PDF is read with pdftotext;
without it, its passages are reported as unchecked.
"""
import collections, html, json, shutil, subprocess, zipfile, re

from evaluate import HERE, RATE_LIMITED, answer_of, ask
from score import holds, measures, report


def office(path):
    """The text of a .docx or .pptx: its XML with the tags taken out."""
    with zipfile.ZipFile(path) as archive:
        parts = sorted(n for n in archive.namelist() if re.match(r"word/document|ppt/slides/slide\d", n))
        xml = "".join(archive.read(n).decode() for n in parts)
    return [html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"</(w|a):p>", "\n", xml)))]


def texts(path):
    """The document's text, or None if it cannot be read here."""
    if path.suffix in (".txt", ".md"):
        return [path.read_text()]
    if path.suffix in (".docx", ".pptx"):
        return office(path)
    if path.suffix == ".pdf":
        if not shutil.which("pdftotext"):
            return None
        return [subprocess.run(["pdftotext", str(path), "-"], capture_output=True, text=True, check=True).stdout]
    # The old formats keep their text as runs of 8-bit or UTF-16 characters.
    raw = path.read_bytes()
    return [raw.decode("cp1252", "ignore"), raw.decode("utf-16-le", "ignore"), raw[1:].decode("utf-16-le", "ignore")]


def check_questions():
    asked = json.loads((HERE / "questions.json").read_text())
    counted = collections.Counter(q["kind"] for q in asked), collections.Counter(q["split"] for q in asked)
    assert counted == ({"answerable": 35, "partial": 10, "absent": 15}, {"tune": 40, "held-out": 20}), counted
    read = {path.name: texts(path) for path in (HERE / "corpus").iterdir()}
    unchecked = [q["id"] for q in asked if q["doc"] and read[q["doc"]] is None]
    missing = [q["id"] for q in asked if q["doc"] and q["id"] not in unchecked and not holds(read[q["doc"]], q["passage"])]
    assert not missing, f"passages not in their document: {missing}"
    print(f"passages found; unchecked here (no pdftotext): {unchecked or 'none'}")


class Busy:
    """Answers 429 a set number of times, then an answer."""

    def __init__(self, busy):
        self.busy = busy

    def ask(self, _conversation, _question):
        self.busy -= 1
        if self.busy >= 0:
            return "error", {"code": "unavailable", "message": RATE_LIMITED}
        claim = {"text": "A claim.", "kind": "stated", "citations": [1]}
        message = {"outcome": "answered", "claims": [claim],
                   "citations": [{"number": 1, "title": "a.txt", "location": {"lines": [1, 2]}}]}
        return "result", {"messages": [{}, message]}


def check_scoring():
    waits = []
    kind, body, limited = ask(Busy(2), "c", "q", waits.append)
    assert (kind, limited, waits) == ("result", 2, [15, 30]), (kind, limited, waits)
    assert ask(Busy(99), "c", "q", waits.append)[2] == 6
    outcome, _, claims = answer_of(kind, body)
    claims[0]["supported"] = True
    records = [
        {"kind": "answerable", "outcome": outcome, "found": True, "claims": claims, "quotes": {"quotes": 2, "found": 2}},
        {"kind": "answerable", "outcome": "not_in_material", "found": False, "claims": []},
        {"kind": "absent", "outcome": "not_in_material", "found": None, "claims": []},
        {"kind": "absent", "outcome": "error", "found": None, "claims": []},
    ]
    assert measures(records) == {"retrieval": (1, 2), "refused": (1, 1), "wrongly_refused": (1, 2), "supported": (1, 1), "quotes": (2, 2)}
    said = report(records, 8)
    assert "50% (1/2), target <= 10%, MISSED" in said and "429): 8" in said, said
    print("scoring and retrying: ok")


if __name__ == "__main__":
    check_questions()
    check_scoring()
