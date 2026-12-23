//! Terminal capability detection kept separate from output producers.

use crate::config::Switch;

/// Default human-readable width when no terminal width is supplied.
pub const DEFAULT_WIDTH: usize = 80;
/// Upper bound for human-readable frames and tables.
pub const MAX_WIDTH: usize = 120;
/// Widths below this threshold use compact layouts where supported.
pub const COMPACT_WIDTH: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
	/// Ratatui-backed inline or full-screen UI.
	Tui,
	/// Static line-oriented output on a capable TTY.
	PlainInteractive,
	/// Deterministic ASCII output for pipes, files, dumb or non-UTF-8
	/// terminals.
	PlainStatic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphSet {
	Unicode,
	Ascii,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamTarget {
	Stdout,
	Stderr,
}

/// Raw inputs needed to select an output mode. Callers gather these from the
/// terminal and the existing `Ui`/`Color` configuration; tests can inject them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityInput {
	pub stdout_is_tty: bool,
	pub stderr_is_tty: bool,
	pub term: Option<String>,
	pub locale: Option<String>,
	/// Result of the existing enhanced-UI decision for this command.
	pub enhanced_ui: bool,
	pub color: Switch,
	pub no_color: bool,
	pub width: Option<usize>,
}

impl CapabilityInput {
	pub fn resolve(&self) -> RenderContext {
		let dumb = is_dumb_terminal(self.term.as_deref());
		let utf8 = locale_is_utf8(self.locale.as_deref());
		let capable_tty = self.stdout_is_tty && !dumb && utf8;
		let output = if self.enhanced_ui && capable_tty {
			OutputMode::Tui
		} else if capable_tty {
			OutputMode::PlainInteractive
		} else {
			OutputMode::PlainStatic
		};
		let glyphs = if capable_tty { GlyphSet::Unicode } else { GlyphSet::Ascii };
		let color = if self.no_color { Switch::Never } else { self.color };
		let width = self.width.unwrap_or(DEFAULT_WIDTH).clamp(1, MAX_WIDTH);

		RenderContext {
			output,
			glyphs,
			color,
			width,
			stdout_is_tty: self.stdout_is_tty,
			stderr_is_tty: self.stderr_is_tty,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderContext {
	pub output: OutputMode,
	pub glyphs: GlyphSet,
	pub color: Switch,
	pub width: usize,
	stdout_is_tty: bool,
	stderr_is_tty: bool,
}

impl RenderContext {
	pub fn is_unicode(&self) -> bool { self.glyphs == GlyphSet::Unicode }

	pub fn is_compact(&self) -> bool { self.width < COMPACT_WIDTH }

	/// Effective color decision for one stream. `NO_COLOR` has already been
	/// folded into `self.color` by `CapabilityInput::resolve`.
	pub fn colors_enabled(&self, target: StreamTarget) -> bool {
		match self.color {
			Switch::Always => true,
			Switch::Never => false,
			Switch::Auto => match target {
				StreamTarget::Stdout => self.stdout_is_tty,
				StreamTarget::Stderr => self.stderr_is_tty,
			},
		}
	}
}

/// Context for the line-oriented progress renderer, which writes to stderr.
/// Only plain modes are returned; color decisions stay with the caller because
/// plain progress never emits color escapes.
pub fn progress_plain_context(
	stderr_is_tty: bool,
	term: Option<String>,
	locale: Option<String>,
	width: Option<usize>,
) -> RenderContext {
	CapabilityInput {
		stdout_is_tty: stderr_is_tty,
		stderr_is_tty,
		term,
		locale,
		enhanced_ui: false,
		color: Switch::Never,
		no_color: true,
		width,
	}
	.resolve()
}

/// Render context for line-oriented stdout commands (summaries, history, etc.).
/// Color is passed as the effective [`Switch`] from `Config::color_mode`; tests
/// of pure renderers should construct a context directly instead.
pub fn plain_stdout_context(color: Switch, no_color: bool) -> RenderContext {
	use std::io::{IsTerminal, stderr, stdout};

	let stdout_is_tty = stdout().is_terminal();
	let stderr_is_tty = stderr().is_terminal();
	let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
		.iter()
		.find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()));
	let width = stdout_is_tty.then(rust_apt::util::terminal_width);
	CapabilityInput {
		stdout_is_tty,
		stderr_is_tty,
		term: std::env::var("TERM").ok(),
		locale,
		enhanced_ui: false,
		color,
		no_color,
		width,
	}
	.resolve()
}

/// Effective column width for stdout output using automatic capability rules.
pub fn stdout_columns() -> usize { plain_stdout_context(Switch::Auto, false).width }

/// Effective column width for stderr output (logs, progress, prompts).
/// Mirrors stdout detection: interactive terminals report their real width;
/// pipes/files use the stable default width.
pub fn stderr_columns() -> usize {
	use std::io::{IsTerminal, stderr};
	let is_tty = stderr().is_terminal();
	let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
		.iter()
		.find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()));
	let width = is_tty.then(rust_apt::util::terminal_width);
	progress_plain_context(
		is_tty,
		std::env::var("TERM").ok(),
		locale,
		width,
	)
	.width
}

