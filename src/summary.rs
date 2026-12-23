use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use rust_apt::util::DiskSpace;
use rust_apt::{Cache, Package, PkgSelectedState};
use time::OffsetDateTime;

use crate::cmd::{self, HistoryEntry, apt_hook_with_pkgs, run_scripts};
use crate::config::{Config, Paths, Theme, color, keys};
use crate::download::Downloader;
use crate::libdot::{DotCache, Operation, PackageKey, PackageTransition, package_key};
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::frame::BoxFrame;
use crate::render::steps::{StepIcon, big_heading, operation_icon, status_line, title_with_icon};
use crate::render::text::{Align, display_width, truncate_with_ellipsis, wrap_to_width};
use crate::steps::{StepKind, StepOutput, StepPlan, StepSlot, StepTracker};
use crate::terminal::{TerminalGuard, use_fullscreen_ui};
use crate::tui::summary::SummaryRow;
use crate::{dpkg, error, info, t, table, tui, util, warn};

pub async fn display_summary(
	cache: &Cache,
	config: &Config,
	pkg_set: &HashMap<Operation, Vec<PackageTransition>>,
	tracker: &mut StepTracker,
) -> Result<bool> {
	if !config.simple_summary()
		&& use_fullscreen_ui(config)
		&& !config.get_bool(keys::ASSUME_YES, false)
		&& !config.get_bool(keys::ASSUME_NO, false)
	{
		// The full-screen summary is the Review phase; its title is branded.
		let _review = tracker.advance(StepKind::Review);
		let mut terminal = TerminalGuard::new()?;
		return tui::summary::SummaryTab::new(cache, config, pkg_set)
			.run(&mut terminal)
			.await;
	}

	let ctx = plain_stdout_context(config.color_mode(), false);
	let sets = sorted_summary_sets(pkg_set);
	let (download, disk) = cache_sizes(cache);
	let review = tracker.advance(StepKind::Review);
	let mut lines = render_summary_document(
		&sets,
		config,
		&ctx,
		config.simple_summary(),
		download,
		disk,
		review,
	);
	let count = sets
		.iter()
		.map(|(_, packages)| packages.len())
		.sum::<usize>();
	if count > 0 {
		lines.push(String::new());
		lines.push(summary_ready_line(&ctx, count));
	}
	if review.is_some_and(|slot| slot.index > 1) {
		println!();
	}
	print_lines(&lines);

	// Confirmation keeps the exact existing yes/no semantics and prompt text.
	util::confirm(config, &t!("prompt-continue"))?;
	Ok(true)
}

