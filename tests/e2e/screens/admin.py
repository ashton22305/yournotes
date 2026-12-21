"""The admin's page: accounts and the shared model."""
import re, uuid

from playwright.sync_api import expect

from run import ORIGIN, compose

from .common import row


def open_admin(s):
    s.sign_in()
    s.page.goto(ORIGIN + "/admin")
    expect(s.page.get_by_role("button", name="Change shared model")).to_be_visible()


def a_person_is_added_disabled_and_deleted(s):
    open_admin(s)
    page = s.page
    email = f"browser-{uuid.uuid4().hex[:6]}@example.com"
    page.get_by_label("Email").fill(email)
    page.get_by_role("button", name="Add person").click()
    expect(page.get_by_text(f"Temporary password for {email}")).to_be_visible()
    s.audit("admin")
    person = row(page, email)
    person.get_by_role("button", name="Disable").click()
    expect(person.get_by_text("Disabled,")).to_be_visible()
    person.get_by_role("button", name="Enable").click()
    expect(person.get_by_text("Active,")).to_be_visible()
    person.get_by_role("button", name="Delete").click()
    expect(person).to_have_count(0)


def the_shared_model_is_changed_only_soon_after_signing_in(s):
    open_admin(s)
    page = s.page
    page.get_by_role("button", name="Change shared model").click()
    expect(page.get_by_label("URL")).to_have_value("http://fake:8080/v1")
    s.audit("shared model form")
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_role("button", name="Change shared model")).to_be_visible()
    # Past the hour, the shared model cannot be changed, and the page says why.
    compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-c",
            "UPDATE session SET signed_in_at = now() - interval '2 hours'")
    page.reload()
    expect(page.get_by_text("To change it, sign out and sign in again.")).to_be_visible()
    expect(page.get_by_text("undefined")).to_have_count(0)
    expect(page.get_by_role("button", name=re.compile("shared model"))).to_have_count(0)
    s.audit("shared model locked")


TESTS = [a_person_is_added_disabled_and_deleted, the_shared_model_is_changed_only_soon_after_signing_in]
