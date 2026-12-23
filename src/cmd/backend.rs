//! `dot backend` — inspect the Rust APT backend (stage 1).
//!
//! The command exercises the new backend modules against the live system:
//! it parses the configured source lists, reads and decompresses every
//! `Packages` index in the APT lists directory, reads the dpkg status
//! database and cross-checks the native Debian version comparator against
//! libapt's ordering for every installed package with a candidate. It is the
//! independent verification entry point for the 0.20.0 backend boundary.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::backend::cache::{PackageView, QueryEquivalence, compare_query_views};
use crate::backend::installer::{DpkgInstaller, PackageInstaller};
use crate::backend::resolver::resolver_for;
use crate::backend::{self, cache, packages, sources, state, version::DebianVersion};
use crate::config::{Config, Paths};
use crate::libdot::cache_with_policy;
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::steps::{StepIcon, big_heading};
use crate::render::text::Align;
use crate::{t, table};

/// Data behind `dot backend` (also serialized by `dot backend --machine`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BackendReport {
	pub mode: String,
	pub rust_enabled: bool,
	pub resolver: String,
	pub installer: String,
	pub source_files: usize,
	pub source_entries: usize,
	pub enabled_source_entries: usize,
	pub index_files: usize,
	pub index_packages: usize,
	pub index_skipped: usize,
	pub status_file: String,
	pub status_packages: usize,
	pub status_installed: usize,
	pub cache_entries: usize,
	pub cache_packages: usize,
	pub cache_installed: usize,
	pub cache_auto_installed: usize,
	pub cache_candidates: usize,
	pub cache_versions: usize,
	pub cache_candidate_checks: usize,
	pub cache_candidate_agree: usize,
	pub query_checks: usize,
	pub query_agree: usize,
	pub query_differences: Vec<String>,
	pub version_checks: usize,
	pub version_agree: usize,
	pub errors: Vec<String>,
}

fn collect_source_files(config: &Config) -> Vec<PathBuf> {
	let mut files = Vec::new();
	let main = config.get_path(&Paths::SourceList);
	if main.is_file() {
		files.push(main);
	}
	let parts = config.get_path(&Paths::SourceParts);
	if let Ok(entries) = std::fs::read_dir(&parts) {
		let mut part_files = entries
			.filter_map(|entry| entry.ok().map(|entry| entry.path()))
			.filter(|path| {
				path.is_file()
					&& path
						.to_string_lossy()
						.rsplit('/')
						.next()
						.is_some_and(|name| name.ends_with(".sources") || name.ends_with(".list"))
			})
			.collect::<Vec<_>>();
		part_files.sort();
		files.extend(part_files);
	}
	files
}

fn is_packages_index(name: &str) -> bool {
	let base = name
		.strip_suffix(".gz")
		.or_else(|| name.strip_suffix(".xz"))
		.or_else(|| name.strip_suffix(".zst"))
		.unwrap_or(name);
	base.ends_with("Packages")
}

fn collect_index_files(lists_dir: &Path) -> Vec<PathBuf> {
	let Ok(entries) = std::fs::read_dir(lists_dir) else {
		return Vec::new();
	};
	let mut files = entries
		.filter_map(|entry| entry.ok().map(|entry| entry.path()))
		.filter(|path| {
			path.is_file()
				&& path
					.file_name()
					.is_some_and(|name| is_packages_index(&name.to_string_lossy()))
		})
		.collect::<Vec<_>>();
	files.sort();
	files
}

