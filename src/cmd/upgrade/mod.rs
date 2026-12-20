mod held;
mod hooks;

use std::collections::HashSet;

use anyhow::{Result, bail};
pub use hooks::{apt_hook_with_pkgs, run_scripts};
use rust_apt::Cache;
use rust_apt::cache::Upgrade;

use crate::config::{Config, color, keys};
use crate::libdot::{PackageKey, cache_with_policy, package_key};
use crate::steps::StepTracker;
use crate::{debug, glob, info, t};

/// Executes an upgrade transaction after applying the selected APT upgrade
/// mode to a fresh cache.
pub async fn upgrade(
	config: &Config,
	upgrade_type: Upgrade,
	refreshed_cache: Option<Cache>,
	tracker: &mut StepTracker,
) -> Result<()> {
	// Reuse the post-update cache when the caller already ran `dot update`
	// early in this invocation (the default for `upgrade`).
	let cache = match refreshed_cache {
		Some(cache) => cache,
		None => cache_with_policy(&[])?,
	};
	let held_snapshots = held::snapshots(&cache);
	let protected = protect_excluded_packages(&cache, config)?;

	debug!("Running Upgrade: {upgrade_type:?}");
	if let Err(err) = cache.upgrade(upgrade_type) {
		if !protected.is_empty() {
			bail!(
				"{}",
				t!("upgrade-exclude-unsafe", "error" => err.to_string())
			);
		}
		bail!(err);
	}

	crate::summary::commit_with_display_rows(
		cache,
		config,
		&protected,
		crate::summary::NothingMessage::UpToDate,
		|changed| held::transitions(held_snapshots, changed, &protected),
		tracker,
	)
	.await
}

fn protect_excluded_packages(cache: &Cache, config: &Config) -> Result<HashSet<PackageKey>> {
	let Some(excludes) = config
		.get_vec(keys::EXCLUDE)
		.filter(|items| !items.is_empty())
	else {
		return Ok(HashSet::new());
	};

	let mut protected = HashSet::new();
	let packages = glob::pkgs_matching_name_patterns(excludes, cache)?;

	for pkg in packages {
		let reason = if pkg.is_upgradable() {
			Some(t!("upgrade-reason-upgrade"))
		} else if pkg.is_auto_removable() {
			Some(t!("upgrade-reason-auto-remove"))
		} else {
			None
		};

		let Some(reason) = reason else {
			continue;
		};

		info!(
			"{}",
			t!(
				"upgrade-protect",
				"package" => color::primary!(pkg.fullname(true)),
				"reason" => reason
			)
		);
		cache.resolver().protect(&pkg);
		pkg.mark_keep();
		protected.insert(package_key(&pkg));
	}

	Ok(protected)
}
