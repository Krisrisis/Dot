use std::collections::BTreeMap;

use anyhow::Result;
use rust_apt::{Cache, Package, PackageFile, PinnedPackage, Version, new_cache};
use serde::Serialize;

use crate::config::{Config, color, keys};
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::frame::BoxFrame;
use crate::render::steps::StepIcon;
use crate::render::text::Align;
use crate::render::tree::{TreeNode, render_tree_width};
use crate::{glob, t, table};

const DPKG_STATUS_FILE: &str = "Debian dpkg status file";

#[derive(Serialize)]
struct PolicySource {
	priority: i32,
	source: String,
}

#[derive(Serialize)]
struct PackagePolicyVersion {
	version: String,
	priority: i32,
	installed: bool,
	candidate: bool,
	sources: Vec<PolicySource>,
}

#[derive(Serialize)]
struct PackagePolicy {
	package: String,
	installed: Option<String>,
	candidate: Option<String>,
	versions: Vec<PackagePolicyVersion>,
}

#[derive(Serialize)]
struct GlobalPolicyFile {
	priority: i32,
	source: String,
	release: Option<String>,
	site: Option<String>,
	downloadable: bool,
}

#[derive(Serialize)]
struct PolicyPin {
	name: String,
	version: String,
	priority: i32,
}

#[derive(Serialize)]
struct GlobalPolicy {
	package_files: Vec<GlobalPolicyFile>,
	pinned_packages: Vec<PolicyPin>,
}

fn ver_string(ver: Option<&str>) -> String {
	ver.map(|value| color::secondary!(value))
		.unwrap_or_else(|| t!("policy-none"))
}

fn status_file(file: &PackageFile<'_>) -> bool {
	file.index_type()
		.is_some_and(|kind| kind == DPKG_STATUS_FILE)
}

fn describe_file(file: &PackageFile<'_>) -> String {
	// The dpkg status database has no repository index to describe.
	if status_file(file) {
		return file.filename().unwrap_or(DPKG_STATUS_FILE).to_string();
	}

	file.index_file().describe(true).trim().to_string()
}

fn include_global_file(file: &PackageFile<'_>) -> bool {
	file.is_downloadable() || status_file(file)
}

fn release_line(file: &PackageFile<'_>) -> Option<String> {
	if status_file(file) {
		return Some("release a=now".to_string());
	}

	let parts = [
		("o", file.origin()),
		("a", file.archive()),
		("n", file.codename()),
		("l", file.label()),
		("c", file.component()),
		("b", file.arch()),
	]
	.into_iter()
	.filter_map(|(key, value)| {
		value
			.filter(|value| !value.is_empty())
			.map(|value| format!("{key}={value}"))
	})
	.collect::<Vec<_>>();

	if parts.is_empty() {
		return None;
	}

	Some(format!("{} {}", t!("policy-release"), parts.join(",")))
}

fn collect_version_sources(ver: &Version<'_>) -> Vec<PolicySource> {
	let mut by_index: BTreeMap<usize, PolicySource> = BTreeMap::new();

	for file in ver.package_files() {
		by_index
			.entry(file.index())
			.or_insert_with(|| PolicySource {
				priority: file.priority(),
				source: describe_file(&file),
			});
	}

	let mut sources = by_index.into_values().collect::<Vec<_>>();
	sources.sort_by(|a, b| {
		b.priority
			.cmp(&a.priority)
			.then_with(|| a.source.cmp(&b.source))
	});
	sources
}

fn collect_package_policy(pkg: &Package<'_>) -> PackagePolicy {
	let installed = pkg.installed();
	let candidate = pkg.candidate();
	let installed_version = installed.as_ref().map(|ver| ver.version().to_string());
	let candidate_version = candidate.as_ref().map(|ver| ver.version().to_string());

	let mut versions = pkg.versions().collect::<Vec<_>>();
	versions.sort_by(|a, b| {
		b.priority_with_files(true)
			.cmp(&a.priority_with_files(true))
			.then_with(|| b.cmp(a))
	});

	let versions = versions
		.into_iter()
		.map(|ver| PackagePolicyVersion {
			version: ver.version().to_string(),
			priority: ver.priority_with_files(true),
			installed: installed.as_ref().is_some_and(|value| value == &ver),
			candidate: candidate.as_ref().is_some_and(|value| value == &ver),
			sources: collect_version_sources(&ver),
		})
		.collect();

	PackagePolicy {
		package: pkg.fullname(true).to_string(),
		installed: installed_version,
		candidate: candidate_version,
		versions,
	}
}