/// Builds the backend report from the live system.
pub async fn collect_report(config: &Config) -> Result<BackendReport> {
	let mode = backend::mode(config);
	let resolver = resolver_for(mode);
	let mut report = BackendReport {
		mode: mode.label().to_string(),
		rust_enabled: mode.uses_rust(),
		resolver: resolver.name().to_string(),
		installer: DpkgInstaller.name().to_string(),
		..BackendReport::default()
	};

	// 1. Source list parsing (sources.list + *.sources / *.list).
	let source_files = collect_source_files(config);
	report.source_files = source_files.len();
	for path in &source_files {
		match std::fs::read_to_string(path) {
			Ok(text) => match sources::parse_auto(&text) {
				Ok(entries) => {
					report.source_entries += entries.len();
					report.enabled_source_entries +=
						entries.iter().filter(|entry| entry.enabled).count();
				},
				Err(error) => report
					.errors
					.push(format!("{}: {error:#}", path.display())),
			},
			Err(error) => report
				.errors
				.push(format!("{}: {error}", path.display())),
		}
	}

	// 2. Packages index parsing (plain, gzip, xz, zstd).
	let lists_dir = config.get_path(&Paths::Lists);
	let index_files = collect_index_files(&lists_dir);
	report.index_files = index_files.len();
	for path in &index_files {
		match packages::read_index(path).await {
			Ok(index) => {
				report.index_packages += index.packages.len();
				report.index_skipped += index.skipped;
			},
			Err(error) => report
				.errors
				.push(format!("{}: {error:#}", path.display())),
		}
	}

	// 3. dpkg status reader.
	let status_path = PathBuf::from(
		config
			.apt
			.file("Dir::State::status", "/var/lib/dpkg/status"),
	);
	report.status_file = status_path.display().to_string();
	if status_path.is_file() {
		match state::read_status(&status_path) {
			Ok(entries) => {
				report.status_packages = entries.len();
				report.status_installed = entries
					.iter()
					.filter(|entry| entry.is_installed())
					.count();
			},
			Err(error) => report.errors.push(format!("{error:#}")),
		}
	}

	// 3b. Merged state/extended_states/Packages cache view.
	let mut merged_cache = None;
	if status_path.is_file() {
		let extended_path = PathBuf::from(
			config
				.apt
				.file("Dir::State::extended_states", "/var/lib/apt/extended_states"),
		);
		match cache::load_cache(&lists_dir, &status_path, Some(&extended_path)).await {
			Ok(loaded) => {
				report.cache_entries = loaded.cache.len();
				report.cache_packages = loaded.cache.unique_packages();
				report.cache_installed = loaded.cache.installed_count();
				report.cache_auto_installed = loaded.cache.auto_installed_count();
				report.cache_candidates = loaded.cache.candidate_count();
				report.cache_versions = loaded.cache.version_count();
				report.errors.extend(loaded.errors);
				merged_cache = Some(loaded.cache);
			},
			Err(error) => report
				.errors
				.push(format!("state cache unavailable: {error:#}")),
		}
	}

	// 4. Native version comparison cross-check against libapt for every
	// installed package that has a candidate version.
	match cache_with_policy(&[]) {
		Ok(cache) => {
			let mut views = Vec::new();
			for pkg in cache.iter() {
				let installed = pkg.installed();
				let candidate = pkg.candidate();
				let view = PackageView {
					package: pkg.name().to_string(),
					architecture: pkg.arch().to_string(),
					installed: installed.as_ref().map(|v| v.version().to_string()),
					candidate: candidate.as_ref().map(|v| v.version().to_string()),
					auto_installed: pkg.is_auto_installed(),
				};
				if view.installed.is_some() || view.candidate.is_some() {
					views.push(view);
				}
				let (Some(installed), Some(candidate)) = (installed, candidate) else {
					continue;
				};
				let (Ok(installed_ver), Ok(candidate_ver)) = (
					DebianVersion::parse(installed.version()),
					DebianVersion::parse(candidate.version()),
				) else {
					continue;
				};
				report.version_checks += 1;
				if installed_ver.cmp(&candidate_ver) == installed.cmp(&candidate) {
					report.version_agree += 1;
				} else {
					report.errors.push(format!(
						"version mismatch for {}: native {installed_ver} vs {candidate_ver}, libapt differs",
						pkg.name()
					));
				}
				if let Some(merged) = &merged_cache
					&& let Some(entry) = merged.get(pkg.name())
					&& let Some(entry_candidate) = &entry.candidate
				{
					report.cache_candidate_checks += 1;
					if entry_candidate == &candidate_ver {
						report.cache_candidate_agree += 1;
					}
				}
			}
			if let Some(merged) = &merged_cache {
				let mut equivalence = QueryEquivalence::default();
				compare_query_views(&views, merged, &mut equivalence);
				report.query_checks = equivalence.checked;
				report.query_agree = equivalence.agree;
				report.query_differences = equivalence.differences;
			}
		},
		Err(error) => report
			.errors
			.push(format!("libapt cache unavailable: {error:#}")),
	}

	Ok(report)
}

