#!/usr/bin/env python3
"""Clicks through the screens in a real browser against the running test stack. Fails on any
console error, which includes a Content Security Policy violation.

It runs a few setup commands through Docker, so the container is given Docker, and the repository
is mounted at its own path so that Compose's file mounts still resolve:

  docker run --rm --network host -v "$PWD:$PWD:ro" -w "$PWD" -v /tmp/shots:/shots \\
    -v /var/run/docker.sock:/var/run/docker.sock -v /usr/bin/docker:/usr/bin/docker:ro \\
    -v /usr/libexec/docker/cli-plugins:/usr/libexec/docker/cli-plugins:ro \\
    mcr.microsoft.com/playwright/python:v1.55.0-noble \\
    sh -c 'pip install -q playwright==1.55.0 && python tests/e2e/browser.py /shots'
"""
import re, sys, pathlib, uuid
from playwright.sync_api import sync_playwright, expect
sys.path.insert(0, str(pathlib.Path(__file__).parent))
from run import ORIGIN, compose, pdf

shots = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/shots")
shots.mkdir(parents=True, exist_ok=True)
problems = []


def watch(page):
    """Every page, including one a link opens, must stay free of console errors."""
    page.on("console", lambda m: m.type == "error" and "401" not in m.text and "403" not in m.text and problems.append(m.text))
    page.on("pageerror", lambda e: problems.append(str(e)))
    page.on("dialog", lambda d: d.accept())


def open_citation(page, name):
    with page.expect_popup() as popup:
        page.get_by_role("link", name=name).first.click()
    return popup.value


def write_note(page, text):
    page.get_by_label("Text", exact=True).fill(text)
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_text("Saved", exact=True)).to_be_visible()
    row = page.get_by_role("listitem").filter(has_text="Plant notes")
    expect(row.get_by_text("Ready", exact=True)).to_be_visible(timeout=60000)


def add_file(page, name, media_type, data):
    page.get_by_label("Add file").set_input_files(files=[{"name": name, "mimeType": media_type, "buffer": data}])
    row = page.get_by_role("listitem").filter(has_text=name)
    expect(row.get_by_text("Ready", exact=True)).to_be_visible(timeout=60000)


def ask(page, question, citation):
    page.get_by_label("Question").fill(question)
    page.get_by_role("button", name="Ask").click()
    expect(page.get_by_role("link", name=citation)).to_be_visible(timeout=30000)


def notes_and_text(page):
    # A note alone is enough to ask about.
    page.get_by_role("button", name="New note").click()
    page.get_by_label("Title").fill("Plant notes")
    page.get_by_label("Text", exact=True).fill("# Stomata\n\nGuard cells open and close the stomata.\n\n- <b>not bold</b>")
    preview = page.get_by_role("region", name="Preview")
    expect(preview.get_by_role("heading", name="Stomata")).to_be_visible()
    expect(preview.get_by_role("listitem")).to_have_text("<b>not bold</b>")
    write_note(page, "# Stomata\n\nGuard cells open and close the stomata.")
    page.get_by_role("button", name="Close").click()
    ask(page, "What do guard cells open and close?", "Plant notes, Stomata, paragraph 1")

    page.get_by_role("button", name="Edit").click()
    write_note(page, "# Stomata\n\nGuard cells swell with water.")
    page.get_by_role("button", name="Close").click()
    old = open_citation(page, "Plant notes, Stomata, paragraph 1")
    expect(old.get_by_text("A newer version of this note exists.")).to_be_visible()
    expect(old.locator("[aria-current]")).to_contain_text("Guard cells open and close the stomata.")
    old.close()

    add_file(page, "guide.md", "text/markdown",
             b"# Photosynthesis\n\nChloroplasts capture light.\n\nThe Calvin cycle fixes carbon dioxide.\n")
    citation = "guide.md, Photosynthesis, paragraph 2"
    ask(page, "What does the Calvin cycle fix?", citation)
    viewer = open_citation(page, citation)
    expect(viewer.locator("[aria-current]")).to_contain_text("The Calvin cycle fixes carbon dioxide.")
    expect(viewer.get_by_role("link", name="Download")).to_be_visible()
    viewer.screenshot(path=shots / "viewer.png")
    viewer.close()


