//! Shared human-readable rendering primitives for dot.
//!
//! The components in this module are pure: they turn plain data into lines of
//! text and never perform terminal, APT, filesystem or network I/O. Ratatui
//! widgets can consume the same labels, widths and glyph decisions.
//!
//! Steps 2-7 wired capabilities, frames, steps, tables, text helpers,
//! progress and tree components into command output. The remaining allowance
//! covers library-only helpers exercised by tests and the legacy `get_table`
//! entry point / re-exports kept as the shared renderer API surface.

#![allow(dead_code, unused_imports)]

pub mod banner;
pub mod capability;
pub mod frame;
pub mod help;
pub mod progress;
pub mod steps;
pub mod table;
pub mod text;
pub mod tree;

#[cfg(test)]
pub(crate) mod test_support;

pub use capability::{CapabilityInput, GlyphSet, OutputMode, RenderContext, StreamTarget};
pub use frame::BoxFrame;
pub use steps::{
	StepIcon, big_heading, operation_icon, single_rule, stats_line, status_badge, status_line,
	step_header, substep,
};
pub use table::Table;
pub use text::Align;
pub use tree::{TreeNode, render_tree};
