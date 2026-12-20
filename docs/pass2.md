# yournotes, second pass

**Status: 20 Dec 2026. A plan, not built.** It follows `docs/DESIGN.md` (the design) and
`docs/contracts.md` (the numbers). Where this file and the design disagree, this file wins for the
second pass, and the design is updated when the step that changes it is done.

The first pass answers questions about PDF files, with checked citations. The second pass adds the
other things a student keeps in a notebook (notes, text, Markdown, Word, PowerPoint), measures how
good the answers are, and makes the project easier to start and to trust.

## 1. Scope

In:

- Housekeeping: mutation tests, a README that starts the app three ways, a re-embed command, clear
  handling of a rate-limited model.
- The grounding evaluation (design section 17), built early and run on the free GLM.
- Locations that are not pages: heading and line, heading and paragraph, slide.
- Text and Markdown files.
- Notes, with versions.
- Word and PowerPoint, old and new formats (`.docx`, `.doc`, `.pptx`, `.ppt`), read directly with the
  `office_oxide` crate, with no PDF conversion.

Out, and left for the third pass or later:

- Quiz, flashcards and study guide (design section 13). They need tables and job types of their own.
- Vision, scans and handwriting. Links. Export.
- Azure deployment, and a real Entra tenant (not set up, so the docs keep saying "not verified").
- Speed work on the answer path (parallel verification, streaming claims, a fast model for questions
  with no derived claims). Only the retry and clearer errors are in this pass.
- OpenDocument and spreadsheets. `office_oxide` also reads `.xlsx` and `.xls`, so spreadsheets are a
  cheap addition later; they need a sheet-and-rows location.

## 2. Decisions

| # | Decision |
|---|---|
| D1 | Order: housekeeping, evaluation runner, locations, text and Markdown, notes, Word and PowerPoint, final run. The evaluation runs alongside everything after step 2 |
| D2 | Word and PowerPoint, old and new formats, are read inside the parser with the `office_oxide` crate. No LibreOffice, no new image, no PDF conversion (section 6) |
| D3 | Notes are versioned. A citation names the version it used. Search uses only the current version (section 5) |
| D4 | The evaluation uses the free GLM through the shared model. It is run on demand, not in every pull request, and it must tolerate a 429 |
| D5 | Mutation targets (section 3): 85% of viable mutants caught over the crate, 95% in the modules that guard access, keys, addresses and quotes. In a pull request, every missed mutant is fixed or listed with a reason. Proposed, not yet agreed |
| D6 | Nothing in this pass needs a real Entra tenant. Sign-in code stays as it is, still unverified |
| D7 | No data migration. The only first-pass data is on one development machine, and `migrations/FROZEN` is still 0, so schema changes edit the existing migrations in place and the local database is reset. `FROZEN` is raised at the first real release, not before |
| D8 | Every new limit goes in `config/yournotes.toml` and `docs/contracts.md`, like the first pass (`scripts/checks/limits.py` enforces it) |

## 3. Housekeeping (step 1)

**README.** Three ways to start, each with its own short list of commands and a "you should see"
line:

1. The fake provider: `scripts/setup --fake`, `docker compose up -d --build`, sign in as
   `admin@example.com`. No key, nothing external.
2. Local with a real model: as 1, then a key in `deploy/secrets/openrouter.key` and
   `scripts/seed-model`, and the `local-embedder` profile for real search (the fake embedder cannot
   match meaning).
3. A real Entra tenant: the existing steps, marked not verified.

Troubleshooting entries, each from something that actually went wrong: a full disk and how to grow
the partition; a free model answering 429; files uploaded under a different embedder not being
found (see re-embed); a stored key unreadable after `scripts/setup` ran again (the `GATEWAY_KEYS`
secret changed).

**Re-embed.** `migrate reembed` clears the vectors of chunks whose `embedding_model` differs from the
current one, and puts those files back in the queue with parsing marked done, so the worker only
embeds. It runs as the owner role, because the worker's role may only write vectors under a lease.
Files show as processing until finished. A test covers a model change.

**A rate-limited model.** A 429 from the model is retried once after a short wait, within the
answer's time limit. Saving a model reports "the model is rate limited, try again" and not
"unavailable". The error code table gains no new code; the message differs.

**Mutation testing.** Run `cargo mutants` over the whole crate once. Fix survivors by strengthening
tests, not by excluding lines. The rest go in `.cargo/mutants.toml` with a reason each. Then
`--in-diff` stays in CI for every later pull request, as the design says.

