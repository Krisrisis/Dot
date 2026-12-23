mod mirrors;
mod net;
mod output;
mod release;
mod region;
mod score;
mod sources;

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};

use crate::config::Config;
use crate::cmd::fetch::region::effective_countries;
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::steps::{StepIcon, big_heading};
use crate::render::text::Align;
use crate::terminal::{TerminalGuard, use_enhanced_ui};
use crate::{debug, t, table, tui};

/// Picks the mirrors that pass the health check, replacing any unhealthy
/// chosen mirror with the next-best healthy scored mirror.
fn plan_healthy_mirrors(
	chosen: &[String],
	scored: &[(String, u128)],
	health: &HashMap<String, bool>,
) -> Vec<String> {
	let mut healthy = Vec::new();
	let mut backups = scored
		.iter()
		.map(|(mirror, _)| mirror)
		.filter(|mirror| {
			health.get(*mirror) == Some(&true) && !chosen.iter().any(|item| item == *mirror)
		})
		.peekable();
	for mirror in chosen {
		if health.get(mirror) == Some(&true) {
			healthy.push(mirror.clone());
			continue;
		}
		// Fail over to the best remaining healthy backup, if any.
		if let Some(backup) = backups.next() {
			healthy.push(backup.clone());
		}
	}
	healthy
}

