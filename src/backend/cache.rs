//! Merged read-only package state/cache view (0.20.2).
//!
//! Combines the dpkg status database, `/var/lib/apt/extended_states` and
//! every parsed `Packages` index into one candidate-version view. It is
//! intentionally independent of frontend rendering and never writes state:
//! dpkg remains the owner of the status database, while libapt continues to
//! serve transactions and policy queries until the native resolver lands.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use indexmap::IndexMap;

use super::packages::{self, ParsedIndex};
use super::state::{self, ExtendedState, InstalledPackage};
use super::version::DebianVersion;

/// Which source contributed a cached version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionSource {
	DpkgStatus,
	PackagesIndex,
}

/// One version of a package in the merged view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedVersion {
	pub version: DebianVersion,
	pub architecture: String,
	pub installed: bool,
	pub available: bool,
	pub source: VersionSource,
	pub fields: IndexMap<String, String>,
}

/// Merged record for one `package:architecture` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageEntry {
	pub package: String,
	pub architecture: String,
	pub installed: Option<DebianVersion>,
	pub candidate: Option<DebianVersion>,
	pub auto_installed: bool,
	pub versions: Vec<CachedVersion>,
}

impl PackageEntry {
	fn new(package: String, architecture: String) -> Self {
		Self {
			package,
			architecture,
			installed: None,
			candidate: None,
			auto_installed: false,
			versions: Vec::new(),
		}
	}

	fn upsert(&mut self, version: CachedVersion) {
		if let Some(existing) = self
			.versions
			.iter_mut()
			.find(|item| {
				item.version == version.version && item.architecture == version.architecture
			}) {
			existing.installed |= version.installed;
			existing.available |= version.available;
			if version.available {
				existing.source = VersionSource::PackagesIndex;
				existing.fields = version.fields;
			}
			return;
		}
		self.versions.push(version);
	}
}

/// Merged status/extended_states/Packages view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateCache {
	/// Keyed by `package:architecture`.
	pub entries: IndexMap<String, PackageEntry>,
	pub status_records: usize,
	pub index_files: usize,
	pub index_records: usize,
}

/// Result of loading a cache from disk; unreadable auxiliary files are
/// reported without discarding the rest of the view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheLoad {
	pub cache: StateCache,
	pub errors: Vec<String>,
}

/// Query projection used to compare the merged cache with libapt for read-only
/// commands (`show`, `policy`, `tree` base metadata).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageView {
	pub package: String,
	pub architecture: String,
	pub installed: Option<String>,
	pub candidate: Option<String>,
	pub auto_installed: bool,
}

impl PackageView {
	pub fn from_entry(entry: &PackageEntry) -> Self {
		Self {
			package: entry.package.clone(),
			architecture: entry.architecture.clone(),
			installed: entry.installed.as_ref().map(|v| v.as_str().to_string()),
			candidate: entry.candidate.as_ref().map(|v| v.as_str().to_string()),
			auto_installed: entry.auto_installed,
		}
	}
}

/// Equivalence result for a batch of read-only query projections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryEquivalence {
	pub checked: usize,
	pub agree: usize,
	pub differences: Vec<String>,
}

/// Compares libapt-derived package views against the merged cache. Differences
/// are recorded and the caller keeps libapt as the query source.
pub fn compare_query_views(
	expected: &[PackageView],
	cache: &StateCache,
	out: &mut QueryEquivalence,
) {
	for view in expected {
		out.checked += 1;
		let actual = cache
			.get_arch(&view.package, &view.architecture)
			.or_else(|| cache.get(&view.package))
			.map(|entry| {
				let mut actual = PackageView::from_entry(entry);
				// APT reports arch:all packages under the native architecture;
				// dpkg status/index records use `all`.
				if actual.architecture == "all" {
					actual.architecture = view.architecture.clone();
				}
				actual
			});
		match actual {
			Some(actual) if actual == *view => out.agree += 1,
			Some(actual) => out.differences.push(format!(
				"{}:{}: libapt installed={:?} candidate={:?} auto={} vs cache installed={:?} candidate={:?} auto={} arch={}",
				view.package,
				view.architecture,
				view.installed,
				view.candidate,
				view.auto_installed,
				actual.installed,
				actual.candidate,
				actual.auto_installed,
				actual.architecture
			)),
			None => out.differences.push(format!(
				"{}:{}: missing from merged cache",
				view.package, view.architecture
			)),
		}
	}
}

