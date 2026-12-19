//! Shared progress bar and statistics text helpers.

use super::capability::GlyphSet;

/// Default number of cells between `[` and `]`.
pub const BAR_WIDTH: usize = 30;

pub fn clamp_ratio(ratio: f64) -> f64 {
	if ratio.is_nan() || ratio <= 0.0 {
		0.0
	} else if ratio >= 1.0 {
		1.0
	} else {
		ratio
	}
}

/// Returns `(filled, unfilled)` cells for a bar of `width` cells.
pub fn bar_cells(ratio: f64, width: usize) -> (usize, usize) {
	let filled = (clamp_ratio(ratio) * width as f64).round() as usize;
	let filled = filled.min(width);
	(filled, width - filled)
}

/// `[████░░░░]` (Unicode) or `[####    ]` (ASCII) with fixed-width cells.
pub fn progress_bar(ratio: f64, width: usize, glyphs: GlyphSet) -> String {
	let (filled, unfilled) = bar_cells(ratio, width);
	let (filled_glyph, unfilled_glyph) = match glyphs {
		GlyphSet::Unicode => ("█", "░"),
		GlyphSet::Ascii => ("#", " "),
	};
	format!(
		"[{}{}]",
		filled_glyph.repeat(filled),
		unfilled_glyph.repeat(unfilled)
	)
}

/// Whole-percent display. It floors so 99.9% is not shown as 100% early.
pub fn progress_percent(ratio: f64) -> String {
	format!("{}%", (clamp_ratio(ratio) * 100.0).floor() as u64)
}

/// `[####] 100% 2.1 MB (1.2 MB/s)` with optional size and rate segments.
pub fn progress_metrics(
	ratio: f64,
	bar_width: usize,
	size: Option<&str>,
	rate: Option<&str>,
	glyphs: GlyphSet,
) -> String {
	let mut line = format!(
		"{} {}",
		progress_bar(ratio, bar_width, glyphs),
		progress_percent(ratio)
	);
	if let Some(size) = size.filter(|value| !value.is_empty()) {
		line.push(' ');
		line.push_str(size);
	}
	if let Some(rate) = rate.filter(|value| !value.is_empty()) {
		line.push_str(&format!(" ({rate}/s)"));
	}
	line
}

/// `Fetched 212 kB in 1s (198 kB/s) ;` where `prefix` is localized by the
/// caller.
pub fn fetched_stats(prefix: &str, size: &str, time: &str, rate: &str) -> String {
	format!("{prefix} {size} in {time} ({rate}/s) ;")
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;

	#[test]
	fn bar_cells_handle_bounds_and_invalid_ratios() {
		assert_eq!(bar_cells(0.0, 10), (0, 10));
		assert_eq!(bar_cells(0.5, 10), (5, 5));
		assert_eq!(bar_cells(0.74, 10), (7, 3));
		assert_eq!(bar_cells(1.0, 10), (10, 0));
		assert_eq!(bar_cells(1.5, 10), (10, 0));
		assert_eq!(bar_cells(-2.0, 10), (0, 10));
		assert_eq!(bar_cells(f64::NAN, 10), (0, 10));
		assert_eq!(bar_cells(0.5, 0), (0, 0));
		assert_eq!(progress_bar(0.5, 6, GlyphSet::Ascii), "[###   ]");
		assert_eq!(progress_bar(0.5, 6, GlyphSet::Unicode), "[███░░░]");
		assert_eq!(progress_percent(0.999), "99%");
		assert_eq!(progress_percent(1.0), "100%");
	}

	#[test]
	fn metrics_and_fetched_stats_snapshot() {
		let lines = [
			progress_metrics(0.0, BAR_WIDTH, None, None, GlyphSet::Unicode),
			progress_metrics(0.25, BAR_WIDTH, Some("512 kB"), None, GlyphSet::Unicode),
			progress_metrics(
				0.5,
				BAR_WIDTH,
				Some("1.0 MB"),
				Some("2.2 MB"),
				GlyphSet::Unicode,
			),
			progress_metrics(
				1.0,
				BAR_WIDTH,
				Some("2.1 MB"),
				Some("198 kB"),
				GlyphSet::Unicode,
			),
			fetched_stats("Fetched", "212 kB", "1s", "198 kB"),
		];
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("render/progress.txt", &rendered);
		assert_eq!(
			bar_cells(0.5, BAR_WIDTH).0 + bar_cells(0.5, BAR_WIDTH).1,
			BAR_WIDTH
		);
	}
}
