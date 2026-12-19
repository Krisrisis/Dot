//! Step headings, icons, status badges and punctuation helpers.

use super::capability::GlyphSet;
use super::text::{display_width, truncate_with_ellipsis};
use crate::config::{Theme, color};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepIcon {
	Update,
	Tree,
	Package,
	Download,
	Install,
	Done,
	History,
	Summary,
	Mirror,
	Upgrade,
	Remove,
	Help,
}

impl StepIcon {
	pub fn unicode(self) -> &'static str {
		match self {
			Self::Update => "🔄",
			Self::Tree => "🌳",
			Self::Package => "📦",
			Self::Download => "⬇️",
			Self::Install => "🔧",
			Self::Done => "✅",
			Self::History => "🕘",
			Self::Summary => "📋",
			Self::Mirror => "🌐",
			Self::Upgrade => "⬆️",
			Self::Remove => "🗑️",
			Self::Help => "📖",
		}
	}

	/// ASCII layouts omit Emoji entirely so non-TTY and dumb terminals remain
	/// unambiguous and width-safe.
	pub fn glyph(self, glyphs: GlyphSet) -> Option<&'static str> {
		match glyphs {
			GlyphSet::Unicode => Some(self.unicode()),
			GlyphSet::Ascii => None,
		}
	}
}

/// Maps a transaction operation to its display icon. `Operation` stays a
/// serializable data enum; icons are presentation-only.
pub fn operation_icon(operation: crate::libdot::Operation) -> StepIcon {
	use crate::libdot::Operation;
	match operation {
		Operation::Install | Operation::Reinstall => StepIcon::Package,
		Operation::Upgrade | Operation::Downgrade => StepIcon::Upgrade,
		Operation::Remove | Operation::AutoRemove | Operation::Purge | Operation::AutoPurge => {
			StepIcon::Remove
		},
		Operation::Configure => StepIcon::Install,
		Operation::Held => StepIcon::Summary,
	}
}

/// Formats an optional Emoji icon and title with a mandatory separating space.
pub fn title_with_icon(icon: Option<StepIcon>, title: &str, glyphs: GlyphSet) -> String {
	match icon.and_then(|icon| icon.glyph(glyphs)) {
		Some(glyph) if !title.is_empty() => format!("{glyph} {title}"),
		Some(glyph) => glyph.to_string(),
		None => title.to_string(),
	}
}

/// `emoji Title` heading emphasized by blank lines instead of rule lines.
pub fn big_heading(
	icon: Option<StepIcon>,
	title: &str,
	width: usize,
	glyphs: GlyphSet,
) -> Vec<String> {
	let width = width.max(1);
	let heading = title_with_icon(icon, title, glyphs);
	let heading = if display_width(&heading) > width {
		truncate_with_ellipsis(&heading, width)
	} else {
		heading
	};
	vec![
		String::new(),
		color::color!(Theme::Primary, heading),
		String::new(),
	]
}

/// `emoji (n / total) : Title` on Unicode; `[n/total] Title` on ASCII.
pub fn step_header(
	icon: StepIcon,
	index: usize,
	total: usize,
	title: &str,
	glyphs: GlyphSet,
) -> String {
	match icon.glyph(glyphs) {
		Some(glyph) => format!("{glyph} ({index} / {total}) : {title}"),
		None => substep(index, total, title),
	}
}

/// `[n/total] Title` with no spaces inside the brackets.
pub fn substep(index: usize, total: usize, title: &str) -> String {
	format!("[{index}/{total}] {title}")
}

/// Single-line separator: `─` on Unicode, `-` on ASCII.
pub fn single_rule(width: usize, glyphs: GlyphSet) -> String {
	let glyph = match glyphs {
		GlyphSet::Unicode => "─",
		GlyphSet::Ascii => "-",
	};
	glyph.repeat(width.max(1))
}

/// `[ OK ]` on Unicode, `[OK]` on ASCII.
pub fn status_badge(label: &str, glyphs: GlyphSet) -> String {
	match glyphs {
		GlyphSet::Unicode => format!("[ {label} ]"),
		GlyphSet::Ascii => format!("[{label}]"),
	}
}

/// Status line ending in `,`: `[ OK ] text ,`.
pub fn status_line(label: &str, text: &str, glyphs: GlyphSet) -> String {
	let badge = color::color!(Theme::Primary, status_badge(label, glyphs));
	let text = text.trim_end();
	if text.is_empty() { format!("{badge} ,") } else { format!("{badge} {text} ,") }
}

