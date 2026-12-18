# yournotes

A local-first, NotebookLM-style study assistant. Upload class material, then generate
quizzes, study guides, flashcards, and grounded Q&A — answered **only** from your own
material, using retrieval-augmented generation (RAG) and any OpenAI-compatible model you
choose, local or remote.

Status: design phase. No implementation yet.

## Design

- [`docs/DESIGN.md`](docs/DESIGN.md): system design (architecture, authentication and
  isolation, data model, job queue, ingestion, grounding, build order).
- [`docs/contracts.md`](docs/contracts.md): how the parts fit: calls, HTTP, errors, limits.
- [`docs/ui.md`](docs/ui.md): UI rules.
