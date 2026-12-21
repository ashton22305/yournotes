#!/usr/bin/env python3
"""Uses the running test stack the way a person would, through the proxy.

  docker compose up -d --build && tests/e2e/run.py
"""
import json, ssl, subprocess, sys, time, urllib.error, urllib.parse, urllib.request, uuid
from http.cookiejar import CookieJar

ORIGIN = "https://localhost:8443"
TLS = ssl.create_default_context()
TLS.check_hostname, TLS.verify_mode = False, ssl.CERT_NONE  # the proxy's local certificate
RUN = uuid.uuid4().hex[:8]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Person:
    def __init__(self):
        self.jar = CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=TLS), urllib.request.HTTPCookieProcessor(self.jar), NoRedirect)

    def raw(self, method, url, body=None, headers=None):
        headers = dict(headers or {})
        if method != "GET":
            headers.setdefault("Origin", ORIGIN)
        if not url.startswith("http"):
            url = ORIGIN + url
        try:
            with self.opener.open(urllib.request.Request(url, body, headers, method=method), timeout=120) as r:
                return r.status, r.headers, r.read()
        except urllib.error.HTTPError as e:
            return e.code, e.headers, e.read()

    def call(self, method, path, body=None, expect=None):
        data = None if body is None else json.dumps(body).encode()
        status, _, raw = self.raw(method, path, data, {"Content-Type": "application/json"} if data else {})
        if expect is not None:
            check(status == expect, f"{method} {path}: {status} {raw[:300]!r}, expected {expect}")
        return json.loads(raw) if raw[:1] in (b"{", b"[") else None

    def sign_in(self, email):
        status, headers, raw = self.raw("GET", "/api/auth/login")
        check(status == 303, f"login: {status} {raw!r}")
        status, headers, raw = self.raw("GET", headers["Location"] + "&" + urllib.parse.urlencode({"email": email}))
        if status != 303:
            return status
        status, _, raw = self.raw("GET", headers["Location"])
        check(status == 303, f"callback: {status} {raw!r}")
        return 303

    def ask(self, conversation, question):
        status, _, raw = self.raw("POST", f"/api/conversations/{conversation}/messages",
                                  json.dumps({"question": question}).encode(), {"Content-Type": "application/json"})
        if status != 200:
            return "error", json.loads(raw)
        events = []
        for block in raw.decode().split("\n\n"):
            lines = dict(l.split(": ", 1) for l in block.splitlines() if l.startswith(("event: ", "data: ")))
            if "event" in lines:
                events.append((lines["event"], json.loads(lines["data"])))
        return events[-1]


def check(ok, what):
    if not ok:
        sys.exit(f"FAILED: {what}")


def step(what):
    print("ok:", what, flush=True)


def compose(*args, ok=True):
    docker = ["docker"] if subprocess.run(["docker", "info"], capture_output=True).returncode == 0 else ["sudo", "docker"]
    r = subprocess.run([*docker, "compose", *args], capture_output=True, text=True)
    check(not ok or r.returncode == 0, f"docker compose {args}: {r.stderr[-500:]}")
    return r



def pdf(*pages):
    """A minimal text PDF, one list of lines per page."""
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", None, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for lines in pages:
        text = "BT /F1 12 Tf 72 720 Td 16 TL " + " ".join(f"({l}) Tj T*" for l in lines) + " ET"
        objects.append(f"<< /Length {len(text)} >>\nstream\n{text}\nendstream".encode())
        content = len(objects)
        objects.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
                       f"/Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>".encode())
        kids.append(f"{len(objects)} 0 R")
    objects[1] = f"<< /Type /Pages /Kids [{' '.join(kids)}] /Count {len(kids)} >>".encode()
    out, offsets = bytearray(b"%PDF-1.4\n"), []
    for n, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{n} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    out += b"".join(f"{o:010} 00000 n \n".encode() for o in offsets)
    out += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    return bytes(out)


def wait_for(person, file_id, status):
    for _ in range(90):
        f = person.call("GET", f"/api/sources/{file_id}", expect=200)
        if f["status"] in ("ready", "failed"):
            check(f["status"] == status, f"file ended {f['status']}: {f['error']}")
            return f
        time.sleep(1)
    check(False, "file was never processed")


def upload(person, notebook, name, data):
    status, _, raw = person.raw("POST", f"/api/notebooks/{notebook}/sources?filename={name}", data,
                                {"Content-Type": "application/octet-stream"})
    return status, json.loads(raw)