impl StateCache {
	pub fn key(package: &str, architecture: &str) -> String {
		format!("{package}:{architecture}")
	}

	pub fn get(&self, name: &str) -> Option<&PackageEntry> {
		if let Some(entry) = self.entries.get(name) {
			return Some(entry);
		}
		self.entries.values().find(|entry| entry.package == name)
	}

	pub fn get_arch(&self, package: &str, architecture: &str) -> Option<&PackageEntry> {
		self.entries.get(&Self::key(package, architecture))
	}

	pub fn len(&self) -> usize { self.entries.len() }

	pub fn unique_packages(&self) -> usize {
		self.entries
			.values()
			.map(|entry| entry.package.as_str())
			.collect::<HashSet<_>>()
			.len()
	}

	pub fn installed_count(&self) -> usize {
		self.entries
			.values()
			.filter(|entry| entry.installed.is_some())
			.count()
	}

	pub fn auto_installed_count(&self) -> usize {
		self.entries
			.values()
			.filter(|entry| entry.auto_installed)
			.count()
	}

	pub fn candidate_count(&self) -> usize {
		self.entries
			.values()
			.filter(|entry| entry.candidate.is_some())
			.count()
	}

	pub fn version_count(&self) -> usize {
		self.entries
			.values()
			.map(|entry| entry.versions.len())
			.sum()
	}

	pub fn iter(&self) -> impl Iterator<Item = &PackageEntry> { self.entries.values() }
}

fn auto_installed_set(extended: &[ExtendedState]) -> HashSet<(String, String)> {
	extended
		.iter()
		.filter(|state| state.auto_installed)
		.map(|state| (state.package.clone(), state.architecture.clone()))
		.collect()
}

fn is_auto_installed(
	auto: &HashSet<(String, String)>,
	package: &str,
	architecture: &str,
) -> bool {
	if auto.contains(&(package.to_string(), architecture.to_string())) {
		return true;
	}
	// dpkg records `Architecture: amd64` in extended_states for some `all`
	// packages; accept a matching package marker when the entry is arch:all.
	architecture == "all" && auto.iter().any(|(name, _)| name == package)
}

/// Merges already-parsed inputs. `status` is the dpkg status database,
/// `extended` the auto-install markers and `indexes` every available Packages
/// index. Candidate selection takes the highest version across installed and
/// available versions; policy pins/priorities are deliberately left to libapt
/// until the native policy engine is implemented.
pub fn merge_cache(
	status: Vec<InstalledPackage>,
	extended: &[ExtendedState],
	indexes: Vec<ParsedIndex>,
) -> StateCache {
	let auto = auto_installed_set(extended);
	let mut cache = StateCache::default();

	for record in status {
		cache.status_records += 1;
		let key = StateCache::key(&record.package, &record.architecture);
		let entry = cache
			.entries
			.entry(key)
			.or_insert_with(|| PackageEntry::new(record.package.clone(), record.architecture.clone()));
		if is_auto_installed(&auto, &record.package, &record.architecture) {
			entry.auto_installed = true;
		}
		if record.is_installed() {
			entry.installed = Some(record.version.clone());
			entry.upsert(CachedVersion {
				version: record.version,
				architecture: record.architecture,
				installed: true,
				available: false,
				source: VersionSource::DpkgStatus,
				fields: record.fields,
			});
		}
	}

	for index in indexes {
		cache.index_files += 1;
		for record in index.packages {
			cache.index_records += 1;
			let key = StateCache::key(&record.package, &record.architecture);
			let entry = cache
				.entries
				.entry(key)
				.or_insert_with(|| PackageEntry::new(record.package.clone(), record.architecture.clone()));
			entry.upsert(CachedVersion {
				version: record.version,
				architecture: record.architecture,
				installed: false,
				available: true,
				source: VersionSource::PackagesIndex,
				fields: record.fields,
			});
		}
	}

	for entry in cache.entries.values_mut() {
		entry.versions.sort_by(|a, b| b.version.cmp(&a.version));
		entry.candidate = entry.versions.iter().map(|item| item.version.clone()).max();
	}
	cache
}

