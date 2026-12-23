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

/// Whether help output should carry ANSI colour on the current stdout.
pub(crate) fn color_enabled() -> bool {
	Color::new(color_mode(), ThemePalette::default())
		.can_color(crate::config::color::Target::Stdout)
}

/// Fits clap-rendered help text to the terminal width. Lines that already fit
/// are untouched; over-wide lines are word-wrapped with indentation preserved
/// and ANSI styling kept on tokens. Over-wide single tokens are truncated
/// with an ellipsis.
pub(crate) fn fit_help_text(text: &str, width: usize) -> String {
	let width = width.max(1);
	let mut out = Vec::new();
	for line in text.lines() {
		if crate::render::text::display_width(line) <= width {
			out.push(line.to_string());
			continue;
		}
		if line.trim().is_empty() {
			out.push(String::new());
			continue;
		}
		let leading = line.chars().take_while(|c| *c == ' ').count();
		let indent = " ".repeat(leading.min(width.saturating_sub(1)));
		let content = &line[leading..];
		let mut current = indent.clone();
		let mut current_width = crate::render::text::display_width(&current);
		let mut first_on_line = true;
		for word in content.split(' ').filter(|word| !word.is_empty()) {
			let word_width = crate::render::text::display_width(word);
			if !first_on_line && current_width + 1 + word_width > width {
				out.push(current);
				current = indent.clone();
				current_width = crate::render::text::display_width(&current);
				first_on_line = true;
			}
			if first_on_line && current_width + word_width > width {
				let available = width.saturating_sub(current_width).max(1);
				let fitted = crate::render::text::truncate_with_ellipsis(word, available);
				current_width += crate::render::text::display_width(&fitted);
				current.push_str(&fitted);
				first_on_line = false;
				continue;
			}
			if !first_on_line {
				current.push(' ');
				current_width += 1;
			}
			current.push_str(word);
			current_width += word_width;
			first_on_line = false;
		}
		if !current.trim().is_empty() {
			out.push(current);
		}
	}
	let mut result = out.join("\n");
	if text.ends_with('\n') {
		result.push('\n');
	}
	result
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

	#[test]
	fn fit_help_text_wraps_and_truncates_to_narrow_widths() {
		let text = "  list          List all packages or only packages based on the provided name\n  -h, --help    Print help\n";
		for width in [40, 60, 120, 200] {
			let fitted = fit_help_text(text, width);
			assert!(
				fitted
					.lines()
					.all(|line| crate::render::text::display_width(line) <= width),
				"overflow at {width}: {fitted:?}"
			);
			assert!(fitted.contains("List all packages"));
		}
		let colored = "  \x1b[1m--flag\x1b[0m description text that wraps nicely";
		let fitted = fit_help_text(colored, 24);
		assert!(fitted.contains('\x1b'));
		assert!(
			fitted
				.lines()
				.all(|line| crate::render::text::display_width(line) <= 24)
		);
	}
}
