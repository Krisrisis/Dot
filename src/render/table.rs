//! Plain-text rounded/ASCII tables with display-width aware cells.

use super::capability::GlyphSet;
use super::text::{Align, display_width, fit_to_width};
use crate::config::{Theme, color};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
	headers: Vec<String>,
	rows: Vec<Vec<String>>,
	alignments: Vec<Align>,
	widths: Vec<usize>,
	glyphs: GlyphSet,
	max_width: Option<usize>,
}

impl Table {
	pub fn new<I, S>(headers: I, glyphs: GlyphSet) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		let headers: Vec<String> = headers.into_iter().map(Into::into).collect();
		let alignments = vec![Align::Left; headers.len()];
		let widths = headers
			.iter()
			.map(|header| display_width(header).max(1))
			.collect();
		Self {
			headers,
			rows: Vec::new(),
			alignments,
			widths,
			glyphs,
			max_width: None,
		}
	}

	pub fn with_max_width(mut self, width: Option<usize>) -> Self {
		self.max_width = width;
		self
	}

	pub fn with_alignments(mut self, alignments: impl IntoIterator<Item = Align>) -> Self {
		for (index, alignment) in alignments
			.into_iter()
			.enumerate()
			.take(self.alignments.len())
		{
			self.alignments[index] = alignment;
		}
		self
	}

	pub fn add_row<I, S>(&mut self, cells: I)
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		let mut row: Vec<String> = cells.into_iter().map(Into::into).collect();
		row.resize(self.headers.len(), String::new());
		for (index, cell) in row.iter().enumerate() {
			self.widths[index] = self.widths[index].max(display_width(cell).max(1));
		}
		self.rows.push(row);
	}

	pub fn set_widths(&mut self, widths: &[usize]) {
		for (index, width) in self.widths.iter_mut().enumerate() {
			*width = widths.get(index).copied().unwrap_or(*width).max(1);
		}
	}

	pub fn widths(&self) -> &[usize] { &self.widths }

	pub fn alignments(&self) -> &[Align] { &self.alignments }

	pub fn total_width(&self) -> usize {
		if self.headers.is_empty() {
			return 0;
		}
		1 + 3 * self.headers.len() + self.widths.iter().sum::<usize>()
	}

	fn fitted_widths(&self) -> Vec<usize> {
		let mut widths = self.widths.clone();
		let Some(total_width) = self.max_width else {
			return widths;
		};
		if self.headers.is_empty() {
			return widths;
		}
		let minimum = 1 + 4 * self.headers.len();
		if total_width <= minimum {
			widths.fill(1);
			return widths;
		}
		let overhead = 1 + 3 * self.headers.len();
		while overhead + widths.iter().sum::<usize>() > total_width {
			let Some((index, _)) = widths
				.iter()
				.enumerate()
				.filter(|(_, width)| **width > 1)
				.max_by_key(|(index, width)| (**width, std::cmp::Reverse(*index)))
			else {
				break;
			};
			widths[index] -= 1;
		}
		widths
	}

	/// Shrinks the widest columns until the table fits `total_width`, when
	/// possible, and remembers the limit for subsequent rows/render calls.
	/// Each column keeps at least one content column.
	pub fn fit_to_width(&mut self, total_width: usize) {
		self.max_width = Some(total_width);
		self.widths = self.fitted_widths();
	}

	fn border(&self, kind: BorderKind, widths: &[usize]) -> String {
		let (left, middle, right, horizontal) = match (self.glyphs, kind) {
			(GlyphSet::Unicode, BorderKind::Top) => ("╭", "┬", "╮", "─"),
			(GlyphSet::Unicode, BorderKind::Middle) => ("├", "┼", "┤", "─"),
			(GlyphSet::Unicode, BorderKind::Bottom) => ("╰", "┴", "╯", "─"),
			(GlyphSet::Ascii, _) => ("+", "+", "+", "-"),
		};
		let segments = widths
			.iter()
			.map(|width| horizontal.repeat(width + 2))
			.collect::<Vec<_>>();
		format!("{left}{}{right}", segments.join(middle))
	}

	fn row_line(&self, cells: &[String], widths: &[usize], theme: Option<Theme>) -> String {
		let vertical = match self.glyphs {
			GlyphSet::Unicode => "│",
			GlyphSet::Ascii => "|",
		};
		let border = color::color!(Theme::Secondary, vertical);
		let mut line = String::new();
		line.push_str(&border);
		for (index, width) in widths.iter().enumerate() {
			let cell = cells.get(index).map(String::as_str).unwrap_or("");
			let fitted = fit_to_width(cell, *width, self.alignments[index]);
			let styled = if fitted.contains('\x1b') {
				fitted
			} else if let Some(theme) = theme {
				color::color!(theme, fitted)
			} else {
				fitted
			};
			line.push(' ');
			line.push_str(&styled);
			line.push(' ');
			line.push_str(&border);
		}
		line
	}

	pub fn render(&self) -> Vec<String> {
		if self.headers.is_empty() {
			return Vec::new();
		}
		let widths = self.fitted_widths();
		let mut lines = Vec::with_capacity(self.rows.len() + 4);
		lines.push(color::color!(
			Theme::Secondary,
			self.border(BorderKind::Top, &widths)
		));
		lines.push(self.row_line(&self.headers, &widths, Some(Theme::Primary)));
		lines.push(color::color!(
			Theme::Secondary,
			self.border(BorderKind::Middle, &widths)
		));
		for (index, row) in self.rows.iter().enumerate() {
			let theme = if index % 2 == 0 { Theme::Regular } else { Theme::Secondary };
			lines.push(self.row_line(row, &widths, Some(theme)));
		}
		lines.push(color::color!(
			Theme::Secondary,
			self.border(BorderKind::Bottom, &widths)
		));
		lines
	}
}

