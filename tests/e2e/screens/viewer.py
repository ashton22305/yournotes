"""The text of a file or a note, opened at what an answer cited."""
from playwright.sync_api import expect

from run import ORIGIN

from .common import add_file, ask, new_notebook, open_citation, write_note

GUIDE = b"# Photosynthesis\n\nChloroplasts capture light.\n\nThe Calvin cycle fixes carbon dioxide.\n"


def a_file_opens_at_the_cited_paragraph(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    add_file(page, "guide.md", "text/markdown", GUIDE)
    citation = "guide.md, Photosynthesis, paragraph 2"
    ask(page, "What does the Calvin cycle fix?", citation)
    viewer = open_citation(page, citation)
    expect(viewer.locator("[aria-current]")).to_contain_text("The Calvin cycle fixes carbon dioxide.")
    expect(viewer.get_by_role("link", name="Download")).to_be_visible()
    s.audit("viewer file", viewer)


def an_old_answer_opens_the_note_as_it_was(s):
    s.sign_in()
    new_notebook(s)
    page = s.page
    page.get_by_role("button", name="New note").click()
    write_note(page, "Plant notes", "# Stomata\n\nGuard cells open and close the stomata.")
    page.get_by_role("button", name="Close").click()
    citation = "Plant notes, Stomata, paragraph 1"
    ask(page, "What do guard cells open and close?", citation)
    page.get_by_role("button", name="Edit").click()
    write_note(page, "Plant notes", "# Stomata\n\nGuard cells swell with water.")
    page.get_by_role("button", name="Close").click()
    old = open_citation(page, citation)
    expect(old.get_by_text("A newer version of this note exists.")).to_be_visible()
    expect(old.locator("[aria-current]")).to_contain_text("Guard cells open and close the stomata.")
    s.audit("viewer old note", old)


def text_that_is_not_there_says_so(s):
    s.sign_in()
    s.expect_failed_loads()
    s.page.goto(f"{ORIGIN}/viewer?file=00000000-0000-0000-0000-000000000000")
    expect(s.page.get_by_role("alert")).to_be_visible()
    s.audit("viewer missing")


TESTS = [a_file_opens_at_the_cited_paragraph, an_old_answer_opens_the_note_as_it_was, text_that_is_not_there_says_so]
