"""The list of notebooks."""
from playwright.sync_api import expect

from .common import row, unique


def a_notebook_is_made_renamed_and_deleted(s):
    s.sign_in()
    page = s.page
    # One long word, which a narrow screen has to break.
    name = unique("Electroencephalographically_" * 2)
    page.get_by_label("Name").fill(name)
    page.get_by_role("button", name="New notebook").click()
    page.wait_for_url("**/notebook?id=*")
    expect(page.get_by_role("heading", name=name)).to_be_visible()
    page.get_by_role("link", name="yournotes").click()
    expect(row(page, name)).to_be_visible()
    s.audit("notebooks")
    renamed = s.prompt_answer = unique("Renamed")
    row(page, name).get_by_role("button", name="Rename").click()
    expect(row(page, renamed)).to_be_visible()
    row(page, renamed).get_by_role("button", name="Delete").click()
    expect(row(page, renamed)).to_have_count(0)


def a_list_that_cannot_be_loaded_says_so(s):
    s.sign_in()
    s.expect_failed_loads()
    s.page.route("**/api/notebooks", lambda route: route.fulfill(
        status=503, json={"code": "unavailable", "message": "Try again shortly.", "retryable": True}))
    s.page.reload()
    expect(s.page.get_by_role("alert")).to_have_text("Try again shortly.")
    s.audit("notebooks failed")


TESTS = [a_notebook_is_made_renamed_and_deleted, a_list_that_cannot_be_loaded_says_so]