/// Verifies each chosen mirror serves a valid Release/InRelease, failing over
/// to the next-best scored mirror when one does not respond.
async fn ensure_healthy_mirrors(
	config: &Config,
	chosen: Vec<String>,
	scored: &[(String, u128)],
	release: &str,
) -> Result<Vec<String>> {
	let _ = config;
	let client = score::probe_client()?;
	let mut health: HashMap<String, bool> = HashMap::new();
	for mirror in &chosen {
		let healthy = score::check_mirror(&client, mirror, release).await;
		if let Err(error) = &healthy {
			debug!("fetch: chosen mirror '{mirror}' failed health check: {error:#}");
		}
		health.insert(mirror.clone(), healthy.is_ok());
	}
	// Probe backups in score order until there are enough healthy ones to
	// replace every unhealthy chosen mirror.
	let missing = chosen
		.iter()
		.filter(|mirror| health.get(*mirror) != Some(&true))
		.count();
	let mut found = 0;
	let mut backups = scored
		.iter()
		.map(|(mirror, _)| mirror)
		.filter(|mirror| !chosen.contains(*mirror));
	while found < missing {
		let Some(backup) = backups.next() else {
			break;
		};
		let ok = score::check_mirror(&client, backup, release).await.is_ok();
		if !ok {
			debug!("fetch: backup mirror '{backup}' is unhealthy");
		} else {
			found += 1;
		}
		health.insert(backup.clone(), ok);
	}
	let result = plan_healthy_mirrors(&chosen, scored, &health);
	for mirror in &chosen {
		if health.get(mirror) != Some(&true) {
			debug!("fetch: dropping unhealthy mirror '{mirror}'");
		}
	}
	Ok(result)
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

async fn choose_and_check_mirrors(
	config: &Config,
	scored: Vec<(String, u128)>,
	release: &str,
) -> Result<(Vec<String>, Vec<(String, String)>, bool)> {
	let scored_snapshot = scored.clone();
	let (chosen, selection_rows) = if let Some(count) = config.auto() {
		debug!("Auto mode, not starting TUI");
		(automatic_mirrors(scored, usize::from(count)), Vec::new())
	} else if !use_enhanced_ui(config) {
		debug!("Plain mode, not starting TUI");
		(automatic_mirrors(scored, 3), Vec::new())
	} else {
		debug!("Interactive mode, starting TUI");
		let mut terminal = TerminalGuard::new()?;
		let app = tui::fetch::App::new(config, scored);
		(app.run(terminal.terminal_mut())?, Vec::new())
	};
	if chosen.is_empty() {
		return Ok((Vec::new(), selection_rows, false));
	}
	let selected_any = !chosen.is_empty();
	let chosen = ensure_healthy_mirrors(config, chosen, &scored_snapshot, release).await?;
	let no_healthy = selected_any && chosen.is_empty();
	let selection_rows = if config.auto().is_some()
		|| (!use_enhanced_ui(config) && selection_rows.is_empty())
	{
		chosen
			.iter()
			.map(|mirror| (mirror.clone(), mirror_score(&scored_snapshot, mirror)))
			.collect::<Vec<_>>()
	} else {
		selection_rows
	};
	Ok((chosen, selection_rows, no_healthy))
}

/// The entry point for the `fetch` command.
pub async fn fetch(config: &Config) -> Result<()> {
	let (distro, release, keyring) = release::detect_release(config)?;
	debug!("Detected '{distro}:{release}'");

	let component = release::get_component(config, &distro)?;
	debug!("Initial component '{component}'");

	let config_countries: Option<HashSet<String>> = config
		.countries()
		.map(|v| v.iter().map(|c| c.to_uppercase()).collect());
	let countries = effective_countries(config_countries.as_ref());

	// Get the current sources on disk to not create duplicates
	let sources = sources::parse_sources(config)?;
	debug!("Sources on disk {sources:#?}");

	// Get the mirrors, limited to the effective country region if detected.
	let mut net_select = mirrors::fetch_mirrors(config, &countries, &distro).await?;
	debug!("NetSelect size '{}'", net_select.len());
	remove_existing_sources(&mut net_select, &sources);
	debug!("NetSelect Dedupe Size '{}'", net_select.len());
	let mut scored = score::score_mirrors(config, net_select, &release).await?;
	debug!("Scored Mirrors '{}'", scored.len());

	let mut attempted_global = countries.is_none();
	if scored.is_empty() && !attempted_global {
		debug!("fetch: no regional candidates; falling back to the global mirror list");
		let mut global = mirrors::fetch_mirrors(config, &None, &distro).await?;
		remove_existing_sources(&mut global, &sources);
		scored = score::score_mirrors(config, global, &release).await?;
		attempted_global = true;
	}
	if scored.is_empty() {
		bail!("{}", t!("fetch-no-mirrors"))
	}

	let (mut chosen, mut selection_rows, mut no_healthy) =
		choose_and_check_mirrors(config, scored, &release).await?;
	if chosen.is_empty() && !attempted_global {
		// Region detection is a best-effort hint; if the regional candidates
		// cannot be used (unhealthy or none selected), retry with the full
		// global mirror list before giving up.
		debug!("fetch: regional mirrors unavailable; retrying with the global mirror list");
		let mut global = mirrors::fetch_mirrors(config, &None, &distro).await?;
		remove_existing_sources(&mut global, &sources);
		let global_scored = score::score_mirrors(config, global, &release).await?;
		if !global_scored.is_empty() {
			let (global_chosen, global_rows, global_no_healthy) =
				choose_and_check_mirrors(config, global_scored, &release).await?;
			if !global_chosen.is_empty() {
				chosen = global_chosen;
				selection_rows = global_rows;
				no_healthy = global_no_healthy;
			}
		}
	}
	if chosen.is_empty() {
		if no_healthy {
			bail!("{}", t!("fetch-no-healthy-mirrors"))
		}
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
	fn unhealthy_chosen_mirrors_fail_over_to_the_next_best_healthy_backup() {
		let chosen = vec![
			"https://slow.example/ubuntu/".to_string(),
			"https://good.example/ubuntu/".to_string(),
			"https://dead.example/ubuntu/".to_string(),
		];
		let scored = vec![
			("https://backup-dead.example/ubuntu/".to_string(), 1),
			("https://backup-good.example/ubuntu/".to_string(), 2),
			("https://slow.example/ubuntu/".to_string(), 5),
			("https://good.example/ubuntu/".to_string(), 6),
			("https://dead.example/ubuntu/".to_string(), 7),
			("https://backup-spare.example/ubuntu/".to_string(), 8),
		];
		let health = HashMap::from([
			("https://slow.example/ubuntu/".to_string(), false),
			("https://good.example/ubuntu/".to_string(), true),
			("https://dead.example/ubuntu/".to_string(), false),
			("https://backup-dead.example/ubuntu/".to_string(), false),
			("https://backup-good.example/ubuntu/".to_string(), true),
			("https://backup-spare.example/ubuntu/".to_string(), true),
		]);

		assert_eq!(
			plan_healthy_mirrors(&chosen, &scored, &health),
			vec![
				"https://backup-good.example/ubuntu/".to_string(),
				"https://good.example/ubuntu/".to_string(),
				"https://backup-spare.example/ubuntu/".to_string(),
			]
		);

		// With no healthy backup left, unhealthy mirrors are dropped.
		let mut only_dead = health.clone();
		only_dead.insert("https://backup-good.example/ubuntu/".to_string(), false);
		only_dead.insert("https://backup-spare.example/ubuntu/".to_string(), false);
		assert_eq!(
			plan_healthy_mirrors(&chosen, &scored, &only_dead),
			vec!["https://good.example/ubuntu/".to_string()]
		);
	}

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
