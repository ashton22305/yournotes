#!/usr/bin/env python3
"""Asks the questions of the grounding evaluation on the running test stack, with its shared model.

  scripts/setup --fake && docker compose up -d --build && scripts/seed-model   # see README.md
  tests/eval/evaluate.py                     # the 40 questions for tuning
  tests/eval/evaluate.py --held-out          # the 20 held back, only for a report
  tests/eval/evaluate.py --judged FILE       # the measures again, after judging claims by hand

Results go to tests/eval/results/, one dated file per run. To judge a claim, set its "supported" to
true or false there. No key is read or printed.
"""
import argparse, datetime, json, pathlib, sys, time, urllib.parse

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "e2e"))
from run import RUN, Person, check, compose  # noqa: E402  (the end-to-end test's browser)

from score import holds, report  # noqa: E402

# Seconds to wait after each rate-limited try of one question, before it counts as an error.
BACKOFF = (15, 30, 60, 120, 240)
RATE_LIMITED = "The model is rate limited. Try again."
# Seconds a file may take to be read and embedded on a small machine.
PROCESSING = 900


def questions(held_out):
    every = json.loads((HERE / "questions.json").read_text())
    return [q for q in every if (q["split"] == "held-out") == held_out]


def rate_limited(kind, body):
    """A busy model, not the person's own usage limit, which says when it frees up."""
    return kind == "error" and (body.get("message") == RATE_LIMITED
                                or body.get("code") == "rate_limited" and not body.get("retry_at"))


def ask(person, conversation, question, sleep=time.sleep):
    """The last event of the answer, and how many tries were rate limited."""
    for tries, wait in enumerate((*BACKOFF, None)):
        kind, body = person.ask(conversation, question)
        if not rate_limited(kind, body):
            return kind, body, tries
        if wait is not None:
            print(f"  rate limited, waiting {wait} s", flush=True)
            sleep(wait)
    return kind, body, len(BACKOFF) + 1


def sign_in():
    """An admin, and a fresh account for this run."""
    admin = Person()
    check(admin.sign_in("admin@example.com") == 303, "admin sign-in: is the test-provider stack up?")
    shared = admin.call("GET", "/api/endpoints", expect=200)["shared"]
    check(shared, "no shared model: run scripts/seed-model first")
    email = f"eval-{RUN}@example.com"
    account = admin.call("POST", "/api/admin/accounts", {"email": email}, expect=201)["id"]
    person = Person()
    check(person.sign_in(email) == 303, "evaluation sign-in")
    return person, account, shared["model"]


def remove_account(account):
    """Signed in again: a long run outlasts how recent an admin's sign-in must be. A failure here
    does not stop the report."""
    admin = Person()
    admin.sign_in("admin@example.com")
    status = admin.raw("DELETE", f"/api/admin/accounts/{account}")[0]
    if status != 204:
        print(f"warning: the run's account {account} was not deleted: {status}")


def upload(person, notebook, path):
    url = f"/api/notebooks/{notebook}/sources?" + urllib.parse.urlencode({"filename": path.name})
    status, _, raw = person.raw("POST", url, path.read_bytes(), {"Content-Type": "application/octet-stream"})
    check(status == 202, f"upload {path.name}: {status} {raw[:300]!r}")
    return json.loads(raw)["id"]


def wait_until_ready(person, name, file):
    deadline = time.monotonic() + PROCESSING
    while time.monotonic() < deadline:
        state = person.call("GET", f"/api/sources/{file}", expect=200)
        if state["status"] in ("ready", "failed"):
            check(state["status"] == "ready", f"{name} failed: {state['error']}")
            return
        time.sleep(2)
    check(False, f"{name} was not processed in {PROCESSING} s")


