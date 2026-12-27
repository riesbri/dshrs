//! Subagents and other work: the bridge protocol, the list under the prompt
//! and the `/work` dashboard.
//!
//! Harness owns every fact here. The bridge projects active lifecycle edges,
//! owned workflow records, and job registry views; the frontend only parses,
//! correlates, and draws them.

pub mod confirm;
pub mod conversation;
mod job_output;
pub mod list;
pub mod model;
pub mod store;
mod tree;
pub mod ui;

/// Work text on one line, without terminal controls, and bounded.
fn flat(text: &str) -> String {
    crate::display::work_flat(text, 4096)
}
