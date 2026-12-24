//! Presentation model and bridge protocol for the `/work` dashboard.
//!
//! Harness owns every fact here. The bridge projects active lifecycle edges,
//! owned workflow records, and job registry views; the frontend only parses,
//! correlates, and draws them.

pub mod conversation;
pub mod list;
pub mod model;
pub mod ui;
