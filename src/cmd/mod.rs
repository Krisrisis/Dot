macro_rules! define_modules {
	($($module:ident),*) => {
		$(
			mod $module;
			pub use $module::$module;
		)*
	};
}

define_modules!(
	show, policy, update, upgrade, history, fetch, clean, list, tree, backend
);

mod do_actions;
pub use do_actions::do_actions;
pub(crate) use tree::transaction_dependency_lines;
pub(crate) use update::{report_upgradable, run_update};

fn broken_package_lines(broken: &str, width: usize) -> Vec<String> {
	crate::render::text::fit_lines(broken, width)
		.into_iter()
		.map(|line| color::color!(Theme::Error, line))
		.collect()
}

/// Prints a solver "broken package" block in the Error theme, fitted to the
/// current stderr width (multi-line indentation is preserved per line).
pub(crate) fn print_broken_package(broken: &str) {
	let width = crate::render::capability::stderr_columns();
	for line in broken_package_lines(broken, width) {
		eprintln!("{line}");
	}
}

pub mod install;
mod setup;
pub mod traits;

use std::collections::HashSet;

use anyhow::Result;
pub use history::HistoryEntry;
pub(crate) use history::prepare_history_store;
use indexmap::IndexMap;
pub use install::{fix_broken, mark_cli_pkgs};
use rust_apt::records::RecordField;
use rust_apt::{DepType, PackageFile, Version, VersionFile};
pub(crate) use setup::CommandSetup;
use show::format_local;
use traits::ShowFormat;
pub use upgrade::{apt_hook_with_pkgs, run_scripts};

use crate::cli::commands::Moo;
use crate::config::{Config, Theme, color, keys};
pub use crate::libdot::Operation;
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::frame::BoxFrame;
use crate::render::steps::{StepIcon, big_heading, title_with_icon};
use crate::render::text::Align;
use crate::render::tree::{TreeNode, render_tree_width};
use crate::util::URL;
use crate::{t, table};

const DEP_ITER: &[DepType] = {
	&[
		DepType::Depends,
		DepType::PreDepends,
		DepType::Suggests,
		DepType::Recommends,
		DepType::Conflicts,
		DepType::Replaces,
		DepType::Obsoletes,
		DepType::DpkgBreaks,
		DepType::Enhances,
	]
};

const RECORDS: [&str; 13] = [
	RecordField::Package,
	RecordField::Version,
	RecordField::Architecture,
	RecordField::Priority,
	RecordField::Essential,
	RecordField::Section,
	RecordField::Source,
	RecordField::InstalledSize,
	RecordField::Size,
	RecordField::Maintainer,
	RecordField::OriginalMaintainer,
	RecordField::Homepage,
	RecordField::SHA256,
];