fn collect_global_file(file: &PackageFile<'_>) -> Option<GlobalPolicyFile> {
	if !include_global_file(file) {
		return None;
	}

	Some(GlobalPolicyFile {
		priority: file.priority(),
		source: describe_file(file),
		release: release_line(file),
		site: file
			.site()
			.filter(|site| !site.is_empty())
			.map(ToString::to_string),
		downloadable: file.is_downloadable(),
	})
}

fn collect_pinned_package(pin: &PinnedPackage) -> PolicyPin {
	PolicyPin {
		name: pin.name.to_string(),
		version: pin.version.to_string(),
		priority: pin.priority,
	}
}

fn collect_global_policy(cache: &Cache) -> GlobalPolicy {
	let package_files = cache
		.package_files()
		.filter_map(|file| collect_global_file(&file))
		.collect::<Vec<_>>();

	let mut pinned_packages = cache
		.pinned_packages()
		.map(|pin| collect_pinned_package(&pin))
		.collect::<Vec<_>>();
	pinned_packages.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.version.cmp(&b.version)));

	GlobalPolicy {
		package_files,
		pinned_packages,
	}
}

fn strip_label_colon(label: &str) -> String {
	label
		.trim_end_matches(|ch| ch == ':' || ch == '：')
		.trim_end()
		.to_string()
}

fn render_package_policy_doc(policy: &PackagePolicy, ctx: &RenderContext) -> Vec<String> {
	let title = match StepIcon::Package.glyph(ctx.glyphs) {
		Some(icon) => format!("{icon} {}", policy.package),
		None => policy.package.clone(),
	};
	let rows = vec![
		(
			strip_label_colon(&t!("policy-installed")),
			ver_string(policy.installed.as_deref()),
		),
		(
			strip_label_colon(&t!("policy-candidate")),
			ver_string(policy.candidate.as_deref()),
		),
	];
	let mut lines = BoxFrame::key_values(title, &rows, ctx.width, ctx.glyphs).render();
	lines.push(String::new());
	lines.push(t!("policy-version-table").trim_end_matches(':').to_string());
	if policy.versions.is_empty() {
		lines.extend(
			BoxFrame::new("", vec![t!("policy-no-versions")], ctx.width, ctx.glyphs).render(),
		);
		return lines;
	}

	let headers = [
		t!("table-version"),
		t!("table-priority"),
		t!("table-status"),
	];
	let mut table = table::get_table_with(
		&headers,
		&[Align::Left, Align::Right, Align::Left],
		ctx.glyphs,
		ctx.width,
	);
	for ver in &policy.versions {
		let mut status = Vec::new();
		if ver.installed {
			status.push(t!("policy-status-installed"));
		}
		if ver.candidate {
			status.push(t!("policy-status-candidate"));
		}
		let status = if status.is_empty() {
			"-".to_string()
		} else {
			format!("[{}]", status.join(", "))
		};
		table.add_row([
			color::secondary!(&ver.version).to_string(),
			ver.priority.to_string(),
			status,
		]);
	}
	lines.extend(table.render());
	let source_roots = policy
		.versions
		.iter()
		.filter(|ver| !ver.sources.is_empty())
		.map(|ver| {
			TreeNode::new(color::secondary!(&ver.version).to_string()).with_children(
				ver.sources
					.iter()
					.map(|source| TreeNode::new(format!("{} {}", source.priority, source.source)))
					.collect(),
			)
		})
		.collect::<Vec<_>>();
	if !source_roots.is_empty() {
		lines.push(String::new());
		lines.push(t!("policy-sources").trim_end_matches(':').to_string());
		lines.extend(render_tree_width(&source_roots, ctx.width, ctx.glyphs));
	}
	lines
}

