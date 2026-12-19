//! Fixed-width rounded/ASCII frames.

use super::capability::GlyphSet;
use super::text::{Align, display_width, pad_to_width, truncate_with_ellipsis, wrap_to_width};
use crate::config::{Theme, color};

/// Smallest frame width that still has room for one content column.
pub const MIN_BOX_WIDTH: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxFrame {
	pub title: String,
	pub lines: Vec<String>,
	pub width: usize,
	pub glyphs: GlyphSet,
}

/// Formats aligned `Label: value` rows for a key-value frame. Continuation
/// lines (wrapped values or embedded newlines) align under the value column.
pub fn key_value_lines(rows: &[(String, String)], inner_width: usize) -> Vec<String> {
	if rows.is_empty() {
		return Vec::new();
	}
	let labels = rows
		.iter()
		.map(|(label, _)| format!("{label}:"))
		.collect::<Vec<_>>();
	let key_width = labels
		.iter()
		.map(|label| display_width(label))
		.max()
		.unwrap_or_default();
	let value_width = inner_width.saturating_sub(key_width + 1).max(1);
	let mut lines = Vec::new();
	for ((_, value), label) in rows.iter().zip(labels) {
		let pad = key_width.saturating_sub(display_width(&label));
		let mut first = true;
		let logical = value.split('\n').collect::<Vec<_>>();
		let logical = if logical.is_empty() { vec![""] } else { logical };
		for raw in logical {
			for chunk in wrap_to_width(raw, value_width) {
				if first {
					lines.push(format!("{label}{}{chunk}", " ".repeat(pad + 1)));
					first = false;
				} else {
					lines.push(format!("{}{chunk}", " ".repeat(key_width + 1)));
				}
			}
		}
	}
	lines
}

impl BoxFrame {
	pub fn key_values(
		title: impl Into<String>,
		rows: &[(String, String)],
		width: usize,
		glyphs: GlyphSet,
	) -> Self {
		let width = width.max(MIN_BOX_WIDTH);
		let lines = key_value_lines(rows, width.saturating_sub(4));
		Self::new(title, lines, width, glyphs)
	}

	pub fn new(
		title: impl Into<String>,
		lines: Vec<String>,
		width: usize,
		glyphs: GlyphSet,
	) -> Self {
		Self {
			title: title.into(),
			lines,
			width: width.max(MIN_BOX_WIDTH),
			glyphs,
		}
	}

	fn glyphs(
		&self,
	) -> (
		&'static str,
		&'static str,
		&'static str,
		&'static str,
		&'static str,
		&'static str,
	) {
		match self.glyphs {
			GlyphSet::Unicode => ("╭", "╮", "╰", "╯", "─", "│"),
			GlyphSet::Ascii => ("+", "+", "+", "+", "-", "|"),
		}
	}

	fn top_border(&self, left: &str, right: &str, horizontal: &str) -> String {
		let inner_width = self.width - 2;
		if self.title.is_empty() || inner_width < 5 {
			return format!("{left}{}{right}", horizontal.repeat(inner_width));
		}

		// "─ " + title + " " + fill = inner_width columns.
		let title = truncate_with_ellipsis(&self.title, inner_width - 3);
		let title_width = display_width(&title);
		let fill = inner_width.saturating_sub(title_width + 3);
		format!(
			"{left}{horizontal} {title} {}{right}",
			horizontal.repeat(fill)
		)
	}