/// Statistics line ending in `;`. Already-terminated input is left unchanged.
pub fn stats_line(text: &str) -> String {
	let trimmed = text.trim_end();
	if trimmed.ends_with(';') {
		trimmed.to_string()
	} else {
		format!("{trimmed} ;")
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;

	#[test]
	fn steps_unicode_snapshot() {
		let mut lines = Vec::new();
		lines.extend(big_heading(
			Some(StepIcon::Summary),
			"Summary",
			64,
			GlyphSet::Unicode,
		));
		lines.push(String::new());
		lines.push(step_header(
			StepIcon::Update,
			1,
			6,
			"Updating Package List",
			GlyphSet::Unicode,
		));
		lines.push(substep(1, 3, "Reading package lists"));
		lines.push(status_line(
			"OK",
			"4 packages upgradable, 0 held back",
			GlyphSet::Unicode,
		));
		lines.push(status_line(
			"Ready",
			"3 packages will be upgraded",
			GlyphSet::Unicode,
		));
		lines.push(stats_line("Fetched 212 kB in 1s (198 kB/s)"));
		lines.push(String::new());
		lines.push(single_rule(32, GlyphSet::Unicode));
		lines.push(String::new());
		lines.push(step_header(
			StepIcon::Done,
			6,
			6,
			"All Done.",
			GlyphSet::Unicode,
		));
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/steps_unicode.txt", &rendered);
	}

	#[test]
	fn steps_ascii_snapshot_and_no_emoji() {
		let mut lines = Vec::new();
		lines.extend(big_heading(
			Some(StepIcon::Summary),
			"Summary",
			64,
			GlyphSet::Ascii,
		));
		lines.push(String::new());
		lines.push(step_header(
			StepIcon::Update,
			1,
			6,
			"Updating Package List",
			GlyphSet::Ascii,
		));
		lines.push(substep(1, 3, "Reading package lists"));
		lines.push(status_line(
			"OK",
			"4 packages upgradable, 0 held back",
			GlyphSet::Ascii,
		));
		lines.push(status_line(
			"Ready",
			"3 packages will be upgraded",
			GlyphSet::Ascii,
		));
		lines.push(stats_line("Fetched 212 kB in 1s (198 kB/s) ;"));
		lines.push(String::new());
		lines.push(single_rule(32, GlyphSet::Ascii));
		lines.push(String::new());
		lines.push(step_header(
			StepIcon::Done,
			6,
			6,
			"All Done.",
			GlyphSet::Ascii,
		));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.is_ascii());
		assert_snapshot("render/steps_ascii.txt", &rendered);
	}

	#[test]
	fn operation_icons_map_every_operation_without_changing_labels() {
		use StepIcon::{Install, Package, Remove, Summary, Upgrade};

		use crate::libdot::Operation;
		let cases = [
			(Operation::Install, Package),
			(Operation::Reinstall, Package),
			(Operation::Upgrade, Upgrade),
			(Operation::Downgrade, Upgrade),
			(Operation::Remove, Remove),
			(Operation::AutoRemove, Remove),
			(Operation::Purge, Remove),
			(Operation::AutoPurge, Remove),
			(Operation::Configure, Install),
			(Operation::Held, Summary),
		];
		for operation in Operation::to_vec() {
			let expected = cases
				.iter()
				.find(|(candidate, _)| *candidate == operation)
				.map(|(_, icon)| *icon)
				.expect("every operation is mapped");
			assert_eq!(operation_icon(operation), expected);
		}
		assert_eq!(Upgrade.unicode(), "⬆️");
		assert_eq!(Remove.unicode(), "🗑️");
		assert_eq!(Upgrade.glyph(GlyphSet::Ascii), None);
	}

	#[test]
	fn emoji_titles_always_have_a_separating_space() {
		for icon in [
			StepIcon::Update,
			StepIcon::Tree,
			StepIcon::Package,
			StepIcon::Download,
			StepIcon::Install,
			StepIcon::Done,
			StepIcon::History,
			StepIcon::Summary,
			StepIcon::Mirror,
			StepIcon::Upgrade,
			StepIcon::Remove,
		] {
			let title = title_with_icon(Some(icon), "AutoRemove (8)", GlyphSet::Unicode);
			assert!(
				title.starts_with(&format!("{} ", icon.unicode())),
				"{title}"
			);
			assert!(title.ends_with(" AutoRemove (8)"), "{title}");
		}
		assert_eq!(
			title_with_icon(Some(StepIcon::Tree), "x", GlyphSet::Ascii),
			"x"
		);
	}

	#[test]
	fn punctuation_helpers_are_exact() {
		assert_eq!(status_badge("OK", GlyphSet::Unicode), "[ OK ]");
		assert_eq!(status_badge("OK", GlyphSet::Ascii), "[OK]");
		assert_eq!(
			status_line("OK", "pkg 1.0 (unpacked)", GlyphSet::Unicode),
			"[ OK ] pkg 1.0 (unpacked) ,"
		);
		assert_eq!(status_line("OK", "", GlyphSet::Unicode), "[ OK ] ,");
		assert_eq!(
			stats_line("Fetched 1 MB in 1s (1 MB/s)"),
			"Fetched 1 MB in 1s (1 MB/s) ;"
		);
		assert_eq!(
			stats_line("Fetched 1 MB in 1s (1 MB/s) ;"),
			"Fetched 1 MB in 1s (1 MB/s) ;"
		);
		assert_eq!(substep(2, 3, "Resolve"), "[2/3] Resolve");
		assert_eq!(single_rule(0, GlyphSet::Ascii), "-");
		assert_eq!(single_rule(3, GlyphSet::Unicode), "───");
	}

	#[test]
	fn big_heading_fits_narrow_wide_and_long_titles() {
		use crate::render::text::display_width;
		let narrow = big_heading(
			Some(StepIcon::Tree),
			"这是一个非常长的依赖分析标题 with a very long translation",
			20,
			GlyphSet::Unicode,
		);
		assert_eq!(narrow[0], "");
		assert_eq!(narrow[2], "");
		assert!(narrow.iter().all(|line| display_width(line) <= 20));
		assert!(narrow[1].ends_with("..."));
		let ascii = big_heading(
			Some(StepIcon::Tree),
			"Long untranslated heading",
			16,
			GlyphSet::Ascii,
		);
		assert!(
			ascii
				.iter()
				.all(|line| line.is_ascii() && display_width(line) <= 16)
		);
		let wide = big_heading(None, "Wide", 200, GlyphSet::Ascii);
		assert_eq!(wide[0], "");
		assert_eq!(wide[1], "Wide");
		assert_eq!(wide[2], "");
		assert!(wide.iter().all(|line| !line.contains('=')));
	}

	/// Golden sample of every spacing rule used across dot output. Each block
	/// exercises one row of the spacing table in `README.md`.
	#[test]
	fn spacing_conventions_snapshot() {
		use crate::render::frame::BoxFrame;
		use crate::render::table::Table;
		use crate::render::text::Align;

		let mut lines = Vec::new();
		// emoji + text, step header, substep, status line, stats line.
		lines.extend(big_heading(
			Some(StepIcon::Upgrade),
			"Upgrade (2)",
			64,
			GlyphSet::Unicode,
		));
		lines.push(step_header(
			StepIcon::Update,
			1,
			6,
			"Updating Package Lists",
			GlyphSet::Unicode,
		));
		lines.push(substep(1, 6, "Reading package lists"));
		lines.push(status_line(
			"OK",
			"4 packages upgradable, 0 held back",
			GlyphSet::Unicode,
		));
		lines.push(stats_line("Fetched 212 kB in 1s (198 kB/s)"));
		lines.push(String::new());

		// Table cells keep one blank cell on each side of every value.
		let mut table = Table::new(["Package", "Version", "Size"], GlyphSet::Unicode)
			.with_alignments([Align::Left, Align::Right, Align::Right]);
		table.add_row(["demo", "1.0", "1 kB"]);
		table.set_widths(&[9, 7, 6]);
		lines.extend(table.render());
		lines.push(String::new());

		// Frames use the same one-cell padding as tables, and key/value rows
		// align every value after the widest label plus one space.
		let rows = vec![
			("Package".to_string(), "demo".to_string()),
			("Installed-Size".to_string(), "1 kB".to_string()),
		];
		lines.extend(
			BoxFrame::key_values("Package Information", &rows, 40, GlyphSet::Unicode).render(),
		);

		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/spacing_conventions.txt", &rendered);
	}
}
