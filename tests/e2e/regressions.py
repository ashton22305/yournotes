#!/usr/bin/env python3
"""One check per fault found in review, against the running test stack. Run after run.py.

  tests/e2e/regressions.py
"""
import datetime, socket, ssl, sys, time, uuid
from concurrent.futures import ThreadPoolExecutor

from run import Person, check, compose, pdf, upload, wait_for

RUN = uuid.uuid4().hex[:8]
MODEL = {"name": "Shared", "base_url": "http://fake:8080/v1", "model": "fake", "context_size": 16000}
LINES = ["Respiration", "The mitochondrion is the main site of aerobic respiration."]


def sql(query):
    return compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-v", "ON_ERROR_STOP=1",
                   "-tAc", query).stdout.strip()


def student(admin, name):
    email = f"{name}-{RUN}@example.com"
    admin.call("POST", "/api/admin/accounts", {"email": email}, expect=201)
    person = Person()
    check(person.sign_in(email) == 303, "sign-in")
    notebook = person.call("POST", "/api/notebooks", {"name": name}, expect=201)["id"]
    status, f = upload(person, notebook, "lecture.pdf", pdf(LINES))
    check(status == 202, f"upload: {status} {f}")
    wait_for(person, f["id"], "ready")
    conversation = person.call("POST", f"/api/notebooks/{notebook}/conversations", expect=201)["id"]
    return person, email, notebook, conversation


def stopping_the_worker_hands_the_job_back(admin):
    person, _, notebook, _ = student(admin, "stop")
    status, f = upload(person, notebook, "slow.pdf", pdf(["slow-embed " + RUN, "A line about osmosis and membranes."]))
    check(status == 202, f"upload: {status} {f}")
    for _ in range(60):
        if person.call("GET", f"/api/sources/{f['id']}", expect=200)["status"] == "processing":
            break
        time.sleep(0.5)
    time.sleep(2)
    try:
        started = time.monotonic()
        compose("stop", "worker")
        took = time.monotonic() - started
        state = sql(f"SELECT state || ' ' || failures FROM job WHERE source_id = '{f['id']}'")
        check(took < 8 and state == "queued 0", f"stop took {took:.1f}s and left the job '{state}'")
    finally:
        compose("start", "worker")
    wait_for(person, f["id"], "ready")


def a_file_just_under_the_limit_is_accepted(admin):
    person, _, notebook, _ = student(admin, "big")
    status, _, raw = person.raw("POST", f"/api/notebooks/{notebook}/sources?filename=big.pdf",
                                b"%PDF-1.4\n" + b" " * 102_000_000, {"Content-Type": "application/pdf"})
    check(status == 202, f"a 102,000,000 byte file: {status} {raw[:200]!r}")


def two_people_can_use_the_shared_model_at_once(admin):
    people = [student(admin, "first"), student(admin, "second")]

    def ask(who):
        kind, result = who[0].ask(who[3], "Where does aerobic respiration happen slow-chat?")
        check(kind == "result", f"ask: {result}")

    started = time.monotonic()
    ask(people[0])
    alone = time.monotonic() - started
    started = time.monotonic()
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(ask, people))
    together = time.monotonic() - started
    check(together < alone * 1.5, f"one question took {alone:.1f}s, two at once took {together:.1f}s")


def a_reasoning_model_can_be_added_and_used(admin):
    person, email, _, conversation = student(admin, "reasoning")
    compose("run", "--rm", "migrate", "migrate", "grant", email, "fake", "8080")
    own = person.call("POST", "/api/endpoints", {**MODEL, "name": "mine", "model": "fake-reasoning", "reasoning": True}, expect=201)
    person.call("PUT", "/api/endpoints/choice", {"choice": own["id"]}, expect=204)
    kind, result = person.ask(conversation, "Where does aerobic respiration happen?")
    check(kind == "result" and result["messages"][1]["outcome"] == "answered", f"answer: {result}")


def an_unreadable_reply_still_counts(admin):
    person, email, _, conversation = student(admin, "usage")
    used = f"SELECT coalesce(sum(tokens), 0) FROM shared_usage JOIN account a ON a.id = account_id WHERE a.email = '{email}'"
    before = int(sql(used))
    person.ask(conversation, "Where does aerobic respiration happen unreadable-reply?")
    after = int(sql(used))
    check(after > before, f"usage stayed at {after}")


def a_grant_goes_to_the_live_account(admin):
    email = f"again-{RUN}@example.com"
    sql(f"INSERT INTO account (entra_oid, email, deleted_at) VALUES ('old-{RUN}', '{email}', now())")
    live = admin.call("POST", "/api/admin/accounts", {"email": email}, expect=201)["id"]
    compose("run", "--rm", "migrate", "migrate", "grant", email, "example.internal", "9999")
    got = sql(f"SELECT account_id FROM private_grant JOIN account a ON a.id = account_id WHERE a.email = '{email}'")
    check(got == live, f"granted to {got}, not the live account {live}")


def used_tokens(email, what="coalesce(sum(tokens), 0)"):
    return int(sql(f"SELECT {what} FROM shared_usage JOIN account a ON a.id = account_id WHERE a.email = '{email}'"))