pub fn is_dumb_terminal(term: Option<&str>) -> bool {
	term.is_some_and(|value| value.eq_ignore_ascii_case("dumb"))
}

/// Best-effort UTF-8 locale check. `C.UTF-8` is UTF-8 capable; plain `C` and
/// `POSIX` are not.
pub fn locale_is_utf8(locale: Option<&str>) -> bool {
	let Some(locale) = locale else {
		// No locale variables set: assume a UTF-8 capable terminal instead of
		// degrading a real interactive terminal to ASCII.
		return true;
	};
	let normalized = locale.to_ascii_uppercase();
	normalized.contains("UTF-8") || normalized.contains("UTF8")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn input() -> CapabilityInput {
		CapabilityInput {
			stdout_is_tty: true,
			stderr_is_tty: true,
			term: Some("xterm-256color".to_string()),
			locale: Some("en_US.UTF-8".to_string()),
			enhanced_ui: false,
			color: Switch::Auto,
			no_color: false,
			width: None,
		}
	}

	#[test]
	fn tty_utf8_selects_plain_interactive_or_tui() {
		let plain = input().resolve();
		assert_eq!(plain.output, OutputMode::PlainInteractive);
		assert_eq!(plain.glyphs, GlyphSet::Unicode);
		assert_eq!(plain.width, DEFAULT_WIDTH);
		assert!(plain.colors_enabled(StreamTarget::Stdout));

		let mut tui_input = input();
		tui_input.enhanced_ui = true;
		let tui = tui_input.resolve();
		assert_eq!(tui.output, OutputMode::Tui);
		assert_eq!(tui.glyphs, GlyphSet::Unicode);
	}

	#[test]
	fn pipes_dumb_and_non_utf8_fall_back_to_static_ascii() {
		let mut pipe = input();
		pipe.stdout_is_tty = false;
		pipe.stderr_is_tty = false;
		let ctx = pipe.resolve();
		assert_eq!(ctx.output, OutputMode::PlainStatic);
		assert_eq!(ctx.glyphs, GlyphSet::Ascii);
		assert!(!ctx.colors_enabled(StreamTarget::Stdout));

		let mut dumb = input();
		dumb.term = Some("dumb".to_string());
		dumb.enhanced_ui = true;
		let ctx = dumb.resolve();
		assert_eq!(ctx.output, OutputMode::PlainStatic);
		assert_eq!(ctx.glyphs, GlyphSet::Ascii);

		let mut c_locale = input();
		c_locale.locale = Some("C".to_string());
		let ctx = c_locale.resolve();
		assert_eq!(ctx.output, OutputMode::PlainStatic);
		assert_eq!(ctx.glyphs, GlyphSet::Ascii);
	}

	#[test]
	fn no_color_does_not_change_glyphs_or_layout() {
		let mut plain = input();
		let colored = plain.resolve();
		plain.no_color = true;
		plain.color = Switch::Always;
		let ctx = plain.resolve();
		assert_eq!(ctx.output, colored.output);
		assert_eq!(ctx.glyphs, colored.glyphs);
		assert_eq!(ctx.color, Switch::Never);
		assert!(!ctx.colors_enabled(StreamTarget::Stdout));
		assert!(!ctx.colors_enabled(StreamTarget::Stderr));
	}

	#[test]
	fn explicit_always_color_is_independent_of_tty_for_color_switch_only() {
		let mut pipe = input();
		pipe.stdout_is_tty = false;
		pipe.color = Switch::Always;
		let ctx = pipe.resolve();
		assert_eq!(ctx.output, OutputMode::PlainStatic);
		assert_eq!(ctx.glyphs, GlyphSet::Ascii);
		assert!(ctx.colors_enabled(StreamTarget::Stdout));
	}

	#[test]
	fn width_is_clamped_and_compact_threshold_is_inclusive() {
		let mut tiny = input();
		tiny.width = Some(0);
		assert_eq!(tiny.resolve().width, 1);
		assert!(tiny.resolve().is_compact());

		let mut wide = input();
		wide.width = Some(500);
		assert_eq!(wide.resolve().width, MAX_WIDTH);

		let mut compact = input();
		compact.width = Some(COMPACT_WIDTH - 1);
		assert!(compact.resolve().is_compact());
		compact.width = Some(COMPACT_WIDTH);
		assert!(!compact.resolve().is_compact());
	}

	#[test]
	fn progress_plain_context_covers_degradation_matrix() {
		let interactive = progress_plain_context(
			true,
			Some("xterm-256color".to_string()),
			Some("en_US.UTF-8".to_string()),
			Some(90),
		);
		assert_eq!(interactive.output, OutputMode::PlainInteractive);
		assert_eq!(interactive.glyphs, GlyphSet::Unicode);
		assert_eq!(interactive.width, 90);

		for (tty, term, locale) in [
			(false, Some("xterm-256color"), Some("en_US.UTF-8")),
			(true, Some("dumb"), Some("en_US.UTF-8")),
			(true, Some("xterm-256color"), Some("C")),
		] {
			let ctx = progress_plain_context(
				tty,
				term.map(str::to_string),
				locale.map(str::to_string),
				None,
			);
			assert_eq!(
				ctx.output,
				OutputMode::PlainStatic,
				"{tty}/{term:?}/{locale:?}"
			);
			assert_eq!(ctx.glyphs, GlyphSet::Ascii, "{tty}/{term:?}/{locale:?}");
			assert_eq!(ctx.width, DEFAULT_WIDTH);
		}

		let no_locale =
			progress_plain_context(true, Some("xterm-256color".to_string()), None, None);
		assert_eq!(no_locale.output, OutputMode::PlainInteractive);
		assert_eq!(no_locale.glyphs, GlyphSet::Unicode);
	}

	#[test]
	fn locale_and_term_helpers_cover_common_variants() {
		for value in ["en_US.UTF-8", "zh_CN.utf8", "C.UTF-8"] {
			assert!(locale_is_utf8(Some(value)), "{value}");
		}
		assert!(locale_is_utf8(None));
		for value in [Some("C"), Some("POSIX"), Some("en_US")] {
			assert!(!locale_is_utf8(value), "{value:?}");
		}
		assert!(is_dumb_terminal(Some("dumb")));
		assert!(is_dumb_terminal(Some("DUMB")));
		assert!(!is_dumb_terminal(Some("xterm")));
		assert!(!is_dumb_terminal(None));
	}
}