def add_corpus(person, asked):
    """A notebook with every document. Gives it and each document's file id."""
    notebook = person.call("POST", "/api/notebooks", {"name": "Evaluation"}, expect=201)["id"]
    files = {}
    for path in sorted((HERE / "corpus").iterdir()):
        files[path.name] = upload(person, notebook, path)
        wait_until_ready(person, path.name, files[path.name])
        print("ready:", path.name, flush=True)
    for q in (q for q in asked if q["doc"]):
        units = person.call("GET", f"/api/sources/{files[q['doc']]}/text", expect=200)["units"]
        if not holds([u["text"] for u in units], q["passage"]):
            print(f"warning: question {q['id']}: its passage is not in one unit of {q['doc']} as the app read it")
    return notebook, files


def logged(account, since, event):
    """What the api last logged of one kind about this account's question, or None."""
    logs = compose("logs", "--no-color", "--no-log-prefix", "--since", since, "api").stdout
    events = [json.loads(line) for line in logs.splitlines() if f'"{event}"' in line]
    mine = [e for e in events if e.get("account_id") == account]
    return mine[-1] if mine else None


def chunk_texts(ids, file):
    """The text of those of the passages that are from this file. Ids are the app's own UUIDs."""
    if not ids:
        return []
    listed = ",".join(f"'{i}'" for i in ids if set(i) <= set("0123456789abcdef-"))
    query = f"SELECT to_json(body) FROM chunk WHERE source_id = '{file}' AND id IN ({listed})"
    out = compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-tAc", query).stdout
    return [json.loads(line) for line in out.splitlines() if line]


def answer_of(kind, body):
    """Outcome, error message and the claims shown, each with where it cites."""
    if kind == "error":
        return "error", body.get("message"), []
    message = body["messages"][-1]
    places = {c["number"]: {"title": c["title"], "location": c["location"]} for c in message["citations"]}
    claims = [{"text": c["text"], "kind": c["kind"], "cites": [places[n] for n in c["citations"]],
               "supported": None} for c in message["claims"]]
    return message["outcome"], None, claims


def one(person, account, notebook, files, q):
    """The record of one question, asked in a conversation of its own, and its rate-limited tries."""
    conversation = person.call("POST", f"/api/notebooks/{notebook}/conversations", expect=201)["id"]
    since = datetime.datetime.now(datetime.timezone.utc).isoformat()
    kind, body, limited = ask(person, conversation, q["question"])
    outcome, error, claims = answer_of(kind, body)
    searched = logged(account, since, "passages_found") if q["doc"] else None
    ids = None if searched is None else searched["chunks"]
    checked = logged(account, since, "quotes_checked")
    quotes = None if checked is None else {"quotes": checked["quotes"], "found": checked["found"]}
    found = None if ids is None else holds(chunk_texts(ids, files[q["doc"]]), q["passage"])
    record = {**q, "outcome": outcome, "error": error, "found": found, "quotes": quotes, "claims": claims}
    return record, limited


def save(path, run):
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps(run, indent=1, ensure_ascii=False) + "\n")


def evaluate(held_out):
    asked = questions(held_out)
    person, account, model = sign_in()
    now = datetime.datetime.now()
    split = "held-out" if held_out else "tune"
    path = HERE / "results" / f"{now:%Y-%m-%d-%H%M%S}-{split}.json"
    run = {"date": now.isoformat(timespec="seconds"), "model": model, "split": split, "rate_limited": 0, "records": []}
    try:
        notebook, files = add_corpus(person, asked)
        for q in asked:
            record, limited = one(person, account, notebook, files, q)
            run["records"].append(record)
            run["rate_limited"] += limited
            save(path, run)  # after every question, so a stopped run keeps what it has
            print(f"{q['id']:>2} {q['kind']:<10} {record['outcome']}", flush=True)
    finally:
        remove_account(account)
    print(f"\nModel: {model}, {split} questions\n{report(run['records'], run['rate_limited'])}\nResults: {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--held-out", action="store_true", help="run the 20 held-out questions instead")
    parser.add_argument("--judged", metavar="FILE", type=pathlib.Path, help="report again from a results file")
    args = parser.parse_args()
    if not args.judged:
        return evaluate(args.held_out)
    run = json.loads(args.judged.read_text())
    print(report(run["records"], run["rate_limited"]))


if __name__ == "__main__":
    main()
