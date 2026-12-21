"""A person's own settings: which model, and their models."""
from playwright.sync_api import expect

from run import ORIGIN, compose

from .common import ADMIN, unique


def open_settings(s):
    s.sign_in()
    s.page.goto(ORIGIN + "/settings")
    expect(s.page.get_by_text("Shared model (Shared)")).to_be_visible()


def a_new_model_starts_as_a_key_with_the_details_folded_away(s):
    open_settings(s)
    page = s.page
    s.audit("settings")
    page.get_by_role("button", name="Add model").click()
    expect(page.get_by_label("URL")).not_to_be_visible()
    s.audit("new model")
    page.get_by_text("Model and provider").click()
    # Filled with OpenRouter's free GLM.
    expect(page.get_by_label("URL")).to_have_value("https://openrouter.ai/api/v1")
    expect(page.get_by_label("Context size in tokens")).to_have_value("10000")
    page.get_by_label("URL").fill("http://localhost:11434/v1")
    expect(page.get_by_text("your computer is host.docker.internal")).to_be_visible()
    s.audit("new model details")


def a_stored_key_can_be_taken_off_a_model(s):
    compose("run", "--rm", "migrate", "migrate", "grant", ADMIN, "fake", "8080")
    open_settings(s)
    page = s.page
    title = unique("Keyed")
    page.get_by_role("button", name="Add model").click()
    page.get_by_text("Model and provider").click()
    page.get_by_label("Name").fill(title)
    page.get_by_label("URL").fill("http://fake:8080/v1")
    page.get_by_label("Model", exact=True).fill("fake")
    page.get_by_label("Context size in tokens").fill("16000")
    page.get_by_label("Key", exact=True).fill("sk-test-key")
    page.get_by_role("button", name="Save").click()
    mine = page.locator("fieldset div.row").filter(has_text=title)
    mine.get_by_role("button", name="Edit").click()
    s.audit("edit model")
    page.get_by_label("Remove the stored key").check()
    # The list stays on screen while the form saves, and is read again after the form closes. Waiting for
    # the last of that reading keeps the next click from opening the model as it was before.
    with page.expect_response(lambda r: r.url.endswith("/api/settings")):
        page.get_by_role("button", name="Save").click()
    mine.get_by_role("button", name="Edit").click()
    expect(page.get_by_role("button", name="Save")).to_be_visible()
    expect(page.get_by_label("Remove the stored key")).to_have_count(0)
    page.get_by_role("button", name="Cancel").click()
    mine.get_by_role("button", name="Delete").click()
    expect(mine).to_have_count(0)


def a_model_that_cannot_be_saved_says_why_and_keeps_the_form(s):
    open_settings(s)
    page = s.page
    s.expect_failed_loads()
    page.route("**/api/endpoints", lambda r: r.fulfill(
        status=422, json={"code": "invalid", "message": "The model did not answer."})
        if r.request.method == "POST" else r.fallback())
    page.get_by_role("button", name="Add model").click()
    page.get_by_label("Key", exact=True).fill("sk-test-key")
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_role("alert")).to_have_text("The model did not answer.")
    expect(page.get_by_role("button", name="Save")).to_be_enabled()
    expect(page.get_by_label("Key", exact=True)).to_have_value("sk-test-key")
    s.audit("model refused")


TESTS = [a_new_model_starts_as_a_key_with_the_details_folded_away, a_stored_key_can_be_taken_off_a_model,
         a_model_that_cannot_be_saved_says_why_and_keeps_the_form]