def first_citation(person, notebook, question):
    """Asks in a new conversation and returns the answer's first citation."""
    conversation = person.call("POST", f"/api/notebooks/{notebook}/conversations", expect=201)["id"]
    kind, result = person.ask(conversation, question)
    check(kind == "result" and result["messages"][1]["outcome"] == "answered", f"{question}: {kind} {result}")
    return conversation, result["messages"][1]["citations"][0]


def text_files(student, other, notebook):
    guide = (b"# Photosynthesis\n\nChloroplasts capture light energy.\n\n"
             b"The Calvin cycle fixes carbon dioxide in the stroma.\n")
    plain = b"Osmosis moves water across a semipermeable membrane.\n"
    added = {}
    for name, data in [("guide.md", guide), ("osmosis.txt", plain)]:
        status, added[name] = upload(student, notebook, name, data)
        check(status == 202, f"upload {name}: {status} {added[name]}")
        wait_for(student, added[name]["id"], "ready")
    markdown = added["guide.md"]["id"]
    _, cited = first_citation(student, notebook, "Where does the Calvin cycle fix carbon dioxide?")
    check(cited["file"] == markdown and cited["note"] is None
          and cited["location"] == {"heading": "Photosynthesis", "paragraph": 2}, f"markdown citation: {cited}")
    _, cited = first_citation(student, notebook, "What moves water across a semipermeable membrane?")
    check(cited["file"] == added["osmosis.txt"]["id"] and cited["location"]["lines"][0] == 1, f"text citation: {cited}")
    shown = student.call("GET", f"/api/sources/{markdown}/text", expect=200)
    check(shown["title"] == "guide.md" and shown["units"][0]["location"] == {"heading": "Photosynthesis", "paragraph": 1}
          and "Calvin cycle" in shown["units"][0]["text"], f"text of the file: {shown}")
    status, headers, raw = student.raw("GET", f"/api/sources/{markdown}/original")
    check(status == 200 and raw == guide and headers["Content-Disposition"].startswith("attachment"),
          "a text file is downloaded, unchanged")
    other.call("GET", f"/api/sources/{markdown}/text", expect=404)
    for f in added.values():
        student.call("DELETE", f"/api/sources/{f['id']}", expect=204)


def wait_for_note(person, note_id):
    for _ in range(90):
        note = person.call("GET", f"/api/notes/{note_id}", expect=200)
        if note["status"] != "processing":
            check(note["status"] == "ready", f"note ended {note['status']}: {note['error']}")
            return note
        time.sleep(1)
    check(False, "note was never processed")


def notes(student, other, notebook):
    """Write, ask, edit, and open what the old answer saw."""
    first = {"title": "Plant notes", "body": "# Stomata\n\nGuard cells open and close the stomata.\n"}
    note = student.call("POST", f"/api/notebooks/{notebook}/notes", first, expect=201)["id"]
    version = wait_for_note(student, note)["version"]
    listed = student.call("GET", f"/api/notebooks/{notebook}/notes", expect=200)
    check([n["id"] for n in listed] == [note] and "body" not in listed[0], f"list: {listed}")
    conversation, cited = first_citation(student, notebook, "What do guard cells open and close?")
    check(cited["file"] is None and cited["note"] == {"id": note, "version": version} and cited["title"] == "Plant notes"
          and cited["location"] == {"heading": "Stomata", "paragraph": 1}, f"note citation: {cited}")

    second = {"title": "Plant notes", "body": "# Stomata\n\nGuard cells swell with water, so the stomata open.\n"}
    student.call("PATCH", f"/api/notes/{note}", second, expect=200)
    changed = wait_for_note(student, note)
    check(changed["version"] != version and changed["body"] == second["body"], f"edit: {changed}")
    old = student.call("GET", f"/api/notes/{note}/versions/{version}", expect=200)
    check(old["newer"] and old["created"] and "open and close" in old["units"][0]["text"], f"old version: {old}")
    check(not student.call("GET", f"/api/notes/{note}/versions/{changed['version']}", expect=200)["newer"],
          "the current version has no newer one")
    _, cited = first_citation(student, notebook, "Why do guard cells swell with water?")
    check(cited["note"] == {"id": note, "version": changed["version"]}, f"search uses the current version: {cited}")

    for method, path, body in [
        ("GET", f"/api/notebooks/{notebook}/notes", None),
        ("POST", f"/api/notebooks/{notebook}/notes", first),
        ("GET", f"/api/notes/{note}", None),
        ("PATCH", f"/api/notes/{note}", first),
        ("DELETE", f"/api/notes/{note}", None),
        ("GET", f"/api/notes/{note}/versions/{version}", None),
    ]:
        other.call(method, path, body, expect=404)

    student.call("DELETE", f"/api/notes/{note}", expect=204)
    kept = student.call("GET", f"/api/conversations/{conversation}/messages", expect=200)[1]["citations"][0]
    check(kept["note"] is None and kept["title"] == "Plant notes", f"citation outlives the note: {kept}")


