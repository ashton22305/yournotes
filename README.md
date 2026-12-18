# yournotes

A local-first, NotebookLM-style study assistant. Upload class material, then generate
quizzes, study guides, flashcards, and grounded Q&A — answered **only** from your own
material, using retrieval-augmented generation (RAG) and any OpenAI-compatible model you
choose, local or remote.

Status: foundation. The database (schema, isolation, queue), the shared contracts and the
grounding kernel are implemented and tested; the services are not yet.

## Design

- [`docs/DESIGN.md`](docs/DESIGN.md): system design (architecture, authentication and
  isolation, data model, job queue, ingestion, grounding, build order).
- [`docs/contracts.md`](docs/contracts.md): how the parts fit: ports, HTTP, errors, ownership.
- [`docs/ui.md`](docs/ui.md): UI rules.
