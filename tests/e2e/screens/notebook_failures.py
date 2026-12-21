"""A notebook when things go wrong: requests failed or held back in the browser, which the test
stack does not do on its own."""
from playwright.sync_api import expect

from .common import SLOW, Held, add_file, ask, conversations, new_notebook, row, send, write_note

WATER = b"Osmosis moves water across a semipermeable membrane.\n"
QUESTION = "What moves water across a semipermeable membrane?"
CITATION = "osmosis.txt, line 1"
EVENTS = "text/event-stream"


def with_a_file(s):
    s.sign_in()
    notebook = new_notebook(s)
    add_file(s.page, "osmosis.txt", "text/plain", WATER)
    return notebook


def two_notes(s):
    s.sign_in()
    notebook = new_notebook(s)
    ids = [s.api("POST", f"/api/notebooks/{notebook}/notes", {"title": title, "body": f"About {title}."})["id"]
           for title in ("First note", "Second note")]
    s.page.reload()
    return ids


def edit(page, title):
    row(page, title).get_by_role("button", name="Edit").click()


def a_failed_upload_is_named_and_leaves_no_trace(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    s.expect_failed_loads()
    chosen = [{"name": "lost.txt", "mimeType": "text/plain", "buffer": WATER}]
    for fail, said in [
        (lambda r: r.fulfill(status=500, json={"code": "internal", "message": "The file could not be stored."}),
         "lost.txt: The file could not be stored."),
        (lambda r: r.fulfill(status=413, content_type="text/html", body="too big"),
         "lost.txt: That file is too large."),
        (lambda r: r.abort(), "lost.txt: Couldn't reach yournotes. Check your connection."),
    ]:
        page.route("**/sources?filename=*", fail)
        page.get_by_label("Add file").set_input_files(files=chosen)
        expect(page.get_by_role("alert")).to_have_text(said)
        expect(page.get_by_text("Uploading")).to_have_count(0)
        expect(page.get_by_text("No files yet.")).to_be_visible()
        page.unroute("**/sources?filename=*")
    s.audit("upload failed")
    # The same file goes through once the fault is gone.
    add_file(page, "lost.txt", "text/plain", WATER)
    expect(page.get_by_role("alert")).to_have_count(0)


def an_answer_that_breaks_off_midway_can_be_asked_again(s):
    with_a_file(s)
    page = s.page
    broken = 'event: progress\ndata: {"stage":"reading","count":3}\n\nevent: result\ndata: {"mess'
    page.route("**/messages", lambda r: r.fulfill(content_type=EVENTS, body=broken)
               if r.request.method == "POST" else r.fallback())
    send(page, QUESTION)
    alert = page.get_by_role("alert")
    expect(alert).to_contain_text("The connection dropped.")
    expect(page.get_by_label("Question")).to_have_value(QUESTION)
    expect(page.locator("p[role=status]")).to_have_count(0)
    s.audit("answer broke off")
    page.unroute("**/messages")
    alert.get_by_role("button", name="Ask again").click()
    expect(page.get_by_role("link", name=CITATION).first).to_be_visible(timeout=SLOW)
    expect(alert).to_have_count(0)


def an_error_in_the_answer_stream_is_shown(s):
    with_a_file(s)
    page = s.page
    refused = 'event: error\ndata: {"code":"rate_limited","message":"Too much for now.","retry_at":"2099-01-01T00:00:00Z"}\n\n'
    page.route("**/messages", lambda r: r.fulfill(content_type=EVENTS, body=refused)
               if r.request.method == "POST" else r.fallback())
    send(page, QUESTION)
    expect(page.get_by_role("alert")).to_contain_text("Too much for now. You can use it again at")
    expect(page.get_by_role("button", name="Ask again")).to_have_count(0)


def a_question_typed_while_an_answer_is_on_its_way_is_kept(s):
    with_a_file(s)
    page = s.page
    held = Held(page, "**/messages", "POST")
    send(page, QUESTION)
    held.wait()
    page.get_by_label("Question").fill("And what is osmosis?")
    held.release()
    expect(page.get_by_role("link", name=CITATION).first).to_be_visible(timeout=SLOW)
    expect(page.get_by_label("Question")).to_have_value("And what is osmosis?")


def a_conversation_that_arrives_late_does_not_replace_the_one_chosen_since(s):
    notebook = with_a_file(s)
    page = s.page
    chooser = conversations(page)
    ask(page, "First: what moves water?", CITATION)
    chooser.select_option("")
    expect(page.locator(".question")).to_have_count(0)
    ask(page, "Second: what moves water across a membrane?", CITATION)
    second, first = [c["id"] for c in s.api("GET", f"/api/notebooks/{notebook}/conversations")]
    held = Held(page, f"**/api/conversations/{first}/messages")
    chooser.select_option(first)
    held.wait()
    chooser.select_option(second)
    expect(page.locator(".question")).to_contain_text("Second")
    held.release()
    expect(page.locator(".question")).to_have_count(1)
    expect(page.locator(".question")).to_contain_text("Second")


def a_conversation_that_cannot_be_opened_says_so(s):
    with_a_file(s)
    page = s.page
    ask(page, QUESTION, CITATION)
    chooser = conversations(page)
    chooser.select_option("")
    s.expect_failed_loads()
    page.route("**/messages", lambda r: r.abort())
    chooser.select_option(index=1)
    expect(page.get_by_role("alert")).to_contain_text("Couldn't reach yournotes.")


def a_note_that_arrives_late_does_not_replace_the_one_opened_since(s):
    first, _ = two_notes(s)
    page = s.page
    held = Held(page, f"**/api/notes/{first}")
    edit(page, "First note")
    held.wait()
    edit(page, "Second note")
    expect(page.get_by_label("Title")).to_have_value("Second note")
    held.release()
    expect(page.get_by_label("Title")).to_have_value("Second note")


def a_note_saved_late_leaves_the_one_opened_since_alone(s):
    first, _ = two_notes(s)
    page = s.page
    edit(page, "First note")
    page.get_by_label("Text", exact=True).fill("Changed.")
    held = Held(page, f"**/api/notes/{first}", "PATCH")
    page.get_by_role("button", name="Save").click()
    held.wait()
    edit(page, "Second note")
    expect(page.get_by_label("Title")).to_have_value("Second note")
    held.release()
    expect(page.get_by_label("Title")).to_have_value("Second note")
    expect(page.get_by_label("Text", exact=True)).to_have_value("About Second note.")
    expect(page.get_by_text("Unsaved changes")).to_have_count(0)


def a_note_that_cannot_be_saved_stays_as_typed(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    s.expect_failed_loads()
    page.route("**/notes", lambda r: r.abort() if r.request.method == "POST" else r.fallback())
    page.get_by_role("button", name="New note").click()
    page.get_by_label("Title").fill("Kept")
    page.get_by_label("Text", exact=True).fill("Not yet stored.")
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_role("alert")).to_contain_text("Couldn't reach yournotes.")
    expect(page.get_by_text("Unsaved changes")).to_be_visible()
    s.audit("note not saved")
    page.unroute("**/notes")
    write_note(page, "Kept", "Not yet stored.")


TESTS = [a_failed_upload_is_named_and_leaves_no_trace, an_answer_that_breaks_off_midway_can_be_asked_again,
         an_error_in_the_answer_stream_is_shown, a_question_typed_while_an_answer_is_on_its_way_is_kept,
         a_conversation_that_arrives_late_does_not_replace_the_one_chosen_since,
         a_conversation_that_cannot_be_opened_says_so,
         a_note_that_arrives_late_does_not_replace_the_one_opened_since,
         a_note_saved_late_leaves_the_one_opened_since_alone, a_note_that_cannot_be_saved_stays_as_typed]