fn render_global_policy_doc(policy: &GlobalPolicy, ctx: &RenderContext) -> Vec<String> {
	let mut file_lines = Vec::new();
	for file in &policy.package_files {
		file_lines.push(format!("{:>3} {}", file.priority, file.source));
		if let Some(release) = &file.release {
			file_lines.push(format!("    {release}"));
		}
		if let Some(site) = &file.site {
			file_lines.push(format!("    {} {site}", t!("policy-origin")));
		}
	}
	if file_lines.is_empty() {
		file_lines.push(t!("policy-none"));
	}
	let mut lines = BoxFrame::new(
		strip_label_colon(&t!("policy-package-files")),
		file_lines,
		ctx.width,
		ctx.glyphs,
	)
	.render();

	lines.push(String::new());
	lines.push(strip_label_colon(&t!("policy-pinned")));
	if policy.pinned_packages.is_empty() {
		lines.extend(BoxFrame::new("", vec![t!("policy-none")], ctx.width, ctx.glyphs).render());
	} else {
		let headers = [
			t!("table-package"),
			t!("table-version"),
			t!("table-priority"),
		];
		let mut table = table::get_table_with(
			&headers,
			&[Align::Left, Align::Left, Align::Right],
			ctx.glyphs,
			ctx.width,
		);
		for pin in &policy.pinned_packages {
			table.add_row([
				color::primary!(&pin.name).to_string(),
				color::secondary!(&pin.version).to_string(),
				pin.priority.to_string(),
			]);
		}
		lines.extend(table.render());
	}
	lines
}

fn policy_global_machine(cache: &Cache) -> Result<()> {
	let policy = collect_global_policy(cache);
	println!("{}", serde_json::to_string_pretty(&policy)?);
	Ok(())
}

fn policy_global(cache: &Cache, config: &Config) {
	let policy = collect_global_policy(cache);
	let ctx = plain_stdout_context(config.color_mode(), false);
	for line in render_global_policy_doc(&policy, &ctx) {
		println!("{line}");
	}
}

fn policy_machine(packages: Vec<Package<'_>>) -> Result<()> {
	let packages = packages
		.into_iter()
		.map(|pkg| collect_package_policy(&pkg))
		.collect::<Vec<_>>();

	println!("{}", serde_json::to_string_pretty(&packages)?);
	Ok(())
}

