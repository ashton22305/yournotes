"""Links: adding a web page by its address, refreshing it, and what is said when that fails."""
import uuid

from playwright.sync_api import expect

from run import set_page

from .common import PHONE, SLOW, ask, new_notebook, open_citation, row

SAVED = "<nav>Menu</nav><h1>Stomata</h1><p>Guard cells open and close the stomata.</p>"
CHANGED = "<h1>Stomata</h1><p>Guard cells swell with water, so the stomata open.</p>"


def files_tab(s):
    """The list of files at phone size, where it has a tab of its own."""
    s.page.set_viewport_size(PHONE)
    s.page.get_by_role("button", name="Files and notes").click()


def add_link(page, url):
    page.get_by_label("Link to a page or file").fill(url)
    page.get_by_role("button", name="Add link").click()


def linked_page(s):
    """A notebook holding a saved page, its row in the list, and the page's name and address."""
    s.sign_in()
    new_notebook(s)
    name = f"stomata-{uuid.uuid4().hex[:6]}"
    url = set_page(name, SAVED)
    add_link(s.page, url)
    entry = row(s.page, name)
    expect(entry.get_by_text("Ready", exact=True)).to_be_visible(timeout=SLOW)
    return entry, name, url


def a_page_is_added_cited_and_refreshed(s):
    entry, name, url = linked_page(s)
    page = s.page
    title = entry.get_by_role("link", name=name)
    saved = title.get_attribute("href")
    expect(entry.get_by_role("link", name="Original page")).to_have_attribute("href", url)
    citation = f"{url.split('://')[1]}, Stomata, paragraph 1"
    ask(page, "What do guard cells open and close?", citation)
    s.audit("link conversation")

    entry.get_by_role("button", name="Refresh").click()
    expect(entry.get_by_text("No change since it was saved.")).to_be_visible(timeout=SLOW)

    set_page(name, CHANGED)
    entry.get_by_role("button", name="Refresh").click()
    expect(title).not_to_have_attribute("href", saved, timeout=SLOW)
    expect(entry.get_by_text("Ready", exact=True)).to_be_visible(timeout=SLOW)

    old = open_citation(page, citation)
    expect(old.get_by_text("A newer copy of this link exists.")).to_be_visible()
    expect(old.locator("[aria-current]")).to_contain_text("open and close")
    s.audit("viewer old link", old)
    old.close()  # Firefox stalls on the first page while another is in front.
    files_tab(s)
    s.audit("link in the list")


def a_refresh_that_cannot_be_read_keeps_the_earlier_copy_and_says_why(s):
    entry, name, _ = linked_page(s)
    saved = entry.get_by_role("link", name=name).get_attribute("href")
    set_page(name, "<div id=app></div>")
    entry.get_by_role("button", name="Refresh").click()
    expect(entry.get_by_text("The last refresh failed: No text was found")).to_be_visible(timeout=SLOW)
    expect(entry.get_by_role("link", name=name)).to_have_attribute("href", saved)
    expect(entry.get_by_text("Ready", exact=True)).to_be_visible()
    files_tab(s)
    s.audit("link refresh failed")


def an_address_that_is_not_public_is_refused_in_words(s):
    s.sign_in()
    s.expect_failed_loads()
    new_notebook(s)
    page = s.page
    add_link(page, "http://127.0.0.1:8080/")
    expect(page.get_by_role("alert")).to_contain_text("isn't allowed")
    expect(page.get_by_text("No files yet.")).to_be_visible()
    files_tab(s)
    s.audit("link refused")


TESTS = [a_page_is_added_cited_and_refreshed, a_refresh_that_cannot_be_read_keeps_the_earlier_copy_and_says_why,
         an_address_that_is_not_public_is_refused_in_words]
