//! Top-level help command construction.
//!
//! Kept out of `parser.rs` because `build.rs` includes that file to generate
//! manpages and has no access to the render/i18n modules.

use clap::ColorChoice;
use clap::CommandFactory;
use clap::builder::styling::{AnsiColor, Color as ClapColor, Style as ClapStyle, Styles};

use crate::cli::DotParser;
use crate::config::Switch;
use crate::config::color::{ColorCode, Modifiers, Theme, ThemePalette};
use crate::render::capability::plain_stdout_context;
use crate::render::help::{color_mode, heading};
use crate::render::text::truncate_with_ellipsis;

/// Build the top-level command used for `dot help`/`dot --help`.
///
/// The upstream `about` sentence is removed and replaced with dot's themed
/// heading so help output starts with a title like the rest of the CLI.
pub fn help_command() -> clap::Command {
	let mode = color_mode();
	let width = plain_stdout_context(mode, false).width as usize;
	let title = truncate_with_ellipsis(&heading(), width.max(1));
	let palette = ThemePalette::default();
	let styles = if mode == Switch::Never {
		Styles::plain()
	} else {
		help_styles(&palette)
	};
	DotParser::command()
		.about(None)
		.color(match mode {
			Switch::Always => ColorChoice::Always,
			Switch::Never => ColorChoice::Never,
			Switch::Auto => ColorChoice::Auto,
		})
		.styles(styles)
		.term_width(width.max(1))
		.max_term_width(width.max(1))
		.after_help(
			"Multi-action:\n  \
			 dot [OPTIONS] <action> [args...] [<action> [args...]]...\n\n  \
			 Global options go before the first action. A known action name starts the next action; use './name' (dot install ./remove) or '--' (dot install -- remove) when a package name matches an action name.\n\n  \
			 Examples:\n    \
			 dot install pkgA remove pkgB\n    \
			 dot install --no-recommends pkgA remove --purge pkgB",
		)
		.help_template(format!(
			"{title}\n\n{{usage-heading}} {{usage}}\n\n{{all-args}}{{after-help}}"
		))
}

fn help_styles(palette: &ThemePalette) -> Styles {
	// Map the dot theme palette onto clap's help/error styles so help output
	// follows the same Theme/Color rules as every other renderer.
	Styles::styled()
		.header(clap_style(palette, Theme::Primary))
		.usage(clap_style(palette, Theme::Primary))
		.literal(clap_style(palette, Theme::Primary))
		.placeholder(clap_style(palette, Theme::Secondary))
		.valid(clap_style(palette, Theme::Secondary))
		.invalid(clap_style(palette, Theme::Warning))
		.error(clap_style(palette, Theme::Error))
}

fn clap_style(palette: &ThemePalette, theme: Theme) -> ClapStyle {
	let style = palette.style(theme);
	let mut out = ClapStyle::new();
	if let Some(color) = clap_color(style.fg) {
		out = out.fg_color(Some(color));
	}
	if let Some(bg) = style.bg.and_then(clap_color) {
		out = out.bg_color(Some(bg));
	}
	if style.modifier.contains(Modifiers::BOLD) {
		out = out.bold();
	}
	if style.modifier.contains(Modifiers::DIM) {
		out = out.dimmed();
	}
	if style.modifier.contains(Modifiers::ITALIC) {
		out = out.italic();
	}
	if style.modifier.contains(Modifiers::UNDERLINED) {
		out = out.underline();
	}
	out
}

fn clap_color(color: ColorCode) -> Option<ClapColor> {
	let ansi = match color {
		ColorCode::Reset | ColorCode::Gray | ColorCode::White => return None,
		ColorCode::Black => AnsiColor::Black,
		ColorCode::Red => AnsiColor::Red,
		ColorCode::Green => AnsiColor::Green,
		ColorCode::Yellow => AnsiColor::Yellow,
		ColorCode::Blue => AnsiColor::Blue,
		ColorCode::Magenta => AnsiColor::Magenta,
		ColorCode::Cyan => AnsiColor::Cyan,
		ColorCode::DarkGray => AnsiColor::BrightBlack,
		ColorCode::LightRed => AnsiColor::BrightRed,
		ColorCode::LightGreen => AnsiColor::BrightGreen,
		ColorCode::LightYellow => AnsiColor::BrightYellow,
		ColorCode::LightBlue => AnsiColor::BrightBlue,
		ColorCode::LightMagenta => AnsiColor::BrightMagenta,
		ColorCode::LightCyan => AnsiColor::BrightCyan,
		ColorCode::Indexed(index) => return Some(ClapColor::Ansi256(index.into())),
		ColorCode::Rgb(r, g, b) => return Some(ClapColor::Rgb((r, g, b).into())),
	};
	Some(ClapColor::Ansi(ansi))
}