#[derive(Clone, Copy)]
enum BorderKind {
	Top,
	Middle,
	Bottom,
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;

	fn sample_table(glyphs: GlyphSet) -> Table {
		let mut table = Table::new(["Package", "Old Version", "New Version", "Size"], glyphs)
			.with_alignments([Align::Left, Align::Left, Align::Left, Align::Right]);
		table.add_row(["libc6", "2.39-0ubuntu8.1", "2.39-0ubuntu8.3", "2.1 MB"]);
		table.add_row(["python3.12", "3.12.3-1", "3.12.3-2", "612 kB"]);
		table.add_row(["libssl3t64", "3.2.1-3", "3.2.1-4", "1.8 MB"]);
		table.set_widths(&[12, 16, 16, 8]);
		table
	}

	#[test]
	fn table_unicode_snapshot() {
		let table = sample_table(GlyphSet::Unicode);
		let lines = table.render();
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/table_unicode.txt", &rendered);
	}

	#[test]
	fn table_ascii_snapshot() {
		let table = sample_table(GlyphSet::Ascii);
		let lines = table.render();
		assert!(lines.iter().all(|line| line.is_ascii()));
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/table_ascii.txt", &rendered);
	}

	#[test]
	fn table_truncates_wide_cells_and_keeps_fixed_width() {
		let mut table = Table::new(["Name", "Size"], GlyphSet::Unicode)
			.with_alignments([Align::Left, Align::Right]);
		table.add_row(["中文包名称", "1.2 MB"]);
		table.add_row(["a-very-long-package-name", "612 kB"]);
		table.set_widths(&[10, 6]);
		let lines = table.render();

		assert_eq!(table.total_width(), 1 + 3 * 2 + 10 + 6);
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
		assert!(lines[3].contains("中文包名称"));
		assert!(lines[3].ends_with("│"));
		assert!(lines[4].contains("..."));
		assert!(lines[4].ends_with("│"));
		assert!(lines[1].contains("   Size │"));
	}

	#[test]
	fn table_preserves_ansi_cells_and_ignores_escapes_for_width() {
		let mut table = Table::new(["Name", "Size"], GlyphSet::Unicode)
			.with_alignments([Align::Left, Align::Right]);
		table.add_row(["\x1b[32m中文包\x1b[0m", "2 kB"]);
		table.add_row(["\x1b[31mabcdefghijkl\x1b[0m", "1 kB"]);
		table.set_widths(&[8, 6]);
		let lines = table.render();
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
		assert!(lines[3].contains("\x1b[32m中文包\x1b[0m"));
		assert!(lines[4].contains("abcde..."));
		assert!(!lines[4].contains("\x1b[31m"));
		assert!(lines[4].ends_with("│"));
	}

	#[test]
	fn table_width_limit_applies_to_rows_added_after_construction() {
		let mut table = Table::new(["Package", "Size"], GlyphSet::Unicode)
			.with_alignments([Align::Left, Align::Right])
			.with_max_width(Some(18));
		table.add_row(["a-very-long-package-name", "123 kB"]);
		let lines = table.render();
		assert!(lines.iter().all(|line| display_width(line) <= 18));
		assert!(lines.iter().any(|line| line.contains("...")));
	}

	#[test]
	fn table_fit_to_width_and_defensive_inputs() {
		let mut table = Table::new(["Package", "Version", "Description"], GlyphSet::Ascii);
		table.add_row(["dot", "1.0", "a very long description that will be trimmed"]);
		table.add_row(["only-two-cells"]);

		table.fit_to_width(30);
		let lines = table.render();
		assert!(lines.iter().all(|line| display_width(line) <= 30));
		assert!(lines.iter().any(|line| line.contains("...")));

		table.fit_to_width(0);
		assert_eq!(table.widths(), &[1, 1, 1]);
		let narrow = table.render();
		assert!(
			narrow
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
		assert_eq!(table.total_width(), 1 + 4 * 3);

		let empty = Table::new(Vec::<String>::new(), GlyphSet::Unicode);
		assert!(empty.render().is_empty());
		assert_eq!(empty.total_width(), 0);
	}

	#[test]
	fn table_applies_theme_colors_when_color_enabled() {
		use crate::config::Switch;
		use crate::config::color::{Color, ThemePalette, setup_color};
		setup_color(Color::new(Switch::Always, ThemePalette::default()));
		let mut table = Table::new(["Name", "Value"], GlyphSet::Unicode);
		table.add_row(["demo", "1.0"]);
		let lines = table.render();
		setup_color(Color::default());
		assert!(lines[0].contains('\x1b'));
		assert!(lines[1].contains('\x1b'));
		assert!(lines[3].contains('\x1b'));
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
	}
}
