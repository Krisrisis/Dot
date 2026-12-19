use anyhow::Result;
use rust_apt::new_cache;

use crate::cmd::{ListRow, ShowVersion, render_list_document};
use crate::config::{Config, color, keys};
use crate::render::capability::plain_stdout_context;
use crate::{glob, t};

/// List or search packages selected from the cache.
pub fn list(config: &Config) -> Result<()> {
	let cache = new_cache!()?;
	let mut missing = Vec::new();
	let packages = if config.command == "search" {
		glob::regex_pkgs(config, &cache)?
	} else {
		match config.pkg_names() {
			Ok(names) => {
				let selection = glob::pkgs_with_modifiers(names, config, &cache)?;
				let (packages, selection_missing) = selection.into_packages_and_missing();
				missing = selection_missing;
				packages
			},
			Err(_) => glob::sorted_pkgs(config, &cache),
		}
	};

	// We at least have one package so we can begin listing.
	let machine = config.get_bool(keys::MACHINE, false);
	let all_versions = config.get_bool("all_versions", false);
	let mut rows = Vec::new();
	for pkg in packages {
		if all_versions && pkg.has_versions() {
			for version in pkg.versions() {
				let show = ShowVersion::new(version);
				if machine {
					show.list(config)?;
				} else {
					rows.push(show.list_row(config));
				}
			}
			continue;
		}

		// Get the candidate if we're only going to show one version.
		// Fall back to the first version in the list if there isn't a
		// candidate.
		if let Some(version) = pkg.candidate().or(pkg.versions().next()) {
			let show = ShowVersion::new(version);
			if machine {
				show.list(config)?;
			} else {
				rows.push(show.list_row(config));
			}
			continue;
		}

		// There are no versions so it must be a virtual package
		let provides = pkg
			.provides()
			.map(|p| p.package().fullname(true))
			.collect::<Vec<_>>()
			.join(", ");

		if machine {
			println!(
				"{} ({}) [{provides}]",
				color::primary!(pkg.fullname(true)),
				t!("list-virtual")
			);
		} else {
			rows.push(ListRow {
				package: color::primary!(pkg.fullname(true)).to_string(),
				version: "-".to_string(),
				source: "-".to_string(),
				status: format!("[{}] [{provides}]", t!("list-virtual")),
				note: if config.get_bool("description", false) {
					Some(t!("show-no-description"))
				} else if config.get_bool("summary", false) {
					Some(t!("show-no-summary"))
				} else {
					None
				},
			});
		}
	}

	if !machine && !rows.is_empty() {
		let ctx = plain_stdout_context(config.color_mode(), false);
		for line in render_list_document(&rows, config, &ctx) {
			println!("{line}");
		}
	}

	glob::log_missing_notices(&missing);
	Ok(())
}
