"""What every screen test uses: a signed-in page, the things a person does, and the checks on a screen."""
import json, pathlib, uuid
from playwright.sync_api import expect

from run import ORIGIN

# Installed by `npm ci --prefix tests/e2e`; the version and its checksum are in the lockfile there.
AXE = pathlib.Path(__file__).parents[1] / "node_modules/axe-core/axe.min.js"
ADMIN = "admin@example.com"
DESKTOP = {"width": 1100, "height": 750}
PHONE = {"width": 320, "height": 640}
TOUCH = 44
SLOW = 60000

SCAN = """async () => (await axe.run(document, {resultTypes: ['violations']})).violations.map(
  v => `${v.id}: ${v.help} at ${v.nodes.map(n => n.target.join(' ')).join(', ')}`)"""

# What a finger has to hit. A checkbox or radio button is hit through the label around it.
PHONE_FAULTS = """touch => {
  const found = [];
  const width = document.documentElement.scrollWidth;
  if (width > window.innerWidth) found.push(`scrolls sideways: ${width}px wide on a ${window.innerWidth}px screen`);
  for (let el of document.querySelectorAll('a[href], button, input, select, textarea, summary')) {
    if (el.type === 'checkbox' || el.type === 'radio') el = el.closest('label') ?? el;
    if (!el.checkVisibility()) continue;
    const box = el.getBoundingClientRect();
    if (Math.round(box.width) >= touch && Math.round(box.height) >= touch) continue;
    const name = (el.textContent.trim() || el.getAttribute('aria-label') || el.type || '').slice(0, 40);
    found.push(`touch target ${el.tagName.toLowerCase()} "${name}" is ${box.width.toFixed()}x${box.height.toFixed()}`);
  }
  return found;
}"""


def unique(prefix):
    return f"{prefix} {uuid.uuid4().hex[:6]}"


class Screen:
    """One test's browser: its own cookies, and a record of everything that must not happen."""

    def __init__(self, browser, shots):
        self.shots = shots
        self.problems = []
        self.failed_loads_expected = False
        self.prompt_answer = ""
        self.context = browser.new_context(ignore_https_errors=True, viewport=DESKTOP)
        self.context.on("page", self._watch)
        self.page = self.context.new_page()

    def _watch(self, page):
        """Every page, including one a link opens, must stay free of console errors."""
        page.on("console", self._console)
        page.on("pageerror", lambda e: self.problems.append(f"page error: {e}"))
        page.on("dialog", lambda d: d.accept(self.prompt_answer) if d.type == "prompt" else d.accept())

    def _console(self, message):
        if message.type != "error":
            return
        # A browser logs a refused request by itself. The content policy's complaints are never let through.
        faked = self.failed_loads_expected and "Failed to load resource" in message.text
        if not (faked or "401" in message.text or "403" in message.text):
            self.problems.append(message.text)

    def expect_failed_loads(self):
        """For a test that fails a request on purpose."""
        self.failed_loads_expected = True

    def sign_in(self, email=ADMIN):
        # Not "/", which leaves for here by itself, sometimes before the browser is done opening it.
        self.page.goto(ORIGIN + "/signin")
        self.page.get_by_role("link", name="Sign in").click()
        self.page.get_by_label("Email").fill(email)
        self.page.get_by_role("button", name="Sign in").click()
        self.page.wait_for_url(ORIGIN + "/")
        expect(self.page.get_by_role("heading", name="Notebooks")).to_be_visible()

    def api(self, method, path, body=None):
        """Sets something up, as the signed-in page would, without clicking through it."""
        reply = self.page.evaluate(
            """async ([method, path, body]) => {
                 const r = await fetch(path, {method, body, headers: body ? {'content-type': 'application/json'} : {}});
                 return {status: r.status, text: await r.text()};
               }""", [method, path, None if body is None else json.dumps(body)])
        assert reply["status"] < 300, f"{method} {path}: {reply}"
        return json.loads(reply["text"]) if reply["text"] else None

    def audit(self, label, page=None):
        """An axe scan in both colour schemes and at both sizes, and the phone layout."""
        page = page or self.page
        self._scan(page, f"{label}, desktop")
        page.emulate_media(color_scheme="dark")
        self._scan(page, f"{label}, dark")
        page.emulate_media(color_scheme="light")
        page.set_viewport_size(PHONE)
        self._scan(page, f"{label}, phone")
        self.problems += [f"{label}: {fault}" for fault in page.evaluate(PHONE_FAULTS, TOUCH)]
        # WebKit takes a picture by adding a stylesheet, which the content policy refuses and logs.
        if page.context.browser.browser_type.name != "webkit":
            self.photograph(page, label.replace(" ", "-"))
        page.set_viewport_size(DESKTOP)

    def photograph(self, page, name):
        # Left to itself, Playwright hides the text caret with a stylesheet, which the policy refuses too.
        page.screenshot(path=self.shots / f"{name}.png", full_page=True, caret="initial")

    def _scan(self, page, label):
        if not page.evaluate("'axe' in window"):
            page.evaluate(AXE.read_text())
        self.problems += [f"{label}: axe {violation}" for violation in page.evaluate(SCAN)]


def new_notebook(screen, name=None):
    """A notebook of this test's own, opened."""
    made = screen.api("POST", "/api/notebooks", {"name": name or unique("Browser test")})["id"]
    screen.page.goto(f"{ORIGIN}/notebook?id={made}")
    expect(screen.page.get_by_label("Question")).to_be_visible()
    return made


def row(page, text):
    return page.get_by_role("listitem").filter(has_text=text)


def add_file(page, name, media_type, data):
    page.get_by_label("Add file").set_input_files(files=[{"name": name, "mimeType": media_type, "buffer": data}])
    expect(row(page, name).get_by_text("Ready", exact=True)).to_be_visible(timeout=SLOW)


def conversations(page):
    return page.get_by_role("combobox", name="Conversation")


def send(page, question):
    page.get_by_label("Question").fill(question)
    page.get_by_role("button", name="Ask", exact=True).click()


def ask(page, question, citation):
    send(page, question)
    expect(page.get_by_role("link", name=citation).last).to_be_visible(timeout=SLOW)


def write_note(page, title, text):
    """Writes into the open note, or a new one, and waits until it can be searched."""
    page.get_by_label("Title").fill(title)
    page.get_by_label("Text", exact=True).fill(text)
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_text("Saved", exact=True)).to_be_visible()
    expect(row(page, title).get_by_text("Ready", exact=True)).to_be_visible(timeout=SLOW)


def open_citation(page, name):
    with page.expect_popup() as popup:
        page.get_by_role("link", name=name).first.click()
    return popup.value


class Held:
    """Keeps the replies to one request waiting until the test lets them go."""

    def __init__(self, page, pattern, method="GET"):
        self.page, self.pattern, self.method, self.routes = page, pattern, method, []
        page.route(pattern, self._hold)

    def _hold(self, route):
        if route.request.method == self.method:
            self.routes.append(route)
        else:
            route.fallback()

    def wait(self):
        for _ in range(100):
            if self.routes:
                return
            self.page.wait_for_timeout(100)
        raise AssertionError(f"{self.method} {self.pattern} was never asked for")

    def release(self):
        """Lets the reply through and waits until the page has had it."""
        self.wait()
        with self.page.expect_response(self.pattern):
            self.routes.pop(0).fallback()
        self.page.wait_for_timeout(300)