	pub fn render(&self) -> Vec<String> {
		let width = self.width.max(MIN_BOX_WIDTH);
		// Content keeps one blank cell on each side of the border, matching the
		// padding used by tables and the TUI frames.
		let content_width = width.saturating_sub(4);
		let (top_left, top_right, bottom_left, bottom_right, horizontal, vertical) = self.glyphs();
		let mut output = Vec::with_capacity(self.lines.len() + 2);
		let top = self.top_border(top_left, top_right, horizontal);
		output.push(color::color!(Theme::Secondary, top));

		for line in &self.lines {
			let fitted = truncate_with_ellipsis(line, content_width);
			let padded = pad_to_width(&fitted, content_width, Align::Left);
			let left = color::color!(Theme::Secondary, vertical);
			let right = color::color!(Theme::Secondary, vertical);
			output.push(format!("{left} {padded} {right}"));
		}

		let bottom = format!(
			"{bottom_left}{}{bottom_right}",
			horizontal.repeat(width - 2)
		);
		output.push(color::color!(Theme::Secondary, bottom));
		output
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;

	#[test]
	fn box_frame_unicode_and_ascii_render_correctly() {
		let lines = vec![
			"No Change: http://archive.ubuntu.com/ubuntu resolute InRelease".to_string(),
			"Updated:   http://security.ubuntu.com/ubuntu resolute-security...".to_string(),
		];
		let unicode = BoxFrame::new(
			"Updating Package List",
			lines.clone(),
			66,
			GlyphSet::Unicode,
		);
		let ascii = BoxFrame::new("Updating Package List", lines, 66, GlyphSet::Ascii);

		let unicode_lines = unicode.render();
		assert!(unicode_lines.iter().all(|line| display_width(line) == 66));
		let rendered = format!("{}\n", unicode_lines.join("\n"));
		assert_snapshot("render/frame_unicode.txt", &rendered);

		let ascii_lines = ascii.render();
		assert!(ascii_lines.iter().all(|line| display_width(line) == 66));
		assert!(ascii_lines.iter().all(|line| line.is_ascii()));
		let rendered = format!("{}\n", ascii_lines.join("\n"));
		assert_snapshot("render/frame_ascii.txt", &rendered);
	}

	#[test]
	fn frame_truncates_title_and_content_to_fixed_width() {
		let frame = BoxFrame::new(
			"A very long title that cannot fit into the frame",
			vec![
				"http://example.invalid/very/long/path/that/must/be/truncated/with/ellipsis"
					.to_string(),
				"中文内容也需要按显示宽度截断并且继续加长".to_string(),
				String::new(),
			],
			30,
			GlyphSet::Unicode,
		);
		let lines = frame.render();
		assert_eq!(lines.len(), 5);
		assert!(lines.iter().all(|line| display_width(line) == 30));
		assert!(lines[1].contains("..."));
		assert!(lines[2].contains("..."));
		assert_eq!(lines[3], format!("│ {} │", " ".repeat(26)));
	}

	#[test]
	fn frame_clamps_tiny_widths_and_omits_partial_titles() {
		let frame = BoxFrame::new("Title", vec!["abcdefgh".to_string()], 1, GlyphSet::Ascii);
		assert_eq!(frame.width, MIN_BOX_WIDTH);
		let lines = frame.render();
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == MIN_BOX_WIDTH)
		);
		assert_eq!(lines.len(), 3);

		let no_title = BoxFrame::new("", vec![], 10, GlyphSet::Unicode);
		assert_eq!(no_title.render(), ["╭────────╮", "╰────────╯"]);
	}

	#[test]
	fn key_value_box_snapshots_unicode_and_ascii() {
		let rows = vec![
			("Package".to_string(), "demo".to_string()),
			("Version".to_string(), "1.0".to_string()),
			(
				"Description".to_string(),
				"A long package description that wraps across multiple lines in the frame."
					.to_string(),
			),
			("中文标签".to_string(), "中文值".to_string()),
		];
		let unicode = BoxFrame::key_values("Package Information", &rows, 48, GlyphSet::Unicode);
		let lines = unicode.render();
		assert!(lines.iter().all(|line| display_width(line) == 48));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("Package:     demo"));
		assert!(rendered.contains("中文标签:") && rendered.contains("中文值"));
		assert_snapshot("render/key_values_unicode.txt", &rendered);

		let ascii = BoxFrame::key_values("Package Information", &rows, 40, GlyphSet::Ascii);
		let lines = ascii.render();
		assert!(lines.iter().all(|line| display_width(line) == 40));
		assert!(
			lines
				.iter()
				.all(|line| !line.contains('│') && !line.contains('╭'))
		);
		assert_snapshot(
			"render/key_values_ascii.txt",
			&format!("{}\n", lines.join("\n")),
		);
	}
}
