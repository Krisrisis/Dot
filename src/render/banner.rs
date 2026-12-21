//! Startup wordmark printed by `dot` without a subcommand.
//!
//! The art is a compact isometric rendering of "DOT": the letters stand on a
//! diagonal baseline and every glyph shows a shaded top/side face, so the
//! banner reads as a three-dimensional wordmark instead of flat text.

use crate::config::{Theme, color};

/// Isometric "DOT" wordmark (11 rows, 40 columns).
const ART: &[&str] = &[
	r"                    ___",
	r"     _____         /\  \",
	r"    /  \  \       /  \  \         ___",
	r"   / /\ \  \     / /\ \  \       /\__\",
	r"  / /  \ \__\   / /  \ \  \     / /  /",
	r" / /__/ \ │__│ / /__/ \ \__\   / /__/",
	r" \ \  \ / /  / \ \  \ / /  /  /  \  \",
	r"  \ \  / /  /   \ \  / /  /  / /\ \  \",
	r"   \ \/ /  /     \ \/ /  /   \/__\ \  \",
	r"    \  /  /       \  /  /         \ \__\",
	r"     \/__/         \/__/           \/__/",
];

/// Width of the wordmark in terminal cells.
const ART_WIDTH: usize = 40;

/// Plain banner lines: the wordmark, a blank line and the centred version.
pub fn lines() -> Vec<String> {
	let version = version_line();
	let pad = ART_WIDTH.saturating_sub(version.chars().count()) / 2;
	let mut out: Vec<String> = ART.iter().map(|line| (*line).to_string()).collect();
	out.push(String::new());
	out.push(format!("{}{version}", " ".repeat(pad)));
	out
}

/// `dot <version>` as shown under the wordmark.
pub fn version_line() -> String { format!("dot {}", env!("CARGO_PKG_VERSION")) }

/// Print the banner to stdout using the configured theme colours.
pub fn print() {
	for line in ART {
		println!("{}", colorize(line));
	}
	println!();
	println!("{}", color::color_str(Theme::Highlight, version_line()));
}

/// Colour shaded faces (`▒`) with the secondary theme and the outlines with the
/// primary theme so the isometric depth survives on colour terminals.
fn colorize(line: &str) -> String {
	let mut out = String::new();
	let mut run = String::new();
	let mut shaded = false;
	let mut started = false;
	for ch in line.chars() {
		let is_shaded = ch == '▒';
		if started && is_shaded != shaded {
			out.push_str(&paint(&run, shaded));
			run.clear();
		}
		run.push(ch);
		shaded = is_shaded;
		started = true;
	}
	if started {
		out.push_str(&paint(&run, shaded));
	}
	out
}

fn paint(text: &str, shaded: bool) -> String {
	if text.is_empty() {
		return String::new();
	}
	let theme = if shaded { Theme::Secondary } else { Theme::Primary };
	color::color_str(theme, text)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn banner_contains_wordmark_and_centred_version() {
		let lines = lines();
		assert_eq!(lines.len(), ART.len() + 2);
		assert!(lines.iter().any(|line| line.contains("___")));
		assert_eq!(lines.last().unwrap().trim(), version_line());
		assert!(lines.iter().all(|line| line.chars().count() <= ART_WIDTH));
	}
}