def signing_out_mid_answer_still_counts(admin):
    person, email, _, conversation = student(admin, "signout")
    with ThreadPoolExecutor(1) as pool:
        asking = pool.submit(person.ask, conversation, "Where does aerobic respiration happen slow-chat?")
        time.sleep(2)
        person.call("POST", "/api/auth/logout")
        asking.result()
    time.sleep(1)
    check(used_tokens(email) > 0, "nothing was counted")


def a_broken_reply_still_counts(admin):
    person, email, _, conversation = student(admin, "broken")
    person.ask(conversation, "Where does aerobic respiration happen broken-reply?")
    check(used_tokens(email) > 0, "nothing was counted")


def questions_sent_together_cannot_pass_the_limit(admin):
    person, email, _, conversation = student(admin, "burst")
    sql(f"INSERT INTO shared_usage (account_id, tokens) SELECT id, 1999999 FROM account WHERE email = '{email}'")
    with ThreadPoolExecutor(3) as pool:
        list(pool.map(lambda _: person.ask(conversation, "Where does aerobic respiration happen slow-chat?"), range(3)))
    calls = used_tokens(email, "count(*)") - 1
    check(calls == 1, f"{calls} calls were made with one token left")


def the_limit_message_gives_the_later_time(admin):
    person, email, _, conversation = student(admin, "both")
    sql(f"INSERT INTO shared_usage (account_id, tokens, used_at) SELECT id, 5000000, now() - interval '1 hour' "
        f"FROM account WHERE email = '{email}'")
    kind, result = person.ask(conversation, "Where does aerobic respiration happen?")
    check(kind == "error" and result["code"] == "rate_limited", f"{result}")
    free = datetime.datetime.fromisoformat(result["retry_at"].replace("Z", "+00:00"))
    wait = free - datetime.datetime.now(datetime.timezone.utc)
    check(wait > datetime.timedelta(hours=6), f"told to come back in {wait}")


def abandoned_uploads_free_their_slots(admin):
    person, email, notebook, _ = student(admin, "leave")
    session = "; ".join(f"{c.name}={c.value}" for c in person.jar)
    context = ssl.create_default_context()
    context.check_hostname, context.verify_mode = False, ssl.CERT_NONE
    open_ones = []
    for n in range(2):
        s = context.wrap_socket(socket.create_connection(("localhost", 8443)), server_hostname="localhost")
        head = (f"POST /api/notebooks/{notebook}/sources?filename=left{n}.pdf HTTP/1.1\r\nHost: localhost:8443\r\n"
                f"Origin: https://localhost:8443\r\nCookie: {session}\r\nContent-Type: application/pdf\r\n"
                f"Content-Length: 20000000\r\n\r\n")
        s.sendall(head.encode() + b"%PDF-1.4\n" + b" " * 6_000_000)
        open_ones.append(s)
    time.sleep(2)
    waiting = (f"SELECT count(*) FROM source s JOIN account a ON a.id = s.account_id "
               f"WHERE a.email = '{email}' AND s.status = 'uploading'")
    check(sql(waiting) == "2", "the uploads never started")
    for s in open_ones:
        s.close()
    time.sleep(3)
    left = sql(waiting)
    check(left == "0", f"{left} abandoned uploads still hold a slot")


def use_own(admin, name, model, reasoning=False):
    person, email, _, conversation = student(admin, name)
    compose("run", "--rm", "migrate", "migrate", "grant", email, "fake", "8080")
    own = person.call("POST", "/api/endpoints", {**MODEL, "name": "mine", "model": model, "context_size": 8192,
                       "reasoning": reasoning},
                      expect=201)
    person.call("PUT", "/api/endpoints/choice", {"choice": own["id"]}, expect=204)
    kind, result = person.ask(conversation, "Where does aerobic respiration happen?")
    check(kind == "result" and result["messages"][1]["outcome"] == "answered", f"answer: {result}")
    return own


def a_model_that_thinks_within_the_usual_settings_can_answer(admin):
    own = use_own(admin, "thinker", "fake-thinker", reasoning=True)
    check(own["capabilities"]["reasoning"], "the reasoning setting was lost")


def a_small_reasoning_model_is_not_overfilled(admin):
    use_own(admin, "small", "fake-small-reasoning", reasoning=True)


def main():
    admin = Person()
    check(admin.sign_in("admin@example.com") == 303, "admin sign-in")
    compose("run", "--rm", "migrate", "migrate", "grant", "shared", "fake", "8080")
    admin.call("PUT", "/api/endpoints/shared", MODEL, expect=200)
    failed = 0
    for test in [stopping_the_worker_hands_the_job_back, a_file_just_under_the_limit_is_accepted,
                 two_people_can_use_the_shared_model_at_once, a_reasoning_model_can_be_added_and_used,
                 an_unreadable_reply_still_counts, a_grant_goes_to_the_live_account,
                 signing_out_mid_answer_still_counts, a_broken_reply_still_counts,
                 questions_sent_together_cannot_pass_the_limit, the_limit_message_gives_the_later_time,
                 abandoned_uploads_free_their_slots, a_model_that_thinks_within_the_usual_settings_can_answer,
                 a_small_reasoning_model_is_not_overfilled]:
        if sys.argv[1:] and test.__name__ not in sys.argv[1:]:
            continue
        try:
            test(admin)
            print("ok:", test.__name__.replace("_", " "), flush=True)
        except (SystemExit, Exception) as e:
            failed += 1
            print("FAIL:", test.__name__.replace("_", " "), "-", str(e)[:300], flush=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
