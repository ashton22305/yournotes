"""A notebook: its files, its notes and the conversation about them."""
from playwright.sync_api import expect

from run import ORIGIN, pdf

from .common import PHONE, add_file, ask, conversations, new_notebook, row, unique, write_note


def nothing_can_be_asked_of_an_empty_notebook(s):
    s.sign_in()
    notebook = new_notebook(s)
    page = s.page
    expect(page.get_by_text("Add a file or a note and wait for it to be ready.")).to_be_visible()
    s.audit("empty notebook")
    # Enter with nothing to search must not start a conversation.
    page.get_by_label("Question").fill("Too early?")
    page.get_by_label("Question").press("Enter")
    page.wait_for_timeout(1500)
    assert s.api("GET", f"/api/notebooks/{notebook}/conversations") == [], "an empty conversation was made"


def a_note_alone_can_be_asked_about(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    page.get_by_role("button", name="New note").click()
    page.get_by_label("Title").fill("Plant notes")
    page.get_by_label("Text", exact=True).fill("# Stomata\n\nGuard cells open and close the stomata.\n\n- <b>not bold</b>")
    preview = page.get_by_role("region", name="Preview")
    expect(preview.get_by_role("heading", name="Stomata")).to_be_visible()
    expect(preview.get_by_role("listitem")).to_have_text("<b>not bold</b>")
    s.audit("note editor")
    write_note(page, "Plant notes", "# Stomata\n\nGuard cells open and close the stomata.")
    page.get_by_role("button", name="Close").click()
    ask(page, "What do guard cells open and close?", "Plant notes, Stomata, paragraph 1")


def files_are_added_asked_about_and_renamed(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    name = "lecture_on_cellular_respiration_and_photosynthesis.pdf"
    add_file(page, name, "application/pdf",
             pdf(["Respiration", "The mitochondrion is the main site of aerobic respiration."]))
    ask(page, "Where does aerobic respiration happen?", f"{name}, page 1")
    s.audit("notebook conversation")
    page.set_viewport_size(PHONE)
    page.get_by_role("button", name="Files and notes").click()
    expect(row(page, name)).to_be_visible()
    expect(page.get_by_label("Question")).not_to_be_visible()
    s.audit("notebook files")
    s.prompt_answer = label = unique("Week")
    row(page, name).get_by_role("button", name="Label").click()
    expect(row(page, name).get_by_text(label)).to_be_visible()
    row(page, name).get_by_role("button", name="Delete").click()
    expect(row(page, name)).to_have_count(0)


def a_notebook_that_is_not_there_says_so(s):
    s.sign_in()
    s.expect_failed_loads()
    s.page.goto(f"{ORIGIN}/notebook?id=00000000-0000-0000-0000-000000000000")
    expect(s.page.get_by_role("alert")).to_be_visible()
    s.audit("notebook missing")


def a_conversation_is_deleted(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    add_file(page, "osmosis.txt", "text/plain", b"Osmosis moves water across a semipermeable membrane.\n")
    ask(page, "What moves water across a semipermeable membrane?", "osmosis.txt, line 1")
    conversations(page).select_option("")
    expect(page.locator(".question")).to_have_count(0)
    conversations(page).select_option(index=1)
    expect(page.locator(".question")).to_have_count(1)
    page.locator("section[aria-label=Conversation]").get_by_role("button", name="Delete").click()
    expect(page.locator(".question")).to_have_count(0)


TESTS = [nothing_can_be_asked_of_an_empty_notebook, a_note_alone_can_be_asked_about,
         files_are_added_asked_about_and_renamed, a_notebook_that_is_not_there_says_so, a_conversation_is_deleted]