The targets, for a strict but not mission-critical codebase:

| Where | Target | Why |
|---|---|---|
| The whole crate | 85% of viable mutants caught | The code is already held to 85% line coverage, strict lints and small functions, so a lower figure would mean tests that run lines without checking them. Community projects commonly use about 70% as a floor and 85-90% for core logic; these are conventions, not cargo-mutants guidance |
| `vault`, the access and session code, address checks in the gateway, the quote and claim checks in `grounding`, the job lease | 95% | A missed mutant here is a security or correctness hole, not a style problem |
| A pull request | Every missed mutant fixed or listed with a reason | A percentage over a small diff is noise, so the rule is per mutant |

The score is caught / (caught + missed). Unviable mutants (they do not compile) are left out, and a
timeout counts as caught, because a mutant that hangs the tests is noticed. The full run is slow, so
it runs locally or on a schedule, and its time is written down. Log which mutants are accepted as
survivors with the commit that accepted them.

## 4. Evaluation runner and locations (steps 2 and 3)

**Evaluation.** `tests/eval/` holds a corpus of a few public-domain or openly licensed documents and
60 questions: 35 answerable, 10 partial, 15 absent but plausible, each with the passage that answers
it. 40 are for tuning and 20 are not looked at until a report. The runner uses the live stack and
the shared model, and prints the five measures of design section 17 with the pass-1 targets beside
them. It never prints a key. A 429 is retried with backoff and counted separately, so a busy free
model is not scored as a refusal. Results are written to a dated file so changes can be compared.

**Locations.** Pages are stored as an integer in `segment`, `chunk` and `citation`. Pass 2 needs
`{page}`, `{slide}` and `{heading, paragraph}`, which contracts already lists.

- `segment`, `chunk` and `citation` replace `page` with a `location` column (jsonb). A check
  constraint allows exactly the known shapes. There is no backfill (D7): the migrations are edited in
  place and the development database is recreated.
- A segment is a "unit of reading": a PDF page, a slide, a section of a document. Its primary key
  stops being the page number and becomes its order within the file (`unit`), and the location says
  what the unit is.
- The citation text the browser shows names the unit: "page 3", "slide 5", "Methods, paragraph 2".
- The quote checks are unchanged. They compare the quoted words with the cited passage's text.

## 5. Text, Markdown and notes (steps 4 and 5)

**Text and Markdown files.**

- Accepted only if the bytes are valid UTF-8 (a leading byte-order mark is dropped) and have no NUL
  bytes. The extension is not trusted. Maximum size is a new limit.
- Markdown is read for headings. Each heading starts a unit, and text before the first heading is
  one unit with no heading. A plain text file is split into units of a set number of lines.
- Locations are `{heading, paragraph}` for Markdown and a line range for text. A line range is a
  fourth location shape: `{lines: [from, to]}`. This adds to the contracts table.
- The viewer is a text page with the cited unit highlighted. The original is downloadable as for PDFs.
- Chunking follows units, then the same size rules as for PDFs.

**Notes.**

- A note has a title and a Markdown body and belongs to one notebook. Maximum body size is a limit.
- Tables: `note` (id, notebook, account, title, current version) and `note_version` (id, note, number,
  body, created). A chunk belongs either to a file or to a note version, so `chunk.source_id`
  becomes nullable and gains `note_version_id`, with a check that exactly one is set.
- Saving a note writes a version, makes it current, and puts a small job in the queue to chunk and
  embed it. Search only sees chunks of current versions. The chunks of a replaced version are
  removed after its embedding is no longer needed; the version's text is kept.
- A citation to a note stores the note version. Opening it shows that version's text, labelled with
  its date and whether a newer version exists. This is the answer to the design's open question.
- A version a saved answer cites is never removed. Versions nothing cites are removed after a
  number of days (a limit), keeping at least the current one.
- A note counts toward the account's storage limit. Deleting a notebook deletes its notes and
  versions, with the same 30-day rule as files.
- A note's text is material, never instructions, like a file's. A student may type anything in it.
- The editor is a plain text area with a preview. No rich editor, no autosave in this pass beyond a
  Save button and a warning when leaving with unsaved changes.
- Routes: list, create, read, update and delete under a notebook, and read of a past version. The
  contracts table and `scripts/checks/contracts.py` list them.

## 6. Word and PowerPoint (step 6)

