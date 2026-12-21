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

Either way needs only Docker with Compose. There is nothing to set up first: Compose reads
[`compose.override.yaml`](compose.override.yaml) by itself, which is for **development only**. Its
passwords and keys are public, and **anyone can sign in as anyone** through its fake sign-in.

### 1. With the test provider

No Entra tenant, AI model or key: a fake one stands in for the sign-in and the chat model, and its
"answers" only repeat lines from your files. Search uses a small local embedding model.

```sh
docker compose up -d --build              # the first build downloads the embedding model (146 MB)
```

Open <https://localhost:8443>, accept the local certificate and sign in as `admin@example.com`.

You should see your notebooks; then, in a new one, an added file becomes ready and a question using
its words is answered with a citation.

### 2. With a real model

Add your OpenRouter key to `.env`, which git ignores, and start as above:

```sh
echo 'OPENROUTER_API_KEY=<your key>' >> .env && chmod 600 .env
docker compose up -d --build
```

The shared model is then the one in `config/yournotes.toml`, OpenRouter's free GLM, and its key is
stored encrypted. Sign-in is still the fake one. Use a separate key with a low spend limit: it is
encrypted with a key that is public here. A model you choose on the Admin page is left alone by later
starts.

### Also

A model on your own computer is `http://host.docker.internal:<port>/v1`, and needs a grant:

```sh
docker compose run --rm migrate migrate grant <your email or "shared"> host.docker.internal <port>
```

Limits are in [`config/yournotes.toml`](config/yournotes.toml). Outside development, name the Compose
files (`-f compose.yaml`) so that the override is left out, set the variables that file leaves empty,
back up the database and file volumes together, and `GATEWAY_KEYS` separately.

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

**Old files are no longer found after changing the embedding model** (`EMBEDDING_MODEL`). Only
passages embedded by the same model can be compared. Restart with the new setting, then embed them
again:

```sh
docker compose up -d
docker compose run --rm migrate migrate reembed
```

Files show as processing until this is done.

**`migrate` fails with "password authentication failed"**, or the gateway log says "a stored model key
could not be decrypted". The database was made with other passwords and keys than these, for example
by an earlier version of this repository, which generated them into `.env`. `docker compose down -v`
starts over and **deletes all data**. Remove that old `.env` too.

## Develop

Everything builds in containers.

```sh
scripts/dev cargo test --all-features     # unit, database and service tests, with a throwaway Postgres and Azurite
scripts/dev cargo clippy --all-features --all-targets
scripts/dev cargo fmt --check
python3 scripts/checks/limits.py          # no limit in code; config, struct and docs agree
python3 scripts/checks/contracts.py       # routes and error codes match docs/contracts.md
scripts/dev npm ci && scripts/dev npm run check && scripts/dev npm test && scripts/dev npm run build
echo COMPOSE_FILE=compose.yaml:compose.override.yaml:deploy/compose.ci.yaml >> .env   # as CI runs it
docker compose up -d --build              # the test provider also embeds, so no key may be in .env
tests/e2e/run.py                          # against that stack
tests/e2e/regressions.py                  # then this, for faults found earlier
```

`tests/e2e/browser.py` tests every screen in a browser; its first lines say how to run it.

CI also runs checks for unused and copied code, dependencies, Docker files and, on pull requests,
mutation testing of the changed lines; DESIGN.md §17 lists them. If a change to who can reach what
in the database is intended, `UPDATE_SNAPSHOT=1 scripts/dev cargo test --test database` rewrites
`tests/access.snap`; read the diff before committing it.
