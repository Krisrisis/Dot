use std::collections::{BTreeSet, HashSet};

use anyhow::Result;
use rust_apt::{DepType, Package, Version};

use crate::config::{Config, Theme, color, keys};
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::steps::{StepIcon, big_heading, step_header};
use crate::render::text::{Align, truncate_with_ellipsis};
use crate::render::tree::{TreeNode, render_tree_width};
use crate::{glob, t, table};

const TREE_DEP_TYPES: &[DepType] = &[
	DepType::Depends,
	DepType::PreDepends,
	DepType::Recommends,
	DepType::Suggests,
];
const MAX_DEPTH: usize = 8;
const MAX_NODES: usize = 64;

/// One analyzed package node in the dependency tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DependencyNode {
	pub label: String,
	pub tag: Option<String>,
	pub tag_theme: Option<Theme>,
	pub children: Vec<DependencyNode>,
}

impl DependencyNode {
	pub(crate) fn new(label: impl Into<String>) -> Self {
		Self {
			label: label.into(),
			tag: None,
			tag_theme: None,
			children: Vec::new(),
		}
	}

	#[cfg(test)]
	pub(crate) fn with_tag(mut self, tag: impl Into<String>) -> Self {
		self.tag = Some(tag.into());
		self
	}

	pub(crate) fn with_styled_tag(mut self, tag: impl Into<String>, theme: Theme) -> Self {
		self.tag = Some(tag.into());
		self.tag_theme = Some(theme);
		self
	}

	#[cfg(test)]
	pub(crate) fn with_children(mut self, children: Vec<Self>) -> Self {
		self.children = children;
		self
	}
}

/// Aggregate metrics shown below the dependency tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TreeStats {
	pub total: usize,
	pub to_install: usize,
	pub installed: usize,
	pub suggested: usize,
	pub max_depth: usize,
}

fn direct_dependency_count(version: &Version<'_>) -> usize {
	let mut keys = BTreeSet::new();
	for kind in TREE_DEP_TYPES {
		let Some(deps) = version.get_depends(kind) else {
			continue;
		};
		for dep in deps {
			if let Some(target) = dep.iter().map(|base| base.target_package()).find(|target| {
				target.is_installed() || target.candidate().is_some() || target.has_versions()
			}) {
				keys.insert(format!("{}:{}", target.name(), target.arch()));
			}
		}
	}
	keys.len()
}

fn analyze_package<'a>(
	pkg: &Package<'a>,
	version: Option<Version<'a>>,
	depth: usize,
	suggested: bool,
	path: &mut Vec<String>,
	visited: &mut HashSet<String>,
	stats: &mut TreeStats,
	budget: &mut usize,
) -> DependencyNode {
	let key = format!("{}:{}", pkg.name(), pkg.arch());
	let installed = pkg.is_installed();
	// An upgrade target keeps the installed package flag, but the version on
	// display is the candidate; tagging it "(already installed)" is wrong.
	let upgrading = pkg
		.installed()
		.is_some_and(|current| version.as_ref().is_some_and(|displayed| displayed != &current));
	let cycle = path.contains(&key);
	let repeated = !cycle && visited.contains(&key);
	let label = match &version {
		Some(ver) => format!("{} {}", pkg.name(), ver.version()),
		None => pkg.name().to_string(),
	};

	*budget = budget.saturating_sub(1);
	stats.total += 1;
	stats.max_depth = stats.max_depth.max(depth);
	if installed {
		stats.installed += 1;
	} else if suggested {
		stats.suggested += 1;
	} else {
		stats.to_install += 1;
	}

	let mut node = if cycle {
		DependencyNode::new(label).with_styled_tag(t!("tree-tag-cycle"), Theme::Warning)
	} else if repeated {
		DependencyNode::new(label).with_styled_tag(t!("tree-tag-visited"), Theme::Warning)
	} else if upgrading {
		DependencyNode::new(label).with_styled_tag(t!("tree-tag-upgrade"), Theme::Notice)
	} else if installed && depth > 1 {
		let more = version.as_ref().map(direct_dependency_count).unwrap_or(0);
		if more > 0 {
			DependencyNode::new(label).with_styled_tag(
				t!("tree-tag-installed-more", "count" => more),
				Theme::Secondary,
			)
		} else {
			DependencyNode::new(label).with_styled_tag(t!("tree-tag-installed"), Theme::Secondary)
		}
	} else if installed {
		DependencyNode::new(label).with_styled_tag(t!("tree-tag-installed"), Theme::Secondary)
	} else if suggested {
		DependencyNode::new(label).with_styled_tag(t!("tree-tag-suggested"), Theme::Notice)
	} else {
		DependencyNode::new(label)
	};

	if cycle
		|| repeated
		|| suggested
		|| (installed && depth > 1)
		|| depth >= MAX_DEPTH
		|| *budget == 0
	{
		return node;
	}

	let Some(ver) = &version else {
		return node;
	};

	visited.insert(key.clone());
	path.push(key);
	let mut seen = BTreeSet::new();
	for kind in TREE_DEP_TYPES {
		let Some(deps) = ver.get_depends(kind) else {
			continue;
		};
		let is_suggested = matches!(kind, DepType::Suggests);
		for dep in deps {
			if *budget == 0 {
				break;
			}

			let Some(target) = dep.iter().map(|base| base.target_package()).find(|target| {
				target.is_installed() || target.candidate().is_some() || target.has_versions()
			}) else {
				continue;
			};

			let target_key = format!("{}:{}", target.name(), target.arch());
			if !seen.insert(target_key) {
				continue;
			}

			let child_ver = target.candidate().or_else(|| target.installed());
			let child = analyze_package(
				target,
				child_ver,
				depth + 1,
				is_suggested,
				path,
				visited,
				stats,
				budget,
			);
			node.children.push(child);
		}
	}
	path.pop();
	node
}

