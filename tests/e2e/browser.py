#!/usr/bin/env python3
"""Runs the browser tests of every screen (tests/e2e/screens) against the running test stack.

  browser.py [shots-directory] [chromium|firefox|webkit] [test-name...]

A test fails on any console error, which includes a Content Security Policy violation, on any axe
violation, and on a phone layout that scrolls sideways or has a touch target under 44px.

It runs a few setup commands through Docker, so the container is given Docker, and the repository
is mounted at its own path so that Compose's file mounts still resolve:

  npm ci --prefix tests/e2e
  docker run --rm --network host -v "$PWD:$PWD:ro" -w "$PWD" -v /tmp/shots:/shots \\
    -v /var/run/docker.sock:/var/run/docker.sock -v /usr/bin/docker:/usr/bin/docker:ro \\
    -v /usr/libexec/docker/cli-plugins:/usr/libexec/docker/cli-plugins:ro \\
    mcr.microsoft.com/playwright/python:v1.55.0-noble \\
    sh -c 'pip install -q playwright==1.55.0 && python tests/e2e/browser.py /shots chromium'
"""
import pathlib, sys
from playwright.sync_api import sync_playwright

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from run import Person, check, compose
from screens import admin, links, notebook, notebook_failures, notebooks, pictures, quizzes, settings, signin, viewer
from screens.common import ADMIN, Screen

SCREENS = [signin, notebooks, notebook, notebook_failures, links, pictures, quizzes, viewer, settings, admin]
MODEL = {"name": "Shared", "base_url": "http://fake:8080/v1", "model": "fake", "context_size": 16000}


def set_shared_model():
    """So that these tests need nothing run before them."""
    compose("run", "--rm", "migrate", "migrate", "grant", "shared", "fake", "8080")
    person = Person()
    check(person.sign_in(ADMIN) == 303, "admin sign-in")
    person.call("PUT", "/api/endpoints/shared", MODEL, expect=200)


def run(browser, shots, test):
    """One test in a browser of its own; what went wrong, if anything did."""
    screen = Screen(browser, shots)
    try:
        test(screen)
    except (SystemExit, Exception) as e:
        screen.problems.append(f"{type(e).__name__}: {str(e)[:600]}")
    # Taken as a copy first: what taking the pictures logs is not the test's doing.
    problems = list(screen.problems)
    if problems:
        for n, page in enumerate(screen.context.pages):
            screen.photograph(page, f"failed-{test.__name__}-{n}")
    screen.context.close()
    return problems


def main():
    shots = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/shots")
    engine = sys.argv[2] if len(sys.argv) > 2 else "chromium"
    shots.mkdir(parents=True, exist_ok=True)
    set_shared_model()
    failed = ran = 0
    with sync_playwright() as p:
        browser = getattr(p, engine).launch()
        for screen in SCREENS:
            for test in screen.TESTS:
                if sys.argv[3:] and test.__name__ not in sys.argv[3:]:
                    continue
                ran += 1
                problems = run(browser, shots, test)
                failed += bool(problems)
                name = f"{screen.__name__.split('.')[-1]}: {test.__name__.replace('_', ' ')}"
                print("FAIL:" if problems else "ok:", name, flush=True)
                for problem in dict.fromkeys(problems):
                    print("   ", problem, flush=True)
        browser.close()
    print(f"{engine}: {ran - failed} of {ran} passed")
    sys.exit(1 if failed or not ran else 0)


if __name__ == "__main__":
    main()
