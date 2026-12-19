//! Shared plain-table entry points backed by `render::table::Table`.
//!
//! Tables use rounded Unicode borders by default and the same display-width
//! calculation as the rest of the formatting layer. Callers may pass an ASCII
//! glyph set and a width limit for degraded/narrow terminals.

use crate::render::capability::GlyphSet;
use crate::render::table::Table;
use crate::render::text::Align;

/// Default table: rounded Unicode borders, left-aligned columns, natural width.
/// Kept as the simple public entry point alongside [`get_table_with`].
#[allow(dead_code)]
pub fn get_table<S: AsRef<str>>(headers: &[S]) -> Table {
	Table::new(headers.iter().map(AsRef::as_ref), GlyphSet::Unicode)
}

/// Table with explicit column alignments, glyph set and a maximum outer width.
/// Widths are adjusted automatically on render, including after rows are added.
pub fn get_table_with<S: AsRef<str>>(
	headers: &[S],
	alignments: &[Align],
	glyphs: GlyphSet,
	width: usize,
) -> Table {
	Table::new(headers.iter().map(AsRef::as_ref), glyphs)
		.with_alignments(alignments.iter().copied())
		.with_max_width(Some(width))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	#[test]
	fn get_table_uses_rounded_borders_and_display_width() {
		let mut table = get_table(&["Package", "Size"]);
		table.add_row(["中文包", "2 kB"]);
		let lines = table.render();
		assert!(lines[0].starts_with('╭'));
		assert!(lines[0].contains('┬'));
		assert_eq!(lines.len(), 5);
		assert!(lines[3].contains("中文包"));
		assert!(lines[4].starts_with('╰'));
		assert!(
			lines
				.iter()
				.all(|line| display_width(line) == table.total_width())
		);
		assert!(lines.iter().any(|line| line.contains("中文包")));
	}

	#[test]
	fn get_table_with_applies_alignments_glyphs_and_width_limit() {
		let mut table = get_table_with(
			&["Package", "Size"],
			&[Align::Left, Align::Right],
			GlyphSet::Ascii,
			18,
		);
		table.add_row(["a-very-long-package-name", "2 kB"]);
		let lines = table.render();
		assert!(lines.iter().all(|line| line.is_ascii()));
		assert!(lines.iter().all(|line| display_width(line) <= 18));
		assert!(lines[3].ends_with("|"));
		assert!(lines[3].contains("..."));
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/table_ascii_get_table_with.txt", &rendered);

		let unicode = get_table_with(
			&["Metric", "Value"],
			&[Align::Left, Align::Left],
			GlyphSet::Unicode,
			36,
		);
		assert!(!unicode.render().is_empty());
	}
}