fn to_render_node(node: &DependencyNode) -> TreeNode {
	let mut rendered = TreeNode::new(node.label.clone());
	if let Some(tag) = &node.tag {
		rendered = rendered.with_tag(tag.clone());
		if let Some(theme) = node.tag_theme {
			rendered = rendered.with_tag_theme(theme);
		}
	}
	rendered.with_children(node.children.iter().map(to_render_node).collect())
}

pub(crate) fn analyze_dependency<'a>(
	pkg: &Package<'a>,
	version: Option<Version<'a>>,
) -> (DependencyNode, TreeStats) {
	let mut stats = TreeStats::default();
	let mut budget = MAX_NODES;
	let mut path = Vec::new();
	let mut visited = HashSet::new();
	let root = analyze_package(
		pkg,
		version,
		1,
		false,
		&mut path,
		&mut visited,
		&mut stats,
		&mut budget,
	);
	(root, stats)
}

pub(crate) fn render_tree_body(
	package: &str,
	root: &DependencyNode,
	stats: &TreeStats,
	ctx: &RenderContext,
) -> Vec<String> {
	let mut lines = big_heading(
		Some(StepIcon::Tree),
		&t!("tree-title", "package" => package),
		ctx.width,
		ctx.glyphs,
	);
	lines.extend(render_tree_width(
		&[to_render_node(root)],
		ctx.width,
		ctx.glyphs,
	));
	lines.extend(big_heading(
		Some(StepIcon::Summary),
		&t!("tree-summary"),
		ctx.width,
		ctx.glyphs,
	));

	let headers = [t!("summary-metric"), t!("summary-value")];
	let mut table = table::get_table_with(
		&headers,
		&[Align::Left, Align::Right],
		ctx.glyphs,
		ctx.width,
	);
	for (label, value) in [
		(t!("tree-metric-total"), stats.total),
		(t!("tree-metric-install"), stats.to_install),
		(t!("tree-metric-installed"), stats.installed),
		(t!("tree-metric-suggested"), stats.suggested),
		(t!("tree-metric-depth"), stats.max_depth),
	] {
		table.add_row([label, value.to_string()]);
	}
	lines.extend(table.render());
	lines
}

pub(crate) fn render_tree_document(
	package: &str,
	root: &DependencyNode,
	stats: &TreeStats,
	ctx: &RenderContext,
) -> Vec<String> {
	let step = step_header(StepIcon::Tree, 1, 1, &t!("tree-analyzing"), ctx.glyphs);
	let mut lines = vec![truncate_with_ellipsis(&step, ctx.width)];
	lines.extend(render_tree_body(package, root, stats, ctx));
	lines
}

/// Machine-readable failure reasons for dependency analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DependencyDataError {
	CacheUnavailable,
	TargetsUnavailable,
	NoCandidate(String),
}

pub(crate) fn render_dependency_error(error: &DependencyDataError) -> String {
	let message = match error {
		DependencyDataError::CacheUnavailable => t!("tree-error-cache"),
		DependencyDataError::TargetsUnavailable => t!("tree-error-targets"),
		DependencyDataError::NoCandidate(package) => {
			t!("tree-error-version", "package" => package)
		},
	};
	color::color!(Theme::Error, message)
}

