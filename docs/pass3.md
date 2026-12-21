# yournotes, third pass

**Status: 21 Dec 2026. Built, except pictures of `.docx` and `.pptx` pages and slides (D7):
`office2pdf` fails `cargo deny` (licences and advisories), so those files are read as text only until
that is decided. Nothing has been tried with a real model.** It follows `docs/DESIGN.md` (the design)
and `docs/contracts.md` (the numbers). Where this file and the design disagree, this file wins for the
third pass, and the design is updated when the step that changes it is done.

The first two passes answer questions about files and notes, with checked citations. The third tests
the web pages, lets a student quiz themselves, reads what is in pictures, and adds links.

## 1. Scope

In:

- Frontend tests and coverage.
- Quizzes, multiple choice.
- Vision: scans, handwriting, figures, and image files (PNG, JPEG).
- Links to outside resources.

Out, and left for later: flashcards, study guides, export, large uploads in pieces, Azure deployment,
a real Entra tenant, and a grounding evaluation.

## 2. Decisions

| # | Decision |
|---|---|
| D1 | Order: frontend tests, quizzes, vision, links. Each is its own pull request or several |
| D2 | Mutation testing stays on for every pull request. Pull requests are kept small enough for its 90 minutes |
| D3 | A quiz is made from the files and notes the student ticks, all ticked to begin with. Every attempt is kept |
| D4 | Text in a picture is transcribed, searched and quoted like any text. A figure gets a saved description that only search uses; a citation shows the picture itself. A picture with both does both, and the citation can be of the whole page, slide or image. We do not cut pictures into parts |
| D5 | A claim citing a picture is checked by a verifier that is shown the picture |
| D6 | A model that cannot read images gets the text only, and the answer says which figures it did not read |
| D7 | Slide and page pictures of `.docx` and `.pptx` come from `office2pdf`, then PDFium. No LibreOffice, no second renderer, and no use of embedded pictures on their own. `.doc` and `.ppt` stay text only |
| D8 | Links may point to any supported file type, or a web page. A saved copy is cited, and refreshed only when the student asks |

## 3. Frontend tests and coverage

As `DESIGN.md` section 17 says: Vitest for `web/src/lib` and the components; browser tests split by
screen, with failures faked in Playwright; an axe scan; phone layout on every screen; Chromium,
Firefox and WebKit. CI requires 85% of lines and 90% of functions of the web code. The Rust floor
stops leaving out `src/bin`, so its start-up code needs tests or must move into the library.

## 4. Quizzes

- The worker makes a quiz as a job: spread the count over the chosen material, draft, check quotes,
  verify the answer and that only one option is correct, remove duplicates, top up once, save. Fewer
  questions is better than invented ones.
- New tables for quizzes, questions and attempts, with row security like the others. A job can now be
  a quiz as well as a file or a note.
- Each question keeps its citations. When a source is deleted or changed, the question stays and is
  marked.
- The answer key is not sent to the browser before the student answers.

## 5. Vision

- **What is sent.** A picture of a whole PDF page, or of a rendered Word page or slide, when it has
  little readable text, an image above a small share of the page, or many drawn shapes. An uploaded
  image file is sent as it is. The thresholds are settings; about 5% of the page is the first try.
- **What comes back.** A transcription of the text, and a description of the whole picture. Both are
  embedded. Only the transcription can be quoted. A hit on the description brings the picture.
- **Where it runs.** Text is searchable first; pictures are read after, by the worker through the
  gateway, within the student's limits.
- **Storage.** Page pictures are kept in the file store and deleted with their file.
- **Answering.** The draft and the verifier are given the pictures themselves. An image citation is
  labelled as read from a picture and opens it.
- **Rendering.** `office2pdf` runs in the parser's sandbox, so no new container. It renders for
  pictures only: `office_oxide` still reads the text, and existing locations do not change. Slide
  numbers must match, hidden slides included. A rendered Word page may break differently from Word's,
  so its citation keeps the heading and paragraph and shows no page number.

## 6. Links

- A new `fetcher` service reaches the internet and holds no database access or keys. It refuses
  private addresses, as the gateway does.
- The saved copy is read like an uploaded file. Refreshing makes a new version, and a citation opens
  the version it used, as with notes.

## 7. Done when

- `scripts/checks/*`, clippy, the cargo, web, end-to-end and browser tests pass, with both coverage
  floors.
- A student can make a quiz from chosen material, take it, see each answer's source, and see past
  attempts.
- With a fake vision model: a scan answers a question by quoted text; a figure is found by its
  description and cited as a picture; a `.pptx` slide is cited as a picture.
- A model that cannot read images still answers from text and says what it left out.
- A student can add a link, ask about it, refresh it, and open an old citation.
- Access tests cover every new table and route as user A against user B.

## 8. Risks and open points

- **`office2pdf` is young** (0.12, needs Rust 1.92). The first task of the vision step is to run it on
  real slides and documents and look at the result. There is no second renderer: where it fails, the
  file keeps its text and gets no pictures. Its dependencies must pass `cargo deny`.
- **The default model reads no images.** The shared model is saved with image reading off. A real
  deployment needs a paid provider that reads images, and which one is not decided.
- **Cost.** A slide-heavy course is many vision calls.
- **Web pages.** How their text is extracted, whether their images are read, and whether redirects are
  followed (the gateway follows none).
- **Left from pass 2.** The README's two ways have not been followed by hand from a clean checkout,
  and no whole-crate mutation run has been done.
