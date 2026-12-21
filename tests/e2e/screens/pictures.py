"""What a notebook says of pictures: waiting, not read, read from, and not shown to the model. The
replies are made up in the browser, since the test stack's model reads every picture at once."""
from playwright.sync_api import expect

from .common import PHONE, new_notebook, row

SCAN_NAME = "photograph_of_the_whiteboard_after_the_respiration_lecture.png"
NOTICE = "This file's pictures aren't read yet. The model rejected the key. yournotes will try again."
LEFT_OUT = "2 pictures in this file weren't read."
NOT_FOUND = "00000000-0000-0000-0000-000000000000"


def held_file(name, notice, pending):
    return {"id": NOT_FOUND[:-1] + str(pending + 1), "title": name, "label": None, "type": "image/png",
            "status": "ready", "progress": {"parsed": True, "chunks_total": 1, "chunks_embedded": 1},
            "error": None, "notice": notice, "pictures_pending": pending}


def said(role, **more):
    return {"id": role, "role": role, "text": None, "outcome": None, "claims": [], "citations": [],
            "incomplete": False, "unread": [], **more}


ANSWER = said(
    "assistant", outcome="answered",
    claims=[{"id": "c1", "text": "Glycolysis splits glucose.", "kind": "stated", "steps": [], "citations": [1]}],
    citations=[{"number": 1, "file": NOT_FOUND, "note": None, "title": SCAN_NAME, "location": {"page": 1},
                "picture": NOT_FOUND}],
    unread=[{"title": "slides.pdf", "location": {"page": 3}}])


def answering(reply):
    return lambda route: route.fulfill(json=reply)


def pictures_waiting_unread_and_cited_are_said(s):
    s.sign_in()
    notebook = new_notebook(s)
    page = s.page
    replies = {
        f"**/api/notebooks/{notebook}/sources": [held_file(SCAN_NAME, NOTICE, 1), held_file("slides.pdf", LEFT_OUT, 0)],
        f"**/api/notebooks/{notebook}/conversations": [{"id": "shown", "title": None}],
        "**/api/conversations/shown/messages": [said("user", text="What splits glucose?"), ANSWER],
    }
    for pattern, reply in replies.items():
        page.route(pattern, answering(reply))
    page.reload()
    expect(page.get_by_text("(read from a picture)")).to_be_visible()
    expect(page.get_by_text("The model was not shown the pictures of slides.pdf, page 3.")).to_be_visible()
    s.audit("picture citation")
    page.set_viewport_size(PHONE)
    page.get_by_role("button", name="Files and notes").click()
    expect(row(page, SCAN_NAME).get_by_text(NOTICE)).to_be_visible()
    expect(row(page, "slides.pdf").get_by_text(LEFT_OUT)).to_be_visible()
    s.audit("picture notices")


TESTS = [pictures_waiting_unread_and_cited_are_said]
