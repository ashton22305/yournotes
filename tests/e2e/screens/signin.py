"""The sign-in page."""
import contextlib

from playwright.sync_api import Error, expect

from run import ORIGIN


def a_signed_out_visitor_is_sent_to_sign_in(s):
    # The page sends them away at once, which some browsers report as the first visit being cut off.
    with contextlib.suppress(Error):
        s.page.goto(ORIGIN + "/", wait_until="commit")
    # Watched by address: waiting for the navigation would see the first one cut off again.
    expect(s.page).to_have_url(ORIGIN + "/signin")
    expect(s.page.get_by_role("link", name="Sign in")).to_be_visible()
    s.audit("sign in")


def signing_in_and_out(s):
    s.sign_in()
    expect(s.page.get_by_role("link", name="Admin")).to_be_visible()
    s.page.goto(ORIGIN + "/settings")
    s.page.get_by_role("button", name="Sign out").click()
    s.page.wait_for_url("**/signin")


TESTS = [a_signed_out_visitor_is_sent_to_sign_in, signing_in_and_out]