**The crate.** `office_oxide` (MIT or Apache-2.0, so inside our `cargo deny` licence list) reads
`.docx`, `.pptx`, `.xlsx` and the old `.doc`, `.ppt` and `.xls` in pure Rust. Its dependencies are
`zip`, `quick-xml`, `flate2` and `encoding_rs` among others. It brings no native code and no TLS. It
turns a file into a structure (`DocumentIR`: sections, then headings, paragraphs, tables and lists),
which gives us headings and slides to use as locations and not only flat text. Checked on crates.io
on 20 Dec 2026: version 0.1.17, first published April 2026, last release November 2026.

**Cautions about it.** It is young, at 0.1.x, and its old-format readers are the least proven part.
A file is untrusted input, so the crate runs only inside the parser, which already has no network,
a 1,024 MB memory limit and a time limit. We add our own checks before calling it: size, and a
look at the zip's entry count, total uncompressed size and ratio from its directory. The pinned
version is checked with `cargo deny` and `cargo audit` like any other.

**Where it runs.** In the parser service, which today takes PDFs. It gains a second route (or a
type field) for Office files, and returns the same kind of result as for a PDF: units with text and
a location. No new service and no new image.

- **Detection.** By content, not name. A zip with `[Content_Types].xml` and `word/document.xml` or
  `ppt/presentation.xml`; or an OLE2 compound file with the Word or PowerPoint streams. Anything
  else with those extensions is refused with a plain message. Password-protected files are refused
  with "remove the password first".
- **Word.** A heading starts a unit; location is `{heading, paragraph}`. Tables are read row by row.
  Images and comments are ignored.
- **PowerPoint.** One unit per slide, in order; location is `{slide}`. Title, text and tables are
  read. Speaker notes are read as a labelled part of the same unit.
- **Viewer.** The extracted-text view from step 4, highlighted at the cited unit. The original
  downloads and opens in the person's own application.
- **Said on the file, not hidden.** Text inside images and charts is not read. Reading order of floating
  boxes may differ from what a person sees.
- **Tests.** Fixtures for each of the four formats are small files committed to the repository. The
  `.doc` and `.ppt` ones are made once with LibreOffice on a developer's machine, in a throwaway
  container that is not part of the build, and checked in. Tests also cover a zip with a huge ratio,
  a truncated file, a password-protected file and a renamed non-Office file.
- **Why not convert to PDF.** The design's plan (LibreOffice in its own service) gives an exact page to
  open, but adds a roughly 1 GB image and a large attack surface. If exact pages are wanted later,
  a converter can be added behind the same interface.

## 7. Done when

- `scripts/checks/*`, clippy, the unit, database and service tests and the end-to-end and browser
  tests pass, as in the first pass.
- A whole-crate mutation run is done, with its score and the accepted survivors recorded.
- The evaluation runner has produced a report on the free GLM, with the five measures against their
  targets. Missed targets are listed with what was tried, and nothing is tuned on the 20 held-out questions.
- A student can add a note, edit it, ask a question that cites it, edit it again, and open the old
  answer's citation to see the version it used.
- A student can add `.txt`, `.md`, `.docx` and `.pptx` files and get cited answers, with locations
  that open correctly.
- The README starts the app all three ways, and the first two were followed from a clean checkout.
- Access tests cover notes and note versions as user A against user B, the access snapshot is
  updated on purpose, and the new tables have row security like the others.

## 8. Risks and open points

- **The free GLM.** It is slow and often rate limited, so evaluation runs may need several tries and
  results will vary. If they are too noisy to compare, say so in the report and switch to a faster
  model for the evaluation only.
- **`office_oxide` is young.** Its old-format readers may mishandle real files or fail on odd ones.
  The sandbox bounds the damage, and a failed file is shown as failed, as a bad PDF is. If it proves
  unreliable on real files, `.doc` and `.ppt` are dropped first and the new formats stay. The evaluation
  corpus includes one file of each type.
- **Schema change.** Step 3 rewrites the key of `segment` and replaces `page` in three tables. With no data to keep
  it is a matter of editing the migrations, the code and the access snapshot together, and the tests
  catch what is missed.
- **Reading order in Word and PowerPoint.** The XML does not always match what a person sees. Floating
  boxes and columns may come out in a different order. Accepted for now and noted on the file.
- **Citing quotes that span units.** A quote must fit one unit, as it fits one page now.
- **Large notes.** The design allows a note to be anything. A size limit and chunking keep the
  worker's cost bounded.
