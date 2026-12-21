# yournotes

A study assistant that answers only from your own class material, and shows the file and page each
point came from.

It has accounts and an admin dashboard, notebooks, questions answered with checked citations,
conversations, and a shared or your own chat model. A notebook takes PDF, Word (`.docx`, `.doc`),
PowerPoint (`.pptx`, `.ppt`), text (`.txt`) and Markdown files, and notes written in the app. It runs
locally with Docker Compose. The Azure deployment is a later step.

- [`docs/DESIGN.md`](docs/DESIGN.md): what it does and why it is built this way
- [`docs/contracts.md`](docs/contracts.md): what the services promise each other and the browser
- [`docs/ui.md`](docs/ui.md): how it looks and reads

## Start it

Each way needs Docker with Compose. `scripts/setup` writes `.env` once and will not overwrite it.

### 1. With the test provider

No Entra tenant, AI model or key: a fake one stands in for both, **anyone can sign in as anyone**,
and its "answers" only repeat lines from your files.

```sh
scripts/setup --fake
docker compose up -d --build
docker compose run --rm migrate migrate grant shared fake 8080
```

Open <https://localhost:8443>, accept the local certificate and sign in as `admin@example.com`. On the
Admin page choose "Set shared model", open "Model and provider" and enter URL `http://fake:8080/v1`,
any name and model, context 16000,
and any text as the key (the form asks for one; the test provider ignores it).

You should see the model saved; then, in a new notebook, an added file becomes ready and a question
using its words is answered with a citation.

### 2. Locally, with a real model

Start as in way 1 (the grant and the fake shared model are not needed). Search with the test provider
only matches shared words, so also run the local embedding model: in `.env`, delete the
`EMBEDDING_URL` and `EMBEDDING_MODEL` lines and add `COMPOSE_PROFILES=local-embedder`. Put an
OpenRouter key in `deploy/secrets/openrouter.key` (ignored by git; use a separate key with a low spend
limit). Then:

```sh
chmod 600 deploy/secrets/openrouter.key
docker compose up -d --build              # the first build downloads the embedding model (146 MB)
docker compose run --rm migrate migrate reembed   # only needed if files were added before the change
scripts/seed-model
```

You should see `Shared model set: GLM 5.3 (free, OpenRouter)`. The model is the one in
`config/yournotes.toml`; the script sends the key to the app's own admin endpoint, which encrypts it,
and never prints it. It works with the fake sign-in only.

### 3. With a real Entra tenant (not verified)

These steps have not been run against a real tenant.

1. In a Microsoft Entra External ID tenant:
   - Register an app for sign-in with the redirect URI `https://localhost:8443/api/auth/callback`
     and a client secret. Make sure ID tokens include the `email` claim.
   - Add an app role named `admin` to it, and assign it to yourself.
   - Register a second app for account management, with a client secret and the Microsoft Graph
     application permission `User.ReadWrite.All`, with admin consent.
   - On the user flow, turn sign-up off and the email one-time code on (for password reset).
2. `scripts/setup`, then fill in the blanks in `.env`. The authority looks like
   `https://<tenant-id>.ciamlogin.com/<tenant-id>/v2.0`, and the tenant domain like
   `<tenant>.onmicrosoft.com`. `.env` already turns on the local embedding model.
3. `docker compose up -d --build`. The first build downloads that model (146 MB).
4. Sign in and set the shared model on the Admin page. The form starts as OpenRouter's free GLM 5.3
   (`z-ai/glm-5.3:free`), so it asks only for your OpenRouter key; the defaults are in
   `config/yournotes.toml`, and "Model and provider" changes them.

You should see Microsoft's sign-in page, and after signing in, the Admin page in the app.

### Also

A model on your own computer is `http://host.docker.internal:<port>/v1`, and needs a grant:

```sh
docker compose run --rm migrate migrate grant <your email or "shared"> host.docker.internal <port>
```

Limits are in [`config/yournotes.toml`](config/yournotes.toml). Back up the database and file
volumes together, and `GATEWAY_KEYS` from `.env` separately.

## If something goes wrong

**The disk is full** (builds fail with "no space left on device", uploads fail, Postgres stops).
`df -h /` shows how full it is and `docker system df` what Docker holds; `docker builder prune` frees
the build cache. To make a virtual machine's disk bigger, enlarge it in the hypervisor or cloud
console, find the partition with `lsblk`, then grow the partition and its filesystem. For an ext4
root on `/dev/sda1` (`growpart` is in the `cloud-guest-utils` package):

```sh
sudo growpart /dev/sda 1
sudo resize2fs /dev/sda1
```

**"The model is rate limited. Try again."** The model answered 429, which free models often do. It
was already tried twice. Wait a minute and ask again, or pick another model under "Model and
provider". The same message can appear when saving a model, which then is not saved.

**Old files are no longer found after changing the embedding model** (`EMBEDDING_MODEL`, for example
moving from way 1 to way 2). Only passages embedded by the same model can be compared. Restart with
the new setting, then embed them again:

```sh
docker compose up -d
docker compose run --rm migrate migrate reembed
```

Files show as processing until this is done.

**Asking says "Something went wrong" and the gateway log says "a stored model key could not be
decrypted"** (`docker compose logs gateway`). `GATEWAY_KEYS` in `.env` is not the one the key was
saved under, for example because `.env` was deleted and `scripts/setup` run again. Put the old value
back. Without it, enter the keys again: `scripts/seed-model` or the Admin page for the shared model,
and each person for their own. A new `.env` also has new database passwords, which an existing
database refuses; if `migrate` fails on that and the old `.env` is gone, `docker compose down -v`
starts over and **deletes all data**.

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

`tests/eval/evaluate.py` measures how good the answers are, on a running stack with a real shared
model (way 2): 40 questions for tuning, or with `--held-out` the 20 kept for reports. Its first lines
say more; `tests/eval/check.py` checks the questions and scoring without a stack.

CI also runs checks for unused and copied code, dependencies, Docker files and, on pull requests,
mutation testing of the changed lines; DESIGN.md §17 lists them. If a change to who can reach what
in the database is intended, `UPDATE_SNAPSHOT=1 scripts/dev cargo test --test database` rewrites
`tests/access.snap`; read the diff before committing it.
