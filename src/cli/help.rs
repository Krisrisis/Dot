//! Top-level help command construction.
//!
//! Kept out of `parser.rs` because `build.rs` includes that file to generate
//! manpages and has no access to the render/i18n modules.

use clap::CommandFactory;

use crate::cli::DotParser;

/// Build the top-level command used for `dot help`/`dot --help`.
///
/// The upstream `about` sentence is removed and replaced with dot's themed
/// heading so help output starts with a title like the rest of the CLI.
pub fn help_command() -> clap::Command {
	let heading = crate::render::help::heading();
	DotParser::command().about(None).help_template(format!(
		"{heading}\n\n{{usage-heading}} {{usage}}\n\n{{all-args}}{{after-help}}"
	))
}
