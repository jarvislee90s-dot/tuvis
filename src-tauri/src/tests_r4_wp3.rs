//! AG-P4-R4 WP3 Task 08–11 agy_r4_ tests module (owned by test-engineer, then run by implementer).
//!
//! Module layout:
//! - `common`: shared fixtures (in-memory SQLite + synthetic tempdir JSONL).
//! - `task08`: Receipt.reasonCode whitelist projection + ProductionProvider/dev_submit guards
//!   (plus HTTP route tests that reference the new pure projection function).
//! - `task09`: normalize_jsonl / new_completed_inputs contract tests (types/functions to implement).
//! - `task10`: post-freeze partial tail, duplicate same-text baseline, rewritten prefix,
//!   and post-observed stability via `receipt::begin_if` / `receipt::reconcile_observed_evidence`.
//! - `task11`: `ClientReclaim` + `DeliveryGuard::close_and_wait` type contract, business-evidence
//!   independence from client exit, Permit/lane release, and concurrent `query` single-flight behavior.

mod common;
mod task08;
mod task09;
mod task10;
mod task11;