fn show_label(key: &str) -> String {
	match key {
		RecordField::Package => t!("show-package"),
		RecordField::Version => t!("show-version"),
		RecordField::Architecture => t!("show-architecture"),
		RecordField::Priority => t!("show-priority"),
		RecordField::Essential => t!("show-essential"),
		RecordField::Section => t!("show-section"),
		RecordField::Source => t!("show-source"),
		RecordField::InstalledSize => t!("show-installed-size"),
		RecordField::Size => t!("show-size"),
		RecordField::Maintainer => t!("show-maintainer"),
		RecordField::OriginalMaintainer => t!("show-original-maintainer"),
		RecordField::Homepage => t!("show-homepage"),
		RecordField::SHA256 => t!("show-sha256"),
		"Archive" => t!("show-archive"),
		"Origin" => t!("show-origin"),
		"Codename" => t!("show-codename"),
		"Component" => t!("show-component"),
		"Provides" => t!("show-provides"),
		"Description" => t!("show-description"),
		"Attributes" => t!("show-attributes"),
		"APT-Sources" => t!("show-apt-sources"),
		"Depends" => t!("show-depends"),
		"PreDepends" => t!("show-pre-depends"),
		"Suggests" => t!("show-suggests"),
		"Recommends" => t!("show-recommends"),
		"Conflicts" => t!("show-conflicts"),
		"Replaces" => t!("show-replaces"),
		"Obsoletes" => t!("show-obsoletes"),
		"Breaks" | "DpkgBreaks" => t!("show-breaks"),
		"Enhances" => t!("show-enhances"),
		_ => key.to_string(),
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShowDependency {
	pub label: String,
	pub children: Vec<String>,
}

/// Renders one `show` document: a key-value frame followed by the existing
/// structured dependency list as a tree (no dependency graph analysis).
pub(crate) fn render_show_document(
	package: &str,
	fields: &[(String, String)],
	dependencies: &[ShowDependency],
	ctx: &RenderContext,
) -> Vec<String> {
	let title = title_with_icon(Some(StepIcon::Package), package, ctx.glyphs);
	let mut lines = BoxFrame::key_values(title, fields, ctx.width, ctx.glyphs).render();
	if !dependencies.is_empty() {
		lines.extend(big_heading(
			Some(StepIcon::Tree),
			&t!("show-dependencies"),
			ctx.width,
			ctx.glyphs,
		));
		let roots = dependencies
			.iter()
			.map(|dependency| {
				TreeNode::new(dependency.label.clone())
					.with_children(dependency.children.iter().map(TreeNode::new).collect())
			})
			.collect::<Vec<_>>();
		lines.extend(render_tree_width(&roots, ctx.width, ctx.glyphs));
	}
	lines
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListRow {
	pub package: String,
	pub version: String,
	pub source: String,
	pub status: String,
	pub note: Option<String>,
}

/// Renders the `list`/`search` package table using the shared table widget.
pub(crate) fn render_list_document(
	rows: &[ListRow],
	config: &Config,
	ctx: &RenderContext,
) -> Vec<String> {
	let description = config.get_bool("description", false);
	let summary = config.get_bool("summary", false);
	let mut headers = vec![
		t!("table-package"),
		t!("table-version"),
		t!("table-source"),
		t!("table-status"),
	];
	if description {
		headers.push(t!("show-description"));
	} else if summary {
		headers.push(t!("list-summary"));
	}
	let alignments = vec![Align::Left; headers.len()];
	let mut lines = big_heading(
		Some(StepIcon::Package),
		&t!("list-title"),
		ctx.width,
		ctx.glyphs,
	);
	let mut table = table::get_table_with(&headers, &alignments, ctx.glyphs, ctx.width);
	for row in rows {
		let mut cells = vec![
			row.package.clone(),
			row.version.clone(),
			row.source.clone(),
			row.status.clone(),
		];
		if description || summary {
			cells.push(row.note.clone().unwrap_or_default());
		}
		table.add_row(cells);
	}
	lines.extend(table.render());
	lines
}

pub(crate) struct ShowVersion<'a> {
	ver: Version<'a>,
	file: Option<VersionFile<'a>>,
	records: IndexMap<&'static str, String>,
}

impl<'a> ShowVersion<'a> {
	pub fn new(ver: Version<'a>) -> Self { Self::from_file(ver, None) }

	pub fn from_file(ver: Version<'a>, file: Option<VersionFile<'a>>) -> Self {
		let records = IndexMap::from_iter(RECORDS.iter().copied().map(|key| {
			let value = match &file {
				Some(file) => file.lookup().get_field(key.to_string()),
				None => ver.get_record(key),
			};
			(key, value.unwrap_or_else(|| t!("unknown")))
		}));
		Self { ver, file, records }
	}

	fn package_file(&self) -> Option<PackageFile<'a>> {
		self.file
			.as_ref()
			.map(VersionFile::package_file)
			.or_else(|| self.ver.package_files().next())
	}

	pub fn map(&self) -> IndexMap<&str, String> {
		let mut map = IndexMap::new();

		for (key, value) in &self.records {
			map.insert(*key, value.to_string());
		}

		// Package File Section
		if let Some(pkg_file) = self.package_file() {
			for (key, option) in [
				("Archive", pkg_file.archive()),
				("Origin", pkg_file.origin()),
				("Codename", pkg_file.codename()),
				("Component", pkg_file.component()),
			] {
				if let Some(value) = option {
					map.insert(key, value.to_string());
				}
			}
		}

		map.insert("Provides", self.ver.provides().collect::<Vec<_>>().format());
		let description = match &self.file {
			Some(file) => file.lookup().get_field("Description".into()),
			None => self.ver.description(),
		};
		if let Some(desc) = description {
			map.insert("Description", desc);
		}

		let pkg = self.ver.parent();
		let mut attrs = vec![];
		if let Some(installed) = pkg.installed() {
			attrs.push(t!("show-attr-installed"));

			// Version isn't downloadable, consider it locally installed
			if !self.ver.is_downloadable() {
				attrs.push(t!("show-attr-local"));
			}

			if pkg.is_auto_removable() {
				attrs.push(t!("show-attr-auto-removable"));
			}

			if pkg.is_auto_installed() {
				attrs.push(t!("show-attr-automatic"));
			}

			if let Some(candidate) = pkg.candidate() {
				// Version is installed, check if it's upgradable
				if self.ver == installed && self.ver < candidate {
					attrs.push(t!(
						"show-attr-upgradable-to",
						"version" => color::ver!(candidate.version()),
					));
				}

				// This Version isn't installed, see if it's the candidate
				if self.ver == candidate && self.ver > installed {
					attrs.push(t!(
						"show-attr-upgradable-from",
						"version" => color::ver!(installed.version()),
					));
				}
			}
		}

		map.insert("Attributes", format!("[{}]", attrs.join(", ")));

		map
	}

	pub fn pretty_map(&self, config: &Config) -> IndexMap<&str, String> {
		let mut map = self.map();
		// Installed-Size records are KiB; Size records are bytes.
		for (field, multiplier) in [(RecordField::InstalledSize, 1024), (RecordField::Size, 1)] {
			if let Some(size) = self.records[field]
				.parse::<u64>()
				.ok()
				.and_then(|size| size.checked_mul(multiplier))
			{
				map.insert(field, config.unit_str(size));
			}
		}

		for kind in DEP_ITER {
			if let Some(deps) = self.ver.get_depends(kind) {
				map.insert(kind.as_ref(), deps.format());
			}
		}

		// Package File Section
		if let Some(pkg_file) = self.package_file() {
			map.insert(
				"Origin",
				pkg_file
					.origin()
					.map(str::to_string)
					.unwrap_or_else(|| t!("unknown")),
			);

			// Check if source is local, pacstall or from a repo
			let mut source = String::new();
			if self.file.is_some() {
				if let Some(path) = pkg_file.filename() {
					map.insert("APT-Sources", path.to_string());
				}
			} else if let Some(archive) = pkg_file.archive() {
				if archive == "now" {
					source += &format_local(self.ver.parent().name());
				} else {
					if let Some(uri) = self.ver.uris().next() {
						source += URL.find(&uri).map_or(uri.as_str(), |url| url.as_str());
					}
					source += &pkg_file.format();
				}
				map.insert("APT-Sources", source);
			}
		}
		map
	}

	fn dependency_fields(&self) -> Vec<ShowDependency> {
		let mut roots = Vec::new();
		for kind in DEP_ITER {
			let Some(deps) = self.ver.get_depends(kind) else {
				continue;
			};
			let mut children = Vec::new();
			let mut seen = HashSet::new();
			for dep in deps {
				let target = dep.first().target_package().name().to_string();
				if !seen.insert(target) {
					continue;
				}
				let label = if dep.is_or() {
					dep.iter()
						.map(|base| base.format())
						.collect::<Vec<_>>()
						.join(" | ")
				} else {
					dep.first().format()
				};
				children.push(label);
			}
			if !children.is_empty() {
				roots.push(ShowDependency {
					label: show_label(kind.as_ref()),
					children,
				});
			}
		}
		roots
	}

	pub fn show(&self, config: &Config) -> Result<()> {
		if config.get_bool(keys::MACHINE, false) {
			println!("{}", self.to_json()?);
			return Ok(());
		}

		let ctx = plain_stdout_context(config.color_mode(), false);
		let package = self.ver.parent().fullname(true).to_string();
		let dep_keys = DEP_ITER
			.iter()
			.map(|kind| kind.as_ref())
			.collect::<HashSet<_>>();
		let fields = self
			.pretty_map(config)
			.into_iter()
			.filter(|(key, _)| !dep_keys.contains(key))
			.map(|(key, value)| (show_label(key), value))
			.collect::<Vec<_>>();
		let dependencies = self.dependency_fields();
		for line in render_show_document(&package, &fields, &dependencies, &ctx) {
			println!("{line}");
		}
		Ok(())
	}

	pub(crate) fn list_row(&self, config: &Config) -> ListRow {
		let package = color::primary!(self.ver.parent().fullname(true)).to_string();
		let version = color::secondary!(self.ver.version()).to_string();
		let source = self
			.package_file()
			.map(|pkg_file| pkg_file.format().trim().to_string())
			.filter(|source| !source.is_empty())
			.unwrap_or_else(|| "-".to_string());
		let status = self
			.map()
			.get("Attributes")
			.cloned()
			.unwrap_or_else(|| "-".to_string());
		let note = if config.get_bool("description", false) {
			Some(
				self.ver
					.description()
					.unwrap_or_else(|| t!("show-no-description"))
					.to_string(),
			)
		} else if config.get_bool("summary", false) {
			Some(
				self.ver
					.summary()
					.unwrap_or_else(|| t!("show-no-summary"))
					.to_string(),
			)
		} else {
			None
		};
		ListRow {
			package,
			version,
			source,
			status,
			note,
		}
	}

	/// Prints machine-readable JSON for one version; human list output is a
	/// shared table rendered by `list` after collecting all rows.
	pub fn list(&self, config: &Config) -> Result<()> {
		if config.get_bool(keys::MACHINE, false) {
			println!("{}", self.to_json()?);
			return Ok(());
		}
		let ctx = plain_stdout_context(config.color_mode(), false);
		for line in render_list_document(&[self.list_row(config)], config, &ctx) {
			println!("{line}");
		}
		Ok(())
	}

	pub fn to_json(&self) -> Result<String> {
		if self.file.is_none() {
			return Ok(serde_json::to_string_pretty(&self.ver)?);
		}
		let mut data = serde_json::to_value(&self.ver)?;
		if let (Some(file), Some(values)) = (&self.file, data.as_object_mut()) {
			for field in RECORDS {
				if let Some(value) = file.lookup().get_field(field.to_string()) {
					values.insert(field.to_string(), value.into());
				} else {
					values.remove(field);
				}
			}
		}
		Ok(serde_json::to_string_pretty(&data)?)
	}
}

const CAT: &str = r#"
   /\_/\    (`\
  (='.'=).--.) )
  (")_(")----\/"#;

pub fn moo(moo: &Moo) -> Result<()> {
	if moo.help {
		println!("I beg, pls moo");
		return Ok(());
	}
	println!("{CAT}");

	println!("\"...I can't moo for I'm a cat...\"");

	if moo.update {
		println!("\"...What did you expect update to do?...\"");
	} else if moo.no_update {
		println!("\"...What did you expect no-update to do?...\"");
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

	fn sample_show_fields() -> Vec<(String, String)> {
		vec![
			("Package".to_string(), "bash".to_string()),
			("Version".to_string(), "5.3-2ubuntu1".to_string()),
			("Architecture".to_string(), "amd64".to_string()),
			("Installed-Size".to_string(), "2 MB".to_string()),
			(
				"Maintainer".to_string(),
				"Ubuntu Developers <ubuntu-devel-discuss@lists.ubuntu.com>".to_string(),
			),
			("Attributes".to_string(), "[Installed, Local]".to_string()),
			(
				"Description".to_string(),
				"GNU Bourne Again SHell\nBash is an sh-compatible command language interpreter."
					.to_string(),
			),
		]
	}

	fn sample_show_dependencies() -> Vec<ShowDependency> {
		vec![
			ShowDependency {
				label: "Depends".to_string(),
				children: vec![
					"base-files (>= 2.1.12)".to_string(),
					"debianutils (>= 5.6-0.1)".to_string(),
				],
			},
			ShowDependency {
				label: "PreDepends".to_string(),
				children: vec![
					"libc6 (>= 2.38)".to_string(),
					"libtinfo6 (>= 6)".to_string(),
				],
			},
		]
	}

	#[test]
	fn show_document_snapshots_key_values_and_dependency_tree() {
		let fields = sample_show_fields();
		let deps = sample_show_dependencies();
		let unicode = render_show_document("bash", &fields, &deps, &context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		for expected in [
			"Package:",
			"Description:",
			"Dependencies",
			"Depends",
			"├──",
			"└──",
			"2 MB",
		] {
			assert!(rendered.contains(expected), "missing {expected}");
		}
		assert_snapshot("show/show_80_unicode.txt", &rendered);

		let ascii = render_show_document("bash", &fields, &deps, &context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+-"));
		assert!(rendered.contains("|--"));
		assert!(rendered.contains("`--"));
		assert_snapshot("show/show_ascii_40.txt", &rendered);
	}

	#[test]
	fn show_document_without_dependencies_has_only_key_value_frame() {
		let lines = render_show_document(
			"demo",
			&[("Package".to_string(), "demo".to_string())],
			&[],
			&context(true, 60),
		);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("demo"));
		assert!(!rendered.contains("Dependencies"));
	}

	fn sample_list_rows() -> Vec<ListRow> {
		vec![
			ListRow {
				package: "bash".to_string(),
				version: "5.3-2ubuntu1".to_string(),
				source: "[now]".to_string(),
				status: "[Installed, Local]".to_string(),
				note: Some("GNU Bourne Again SHell".to_string()),
			},
			ListRow {
				package: "中文包名称很长".to_string(),
				version: "1.0".to_string(),
				source: "[resolute main]".to_string(),
				status: "[Candidate]".to_string(),
				note: Some("用于测试显示宽度的包".to_string()),
			},
		]
	}

	#[test]
	fn list_document_snapshots_table_unicode_ascii_and_description_column() {
		let rows = sample_list_rows();
		let config = Config::default();
		let unicode = render_list_document(&rows, &config, &context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", unicode.join("\n"));
		for expected in [
			"Package",
			"Version",
			"Source",
			"Status",
			"中文包名称很长",
			"[Installed, Local]",
		] {
			assert!(rendered.contains(expected), "missing {expected}");
		}
		assert!(!rendered.contains("Description"));
		assert_snapshot("list/list_80_unicode.txt", &rendered);

		let ascii = render_list_document(&rows, &config, &context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+--"));
		assert_snapshot("list/list_ascii_40.txt", &rendered);

		let mut with_description = Config::default();
		with_description.set_bool("description", true);
		let lines = render_list_document(&rows, &with_description, &context(true, 140));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("Description"));
		assert!(rendered.contains("GNU Bourne Again SHell"));
	}

	#[test]
	fn list_and_show_renderers_preserve_ansi_cell_width() {
		let rows = vec![ListRow {
			package: "\x1b[32mbash\x1b[0m".to_string(),
			version: "5.3".to_string(),
			source: "[now]".to_string(),
			status: "[Installed]".to_string(),
			note: None,
		}];
		let lines = render_list_document(&rows, &Config::default(), &context(true, 60));
		assert!(lines.iter().all(|line| display_width(line) <= 60));
		assert!(
			lines
				.iter()
				.any(|line| line.contains("\x1b[32mbash\x1b[0m"))
		);
	}

	#[test]
	fn show_and_list_renderers_handle_extreme_widths_and_long_text() {
		let fields = vec![
			("Package".to_string(), "pkg-name-中文-".repeat(20)),
			("Description".to_string(), "long description ".repeat(30)),
		];
		let deps = vec![ShowDependency {
			label: "Depends".to_string(),
			children: vec!["very-long-dependency-name (>= 12345678901234567890)".to_string()],
		}];
		let rows = vec![ListRow {
			package: "pkg-name-中文-".repeat(20),
			version: "1.0".repeat(30),
			source: "[now]".to_string(),
			status: "[Installed]".to_string(),
			note: Some("long description ".repeat(20)),
		}];
		let config = Config::default();
		for width in [1, 2, 5, 6, 10, 20, 39, 40, 80, 120] {
			let ctx = context(true, width);
			let show = render_show_document("pkg", &fields, &deps, &ctx);
			let list = render_list_document(&rows, &config, &ctx);
			assert!(!show.is_empty() && !list.is_empty());
			if width >= 20 {
				assert!(show.iter().all(|line| display_width(line) <= ctx.width));
				assert!(list.iter().all(|line| display_width(line) <= ctx.width));
			}
		}
		for width in [121, 200, 500] {
			let mut ctx = context(true, width);
			ctx.width = width;
			let show = render_show_document("pkg", &fields, &deps, &ctx);
			let list = render_list_document(&rows, &config, &ctx);
			assert!(show.iter().all(|line| display_width(line) <= width));
			assert!(list.iter().all(|line| display_width(line) <= width));
		}
	}

	#[test]
	fn broken_package_lines_use_error_theme_and_fit_width() {
		use crate::config::color::{Color, ThemePalette, setup_color};
		setup_color(Color::new(Switch::Always, ThemePalette::default()));
		let lines = broken_package_lines(" pkg :\n  Depends: missing-dependency (>= 1.0)", 18);
		setup_color(Color::default());
		assert!(lines.iter().all(|line| line.contains("\x1b[")));
		assert!(lines.iter().all(|line| display_width(line) <= 18));
		assert!(lines[0].contains("pkg"));
	}
}