FAKE = "http://localhost:8090"  # the test provider, as published to this machine


def set_page(name, html):
    request = urllib.request.Request(f"{FAKE}/pages/{name}", html.encode(), method="PUT")
    urllib.request.urlopen(request, timeout=30).close()
    return f"http://fake:8080/pages/{name}"  # as the fetcher reaches it


def links(student, other, notebook):
    """Add a page as a link, ask about it, refresh it, and open what the old answer saw."""
    name = f"stomata-{RUN}"
    url = set_page(name, "<nav>Menu</nav><h1>Stomata</h1><p>Guard cells open and close the stomata.</p>")
    add = f"/api/notebooks/{notebook}/links"
    first = student.call("POST", add, {"url": f"http://fake:8080/redirect?to={url}"}, expect=202)
    student.call("POST", add, {"url": f"http://fake:8080/redirect?to={url}"}, expect=409)
    student.call("POST", add, {"url": "http://127.0.0.1:8080/"}, expect=403)
    student.call("POST", add, {"url": "http://169.254.169.254/latest"}, expect=403)
    wait_for(student, first["id"], "ready")
    conversation, cited = first_citation(student, notebook, "What do guard cells open and close?")
    check(cited["file"] == first["id"] and cited["location"] == {"heading": "Stomata", "paragraph": 1}, f"link: {cited}")

    set_page(name, "<h1>Stomata</h1><p>Guard cells swell with water, so the stomata open.</p>")
    refresh = f"/api/links/{first['link']['id']}/refresh"
    other.call("POST", refresh, expect=404)
    other.call("POST", add, {"url": url}, expect=404)
    second = student.call("POST", refresh, expect=202)
    wait_for(student, second["id"], "ready")
    _, cited = first_citation(student, notebook, "Why do guard cells swell with water?")
    check(cited["file"] == second["id"], f"search uses the newest copy: {cited}")
    old = student.call("GET", f"/api/conversations/{conversation}/messages", expect=200)[1]["citations"][0]
    shown = student.call("GET", f"/api/sources/{old['file']}/text", expect=200)
    check(old["file"] == first["id"] and "open and close" in shown["units"][0]["text"], f"old copy: {shown}")
    check(student.call("GET", f"/api/sources/{first['id']}", expect=200)["link"]["newer"], "a newer copy exists")
    student.call("DELETE", f"/api/sources/{second['id']}", expect=204)
    student.call("GET", f"/api/sources/{first['id']}", expect=404)


def wait_for_quiz(person, quiz_id):
    for _ in range(90):
        quiz = person.call("GET", f"/api/quizzes/{quiz_id}", expect=200)
        if quiz["status"] != "processing":
            check(quiz["status"] == "ready", f"quiz ended {quiz['status']}: {quiz['error']}")
            return quiz
        time.sleep(1)
    check(False, "quiz was never made")


def quizzes(student, other, notebook, file_id):
    """Make one from a file, answer a question, and delete it."""
    wanted = {"count": 5, "files": [file_id], "notes": []}
    path = f"/api/notebooks/{notebook}/quizzes"
    other.call("POST", path, wanted, expect=404)
    quiz = student.call("POST", path, wanted, expect=202)["id"]
    made = wait_for_quiz(student, quiz)
    check(0 < made["questions"] < 5 and made["attempts"] == [], f"only what the file supports: {made}")
    attempt = student.call("POST", f"/api/quizzes/{quiz}/attempts", expect=201)
    question = attempt["questions"][0]
    check(question["answer"] is None and "page" not in json.dumps(attempt["questions"]),
          f"no key or source before answering: {attempt}")
    answers = f"/api/attempts/{attempt['id']}/answers"
    choice = {"question": question["id"], "choice": 0}
    answer = student.call("POST", answers, choice, expect=200)["answer"]
    check(answer["correct"] in range(4) and answer["citations"][0]["file"] == file_id, f"answered: {answer}")
    student.call("POST", answers, choice, expect=409)
    listed = student.call("GET", f"/api/quizzes/{quiz}", expect=200)["attempts"]
    check(len(listed) == 1 and listed[0]["answered"] == 1, f"attempts: {listed}")
    for method, target, body in [("GET", path, None), ("GET", f"/api/quizzes/{quiz}", None),
                                 ("GET", f"/api/attempts/{attempt['id']}", None), ("POST", answers, choice),
                                 ("POST", f"/api/quizzes/{quiz}/attempts", None),
                                 ("DELETE", f"/api/quizzes/{quiz}", None)]:
        other.call(method, target, body, expect=404)
    student.call("DELETE", f"/api/quizzes/{quiz}", expect=204)


