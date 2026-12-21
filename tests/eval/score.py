"""The measures of DESIGN section 17, worked out from what each question got back. No network."""
import re

# Name, what it measures, the pass-1 target, and whether the value must be at least or at most it.
TARGETS = [
    ("retrieval", "Correct passage in top 8", 90, "at least"),
    ("refused", "Absent questions refused", 90, "at least"),
    ("wrongly_refused", "Answerable questions wrongly refused", 10, "at most"),
    ("supported", "Displayed claims supported (judged by hand)", 95, "at least"),
    ("quotes", "Drafted quotes present in cited passage, for claims shown", 100, "at least"),
]
def plain(text):
    """Letters and digits only: extraction differs in spacing, hyphens, quote marks and line ends."""
    return re.sub(r"[\W_]+", "", text.lower())


def holds(texts, passage):
    return any(plain(passage) in plain(text) for text in texts)


def refused(record):
    return record["outcome"] == "not_in_material"


def share(items, good):
    """(how many are good, how many there are)."""
    return sum(1 for item in items if good(item)), len(items)


def quote_share(records):
    """(quotes found, quotes of claims shown), from what the api logged for each answer."""
    counts = [r["quotes"] for r in records if r.get("quotes")]
    return sum(c["found"] for c in counts), sum(c["quotes"] for c in counts)


def measures(records):
    """Each measure as (count, total). Questions that ended in an error are left out of all of them."""
    done = [r for r in records if r["outcome"] != "error"]
    searched = [r for r in done if r["found"] is not None]
    judged = [c for r in done for c in r["claims"] if c["supported"] is not None]
    return {
        "retrieval": share(searched, lambda r: r["found"]),
        "refused": share([r for r in done if r["kind"] == "absent"], refused),
        "wrongly_refused": share([r for r in done if r["kind"] == "answerable"], refused),
        "supported": share(judged, lambda c: c["supported"]),
        "quotes": quote_share(done),
    }


def line(name, target, way, counted):
    goal = f"target {'>=' if way == 'at least' else '<='} {target}%"
    count, total = counted
    if not total:
        return f"{name}: not measured ({goal})"
    value = 100 * count / total
    met = value >= target if way == "at least" else value <= target
    return f"{name}: {value:.0f}% ({count}/{total}), {goal}, {'met' if met else 'MISSED'}"


def report(records, rate_limited):
    counted = measures(records)
    lines = [line(*row[1:], counted[row[0]]) for row in TARGETS]
    partial = [r for r in records if r["kind"] == "partial"]
    outcomes = [r["outcome"] for r in partial]
    lines.append("Partial questions: " + ", ".join(f"{outcomes.count(o)} {o}" for o in sorted(set(outcomes))))
    errors = sum(1 for r in records if r["outcome"] == "error")
    lines.append(f"Questions: {len(records)}, errors: {errors}, rate-limited tries (429): {rate_limited}")
    return "\n".join(lines)
