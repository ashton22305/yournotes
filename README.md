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
and its "answers" only repeat lines from your files. (With a key in `deploy/secrets/openrouter.key`,
setup prepares way 2 instead.)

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

Put an OpenRouter key in `deploy/secrets/openrouter.key` (ignored by git; use a separate key with a
low spend limit) **before** running setup, which then sets up the local embedding model too:

```sh
scripts/setup --fake
docker compose up -d --build              # the first build downloads the embedding model (146 MB)
scripts/seed-model
```

You should see setup say it found the key, then `Shared model set: GLM 5.3 (free, OpenRouter)`.
Sign-in is still the fake one. The model is the one in `config/yournotes.toml`; `seed-model` sends the
key to the app's own admin endpoint, which encrypts it, and never prints it.

If you already have an `.env` from way 1, keep it: delete its `EMBEDDING_URL` and `EMBEDDING_MODEL`
lines, add `COMPOSE_PROFILES=local-embedder`, run the last two commands, then
`docker compose run --rm migrate migrate reembed` for files already added.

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

CI also runs checks for unused and copied code, dependencies, Docker files and, on pull requests,
mutation testing of the changed lines; DESIGN.md §17 lists them. If a change to who can reach what
in the database is intended, `UPDATE_SNAPSHOT=1 scripts/dev cargo test --test database` rewrites
`tests/access.snap`; read the diff before committing it.