pub fn policy(config: &Config) -> Result<()> {
	let cache = new_cache!()?;
	let pkg_names = config.get_vec(keys::PKG_NAMES);
	if pkg_names.is_none_or(|names| names.is_empty()) {
		if config.get_bool(keys::MACHINE, false) {
			return policy_global_machine(&cache);
		}

		policy_global(&cache, config);
		return Ok(());
	}

	let selection = glob::pkgs_with_modifiers(config.pkg_names()?, config, &cache)?;
	let (packages, missing) = selection.into_packages_and_missing();
	if config.get_bool(keys::MACHINE, false) {
		glob::log_missing_notices(&missing);
		return policy_machine(packages);
	}

	let ctx = plain_stdout_context(config.color_mode(), false);
	for (idx, pkg) in packages.into_iter().enumerate() {
		if idx > 0 {
			println!();
		}

		let policy = collect_package_policy(&pkg);
		for line in render_package_policy_doc(&policy, &ctx) {
			println!("{line}");
		}
	}

	glob::log_missing_notices(&missing);

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Switch;
	use crate::render::capability::CapabilityInput;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn policy_context(unicode: bool, width: usize) -> RenderContext {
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

	fn sample_package_policy() -> PackagePolicy {
		PackagePolicy {
			package: "bash".to_string(),
			installed: Some("5.3-2ubuntu1".to_string()),
			candidate: Some("5.3-2ubuntu3".to_string()),
			versions: vec![
				PackagePolicyVersion {
					version: "5.3-2ubuntu3".to_string(),
					priority: 500,
					installed: false,
					candidate: true,
					sources: vec![PolicySource {
						priority: 500,
						source: "resolute/main amd64 Packages".to_string(),
					}],
				},
				PackagePolicyVersion {
					version: "5.3-2ubuntu1".to_string(),
					priority: 100,
					installed: true,
					candidate: false,
					sources: vec![PolicySource {
						priority: 100,
						source: "/var/lib/dpkg/status".to_string(),
					}],
				},
			],
		}
	}

	fn sample_global_policy() -> GlobalPolicy {
		GlobalPolicy {
			package_files: vec![GlobalPolicyFile {
				priority: 100,
				source: "/var/lib/dpkg/status".to_string(),
				release: Some("release a=now".to_string()),
				site: None,
				downloadable: false,
			}],
			pinned_packages: vec![PolicyPin {
				name: "demo".to_string(),
				version: "1.0".to_string(),
				priority: 990,
			}],
		}
	}

	#[test]
	fn package_policy_snapshots_unicode_and_ascii() {
		let policy = sample_package_policy();
		let unicode = render_package_policy_doc(&policy, &policy_context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		assert!(rendered.contains("Installed:"));
		assert!(rendered.contains("Candidate:"));
		assert!(rendered.contains("Version table"));
		assert!(rendered.contains("[Installed]"));
		assert!(rendered.contains("[Candidate]"));
		assert!(rendered.contains("Sources"));
		assert!(rendered.contains("500 resolute/main amd64 Packages"));
		assert!(rendered.contains("100 /var/lib/dpkg/status"));
		assert_snapshot("policy/package_policy_80_unicode.txt", &rendered);

		let ascii = render_package_policy_doc(&policy, &policy_context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+--"));
		assert_snapshot("policy/package_policy_ascii_40.txt", &rendered);
	}

	#[test]
	fn package_policy_without_versions_uses_message_frame() {
		let mut policy = sample_package_policy();
		policy.versions.clear();
		let lines = render_package_policy_doc(&policy, &policy_context(true, 80));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains(&t!("policy-no-versions")));
		assert_snapshot("policy/package_policy_none_80_unicode.txt", &rendered);
	}

	#[test]
	fn global_policy_snapshots_unicode_and_ascii() {
		let policy = sample_global_policy();
		let unicode = render_global_policy_doc(&policy, &policy_context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		assert!(rendered.contains("Package files"));
		assert!(rendered.contains("Pinned packages"));
		assert!(rendered.contains("demo"));
		assert_snapshot("policy/global_policy_80_unicode.txt", &rendered);

		let ascii = render_global_policy_doc(&policy, &policy_context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert_snapshot("policy/global_policy_ascii_40.txt", &rendered);
	}

	#[test]
	fn global_policy_empty_lists_use_none_frames() {
		let policy = GlobalPolicy {
			package_files: vec![],
			pinned_packages: vec![],
		};
		let lines = render_global_policy_doc(&policy, &policy_context(true, 80));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.matches(&t!("policy-none")).count() >= 2);
	}

	#[test]
	fn policy_renderers_handle_extreme_widths_and_long_values() {
		let mut policy = sample_package_policy();
		policy.package = "长包名-".repeat(30);
		policy.versions[0].sources[0].source = "https://mirror.example/very/long/path/".repeat(10);
		let global = sample_global_policy();
		for width in [1, 2, 5, 6, 10, 20, 39, 40, 80, 120] {
			let ctx = policy_context(true, width);
			let package = render_package_policy_doc(&policy, &ctx);
			let global_lines = render_global_policy_doc(&global, &ctx);
			assert!(!package.is_empty() && !global_lines.is_empty());
			if width >= 20 {
				assert!(package.iter().all(|line| display_width(line) <= ctx.width));
				assert!(
					global_lines
						.iter()
						.all(|line| display_width(line) <= ctx.width)
				);
			}
		}
	}
}
