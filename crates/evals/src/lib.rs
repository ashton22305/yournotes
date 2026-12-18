//! `evals`: not implemented yet. See docs/contracts.md.
//!
//! A second composition root (contracts.md rule 1). It wires `store-search`, `retrieval` and
//! `clients` itself, so retrieval (recall at 8, the gate) is measured without a chat model, and
//! uses the public HTTP API for end-to-end grounding runs.
//!
//! Public API, relied on by nothing else:
//!
//! ```text
//! bin `yn-eval`; loading and scoring live in lib.rs. Questions and material come from a directory
//! outside git (`YN_EVAL_DIR`), never from the repository.
//! ```
