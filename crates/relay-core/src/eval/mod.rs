//! AI capability evaluation center (model + scoring).
//!
//! Replaces the legacy score model, where the tier of a model was decided by
//! whether an external leaderboard entry happened to exist for it, with task
//! based evaluation of the models the user actually configured.

// The eval layer ships whole: some helpers (owned run options, row
// comparison variants, progress payloads) are only reached through the
// desktop command layer, so the library build may not use them all yet.
#![allow(dead_code)]

pub mod agent;
pub mod bank;
pub mod code;
pub mod constraint;
pub mod judge;
pub mod model;
pub mod report;
pub mod run;

pub use bank::{load_bank, save_bank, select_cases, render_prompt, bank_summary, import_bank, parse_bank, validate_bank};
pub use report::build_report;
pub use model::{Bank, BankSummary, Case, CaseVerdict, CategoryScore, EvaluationReport, Gate};