def main():
    guest = Person()
    for _ in range(60):
        try:
            if guest.raw("GET", "/signin")[0] == 200:
                break
        except (urllib.error.URLError, ConnectionError):
            pass
        time.sleep(1)
    status, headers, _ = guest.raw("GET", "/signin")
    check(status == 200 and "default-src 'self'" in headers["Content-Security-Policy"], "sign-in page and CSP")
    guest.call("GET", "/api/notebooks", expect=401)
    check(guest.raw("GET", "/internal/chat")[0] == 404, "no internal route through the proxy")
    step("pages carry a CSP; signed-out calls are refused; internal routes are not exposed")

    compose("run", "--rm", "migrate", "migrate", "grant", "shared", "fake", "8080")
    admin = Person()
    check(admin.sign_in("admin@example.com") == 303, "admin sign-in")
    check(admin.call("GET", "/api/auth/me", expect=200)["is_admin"], "admin role")
    status, _, _ = admin.raw("POST", "/api/notebooks", b'{"name":"x"}',
                             {"Origin": "https://evil.example", "Content-Type": "application/json"})
    check(status == 403, "a write from another origin")
    model = {"name": "Shared", "base_url": "http://fake:8080/v1", "model": "fake", "context_size": 16000}
    admin.call("PUT", "/api/endpoints/shared", model, expect=200)
    step("an admin signs in and sets the shared model")

    email = f"student-{RUN}@example.com"
    added = admin.call("POST", "/api/admin/accounts", {"email": email}, expect=201)
    check(len(added["temporary_password"]) > 12, "temporary password")
    student = Person()
    check(student.sign_in(email) == 303, "student sign-in")
    student.call("GET", "/api/admin/accounts", expect=403)
    student.call("PUT", "/api/endpoints/shared", model, expect=403)
    check(student.call("GET", "/api/endpoints", expect=200)["shared"] == {"name": "Shared", "model": "fake"},
          "a student does not see where the shared model is")
    student.call("POST", "/api/endpoints", {**model, "name": "mine"}, expect=403)
    step("the admin adds a student, who cannot use admin routes or an ungranted private address")

    notebook = student.call("POST", "/api/notebooks", {"name": "Biology"}, expect=201)["id"]
    status, body = upload(student, notebook, "picture.png", b"\x89PNG\r\n\x1a\n\0\0\0")
    check(status == 422, f"a type that cannot be added: {status} {body}")
    lecture = pdf(["Cell division", "Mitosis produces two genetically identical daughter cells."],
                  ["Respiration", "The mitochondrion is the main site of aerobic respiration."])
    status, f = upload(student, notebook, "lecture.pdf", lecture)
    check(status == 202, f"upload: {status} {f}")
    done = wait_for(student, f["id"], "ready")
    check(done["pages"] == 2 and done["progress"]["chunks_embedded"] > 0, f"pages and chunks: {done}")
    status, body = upload(student, notebook, "again.pdf", lecture)
    check(status == 409, f"duplicate: {status} {body}")
    status, bad = upload(student, notebook, "broken.pdf", b"%PDF-1.4\nnothing else")
    wait_for(student, bad["id"], "failed")
    status, _, raw = student.raw("GET", f"/api/sources/{f['id']}/original")
    check(status == 200 and raw == lecture, "the original comes back unchanged")
    step("a PDF is processed to ready; unknown types, duplicates and damaged files are refused or failed")

    conversation = student.call("POST", f"/api/notebooks/{notebook}/conversations", expect=201)["id"]
    secret = "Where does aerobic respiration happen"
    kind, result = student.ask(conversation, secret + "?")
    check(kind == "result", f"ask: {kind} {result}")
    answer = result["messages"][1]
    check(answer["outcome"] == "answered" and answer["citations"][0]["location"] == {"page": 2}
          and answer["citations"][0]["file"] == f["id"] and "mitochondrion" in answer["claims"][0]["text"],
          f"answer: {answer}")
    check("files_not_ready" not in answer, "files that are not ready are left out without a word")
    kind, result = student.ask(conversation, "Who won the 1998 football championship?")
    check(kind == "result" and result["messages"][1]["outcome"] == "not_in_material", f"not covered: {result}")
    check(len(student.call("GET", f"/api/conversations/{conversation}/messages", expect=200)) == 4, "history saved")
    step("a question is answered with a page citation; an unrelated one is 'not in your material'")

    other_email = f"other-{RUN}@example.com"
    admin.call("POST", "/api/admin/accounts", {"email": other_email}, expect=201)
    other = Person()
    check(other.sign_in(other_email) == 303, "second student")
    for path in [f"/api/notebooks/{notebook}", f"/api/notebooks/{notebook}/sources", f"/api/sources/{f['id']}",
                 f"/api/sources/{f['id']}/original", f"/api/conversations/{conversation}/messages"]:
        other.call("GET", path, expect=404)
    # Every route that takes someone else's id, with every method it has: all "not found".
    for method, path, body in [
        ("PATCH", f"/api/notebooks/{notebook}", {"name": "x"}),
        ("GET", f"/api/notebooks/{notebook}/conversations", None),
        ("POST", f"/api/notebooks/{notebook}/conversations", None),
        ("PATCH", f"/api/sources/{f['id']}", {"title": "x"}),
        ("GET", f"/api/conversations/{conversation}", None),
        ("PATCH", f"/api/conversations/{conversation}", {"title": "x"}),
        ("DELETE", f"/api/conversations/{conversation}", None),
    ]:
        other.call(method, path, body, expect=404)
    status, _ = upload(other, notebook, "x.pdf", lecture)
    check(status == 404, f"uploading into another's notebook: {status}")
    other.call("DELETE", f"/api/sources/{f['id']}", expect=404)
    other.call("DELETE", f"/api/notebooks/{notebook}", expect=404)
    kind, result = other.ask(conversation, "What is mitosis?")
    check(kind == "error" and result["code"] == "not_found", f"asking in another's conversation: {result}")
    step("a second user cannot see, use or delete any of it")

    text_files(student, other, notebook)
    step("Markdown and text files are cited by heading or line, shown as text and downloaded")

    notes(student, other, notebook)
    step("a note is written, cited and edited; the old answer still opens the version it used")

    links(student, other, notebook)
    step("a link is read, cited and refreshed; the old answer still opens the copy it used; private addresses are refused")
    quizzes(student, other, notebook, f["id"])
    step("a quiz is made from a file and taken; the key comes only with an answer")

    student.call("DELETE", f"/api/sources/{f['id']}", expect=204)
    old = student.call("GET", f"/api/conversations/{conversation}/messages", expect=200)[1]["citations"][0]
    check(old["file"] is None and old["title"] == "lecture.pdf", f"citation outlives the file: {old}")
    step("deleting a file keeps the citation's name and page without a link")

    compose("run", "--rm", "migrate", "migrate", "grant", email, "fake", "8080")
    own = student.call("POST", "/api/endpoints", {**model, "name": "mine", "key": "sk-test-key"}, expect=201)
    check(own["has_key"] and "sk-test-key" not in json.dumps(own), "a key is never returned")
    other.call("PATCH", f"/api/endpoints/{own['id']}", {**model, "name": "x"}, expect=404)
    other.call("PUT", "/api/endpoints/choice", {"choice": own["id"]}, expect=404)
    changed = student.call("PATCH", f"/api/endpoints/{own['id']}", {**model, "name": "renamed", "revision": 1}, expect=200)
    check(changed["revision"] == 2 and changed["has_key"], f"edit keeps the key: {changed}")
    student.call("PATCH", f"/api/endpoints/{own['id']}", {**model, "base_url": "http://fake:8080/v1/x", "revision": 2}, expect=422)
    student.call("PUT", "/api/endpoints/choice", {"choice": own["id"]}, expect=204)
    status, f2 = upload(student, notebook, "second.pdf", lecture)
    check(status == 202, f"upload again: {status} {f2}")
    wait_for(student, f2["id"], "ready")
    kind, result = student.ask(conversation, "What is the mitochondrion?")
    check(kind == "result" and result["messages"][1]["outcome"] == "answered", f"own model: {result}")
    student.call("DELETE", f"/api/endpoints/{own['id']}", expect=204)
    kind, result = student.ask(conversation, "What is the mitochondrion?")
    check(kind == "error" and "Choose a model" in result["message"], f"no silent switch: {result}")
    step("a student can use their own model; deleting it does not switch them to the shared one")

    student.call("PUT", "/api/endpoints/choice", {"choice": "shared"}, expect=204)
    compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-v", "ON_ERROR_STOP=1", "-c",
            f"INSERT INTO shared_usage (account_id, tokens) SELECT id, 2000000 FROM account WHERE email = '{email}'")
    kind, result = student.ask(conversation, "What is the mitochondrion?")
    check(kind == "error" and result["code"] == "rate_limited" and result["retry_at"], f"limit: {result}")
    step("the shared model's limit refuses and says when it frees up")

    compose("run", "--rm", "-e", "MAINTENANCE_EVERY=", "maintenance", "maintenance")
    left = compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-tAc",
                   "SELECT count(*) FROM file_cleanup").stdout.strip()
    check(left == "0", f"stored files waiting to be removed: {left}")
    step("maintenance removes the stored files of deleted records")

    rows = admin.call("GET", "/api/admin/accounts", expect=200)
    check(all(set(r) == {"id", "email", "status", "storage_used", "storage_limit"} for r in rows), "admin fields")
    student_id = added["id"]
    admin.call("PATCH", f"/api/admin/accounts/{student_id}", {"storage_limit": 100}, expect=200)
    status, body = upload(student, notebook, "big.pdf", lecture)
    check(status == 409 and "storage" in body["message"], f"quota: {status} {body}")
    admin.call("PATCH", f"/api/admin/accounts/{student_id}", {"enabled": False}, expect=200)
    student.call("GET", "/api/notebooks", expect=401)
    check(student.sign_in(email) == 403, "a disabled account cannot sign in")
    admin.call("DELETE", f"/api/admin/accounts/{student_id}", expect=204)
    me = admin.call("GET", "/api/auth/me", expect=200)["id"]
    admin.call("DELETE", f"/api/admin/accounts/{me}", expect=409)
    step("storage limits, disabling and deleting work; an admin cannot delete themself")

    logs = compose("logs", "--no-color", "api", "worker", "gateway", "auth", "admin", "parser", "fetcher").stdout
    for leaked in [secret, "mitochondrion", "lecture.pdf", "Stomata", "stomata", "Calvin", "guide.md", added["temporary_password"]]:
        check(leaked not in logs, f"logs contain {leaked!r}")
    check('"event":"model_call"' in logs and '"event":"job_done"' in logs, "expected events")
    step("logs hold events but no document text, questions, file names or passwords")

    probe = "for h in 1.1.1.1:443 postgres:5432 gateway:8081 fake:8080; do " \
            "timeout 3 bash -c \"</dev/tcp/${h%:*}/${h#*:}\" 2>/dev/null && echo reached $h; done; true"
    reached = compose("exec", "-T", "parser", "bash", "-c", probe).stdout
    check(reached.strip() == "", f"the parser {reached}")
    step("the parser cannot reach the internet, database, gateway or model")

    def reaches(service, target):
        probe = f"timeout 3 bash -c '</dev/tcp/{target}' 2>/dev/null && echo yes || echo no"
        return compose("exec", "-T", service, "bash", "-c", probe).stdout.strip() == "yes"

    for target in ["postgres/5432", "azurite/10000", "172.30.14.250/8081", "api/8080", "172.30.10.250/8080", "gateway/8080", "parser/8080"]:
        check(not reaches("fetcher", target), f"the fetcher reached {target}")
    check(reaches("api", "fetcher/8080") and not reaches("worker", "fetcher/8080"), "only the api asks the fetcher")
    step("the fetcher cannot reach the database, file store or another service")

    check(reaches("api", "172.30.14.250/8081") and reaches("worker", "172.30.14.250/8081"), "api and worker reach model calls")
    for service in ["auth", "admin", "maintenance", "postgres"]:
        for target in ["172.30.14.250/8081", "gateway/8081"]:
            check(not reaches(service, target), f"{service} reached the gateway's internal port at {target}")
    step("only api and worker reach the gateway's internal port")


if __name__ == "__main__":
    main()