fn is_packages_index(name: &str) -> bool {
	let base = name
		.strip_suffix(".gz")
		.or_else(|| name.strip_suffix(".xz"))
		.or_else(|| name.strip_suffix(".zst"))
		.unwrap_or(name);
	base.ends_with("Packages")
}

/// Lists every `Packages` index (plain or compressed) in an APT lists dir.
pub fn collect_index_files(lists_dir: &Path) -> Vec<PathBuf> {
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

/// Loads the merged view from the filesystem. The status file is required;
/// a missing extended_states file is normal (no auto-install markers), and
/// unreadable index files are returned as non-fatal errors.
pub async fn load_cache(
	lists_dir: &Path,
	status_path: &Path,
	extended_path: Option<&Path>,
) -> Result<CacheLoad> {
	let status = state::read_status(status_path)
		.with_context(|| format!("failed to load status {}", status_path.display()))?;
	let mut load = CacheLoad::default();

	let extended = match extended_path {
		Some(path) if path.is_file() => match state::read_extended_states(path) {
			Ok(states) => states,
			Err(error) => {
				load.errors.push(format!("{error:#}"));
				Vec::new()
			},
		},
		_ => Vec::new(),
	};

	let mut indexes = Vec::new();
	for path in collect_index_files(lists_dir) {
		match packages::read_index(&path).await {
			Ok(index) => indexes.push(index),
			Err(error) => load.errors.push(format!("{error:#}")),
		}
	}

	load.cache = merge_cache(status, &extended, indexes);
	Ok(load)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn status_record(package: &str, version: &str, architecture: &str, installed: bool) -> InstalledPackage {
		InstalledPackage {
			package: package.to_string(),
			version: DebianVersion::parse(version).unwrap(),
			architecture: architecture.to_string(),
			status: if installed {
				"install ok installed".to_string()
			} else {
				"deinstall ok config-files".to_string()
			},
			fields: IndexMap::from([("Package".to_string(), package.to_string())]),
		}
	}

	fn index(packages: &[(&str, &str, &str, Option<&str>)]) -> ParsedIndex {
		ParsedIndex {
			packages: packages
				.iter()
				.map(|(package, version, architecture, filename)| super::packages::PackageRecord {
					package: (*package).to_string(),
					version: DebianVersion::parse(version).unwrap(),
					architecture: (*architecture).to_string(),
					filename: filename.map(str::to_string),
					size: None,
					sha256: None,
					depends: None,
					fields: IndexMap::from([("Package".to_string(), (*package).to_string())]),
				})
				.collect(),
			skipped: 0,
		}
	}

	#[test]
	fn merges_status_extended_states_and_indexes_into_candidate_view() {
		let status = vec![
			status_record("httpd", "2.4.58-1", "amd64", true),
			status_record("manual", "1.0", "amd64", true),
			status_record("removed", "0.9", "amd64", false),
		];
		let extended = vec![
			ExtendedState {
				package: "httpd".to_string(),
				architecture: "amd64".to_string(),
				auto_installed: true,
				fields: IndexMap::new(),
			},
			ExtendedState {
				package: "all-auto".to_string(),
				architecture: "amd64".to_string(),
				auto_installed: true,
				fields: IndexMap::new(),
			},
		];
		let indexes = vec![index(&[
			("httpd", "2.4.62-1", "amd64", Some("pool/main/h/httpd/httpd_2.4.62-1_amd64.deb")),
			("httpd", "2.4.58-1", "amd64", Some("pool/main/h/httpd/httpd_2.4.58-1_amd64.deb")),
			("manual", "1.0", "amd64", Some("pool/main/m/manual/manual_1.0_amd64.deb")),
			("newpkg", "3.0", "all", None),
		])];

		let cache = merge_cache(status, &extended, indexes);
		assert_eq!(cache.status_records, 3);
		assert_eq!(cache.index_files, 1);
		assert_eq!(cache.index_records, 4);
		assert_eq!(cache.unique_packages(), 4);
		assert_eq!(cache.installed_count(), 2);
		assert_eq!(cache.auto_installed_count(), 1);

		let httpd = cache.get_arch("httpd", "amd64").unwrap();
		assert_eq!(httpd.installed.as_ref().unwrap().as_str(), "2.4.58-1");
		assert_eq!(httpd.candidate.as_ref().unwrap().as_str(), "2.4.62-1");
		assert!(httpd.auto_installed);
		assert_eq!(httpd.versions.len(), 2);
		let current = httpd
			.versions
			.iter()
			.find(|version| version.version.as_str() == "2.4.58-1")
			.unwrap();
		assert!(current.installed && current.available);

		let manual = cache.get("manual").unwrap();
		assert_eq!(manual.candidate.as_ref().unwrap().as_str(), "1.0");
		assert!(!manual.auto_installed);

		let newpkg = cache.get("newpkg").unwrap();
		assert!(newpkg.installed.is_none());
		assert_eq!(newpkg.candidate.as_ref().unwrap().as_str(), "3.0");

		let removed = cache.get("removed").unwrap();
		assert!(removed.installed.is_none());
		assert!(removed.candidate.is_none());
	}

	#[test]
	fn candidate_falls_back_to_installed_version_without_index_entries() {
		let cache = merge_cache(
			vec![status_record("localpkg", "1:2.0-1", "all", true)],
			&[],
			Vec::new(),
		);
		let entry = cache.get("localpkg").unwrap();
		assert_eq!(entry.candidate.as_ref().unwrap().as_str(), "1:2.0-1");
		assert_eq!(entry.versions.len(), 1);
		assert_eq!(entry.versions[0].source, VersionSource::DpkgStatus);
	}

	#[test]
	fn query_view_comparison_reports_matches_and_differences() {
		let cache = merge_cache(
			vec![status_record("bash", "5.2-2", "amd64", true)],
			&[],
			vec![index(&[("bash", "5.2-3", "amd64", None), ("curl", "8.5", "amd64", None)])],
		);
		let expected = vec![
			PackageView {
				package: "bash".into(),
				architecture: "amd64".into(),
				installed: Some("5.2-2".into()),
				candidate: Some("5.2-3".into()),
				auto_installed: false,
			},
			PackageView {
				package: "curl".into(),
				architecture: "amd64".into(),
				installed: None,
				candidate: Some("8.4".into()),
				auto_installed: false,
			},
		];
		let mut equivalence = QueryEquivalence::default();
		compare_query_views(&expected, &cache, &mut equivalence);
		assert_eq!(equivalence.checked, 2);
		assert_eq!(equivalence.agree, 1);
		assert_eq!(equivalence.differences.len(), 1);
		assert!(equivalence.differences[0].contains("curl:amd64"));
	}

	#[tokio::test]
	async fn load_cache_reads_status_extended_states_and_compressed_index() {
		use async_compression::tokio::write::GzipEncoder;
		use tokio::io::AsyncWriteExt;

		let dir = std::env::temp_dir().join(format!("dot-backend-cache-{}", std::process::id()));
		tokio::fs::create_dir_all(&dir).await.unwrap();
		let lists = dir.join("lists");
		tokio::fs::create_dir_all(&lists).await.unwrap();
		let status = dir.join("status");
		tokio::fs::write(
			&status,
			"Package: bash\nStatus: install ok installed\nArchitecture: amd64\nVersion: 5.2-2\n\n",
		)
		.await
		.unwrap();
		let extended = dir.join("extended_states");
		tokio::fs::write(
			&extended,
			"Package: bash\nArchitecture: amd64\nAuto-Installed: 1\n",
		)
		.await
		.unwrap();

		let mut encoder = GzipEncoder::new(Vec::new());
		encoder
			.write_all(b"Package: bash\nVersion: 5.2-3\nArchitecture: amd64\n\nPackage: curl\nVersion: 8.5\nArchitecture: amd64\n\n")
			.await
			.unwrap();
		encoder.shutdown().await.unwrap();
		let compressed = encoder.into_inner();
		tokio::fs::write(lists.join("archive_Packages.gz"), compressed)
			.await
			.unwrap();

		let loaded = load_cache(&lists, &status, Some(&extended)).await.unwrap();
		tokio::fs::remove_dir_all(&dir).await.ok();
		assert!(loaded.errors.is_empty());
		let bash = loaded.cache.get("bash").unwrap();
		assert_eq!(bash.candidate.as_ref().unwrap().as_str(), "5.2-3");
		assert!(bash.auto_installed);
		assert_eq!(loaded.cache.get("curl").unwrap().candidate.as_ref().unwrap().as_str(), "8.5");
	}
}