/// Lines for the `Analyzing Dependency Tree` step inside transaction
/// commands. Data always comes from the resolved APT cache/depcache; missing
/// cache/target/version metadata is reported explicitly instead of skipped.
pub(crate) fn transaction_dependency_lines(
	cache: &rust_apt::Cache,
	config: &Config,
	pkgs: &[Package<'_>],
	extra_names: &[String],
	ctx: &RenderContext,
) -> Vec<String> {
	let mut lines = Vec::new();
	if cache.package_files().next().is_none() && cache.iter().next().is_none() {
		lines.push(render_dependency_error(
			&DependencyDataError::CacheUnavailable,
		));
		return lines;
	}

	let mut nodes = Vec::new();
	let mut errors = Vec::new();
	let requested = config.get_vec(keys::PKG_NAMES);
	if let Some(names) = requested {
		for raw in names {
			let base = raw.split('=').next().unwrap_or(raw);
			if let Some(pkg) = cache.get(base) {
				let version = pkg.candidate().or_else(|| pkg.installed());
				if version.is_none() {
					errors.push(DependencyDataError::NoCandidate(pkg.name().to_string()));
					continue;
				}
				let (node, stats) = analyze_dependency(&pkg, version);
				nodes.push((pkg.name().to_string(), node, stats));
			}
		}
		if nodes.is_empty() && errors.is_empty() {
			errors.push(DependencyDataError::TargetsUnavailable);
		}
	} else if !pkgs.is_empty() {
		for pkg in pkgs.iter().take(3) {
			let version = pkg.candidate().or_else(|| pkg.installed());
			if version.is_none() {
				errors.push(DependencyDataError::NoCandidate(pkg.name().to_string()));
				continue;
			}
			let (node, stats) = analyze_dependency(pkg, version);
			nodes.push((pkg.name().to_string(), node, stats));
		}
		if nodes.is_empty() && errors.is_empty() {
			errors.push(DependencyDataError::TargetsUnavailable);
		}
	} else {
		for name in extra_names.iter().take(3) {
			if let Some(pkg) = cache.get(name) {
				let version = pkg.candidate().or_else(|| pkg.installed());
				if version.is_none() {
					errors.push(DependencyDataError::NoCandidate(pkg.name().to_string()));
					continue;
				}
				let (node, stats) = analyze_dependency(&pkg, version);
				nodes.push((pkg.name().to_string(), node, stats));
			}
		}
		if nodes.is_empty() && errors.is_empty() {
			errors.push(DependencyDataError::TargetsUnavailable);
		}
	}

	for (index, (package, node, stats)) in nodes.iter().enumerate() {
		if index > 0 {
			lines.push(String::new());
		}
		lines.extend(render_tree_body(package, node, stats, ctx));
	}
	for error in &errors {
		if !lines.is_empty() {
			lines.push(String::new());
		}
		lines.push(render_dependency_error(error));
	}
	lines
}

/// Analyze and render the dependency graph for the requested packages.
pub fn tree(config: &Config) -> Result<()> {
	let cache = crate::libdot::cache_with_policy(&[])?;
	let selection = glob::pkgs_with_modifiers(config.pkg_names()?, config, &cache)?;
	let (packages, missing) = selection.into_packages_and_missing();
	let ctx = plain_stdout_context(config.color_mode(), false);

	for (index, pkg) in packages.iter().enumerate() {
		if index > 0 {
			println!();
		}
		let version = pkg.candidate().or_else(|| pkg.installed());
		let (root, stats) = analyze_dependency(pkg, version);
		for line in render_tree_document(pkg.name(), &root, &stats, &ctx) {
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

	fn sample_node() -> DependencyNode {
		DependencyNode::new("vlc 3.0.20-3build1").with_children(vec![
			DependencyNode::new("libvlccore9 3.0.20-3build1").with_children(vec![
				DependencyNode::new("libc6").with_tag("(already installed)"),
				DependencyNode::new("libvlc5").with_tag("(already installed)"),
			]),
			DependencyNode::new("vlc-data 3.0.20-3build1"),
			DependencyNode::new("vlc-plugin-base 3.0.20-3build1").with_children(vec![
				DependencyNode::new("libvlc5").with_tag("(already installed)"),
				DependencyNode::new("vlc-plugin-access-extra 3.0.20-3build1"),
			]),
			DependencyNode::new("vlc-plugin-qt 3.0.20-3build1")
				.with_tag("[suggested, not installed]"),
		])
	}

	fn sample_stats() -> TreeStats {
		TreeStats {
			total: 9,
			to_install: 5,
			installed: 3,
			suggested: 1,
			max_depth: 4,
		}
	}

	fn context(unicode: bool, width: usize) -> RenderContext {
		CapabilityInput {
			stdout_is_tty: unicode,
			stderr_is_tty: unicode,
			term: Some(if unicode { "xterm-256color" } else { "dumb" }.to_string()),
			locale: Some("en_US.UTF-8".to_string()),
			enhanced_ui: false,
			color: Switch::Never,
			no_color: true,
			width: Some(width),
		}
		.resolve()
	}

	#[test]
	fn tree_document_snapshots_unicode_and_ascii() {
		let ctx = context(true, 80);
		let lines = render_tree_document("vlc", &sample_node(), &sample_stats(), &ctx);
		assert_snapshot(
			"tree/tree_80_unicode.txt",
			&format!("{}\n", lines.join("\n")),
		);

		let ctx = context(false, 40);
		let lines = render_tree_document("vlc", &sample_node(), &sample_stats(), &ctx);
		assert_snapshot("tree/tree_ascii_40.txt", &format!("{}\n", lines.join("\n")));
	}

	#[test]
	fn dependency_errors_are_explicit_and_distinct() {
		let cache = render_dependency_error(&DependencyDataError::CacheUnavailable);
		let targets = render_dependency_error(&DependencyDataError::TargetsUnavailable);
		let version = render_dependency_error(&DependencyDataError::NoCandidate("zig".to_string()));
		assert!(cache.contains("APT cache"));
		assert!(targets.contains("requested packages"));
		assert!(version.contains("zig"));
		assert_ne!(cache, targets);
		assert_ne!(targets, version);
	}

	#[test]
	fn transaction_dependency_step_reports_missing_data_explicitly() {
		let Ok(cache) = rust_apt::new_cache!() else {
			return;
		};
		let config = Config::default();
		let ctx = context(false, 80);
		let lines = transaction_dependency_lines(
			&cache,
			&config,
			&[],
			&["dot-package-that-does-not-exist-xyz".to_string()],
			&ctx,
		);
		let text = lines.join("\n");
		assert!(!lines.is_empty());
		assert!(
			text.contains("APT cache")
				|| text.contains("requested packages")
				|| text.contains("dependency analysis"),
			"expected explicit dependency data error, got: {text}"
		);
	}

	#[test]
	fn tree_document_respects_narrow_and_wide_widths() {
		use crate::render::text::display_width;
		for width in [1, 2, 5, 10, 20, 39, 40, 80, 120] {
			let ctx = context(true, width);
			let lines = render_tree_document("vlc", &sample_node(), &sample_stats(), &ctx);
			assert!(!lines.is_empty());
			if width >= 20 {
				assert!(lines.iter().all(|line| display_width(line) <= width));
			}
		}
		let ctx = context(true, 120);
		let lines = render_tree_document("vlc", &sample_node(), &sample_stats(), &ctx);
		assert!(lines.iter().all(|line| display_width(line) <= 120));
	}
	#[test]
	fn analyzed_tree_converges_folds_installed_nodes_and_respects_limits() {
		assert!(MAX_DEPTH <= 8);
		assert!(MAX_NODES <= 64);
		let Ok(cache) = rust_apt::new_cache!() else {
			return;
		};
		for name in ["bash", "apt", "coreutils"] {
			let Some(pkg) = cache.get(name) else {
				continue;
			};
			let version = pkg.candidate().or_else(|| pkg.installed());
			let (root, stats) = analyze_dependency(&pkg, version);
			assert!(stats.total <= MAX_NODES, "{name}: {} nodes", stats.total);
			assert!(
				stats.max_depth <= MAX_DEPTH,
				"{name}: depth {}",
				stats.max_depth
			);
			fn count(node: &DependencyNode) -> usize {
				1 + node.children.iter().map(count).sum::<usize>()
			}
			let mut tags = Vec::new();
			fn collect(node: &DependencyNode, tags: &mut Vec<String>) {
				if let Some(tag) = &node.tag {
					tags.push(tag.clone());
				}
				for child in &node.children {
					collect(child, tags);
				}
			}
			collect(&root, &mut tags);
			assert!(count(&root) <= MAX_NODES);
			assert!(root.children.len() <= MAX_NODES);
			// Real system packages contain installed dependencies, which must
			// be folded or repeated; the tree must not explode into hundreds of
			// nodes.
			assert!(!tags.is_empty(), "{name}: expected folded/tagged nodes");
		}
	}
}
