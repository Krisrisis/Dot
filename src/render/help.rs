//! Themed heading for the clap-rendered help output.
//!
//! Clap owns the help body (`Usage`, `Commands`, `Options`). dot only replaces
//! the upstream `about` sentence with the same blank-line heading used by the
//! rest of the CLI, so `dot help` and `dot --help` start with a title instead
//! of an English one-liner.

use crate::config::Switch;
use crate::config::color::{Color, Theme, ThemePalette};
use crate::render::capability::plain_stdout_context;
use crate::render::steps::{StepIcon, title_with_icon};

/// `📖 dot Help` (or the ASCII equivalent) with the primary theme colour.
pub fn heading() -> String {
	let context = plain_stdout_context(color_mode(), false);
	let title = title_with_icon(
		Some(StepIcon::Help),
		&crate::t!("help-title"),
		context.glyphs,
	);
	let title = crate::render::text::truncate_with_ellipsis(&title, context.width.max(1));
	Color::new(color_mode(), ThemePalette::default()).color(Theme::Primary, title)
}

/// Effective colour switch from the raw CLI/env before clap parses help.
pub(crate) fn color_mode() -> Switch {
	if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
		return Switch::Never;
	}

	let args: Vec<String> = std::env::args().skip(1).collect();
	let mut mode = Switch::Auto;
	let mut index = 0;
	while index < args.len() {
		match args[index].as_str() {
			"--no-color" => mode = Switch::Never,
			"--color" => {
				if let Some(value) = args.get(index + 1) {
					mode = switch(value);
				}
				index += 1;
			},
			arg => {
				if let Some(value) = arg.strip_prefix("--color=") {
					mode = switch(value);
				}
			},
		}
		index += 1;
	}
	mode
}

fn switch(value: &str) -> Switch {
	match value.trim().to_ascii_lowercase().as_str() {
		"always" => Switch::Always,
		"never" => Switch::Never,
		_ => Switch::Auto,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn switch_parses_clap_color_choices() {
		assert_eq!(switch("always"), Switch::Always);
		assert_eq!(switch("never"), Switch::Never);
		assert_eq!(switch("auto"), Switch::Auto);
		assert_eq!(switch("unexpected"), Switch::Auto);
	}
}
