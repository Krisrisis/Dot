use anyhow::{Result, bail};
use rust_apt::Cache;
use rust_apt::util::show_broken_pkg;

use crate::cmd::Operation;
use crate::config::{Config, keys};
use crate::deb::DebFile;
use crate::download::Downloader;
use crate::libdot::cache_with_policy;
use crate::steps::StepTracker;
use crate::{debug, glob, info, t};

/// Sort command line pkgs and download http pkgs
///
/// Return the first Vec is packages to lookup in the cache, the 2nd is DebFiles
pub async fn split_local(config: &Config) -> Result<(Vec<String>, Vec<DebFile>)> {
	let mut http_pkgs = vec![];
	let mut deb_files = vec![];
	let mut cache_pkgs = vec![];

	for pkg in config.pkg_names()? {
		if pkg.starts_with("http") {
			http_pkgs.push(pkg);
			continue;
		}

		// Treat it as pkg name if it isn't .deb
		if !pkg.ends_with(".deb") {
			cache_pkgs.push(pkg);
			continue;
		}

		// All else are local
		deb_files.push(DebFile::new(pkg).await?);
	}

	if !http_pkgs.is_empty() {
		let mut downloader = Downloader::new(config)?;
		for pkg in http_pkgs {
			downloader.add_from_cmdline(&pkg)?;
		}

		for uri in downloader.run(config, true).await? {
			if config.verbose() {
				let line = t!("install-downloaded", "path" => format!("{:?}", uri.archive));
				let width = crate::render::capability::stdout_columns();
				for fitted in crate::render::text::fit_lines(&line, width) {
					println!("{fitted}");
				}
			}
			deb_files.push(DebFile::new(uri.archive.to_string_lossy().into()).await?);
		}
	}
	Ok((cache_pkgs, deb_files))
}

pub async fn mark_cli_pkgs(
	config: &mut Config,
	operation: Operation,
	refreshed_cache: Option<Cache>,
	tracker: &mut StepTracker,
) -> Result<()> {
	let (cache_pkgs, deb_files) = split_local(config).await?;
	let cache = if deb_files.is_empty() {
		match refreshed_cache {
			Some(cache) => cache,
			None => cache_with_policy(&[])?,
		}
	} else {
		let deb_paths: Vec<&str> = deb_files.iter().map(|deb| deb.path.as_str()).collect();
		cache_with_policy(&deb_paths)?
	};

	let mut selection = glob::pkgs_with_modifiers(cache_pkgs, config, &cache)?;

	// Fetch the correct local .deb and version from the cache
	for deb in deb_files {
		let Some(pkg) = cache.get(deb.name()) else {
			continue;
		};

		info!(
			"{}",
			t!(
				"pkg-select",
				"selected" => pkg.name(),
				"requested" => &deb.path
			)
		);

		let Some(ver) = pkg.get_version(deb.version()) else {
			bail!(
				"{}",
				t!(
					"pkg-version-missing",
					"version" => deb.version(),
					"package" => pkg.name()
				)
			)
		};
		selection.add(pkg, Some(ver), None);
	}

	selection.mark(
		&cache,
		operation,
		config.get_bool("purge", false),
		config.apt.bool("APT::Get::Only-Upgrade", false),
	)?;

	if let Err(err) = cache.resolve(config.get_no_bool(keys::FIX_BROKEN, true)) {
		debug!("Broken Count: {}", cache.depcache().broken_count());
		for pkg in cache.iter() {
			if let Some(broken) = show_broken_pkg(&cache, &pkg, false) {
				crate::cmd::print_broken_package(&broken);
			};
		}
		bail!(err);
	}

	crate::summary::commit_with_tracker(cache, config, tracker).await
}

pub async fn fix_broken(
	config: &mut Config,
	refreshed_cache: Option<Cache>,
	tracker: &mut StepTracker,
) -> Result<()> {
	let cache = match refreshed_cache {
		Some(cache) => cache,
		None => cache_with_policy(&[])?,
	};
	if !cache.fix_broken() {
		bail!("{}", t!("pkg-fix-broken"))
	}

	crate::summary::commit_with_tracker(cache, config, tracker).await
}
