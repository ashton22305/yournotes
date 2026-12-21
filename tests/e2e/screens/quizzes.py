"""Quizzes: making one, taking it, and what happens when replies are late or refused."""
from playwright.sync_api import expect

from .common import SLOW, Held, add_file, new_notebook, row

WATER = b"Osmosis moves water across a semipermeable membrane.\n"
FILE = "osmosis.txt"


def with_a_file(s):
    s.sign_in()
    notebook = new_notebook(s)
    add_file(s.page, FILE, "text/plain", WATER)
    return notebook


def panel(page):
    return page.locator("section[aria-label=Quiz]")


def quiz_row(page):
    """The quiz in the list; it is named after the file it is made from."""
    return row(page, FILE).filter(has=page.get_by_role("button", name="Open", exact=True))


def make(page):
    page.get_by_role("button", name="New quiz").click()
    page.get_by_role("button", name="Make quiz").click()
    expect(page.get_by_role("button", name="Take the quiz")).to_be_visible(timeout=SLOW)


def delete(page):
    quiz_row(page).get_by_role("button", name="Delete").click()
    expect(page.get_by_text("No quizzes yet.")).to_be_visible()


def a_quiz_is_made_taken_and_deleted(s):
    with_a_file(s)
    page = s.page
    page.get_by_role("button", name="New quiz").click()
    expect(panel(page).get_by_role("checkbox", name=FILE)).to_be_checked()
    s.audit("new quiz")
    make(page)
    s.audit("quiz made")
    page.get_by_role("button", name="Take the quiz").click()
    expect(panel(page).get_by_role("radio").first).to_be_visible()
    expect(panel(page).get_by_role("link")).to_have_count(0)
    s.audit("quiz question")
    panel(page).get_by_role("radio").first.check()
    page.get_by_role("button", name="Check answer").click()
    expect(panel(page).get_by_role("link", name=f"{FILE}, line 1")).to_be_visible()
    s.audit("quiz answered")
    page.get_by_role("button", name="Back to the quiz").click()
    expect(page.get_by_role("button", name="Open attempt")).to_be_visible()
    s.audit("quiz attempts")
    delete(page)
    expect(panel(page)).to_have_count(0)


def a_quiz_that_arrives_late_does_not_replace_what_was_asked_for_since(s):
    with_a_file(s)
    page = s.page
    make(page)
    page.get_by_role("button", name="Close quiz").click()
    held = Held(page, "**/api/quizzes/*")
    quiz_row(page).get_by_role("button", name="Open", exact=True).click()
    held.wait()
    page.get_by_role("button", name="New quiz").click()
    held.release()
    expect(page.get_by_role("button", name="Make quiz")).to_be_visible()
    expect(page.get_by_role("button", name="Take the quiz")).to_have_count(0)
    page.unroute("**/api/quizzes/*")
    delete(page)


def a_quiz_that_cannot_be_asked_for_says_why(s):
    with_a_file(s)
    page = s.page
    s.expect_failed_loads()
    said = "Wait for your other quiz to be made, or delete it."
    page.route("**/quizzes", lambda r: r.fulfill(status=409, json={"code": "conflict", "message": said})
               if r.request.method == "POST" else r.fallback())
    page.get_by_role("button", name="New quiz").click()
    page.get_by_role("button", name="Make quiz").click()
    expect(panel(page).get_by_role("alert")).to_have_text(said)
    expect(page.get_by_role("button", name="Make quiz")).to_be_enabled()
    s.audit("quiz refused")


TESTS = [a_quiz_is_made_taken_and_deleted, a_quiz_that_arrives_late_does_not_replace_what_was_asked_for_since,
         a_quiz_that_cannot_be_asked_for_says_why]
