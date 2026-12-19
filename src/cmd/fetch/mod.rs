mod mirrors;
mod output;
mod release;
mod score;
mod sources;

use std::collections::HashSet;

use anyhow::{Result, bail};

use crate::config::Config;
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::steps::{StepIcon, big_heading};
use crate::render::text::Align;
use crate::terminal::{TerminalGuard, use_enhanced_ui};
use crate::{debug, t, table, tui};

fn selected_countries(config: &Config) -> Option<HashSet<String>> {
	let values = config.countries()?;
	let mut countries = HashSet::new();

	for value in values {
		countries.insert(value.to_uppercase());
	}

	Some(countries)
}

fn remove_existing_sources(net_select: &mut HashSet<String>, sources: &HashSet<String>) {
	let mut remove = HashSet::new();

	for mirror in net_select.iter() {
		for source in sources {
			if mirror.contains(source) {
				remove.insert(mirror.to_string());
			}
		}
	}

	net_select.retain(|n| !remove.contains(n));
}

fn automatic_mirrors(scored: Vec<(String, u128)>, count: usize) -> Vec<String> {
	scored
		.into_iter()
		.take(count)
		.map(|(mirror, _)| mirror)
		.collect()
}

fn mirror_score(scored: &[(String, u128)], mirror: &str) -> String {
	scored
		.iter()
		.find(|(url, _)| url == mirror)
		.map_or_else(|| "-".to_string(), |(_, score)| format!("{score} ms"))
}

/// Renders the mirrors selected in automatic/plain mode as a shared table.
fn render_fetch_selection(rows: &[(String, String)], ctx: &RenderContext) -> Vec<String> {
	let mut lines = big_heading(
		Some(StepIcon::Mirror),
		&t!("fetch-title"),
		ctx.width,
		ctx.glyphs,
	);
	lines.push(String::new());
	let headers = [t!("fetch-table-mirror"), t!("fetch-table-score")];
	let mut table = table::get_table_with(
		&headers,
		&[Align::Left, Align::Right],
		ctx.glyphs,
		ctx.width,
	);
	for (mirror, score) in rows {
		table.add_row([mirror.clone(), score.clone()]);
	}
	lines.extend(table.render());
	lines
}

/// The entry point for the `fetch` command.
pub async fn fetch(config: &Config) -> Result<()> {
	let (distro, release, keyring) = release::detect_release(config)?;
	debug!("Detected '{distro}:{release}'");

	let component = release::get_component(config, &distro)?;
	debug!("Initial component '{component}'");

	let countries = selected_countries(config);

	// Get the current sources on disk to not create duplicates
	let sources = sources::parse_sources(config)?;
	debug!("Sources on disk {sources:#?}");

	// Get the mirrors
	let mut net_select = mirrors::fetch_mirrors(config, &countries, &distro).await?;
	debug!("NetSelect size '{}'", net_select.len());

	// Remove domains that are already defined on disk
	remove_existing_sources(&mut net_select, &sources);
	debug!("NetSelect Dedupe Size '{}'", net_select.len());

	// Score the mirrors
	let scored = score::score_mirrors(config, net_select, &release).await?;
	debug!("Scored Mirrors '{}'", scored.len());

	if scored.is_empty() {
		bail!("{}", t!("fetch-no-mirrors"))
	}

	// Only run the TUI if --auto is not on and a TUI is available.
	let (chosen, selection_rows) = if let Some(count) = config.auto() {
		debug!("Auto mode, not starting TUI");
		let chosen = automatic_mirrors(scored.clone(), usize::from(count));
		let rows = chosen
			.iter()
			.map(|mirror| (mirror.clone(), mirror_score(&scored, mirror)))
			.collect::<Vec<_>>();
		(chosen, rows)
	} else if !use_enhanced_ui(config) {
		debug!("Plain mode, not starting TUI");
		let chosen = automatic_mirrors(scored.clone(), 3);
		let rows = chosen
			.iter()
			.map(|mirror| (mirror.clone(), mirror_score(&scored, mirror)))
			.collect::<Vec<_>>();
		(chosen, rows)
	} else {
		debug!("Interactive mode, starting TUI");
		let mut terminal = TerminalGuard::new()?;
		let app = tui::fetch::App::new(config, scored);
		(app.run(terminal.terminal_mut())?, Vec::new())
	};

	if chosen.is_empty() {
		bail!("{}", t!("fetch-none-selected"))
	}

	if !selection_rows.is_empty() {
		let ctx = plain_stdout_context(config.color_mode(), false);
		for line in render_fetch_selection(&selection_rows, &ctx) {
			println!("{line}");
		}
	}

	output::write_dot_sources(config, &chosen, component, &release, &keyring).await
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn automatic_selection_keeps_the_fastest_requested_mirrors() {
		let scored = vec![
			("first".to_string(), 1),
			("second".to_string(), 2),
			("third".to_string(), 3),
			("fourth".to_string(), 4),
		];

		assert_eq!(automatic_mirrors(scored, 3), ["first", "second", "third"]);
	}

	#[test]
	fn fetch_selection_snapshots_unicode_and_ascii() {
		use crate::config::Switch;
		use crate::render::capability::CapabilityInput;
		use crate::render::test_support::assert_snapshot;
		use crate::render::text::display_width;

		fn context(unicode: bool, width: usize) -> RenderContext {
			CapabilityInput {
				stdout_is_tty: unicode,
				stderr_is_tty: unicode,
				term: Some(if unicode { "xterm-256color" } else { "dumb" }.to_string()),
				locale: Some("en_US.UTF-8".to_string()),
				enhanced_ui: false,
				color: Switch::Never,
				no_color: false,
				width: Some(width),
			}
			.resolve()
		}

		let rows = vec![
			(
				"https://mirror.example/ubuntu/very/long/path".to_string(),
				"12 ms".to_string(),
			),
			(
				"https://archive.example/ubuntu".to_string(),
				"7 ms".to_string(),
			),
			(
				"https://中文.example/镜像源".to_string(),
				"3 ms".to_string(),
			),
		];
		let unicode = render_fetch_selection(&rows, &context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		assert!(rendered.contains("dot Fetch"));
		assert!(rendered.contains("Mirror"));
		assert!(rendered.contains("Score"));
		assert!(rendered.contains("中文.example"));
		assert_snapshot("fetch/selection_80_unicode.txt", &rendered);

		let ascii = render_fetch_selection(&rows, &context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+--"));
		assert_snapshot("fetch/selection_ascii_40.txt", &rendered);
	}

	#[test]
	fn fetch_selection_handles_extreme_widths_and_long_urls() {
		use crate::config::Switch;
		use crate::render::capability::CapabilityInput;
		use crate::render::text::display_width;

		let rows = vec![(
			"https://mirror.example/".to_string() + &"very-long-path/".repeat(30),
			"12345 ms".to_string(),
		)];
		for width in [1, 2, 5, 6, 10, 20, 39, 40, 80, 120] {
			let ctx = CapabilityInput {
				stdout_is_tty: true,
				stderr_is_tty: true,
				term: Some("xterm-256color".to_string()),
				locale: Some("en_US.UTF-8".to_string()),
				enhanced_ui: false,
				color: Switch::Never,
				no_color: false,
				width: Some(width),
			}
			.resolve();
			let lines = render_fetch_selection(&rows, &ctx);
			assert!(!lines.is_empty());
			if width >= 20 {
				assert!(lines.iter().all(|line| display_width(line) <= ctx.width));
			}
		}
	}
}