with sync_playwright() as p:
    browser = p.chromium.launch()
    context = browser.new_context(ignore_https_errors=True, viewport={"width": 1100, "height": 750})
    context.on("page", watch)
    page = context.new_page()

    page.goto(ORIGIN + "/")
    page.wait_for_url("**/signin")
    page.get_by_role("link", name="Sign in").click()
    page.get_by_label("Email").fill("admin@example.com")
    page.get_by_role("button", name="Sign in").click()
    page.wait_for_url(ORIGIN + "/")
    expect(page.get_by_role("link", name="Admin")).to_be_visible()

    name = f"Browser test {uuid.uuid4().hex[:6]}"
    page.get_by_label("Name").fill(name)
    page.get_by_role("button", name="New notebook").click()
    page.wait_for_url("**/notebook?id=*")
    # Enter with nothing to search must not start a conversation.
    notebook = page.url.split("id=")[1]
    page.get_by_label("Question").fill("Too early?")
    page.get_by_label("Question").press("Enter")
    page.wait_for_timeout(1500)
    count = page.evaluate("id => fetch(`/api/notebooks/${id}/conversations`).then(r => r.json()).then(c => c.length)", notebook)
    assert count == 0, "an empty conversation was made"
    page.get_by_label("Question").fill("")
    expect(page.get_by_text("Add a file or a note and wait for it to be ready.")).to_be_visible()
    notes_and_text(page)
    add_file(page, "lecture.pdf", "application/pdf",
             pdf(["Respiration", "The mitochondrion is the main site of aerobic respiration."]))
    ask(page, "Where does aerobic respiration happen?", "lecture.pdf, page 1")
    page.screenshot(path=shots / "notebook.png")
    page.set_viewport_size({"width": 320, "height": 640})
    assert page.evaluate("document.documentElement.scrollWidth <= 320"), "scrolls sideways on a phone"
    page.get_by_role("button", name="Files and notes").click()
    page.screenshot(path=shots / "phone-files.png")
    page.set_viewport_size({"width": 1100, "height": 750})

    page.goto(ORIGIN + "/settings")
    expect(page.get_by_text("Shared model (Shared)")).to_be_visible()
    page.get_by_role("button", name="Add model").click()
    # A new model starts as a key field with the details folded away, filled with OpenRouter's free GLM.
    expect(page.get_by_label("URL")).not_to_be_visible()
    page.get_by_text("Model and provider").click()
    expect(page.get_by_label("URL")).to_have_value("https://openrouter.ai/api/v1")
    expect(page.get_by_label("Context size in tokens")).to_have_value("10000")
    page.get_by_label("URL").fill("http://localhost:11434/v1")
    expect(page.get_by_text("your computer is host.docker.internal")).to_be_visible()
    page.screenshot(path=shots / "settings.png")

    # A stored key can be taken off a model, including when its address changes.
    compose("run", "--rm", "migrate", "migrate", "grant", "admin@example.com", "fake", "8080")
    title = f"Keyed {uuid.uuid4().hex[:6]}"
    page.get_by_label("Name").fill(title)
    page.get_by_label("URL").fill("http://fake:8080/v1")
    page.get_by_label("Model", exact=True).fill("fake")
    page.get_by_label("Context size in tokens").fill("16000")
    page.get_by_label("Key", exact=True).fill("sk-test-key")
    page.get_by_role("button", name="Save").click()
    mine = page.locator("fieldset div.row").filter(has_text=title)
    mine.get_by_role("button", name="Edit").click()
    page.get_by_label("Remove the stored key").check()
    page.get_by_role("button", name="Save").click()
    mine.get_by_role("button", name="Edit").click()
    expect(page.get_by_role("button", name="Save")).to_be_visible()
    expect(page.get_by_label("Remove the stored key")).to_have_count(0)
    page.get_by_role("button", name="Cancel").click()
    mine.get_by_role("button", name="Delete").click()
    expect(mine).to_have_count(0)

    page.goto(ORIGIN + "/admin")
    email = f"browser-{uuid.uuid4().hex[:6]}@example.com"
    page.get_by_label("Email").fill(email)
    page.get_by_role("button", name="Add person").click()
    expect(page.get_by_text(f"Temporary password for {email}")).to_be_visible()
    page.get_by_role("button", name="Change shared model").click()
    expect(page.get_by_label("URL")).to_have_value("http://fake:8080/v1")
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_role("button", name="Change shared model")).to_be_visible()
    row = page.get_by_role("listitem").filter(has_text=email)
    row.get_by_role("button", name="Disable").click()
    expect(row.get_by_text("Disabled,")).to_be_visible()
    row.get_by_role("button", name="Enable").click()
    expect(row.get_by_text("Active,")).to_be_visible()
    row.get_by_role("button", name="Delete").click()
    expect(row).to_have_count(0)
    page.screenshot(path=shots / "admin.png", full_page=True)

    # Past the hour, the shared model cannot be changed, and the page says why.
    compose("exec", "-T", "postgres", "psql", "-U", "postgres", "-d", "yournotes", "-c",
            "UPDATE session SET signed_in_at = now() - interval '2 hours'")
    page.reload()
    expect(page.get_by_text("To change it, sign out and sign in again.")).to_be_visible()
    expect(page.get_by_text("undefined")).to_have_count(0)
    expect(page.get_by_role("button", name=re.compile("shared model"))).to_have_count(0)

    page.goto(ORIGIN + "/settings")
    page.get_by_role("button", name="Sign out").click()
    page.wait_for_url("**/signin")
    browser.close()

if problems:
    sys.exit("FAILED: console errors:\n" + "\n".join(problems))
print("ok: every screen works in a browser with no console or CSP errors")