fn summary_rows(report: &BackendReport) -> Vec<(String, String)> {
	vec![
		(t!("backend-mode"), report.mode.clone()),
		(t!("backend-resolver"), report.resolver.clone()),
		(t!("backend-installer"), report.installer.clone()),
		(
			t!("backend-sources"),
			t!(
				"backend-sources-value",
				"files" => report.source_files,
				"entries" => report.source_entries,
				"enabled" => report.enabled_source_entries
			),
		),
		(
			t!("backend-indexes"),
			t!(
				"backend-indexes-value",
				"files" => report.index_files,
				"packages" => report.index_packages,
				"skipped" => report.index_skipped
			),
		),
		(
			t!("backend-status"),
			t!(
				"backend-status-value",
				"packages" => report.status_packages,
				"installed" => report.status_installed
			),
		),
		(
			t!("backend-version-check"),
			t!(
				"backend-version-value",
				"agree" => report.version_agree,
				"checks" => report.version_checks
			),
		),
	]
}

/// Renders the backend report as heading + key/value table.
pub fn render_backend_report(report: &BackendReport, ctx: &RenderContext) -> Vec<String> {
	let mut lines = big_heading(
		Some(StepIcon::Package),
		&t!("backend-title"),
		ctx.width,
		ctx.glyphs,
	);
	let rows = summary_rows(report);
	let mut table = table::get_table_with(
		&[t!("backend-metric"), t!("backend-value")],
		&[Align::Left, Align::Left],
		ctx.glyphs,
		ctx.width,
	);
	for (label, value) in rows {
		table.add_row([label, value]);
	}
	lines.extend(table.render());
	for error in &report.errors {
		lines.extend(crate::render::text::fit_lines(
			&format!("  {error}"),
			ctx.width,
		));
	}
	lines
}

/// Entry point for `dot backend`.
pub async fn backend(config: &Config) -> Result<()> {
	let report = collect_report(config).await?;
	if config.get_bool("machine", false) {
		println!("{}", serde_json::to_string_pretty(&report)?);
		return Ok(());
	}
	let ctx = plain_stdout_context(config.color_mode(), false);
	for line in render_backend_report(&report, &ctx) {
		println!("{line}");
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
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

	fn sample_report() -> BackendReport {
		BackendReport {
			mode: "auto (Rust + libapt fallback)".to_string(),
			rust_enabled: true,
			resolver: "libapt (rust-apt depcache)".to_string(),
			installer: "dpkg".to_string(),
			source_files: 2,
			source_entries: 3,
			enabled_source_entries: 2,
			index_files: 4,
			index_packages: 120,
			index_skipped: 0,
			status_file: "/var/lib/dpkg/status".to_string(),
			status_packages: 42,
			status_installed: 40,
			cache_entries: 41,
			cache_packages: 41,
			cache_installed: 40,
			cache_auto_installed: 12,
			cache_candidates: 39,
			cache_versions: 70,
			cache_candidate_checks: 38,
			cache_candidate_agree: 38,
			query_checks: 40,
			query_agree: 40,
			query_differences: Vec::new(),
			version_checks: 38,
			version_agree: 38,
			errors: vec![],
		}
	}

	#[test]
	fn package_index_detection_covers_compressions_and_flat_repos() {
		assert!(is_packages_index("archive_ubuntu_com_ubuntu_dists_noble_main_binary-amd64_Packages"));
		assert!(is_packages_index("archive_ubuntu_com_ubuntu_dists_noble_main_binary-amd64_Packages.gz"));
		assert!(is_packages_index("deb.example_Packages.xz"));
		assert!(is_packages_index("Packages"));
		assert!(!is_packages_index("Packages.diff_Index"));
		assert!(!is_packages_index("Release"));
	}

	#[test]
	fn backend_report_snapshots_unicode_and_ascii() {
		let report = sample_report();
		let unicode = render_backend_report(&report, &context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		assert!(rendered.contains("dot Backend"));
		assert!(rendered.contains("dpkg"));
		assert!(rendered.contains("120"));
		assert_snapshot("backend/report_80_unicode.txt", &rendered);

		let ascii = render_backend_report(&report, &context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert_snapshot("backend/report_ascii_40.txt", &rendered);
	}

	#[test]
	fn backend_report_surfaces_errors_and_glyphs() {
		let mut report = sample_report();
		report.errors.push("something failed".to_string());
		let lines = render_backend_report(&report, &context(true, 100));
		assert!(lines.iter().any(|line| line.contains("something failed")));
	}
}