fn print_lines(lines: &[String]) {
	for line in lines {
		println!("{line}");
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryDisk {
	Required(u64),
	Freed(u64),
}

fn cache_sizes(cache: &Cache) -> (u64, SummaryDisk) {
	let download = cache.depcache().download_size();
	let disk = match cache.depcache().disk_size() {
		DiskSpace::Require(size) => SummaryDisk::Required(size),
		DiskSpace::Free(size) => SummaryDisk::Freed(size),
	};
	(download, disk)
}

fn strip_label_colon(label: &str) -> String {
	label
		.trim_end_matches(|ch| ch == ':' || ch == '：')
		.trim_end()
		.to_string()
}

fn size_summary_rows(download: u64, disk: SummaryDisk, config: &Config) -> Vec<(String, String)> {
	let mut rows = Vec::new();
	if download > 0 {
		rows.push((
			strip_label_colon(&t!("summary-total-download")),
			config.unit_str(download),
		));
	}
	let (label, size) = match disk {
		SummaryDisk::Required(size) => (t!("summary-disk-required"), size),
		SummaryDisk::Freed(size) => (t!("summary-disk-free"), size),
	};
	rows.push((strip_label_colon(&label), config.unit_str(size)));
	rows
}

fn summary_ready_line(ctx: &RenderContext, count: usize) -> String {
	truncate_with_ellipsis(
		&status_line("Ready", &t!("summary-ready", "count" => count), ctx.glyphs),
		ctx.width,
	)
}

fn operation_title(operation: Operation, count: usize, ctx: &RenderContext) -> String {
	let title = format!("{} ({count})", operation.label());
	title_with_icon(Some(operation_icon(operation)), &title, ctx.glyphs)
}

fn render_empty_summary(ctx: &RenderContext) -> Vec<String> {
	BoxFrame::new("", vec![t!("summary-nothing")], ctx.width, ctx.glyphs).render()
}

fn render_size_summary(
	download: u64,
	disk: SummaryDisk,
	config: &Config,
	ctx: &RenderContext,
) -> Vec<String> {
	let rows = size_summary_rows(download, disk, config);
	let label_width = rows
		.iter()
		.map(|(label, _)| display_width(label))
		.max()
		.unwrap_or_default();
	let content = rows
		.into_iter()
		.map(|(label, value)| {
			let padding = label_width.saturating_sub(display_width(&label)) + 1;
			format!("{label}:{}{value}", " ".repeat(padding))
		})
		.collect::<Vec<_>>();
	let title = title_with_icon(Some(StepIcon::Summary), &t!("summary-title"), ctx.glyphs);
	BoxFrame::new(title, content, ctx.width, ctx.glyphs).render()
}

fn render_full_summary(
	sets: &[(Operation, &[PackageTransition])],
	config: &Config,
	ctx: &RenderContext,
	download: u64,
	disk: SummaryDisk,
) -> Vec<String> {
	let mut lines = Vec::new();

	for (operation, packages) in sets {
		let rows = packages.iter().map(SummaryRow::new).collect::<Vec<_>>();
		lines.extend(big_heading(
			Some(operation_icon(*operation)),
			&format!("{} ({})", operation.label(), packages.len()),
			ctx.width,
			ctx.glyphs,
		));

		let headers = rows[0].headers();
		let alignments = rows[0].alignments(config);
		let mut table = table::get_table_with(&headers, &alignments, ctx.glyphs, ctx.width);
		for row in &rows {
			table.add_row(row.items(config).iter().map(|item| item.string.clone()));
		}
		lines.extend(table.render());
	}

	lines.extend(big_heading(
		Some(StepIcon::Summary),
		&t!("summary-title"),
		ctx.width,
		ctx.glyphs,
	));

	let mut metrics = table::get_table_with(
		&[t!("summary-metric"), t!("summary-value")],
		&[Align::Left, Align::Left],
		ctx.glyphs,
		ctx.width,
	);
	for (operation, packages) in sets {
		metrics.add_row([operation.label(), packages.len().to_string()]);
	}
	for (label, value) in size_summary_rows(download, disk, config) {
		metrics.add_row([label, value]);
	}
	lines.extend(metrics.render());
	lines
}

fn render_simple_summary(
	sets: &[(Operation, &[PackageTransition])],
	config: &Config,
	ctx: &RenderContext,
	download: u64,
	disk: SummaryDisk,
) -> Vec<String> {
	let mut lines = Vec::new();
	let inner_width = ctx.width.saturating_sub(4).max(1);

	for (operation, packages) in sets {
		let entries = packages
			.iter()
			.map(|package| {
				package.held_reason.as_ref().map_or_else(
					|| package.name.clone(),
					|reason| format!("{} ({})", package.name, reason.summary()),
				)
			})
			.collect::<Vec<_>>()
			.join(", ");
		let content = wrap_to_width(&entries, inner_width);
		if !lines.is_empty() {
			lines.push(String::new());
		}
		lines.extend(
			BoxFrame::new(
				operation_title(*operation, packages.len(), ctx),
				content,
				ctx.width,
				ctx.glyphs,
			)
			.render(),
		);
	}

	if !lines.is_empty() {
		lines.push(String::new());
	}
	lines.extend(render_size_summary(download, disk, config, ctx));
	lines
}

fn render_summary_document(
	sets: &[(Operation, &[PackageTransition])],
	config: &Config,
	ctx: &RenderContext,
	simple: bool,
	download: u64,
	disk: SummaryDisk,
	review: Option<StepSlot>,
) -> Vec<String> {
	let mut lines = Vec::new();
	if let Some(slot) = review {
		lines.push(truncate_with_ellipsis(&slot.header(ctx.glyphs), ctx.width));
		lines.push(String::new());
	}
	if sets.is_empty() {
		lines.extend(render_empty_summary(ctx));
		return lines;
	}

	if simple {
		lines.extend(render_simple_summary(sets, config, ctx, download, disk));
	} else {
		lines.extend(render_full_summary(sets, config, ctx, download, disk));
	}
	lines
}

fn sorted_summary_sets(
	pkg_set: &HashMap<Operation, Vec<PackageTransition>>,
) -> Vec<(Operation, &[PackageTransition])> {
	Operation::to_vec()
		.into_iter()
		.filter_map(|op| {
			pkg_set
				.get(&op)
				.filter(|packages| !packages.is_empty())
				.map(|packages| (op, packages.as_slice()))
		})
		.collect()
}

fn print_readonly_summary(
	cache: &Cache,
	config: &Config,
	pkg_set: &HashMap<Operation, Vec<PackageTransition>>,
	tracker: &mut StepTracker,
) {
	let ctx = plain_stdout_context(config.color_mode(), false);
	let sets = sorted_summary_sets(pkg_set);
	let (download, disk) = cache_sizes(cache);
	let review = tracker.advance(StepKind::Review);
	let lines = if config.simple_summary() {
		render_simple_summary(&sets, config, &ctx, download, disk)
	} else {
		render_full_summary(&sets, config, &ctx, download, disk)
	};
	if let Some(slot) = review {
		if slot.index > 1 {
			println!();
		}
		println!(
			"{}",
			truncate_with_ellipsis(&slot.header(ctx.glyphs), ctx.width)
		);
		println!();
	}
	print_lines(&lines);
}

/// Package name -> installed/target version map passed to the install phase.
/// Versions come from the transition records built by the summary, never from
/// dpkg status output.
fn package_versions(
	pkg_set: &HashMap<Operation, Vec<PackageTransition>>,
) -> HashMap<String, String> {
	let mut versions = HashMap::new();
	for packages in pkg_set.values() {
		for package in packages {
			if let Some(version) = package
				.after
				.version
				.as_deref()
				.or(package.before.version.as_deref())
			{
				versions
					.entry(package.name.clone())
					.or_insert_with(|| version.to_string());
			}
		}
	}
	versions
}

fn add_display_rows(
	pkg_set: &mut HashMap<Operation, Vec<PackageTransition>>,
	pkgs: &[Package<'_>],
	display_rows: impl FnOnce(&HashSet<PackageKey>) -> Vec<PackageTransition>,
) {
	let changed = pkgs.iter().map(package_key).collect::<HashSet<_>>();
	for package in display_rows(&changed) {
		pkg_set.entry(package.operation).or_default().push(package);
	}
}

fn package_is_protected(package: &Package<'_>) -> bool {
	package.is_essential()
		|| package.versions().any(|version| {
			version.version_files().any(|file| {
				["Important", "Protected"].iter().any(|field| {
					file.lookup()
						.get_field((*field).to_string())
						.is_some_and(|value| value.eq_ignore_ascii_case("yes"))
				})
			})
		})
}

fn check_protected(config: &Config, pkgs: &[Package<'_>]) -> Result<()> {
	let protected = pkgs
		.iter()
		.filter(|package| package.marked_delete() && package_is_protected(package))
		.collect::<Vec<_>>();

	if protected.is_empty() {
		return Ok(());
	}

	warn!("{}", t!("summary-protected"));
	let protected_line = format!(
		"  {}",
		protected
			.iter()
			.map(|p| p.name())
			.collect::<Vec<_>>()
			.join(", ")
	);
	let width = crate::render::capability::stderr_columns();
	for line in crate::render::text::fit_lines(&protected_line, width) {
		eprintln!("{line}");
	}

	if config.get_bool(keys::REMOVE_ESSENTIAL, false)
		|| config.apt.bool("APT::Get::allow-remove-essential", false)
		|| config.apt.bool("APT::Get::Force-Yes", false)
	{
		return Ok(());
	}

	error!("{}", t!("summary-remove-protected"));

	let switch = color::color!(Theme::Warning, "--remove-essential");
	bail!("{}", t!("summary-use-switch", "switch" => switch))
}

fn check_unattended_safety(config: &Config, pkgs: &[Package<'_>]) -> Result<()> {
	if !config.get_bool(keys::ASSUME_YES, false) || config.apt.bool("APT::Get::Force-Yes", false) {
		return Ok(());
	}

	if !config.apt.bool("APT::Get::allow-downgrades", false)
		&& pkgs.iter().any(|package| {
			matches!(
				(package.installed(), package.install_version()),
				(Some(installed), Some(target)) if target < installed
			)
		}) {
		bail!("{}", t!("summary-downgrade-assume-yes"));
	}

	if !config
		.apt
		.bool("APT::Get::allow-change-held-packages", false)
		&& pkgs.iter().any(|package| {
			package.selected_state() == PkgSelectedState::Hold
				&& package.install_version() != package.installed()
		}) {
		bail!("{}", t!("summary-held-assume-yes"));
	}

	Ok(())
}

pub async fn commit(cache: Cache, config: &Config) -> Result<()> {
	let plan = StepPlan::transaction(
		false,
		config.get_bool("download_only", false),
		config.get_bool("print_uris", false),
	);
	let mut tracker = StepTracker::new(plan);
	commit_with_tracker(cache, config, &mut tracker).await
}

/// Message printed when a transaction ends up with no package changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NothingMessage {
	/// Generic no-op message (`dot install`, `dot remove`, ...).
	Nothing,
	/// Upgrade-specific: package lists were refreshed and nothing needs
	/// upgrading, so "Nothing to do." after `Fetched ...` would read as if the
	/// download had been wasted. Print an explicit up-to-date status instead.
	UpToDate,
}

pub(crate) fn nothing_message(nothing: NothingMessage, ctx: &RenderContext) -> String {
	match nothing {
		NothingMessage::Nothing => t!("summary-nothing"),
		NothingMessage::UpToDate => status_line("OK", &t!("summary-up-to-date"), ctx.glyphs),
	}
}

/// Commits using a command-level step plan (which may already include Update).
pub async fn commit_with_tracker(
	cache: Cache,
	config: &Config,
	tracker: &mut StepTracker,
) -> Result<()> {
	commit_with_display_rows(
		cache,
		config,
		&HashSet::new(),
		NothingMessage::Nothing,
		|_| Vec::new(),
		tracker,
	)
	.await
}

pub(crate) async fn commit_with_display_rows(
	cache: Cache,
	config: &Config,
	protected: &HashSet<PackageKey>,
	nothing: NothingMessage,
	display_rows: impl FnOnce(&HashSet<PackageKey>) -> Vec<PackageTransition>,
	tracker: &mut StepTracker,
) -> Result<()> {
	let purge = config.get_bool("purge", false);
	let remove_config = config.get_bool("remove_config", false);
	if remove_config && !purge {
		bail!("{}", t!("autoremove-config-purge"));
	}

	let auto_remove_requested = config.get_no_bool(keys::AUTO_REMOVE, true);
	let auto_remove = config.should_auto_remove();
	if auto_remove_requested && !auto_remove {
		info!("{}", t!("autoremove-assume-yes"));
	}

	// Package is not really mutable in the way clippy thinks.
	#[allow(clippy::mutable_key_type)]
	let auto = if auto_remove {
		cache.auto_remove(remove_config, purge, protected)
	} else {
		HashSet::new()
	};

	let (pkgs, mut pkg_set) = cache.sort_changes(auto)?;
	add_display_rows(&mut pkg_set, &pkgs, display_rows);
	run_scripts(config, "APT::Install::Pre-Invoke")?;
	check_protected(config, &pkgs)?;
	check_unattended_safety(config, &pkgs)?;

	if pkg_set.is_empty() {
		let ctx = plain_stdout_context(config.color_mode(), false);
		println!("{}", nothing_message(nothing, &ctx));
		run_scripts(config, "APT::Install::Post-Invoke-Success")?;
		return Ok(());
	}

	let print_uris = config.get_bool("print_uris", false);
	if let Some(slot) = tracker.advance(StepKind::Dependency) {
		let output = StepOutput::from_config(config);
		output.header(slot, slot.index > 1, true);
		let ctx = plain_stdout_context(config.color_mode(), false);
		let extra_names = pkg_set
			.values()
			.flatten()
			.map(|package| package.name.clone())
			.collect::<Vec<_>>();
		for line in
			crate::cmd::transaction_dependency_lines(&cache, config, &pkgs, &extra_names, &ctx)
		{
			println!("{line}");
		}
	}

	if pkgs.is_empty() {
		print_readonly_summary(&cache, config, &pkg_set, tracker);
		run_scripts(config, "APT::Install::Post-Invoke-Success")?;
		return Ok(());
	}

	if !print_uris && !crate::summary::display_summary(&cache, config, &pkg_set, tracker).await? {
		bail!("{}", t!("prompt-refused"));
	};

	let versions = pkgs
		.iter()
		.filter_map(|p| p.install_version())
		.collect::<Vec<_>>();

	let mut downloader = Downloader::new(config)?;
	let archive = config.get_path(&Paths::Archive);

	for ver in &versions {
		if ver
			.uris()
			.next()
			.is_some_and(|uri| !uri.starts_with("file:"))
		{
			downloader.add_version(ver, &archive).await?;
		}
	}

	if print_uris {
		for uri in downloader.uris() {
			println!("{}", uri.to_json()?);
		}
		// Print uris does not go past here
		return Ok(());
	};

	let started_at = OffsetDateTime::now_utc();
	let output = StepOutput::from_config(config);
	let download_slot = tracker.advance(StepKind::Download);
	if let Some(slot) = download_slot {
		// Always print the step header so it remains visible after the
		// interactive progress viewport is cleared.
		output.header(slot, slot.index > 1, false);
	}

	// Only download if needed
	// Downloader will error if empty download
	// TODO: Should probably just make run check and return Ok(vec![])?
	if !downloader.uris().is_empty() {
		let _finished = downloader
			.run_with_step(config, false, download_slot.map(StepSlot::progress_step))
			.await?;
	}

	if config.get_bool("download_only", false) {
		if let Some(done) = tracker.advance(StepKind::Done) {
			output.done(done);
		}
		return Ok(());
	}

	let install_slot = tracker.advance(StepKind::Install);
	if let Some(slot) = install_slot {
		output.header(slot, slot.index > 1, true);
	}

	let history_id = cmd::prepare_history_store(config)?;

	// TODO: There should likely be a field in the history
	// to mark that it was a transaction that failed.
	// The idea is to run the rest of this program,
	// catch any errors, and then write the history file
	// Either way but we'll know that it failed.

	run_scripts(config, "DPkg::Pre-Invoke")?;
	apt_hook_with_pkgs(config, &pkgs, "DPkg::Pre-Install-Pkgs")?;

	config.apt.set("Dpkg::Use-Pty", "0");

	let versions = package_versions(&pkg_set);
	let install_result = dpkg::run_install(
		cache,
		config,
		&versions,
		install_slot.map(StepSlot::progress_step),
	);
	let history_result = if install_result.is_ok() {
		let history_packages = pkg_set.into_values().flatten().collect::<Vec<_>>();
		if history_packages.is_empty() {
			Ok(())
		} else {
			HistoryEntry::applied(config, history_id, started_at, history_packages)
				.and_then(|entry| entry.write_to_file(config))
		}
	} else {
		Ok(())
	};
	let post_invoke_result = run_scripts(config, "DPkg::Post-Invoke");

	install_result?;
	history_result?;
	post_invoke_result?;
	run_scripts(config, "APT::Install::Post-Invoke-Success")?;

	check_reboot_required(config);
	if let Some(done) = tracker.advance(StepKind::Done) {
		output.done(done);
	}

	Ok(())
}

fn check_reboot_required(config: &Config) {
	let reboot_path = config.get_path(&Paths::RebootRequired);
	if !reboot_path.exists() {
		return;
	}

	info!("{}", t!("summary-reboot"));

	let pkgs_path = config.get_path(&Paths::RebootRequiredPkgs);
	if let Ok(content) = std::fs::read_to_string(&pkgs_path) {
		let pkgs: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
		if !pkgs.is_empty() {
			info!("{}", t!("summary-reboot-packages"));
			info!(" {}", pkgs.join(", "));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Switch;
	use crate::libdot::{HeldReason, PackageState};
	use crate::render::capability::CapabilityInput;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn normal_review() -> Option<StepSlot> {
		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		tracker.advance(StepKind::Dependency);
		tracker.advance(StepKind::Review)
	}

	fn transition(name: &str, operation: Operation) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			1,
			operation,
			PackageState::missing(),
			PackageState::config_only(Some("1.0".to_string()), Some(false)),
		)
	}

	#[test]
	fn sorted_summary_sets_use_transaction_order_and_skip_empty_sets() {
		let mut pkg_set = HashMap::new();
		pkg_set.insert(
			Operation::Upgrade,
			vec![transition("upgrade", Operation::Upgrade)],
		);
		pkg_set.insert(
			Operation::Remove,
			vec![transition("remove", Operation::Remove)],
		);
		pkg_set.insert(Operation::Install, Vec::new());
		pkg_set.insert(Operation::Held, vec![transition("held", Operation::Held)]);

		let operations = sorted_summary_sets(&pkg_set)
			.into_iter()
			.map(|(operation, _)| operation)
			.collect::<Vec<_>>();

		assert_eq!(
			operations,
			vec![Operation::Remove, Operation::Upgrade, Operation::Held]
		);
	}

	fn summary_context(unicode: bool, width: usize) -> RenderContext {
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

	fn state(version: &str, auto_installed: bool, config_files_only: bool) -> PackageState {
		PackageState {
			version: Some(version.to_string()),
			auto_installed: Some(auto_installed),
			config_files_only,
		}
	}

	fn install(name: &str, size: u64) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			size,
			Operation::Install,
			PackageState::missing(),
			state("1.0", false, false),
		)
	}

	fn upgrade(name: &str, old: &str, new: &str, size: u64) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			size,
			Operation::Upgrade,
			state(old, false, false),
			state(new, false, false),
		)
	}

	fn upgrade_held(name: &str, old: &str, new: &str, size: u64) -> PackageTransition {
		PackageTransition::held(
			name.to_string(),
			size,
			state(old, false, false),
			state(new, false, false),
			HeldReason::KeptBack,
		)
	}

	fn remove(name: &str, size: u64) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			size,
			Operation::Remove,
			state("1.0", false, false),
			PackageState::config_only(Some("1.0".to_string()), Some(false)),
		)
	}

	fn held(name: &str, size: u64) -> PackageTransition {
		PackageTransition::held(
			name.to_string(),
			size,
			state("1.0", false, false),
			state("2.0", false, false),
			HeldReason::ManualHold,
		)
	}

	fn multi_operation_sets() -> Vec<(Operation, Vec<PackageTransition>)> {
		vec![
			(
				Operation::Upgrade,
				vec![
					upgrade("libc6", "2.39-0ubuntu8.1", "2.39-0ubuntu8.3", 2_100_000),
					upgrade("中文包名称很长", "1.0", "2.0", 2048),
				],
			),
			(Operation::Install, vec![install("demo", 4096)]),
			(Operation::Remove, vec![remove("gone", 1024)]),
			(
				Operation::Held,
				vec![
					held("held-pkg", 2048),
					upgrade_held("kept-pkg", "0.9", "1.0", 3072),
				],
			),
		]
	}

	fn borrowed_sets(
		sets: &[(Operation, Vec<PackageTransition>)],
	) -> Vec<(Operation, &[PackageTransition])> {
		sets.iter()
			.map(|(operation, packages)| (*operation, packages.as_slice()))
			.collect()
	}

	#[test]
	fn summary_render_full_snapshot_unicode_ascii_and_widths() {
		let config = Config::default();
		let owned = multi_operation_sets();
		let sets = borrowed_sets(&owned);
		let width = 80;

		let ctx = summary_context(true, width);
		let lines = render_summary_document(
			&sets,
			&config,
			&ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		assert!(lines[0].contains("📦 (2 / 5) : Reviewing Changes"));
		assert!(lines.iter().any(|line| line.contains("⬆️ Upgrade (2)")));
		assert!(lines.iter().any(|line| line.contains("📦 Install (1)")));
		assert!(lines.iter().any(|line| line.contains("🗑️ Remove (1)")));
		assert!(lines.iter().any(|line| line.contains("📋 Held (2)")));
		assert!(lines.iter().any(|line| line.contains("📋 Summary")));
		assert!(lines.iter().all(|line| display_width(line) <= width));
		assert!(
			lines
				.iter()
				.any(|line| line.contains("Metric") && line.contains("Value"))
		);
		assert!(lines.iter().any(|line| line.contains("3 MB")));
		assert!(lines.iter().any(|line| line.contains("4 MB")));
		let rendered = format!("{}\n", lines.join("\n"));
		assert_snapshot("summary/full_multi_unicode.txt", &rendered);

		let ascii_ctx = summary_context(false, width);
		let ascii = render_summary_document(
			&sets,
			&config,
			&ascii_ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(ascii.iter().all(|line| display_width(line) <= width));
		assert!(!rendered.contains('╭'));
		assert!(!rendered.contains("⬆️"));
		assert!(rendered.contains("+--"));
		assert_snapshot("summary/full_multi_ascii.txt", &rendered);

		let narrow_ctx = summary_context(true, 40);
		let narrow = render_summary_document(
			&sets,
			&config,
			&narrow_ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		assert!(narrow.iter().all(|line| display_width(line) <= 40));
		assert!(narrow.iter().any(|line| line.contains("...")));
		assert_snapshot(
			"summary/full_narrow_40_unicode.txt",
			&format!("{}\n", narrow.join("\n")),
		);

		let wide_ctx = summary_context(true, 120);
		let wide = render_summary_document(
			&sets,
			&config,
			&wide_ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		assert!(wide.iter().all(|line| display_width(line) <= 120));
		assert!(wide[0].contains("📦 (2 / 5) : Reviewing Changes"));
		assert!(wide.iter().all(|line| !line.contains("====")));
		assert_snapshot(
			"summary/full_wide_120_unicode.txt",
			&format!("{}\n", wide.join("\n")),
		);

		for extra_width in [60, 200] {
			let ctx = summary_context(true, extra_width);
			let lines = render_summary_document(
				&sets,
				&config,
				&ctx,
				false,
				3_000_000,
				SummaryDisk::Required(4_000_000),
				normal_review(),
			);
			assert!(lines.iter().all(|line| display_width(line) <= extra_width));
			assert!(lines[0].contains("Reviewing Changes"));
			assert!(lines.iter().any(|line| line.contains("Summary")));
			assert!(lines.iter().any(|line| line.contains("Upgrade (2)")));
		}
	}

	#[test]
	fn summary_render_install_cjk_snapshot() {
		let config = Config::default();
		let owned = vec![(
			Operation::Install,
			vec![install("中文包名称很长", 2048), install("demo", 1024)],
		)];
		let sets = borrowed_sets(&owned);
		let ctx = summary_context(true, 80);
		let lines = render_summary_document(
			&sets,
			&config,
			&ctx,
			false,
			2048,
			SummaryDisk::Freed(1024),
			normal_review(),
		);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("中文包名称很长"));
		assert!(rendered.contains("2 kB"));
		assert!(rendered.contains("Freed") || rendered.contains("Disk space to free"));
		assert_snapshot("summary/install_cjk_unicode.txt", &rendered);
	}

	#[test]
	fn summary_render_downgrade_and_held_snapshot() {
		let config = Config::default();
		let owned = vec![
			(
				Operation::Downgrade,
				vec![PackageTransition::transition(
					"libfoo".to_string(),
					3_000_000,
					Operation::Downgrade,
					state("2.0", false, false),
					state("1.5", false, false),
				)],
			),
			(
				Operation::Held,
				vec![
					held("held-pkg", 2048),
					upgrade_held("kept-pkg", "0.9", "1.0", 3072),
				],
			),
		];
		let sets = borrowed_sets(&owned);
		let ctx = summary_context(true, 80);
		let lines = render_summary_document(
			&sets,
			&config,
			&ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("⬆️ Downgrade (1)"));
		assert!(rendered.contains("📋 Held (2)"));
		assert!(rendered.contains("2.0"));
		assert!(rendered.contains("1.5"));
		assert!(rendered.contains("Manual hold"));
		assert!(rendered.contains("Kept back"));
		assert!(rendered.contains("Old Version"));
		assert!(rendered.contains("New Version"));
		assert!(rendered.contains("Reason"));
		assert!(lines.iter().all(|line| display_width(line) <= 80));
		assert_snapshot("summary/downgrade_held_80_unicode.txt", &rendered);
	}

	#[test]
	fn summary_render_simple_snapshot_unicode_and_ascii() {
		let config = Config::default();
		let owned = multi_operation_sets();
		let sets = borrowed_sets(&owned);

		let ctx = summary_context(true, 80);
		let lines = render_summary_document(
			&sets,
			&config,
			&ctx,
			true,
			3_000_000,
			SummaryDisk::Freed(512_000),
			normal_review(),
		);
		assert!(lines[0].contains("📦 (2 / 5) : Reviewing Changes"));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("⬆️ Upgrade (2)"));
		assert!(rendered.contains("kept-pkg"));
		assert!(rendered.contains("held-pkg"));
		assert!(rendered.contains("╭"));
		assert!(!rendered.contains("├──"));
		assert!(rendered.contains("3 MB"));
		assert_snapshot("summary/simple_80_unicode.txt", &rendered);

		let ascii_ctx = summary_context(false, 40);
		let ascii = render_summary_document(
			&sets,
			&config,
			&ascii_ctx,
			true,
			3_000_000,
			SummaryDisk::Freed(512_000),
			normal_review(),
		);
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+--"));
		assert_snapshot("summary/simple_ascii_40.txt", &rendered);
	}

	#[test]
	fn summary_render_empty_snapshot() {
		let config = Config::default();
		let ctx = summary_context(true, 80);
		let lines = render_summary_document(
			&[],
			&config,
			&ctx,
			false,
			0,
			SummaryDisk::Freed(0),
			normal_review(),
		);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("📦 (2 / 5) : Reviewing Changes"));
		assert!(rendered.contains(&t!("summary-nothing")));
		assert_snapshot("summary/empty_80_unicode.txt", &rendered);
	}

	#[test]
	fn summary_review_header_uses_upgrade_step_plan_numbers() {
		let config = Config::default();
		let owned = vec![(
			Operation::Upgrade,
			vec![upgrade("demo", "0.9", "1.0", 2048)],
		)];
		let sets = borrowed_sets(&owned);
		let mut tracker = StepTracker::new(StepPlan::transaction(true, false, false));
		assert!(tracker.advance(StepKind::Update).is_some());
		assert!(tracker.advance(StepKind::Dependency).is_some());
		let review = tracker.advance(StepKind::Review);

		let ctx = summary_context(true, 80);
		let lines = render_summary_document(
			&sets,
			&config,
			&ctx,
			false,
			2048,
			SummaryDisk::Required(1024),
			review,
		);
		assert_eq!(lines[0], "📦 (3 / 6) : Reviewing Changes");
		assert_eq!(lines[1], "");
		assert!(lines.iter().all(|line| display_width(line) <= 80));
		assert_snapshot(
			"summary/upgrade_review_80_unicode.txt",
			&format!("{}\n", lines.join("\n")),
		);

		let ascii_ctx = summary_context(false, 40);
		let ascii = render_summary_document(
			&sets,
			&config,
			&ascii_ctx,
			true,
			2048,
			SummaryDisk::Required(1024),
			review,
		);
		assert_eq!(ascii[0], "[3/6] Reviewing Changes");
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		assert_snapshot(
			"summary/upgrade_review_ascii_40.txt",
			&format!("{}\n", ascii.join("\n")),
		);
	}

	#[test]
	fn upgrade_without_changes_reports_up_to_date_not_nothing_to_do() {
		let unicode = summary_context(true, 80);
		assert_eq!(
			nothing_message(NothingMessage::UpToDate, &unicode),
			"[ OK ] All packages are up to date ,"
		);
		assert_snapshot(
			"summary/up_to_date_unicode.txt",
			&format!("{}\n", nothing_message(NothingMessage::UpToDate, &unicode)),
		);
		let ascii = summary_context(false, 40);
		assert_eq!(
			nothing_message(NothingMessage::UpToDate, &ascii),
			"[OK] All packages are up to date ,"
		);
		// Generic commands keep the existing no-op wording (only-upgrade skip).
		assert_eq!(
			nothing_message(NothingMessage::Nothing, &unicode),
			"Nothing to do."
		);
	}

	#[test]
	fn summary_ready_line_uses_status_punctuation_and_plural() {
		let unicode = summary_context(true, 80);
		assert_eq!(
			summary_ready_line(&unicode, 1),
			"[ Ready ] 1 package will be changed ,"
		);
		assert_eq!(
			summary_ready_line(&unicode, 3),
			"[ Ready ] 3 packages will be changed ,"
		);
		let ascii = summary_context(false, 80);
		assert_eq!(
			summary_ready_line(&ascii, 2),
			"[Ready] 2 packages will be changed ,"
		);
	}

	#[test]
	fn summary_render_boundaries_narrow_wide_long_text_do_not_panic() {
		let config = Config::default();
		let mut owned = multi_operation_sets();
		owned[0].1[0].name = "这是一个非常长的包名-".repeat(8);
		owned[0].1[0].before.version = Some("版本".repeat(20));
		owned[0].1[0].after.version = Some("版本".repeat(20) + "2");
		let sets = borrowed_sets(&owned);
		for width in [1, 2, 5, 6, 10, 20, 39, 40, 80, 120] {
			let ctx = summary_context(true, width);
			let full = render_summary_document(
				&sets,
				&config,
				&ctx,
				false,
				3_000_000,
				SummaryDisk::Required(4_000_000),
				normal_review(),
			);
			let simple = render_summary_document(
				&sets,
				&config,
				&ctx,
				true,
				3_000_000,
				SummaryDisk::Required(4_000_000),
				normal_review(),
			);
			let empty = render_summary_document(
				&[],
				&config,
				&ctx,
				false,
				0,
				SummaryDisk::Freed(0),
				normal_review(),
			);
			assert!(!full.is_empty() && !simple.is_empty() && !empty.is_empty());
			if ctx.width >= 40 {
				for line in full.iter().chain(simple.iter()).chain(empty.iter()) {
					assert!(
						display_width(line) <= ctx.width,
						"line wider than {}: {line:?}",
						ctx.width
					);
				}
			}
		}
		let ascii_ctx = summary_context(false, 40);
		let lines = render_summary_document(
			&sets,
			&config,
			&ascii_ctx,
			false,
			3_000_000,
			SummaryDisk::Required(4_000_000),
			normal_review(),
		);
		assert!(lines.iter().all(|line| display_width(line) <= 40));
	}
}
