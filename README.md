# yournotes

A study assistant that answers only from your own class material, and shows the file and page each
point came from.

The first pass is built: accounts and an admin dashboard, notebooks with PDF files, questions
answered with checked citations, conversations, and a shared or your own chat model. It runs locally
with Docker Compose. The Azure deployment is a later step.

- [`docs/DESIGN.md`](docs/DESIGN.md): what it does and why it is built this way
- [`docs/contracts.md`](docs/contracts.md): what the services promise each other and the browser
- [`docs/ui.md`](docs/ui.md): how it looks and reads

## Try it with the test provider

Needs Docker with Compose. No Entra tenant or AI model: a fake one stands in for both, **anyone can
sign in as anyone**, and its "answers" only repeat lines from your files.

```sh
scripts/setup --fake
docker compose up -d --build
docker compose run --rm migrate migrate grant shared fake 8080
```

Open <https://localhost:8443> and accept the local certificate. Sign in as `admin@example.com`, then
on the Admin page choose "Set shared model", open "Model and provider" and enter URL `http://fake:8080/v1`, any name and model, context 16000.

To try a real model locally instead, keep an OpenRouter key in `deploy/secrets/openrouter.key` (ignored by
git; `chmod 600` it, and use a separate key with a low spend limit) and run `scripts/seed-model`. It sets the
shared model from `config/yournotes.toml` (the free GLM) through the app's own admin endpoint, which
encrypts the key. The key is never printed or passed on a command line. It works with the fake sign-in only.
A free model that is rate limited answers 429, and the script then says to try again.

## Run it for real

1. In a Microsoft Entra External ID tenant:
   - Register an app for sign-in with the redirect URI `https://localhost:8443/api/auth/callback`
     and a client secret. Make sure ID tokens include the `email` claim.
   - Add an app role named `admin` to it, and assign it to yourself.
   - Register a second app for account management, with a client secret and the Microsoft Graph
     application permission `User.ReadWrite.All`, with admin consent.
   - On the user flow, turn sign-up off and the email one-time code on (for password reset).
2. `scripts/setup`, then fill in the blanks in `.env`. The authority looks like
   `https://<tenant-id>.ciamlogin.com/<tenant-id>/v2.0`, and the tenant domain like
   `<tenant>.onmicrosoft.com`.
3. `docker compose up -d --build`. The first build downloads a small embedding model (146 MB).
4. Sign in and set the shared model on the Admin page. The form starts as OpenRouter's free GLM 5.3
   (`z-ai/glm-5.3:free`), so it asks only for your OpenRouter key; the defaults are in
   `config/yournotes.toml`, and "Model and provider" changes them.

A model on your own computer is `http://host.docker.internal:<port>/v1`, and needs a grant:

```sh
docker compose run --rm migrate migrate grant <your email or "shared"> host.docker.internal <port>
```

Limits are in [`config/yournotes.toml`](config/yournotes.toml). Back up the database and file
volumes together, and `GATEWAY_KEYS` from `.env` separately.

## Develop

Everything builds in containers.

```sh
scripts/dev cargo test --all-features     # unit, database and service tests, with a throwaway Postgres and Azurite
scripts/dev cargo clippy --all-features --all-targets
scripts/dev cargo fmt --check
python3 scripts/checks/limits.py          # no limit in code; config, struct and docs agree
python3 scripts/checks/contracts.py       # routes and error codes match docs/contracts.md
scripts/dev npm ci && scripts/dev npm run check && scripts/dev npm run build
tests/e2e/run.py                          # against a running test-provider stack
tests/e2e/regressions.py                  # then this, for faults found earlier
```

`tests/e2e/browser.py` clicks through the screens; its first lines say how to run it.

CI also runs checks for unused and copied code, dependencies, Docker files and, on pull requests,
mutation testing of the changed lines; DESIGN.md §17 lists them. If a change to who can reach what
in the database is intended, `UPDATE_SNAPSHOT=1 scripts/dev cargo test --test database` rewrites
`tests/access.snap`; read the diff before committing it.
