use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fs, io};

pub(crate) const DEFAULT_HISTORY_DIR: &str = "/var/lib/dot/history";
pub(crate) const LEGACY_HISTORY_DIR: &str = "/var/lib/nala/history";
const DOT_SOURCES_PATH: &str = "/etc/apt/sources.list.d/dot.sources";
const REBOOT_REQUIRED: &str = "/run/reboot-required";
const REBOOT_PKGS: &str = "/run/reboot-required.pkgs";

#[derive(Clone, Copy)]
pub enum PathSpec {
	Apt {
		key: &'static str,
		default: &'static str,
	},
	Fixed(&'static str),
}

/// Represents different file and directory paths
pub enum Paths {
	/// The Archive dir holds packages.
	/// Default dir `/var/cache/apt/archives/`
	Archive,
	/// The Lists dir hold package lists from `update` command.
	/// Default dir `/var/lib/apt/lists/`
	Lists,
	/// The main Source List.
	/// Default file `/etc/apt/sources.list`
	SourceList,
	/// The Sources parts directory
	/// Default dir `/etc/apt/sources.list.d/`
	SourceParts,
	/// dot Sources file is generated from the `fetch` command.
	/// Default file `/etc/apt/sources.list.d/dot.sources`
	DotSources,
	/// File indicating a reboot is needed
	RebootRequired,
	/// File listing packages requiring reboot
	RebootRequiredPkgs,

	History,
}

impl Paths {
	pub fn spec(&self) -> PathSpec {
		match self {
			Paths::Archive => PathSpec::Apt {
				key: "Dir::Cache::Archives",
				default: "/var/cache/apt/archives/",
			},
			Paths::Lists => PathSpec::Apt {
				key: "Dir::State::Lists",
				default: "/var/lib/apt/lists/",
			},
			Paths::SourceList => PathSpec::Apt {
				key: "Dir::Etc::sourcelist",
				default: "/etc/apt/sources.list",
			},
			Paths::SourceParts => PathSpec::Apt {
				key: "Dir::Etc::sourceparts",
				default: "/etc/apt/sources.list.d/",
			},
			Paths::DotSources => PathSpec::Fixed(DOT_SOURCES_PATH),
			Paths::RebootRequired => PathSpec::Fixed(REBOOT_REQUIRED),
			Paths::RebootRequiredPkgs => PathSpec::Fixed(REBOOT_PKGS),
			Paths::History => PathSpec::Fixed(DEFAULT_HISTORY_DIR),
		}
	}

	pub fn path(&self) -> &'static str {
		match self.spec() {
			PathSpec::Apt { key, .. } => key,
			PathSpec::Fixed(path) => path,
		}
	}

	pub fn default_path(&self) -> &'static str {
		match self.spec() {
			PathSpec::Apt { default, .. } => default,
			PathSpec::Fixed(path) => path,
		}
	}
}

fn legacy_history_json_path(history_dir: &Path) -> PathBuf {
	let mut path = OsString::from(history_dir.as_os_str());
	path.push(".json");
	PathBuf::from(path)
}

fn copy_dir_all(src: &Path, dst: &Path) -> io::Result<()> {
	fs::create_dir_all(dst)?;
	for entry in fs::read_dir(src)? {
		let entry = entry?;
		let file_type = entry.file_type()?;
		let target = dst.join(entry.file_name());
		if file_type.is_dir() {
			copy_dir_all(&entry.path(), &target)?;
		} else {
			fs::copy(entry.path(), target)?;
		}
	}
	Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LegacyHistoryMigration {
	NotNeeded,
	DestinationExists,
	Migrated,
	Failed(String),
}

/// One-time migration of the legacy `/var/lib/nala/history` directory (and its
/// sibling legacy history file) to the `dot` history path. An existing `dot`
/// history directory always wins and is never merged or overwritten.
pub(crate) fn migrate_legacy_history(dot_dir: &Path, legacy_dir: &Path) -> LegacyHistoryMigration {
	if dot_dir.exists() {
		return LegacyHistoryMigration::DestinationExists;
	}

	let legacy_json = legacy_history_json_path(legacy_dir);
	let dot_json = legacy_history_json_path(dot_dir);
	if !legacy_dir.exists() && !legacy_json.exists() {
		return LegacyHistoryMigration::NotNeeded;
	}

	if legacy_dir.exists() {
		if let Some(parent) = dot_dir.parent()
			&& let Err(err) = fs::create_dir_all(parent)
		{
			return LegacyHistoryMigration::Failed(err.to_string());
		}
		if let Err(rename_err) = fs::rename(legacy_dir, dot_dir)
			&& let Err(copy_err) =
				copy_dir_all(legacy_dir, dot_dir).and_then(|_| fs::remove_dir_all(legacy_dir))
		{
			return LegacyHistoryMigration::Failed(format!("{rename_err}; {copy_err}"));
		}
	}

	if legacy_json.exists() && !dot_json.exists() {
		if let Some(parent) = dot_json.parent()
			&& let Err(err) = fs::create_dir_all(parent)
		{
			return LegacyHistoryMigration::Failed(err.to_string());
		}
		if let Err(rename_err) = fs::rename(&legacy_json, &dot_json) {
			if let Err(copy_err) = fs::copy(&legacy_json, &dot_json) {
				return LegacyHistoryMigration::Failed(format!("{rename_err}; {copy_err}"));
			}
			let _ = fs::remove_file(&legacy_json);
		}
	}

	LegacyHistoryMigration::Migrated
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HistoryNotice {
	Migrated {
		from: String,
		to: String,
	},
	LegacyEnv {
		path: String,
	},
	MigrationFailed {
		from: String,
		to: String,
		error: String,
		path: String,
	},
}

/// Resolves the history directory with explicit CLI/env overrides first,
/// falling back to `DOT_HISTORY_DIR` before the deprecated `NALA_HISTORY_DIR`.
/// Only the default path performs the one-time legacy directory migration.
pub(crate) fn resolve_history_dir(
	cli: Option<&str>,
	dot_env: Option<&str>,
	legacy_env: Option<&str>,
	default_dot: &Path,
	default_legacy: &Path,
) -> (PathBuf, Vec<HistoryNotice>) {
	if let Some(dir) = cli {
		return (PathBuf::from(dir), Vec::new());
	}
	if let Some(dir) = dot_env {
		return (PathBuf::from(dir), Vec::new());
	}
	if let Some(dir) = legacy_env {
		return (
			PathBuf::from(dir),
			vec![HistoryNotice::LegacyEnv {
				path: dir.to_string(),
			}],
		);
	}

	match migrate_legacy_history(default_dot, default_legacy) {
		LegacyHistoryMigration::NotNeeded | LegacyHistoryMigration::DestinationExists => {
			(default_dot.to_path_buf(), Vec::new())
		},
		LegacyHistoryMigration::Migrated => (
			default_dot.to_path_buf(),
			vec![HistoryNotice::Migrated {
				from: default_legacy.display().to_string(),
				to: default_dot.display().to_string(),
			}],
		),
		LegacyHistoryMigration::Failed(error) => {
			let fallback =
				if default_legacy.exists() || legacy_history_json_path(default_legacy).exists() {
					default_legacy
				} else {
					default_dot
				};
			(
				fallback.to_path_buf(),
				vec![HistoryNotice::MigrationFailed {
					from: default_legacy.display().to_string(),
					to: default_dot.display().to_string(),
					error,
					path: fallback.display().to_string(),
				}],
			)
		},
	}
}

#[cfg(test)]
mod tests {
	use std::time::{SystemTime, UNIX_EPOCH};

	use super::*;

	fn temp_dir(label: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let dir = std::env::temp_dir().join(format!(
			"dot-paths-test-{label}-{}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn legacy_history_directory_and_json_migrate_once() {
		let dir = temp_dir("migrate");
		let legacy_dir = dir.join("legacy/history");
		let dot_dir = dir.join("dot/history");
		fs::create_dir_all(&legacy_dir).unwrap();
		fs::write(legacy_dir.join("1.json"), "{\"schema_version\":1}").unwrap();
		fs::write(legacy_history_json_path(&legacy_dir), "{\"1\": {}}").unwrap();

		assert_eq!(
			migrate_legacy_history(&dot_dir, &legacy_dir),
			LegacyHistoryMigration::Migrated
		);
		assert!(dot_dir.join("1.json").is_file());
		assert!(legacy_history_json_path(&dot_dir).is_file());
		assert!(!legacy_dir.exists());
		assert!(!legacy_history_json_path(&legacy_dir).exists());

		// A second run is a no-op and never overwrites the dot directory.
		fs::write(dot_dir.join("1.json"), "new").unwrap();
		assert_eq!(
			migrate_legacy_history(&dot_dir, &legacy_dir),
			LegacyHistoryMigration::DestinationExists
		);
		assert_eq!(fs::read_to_string(dot_dir.join("1.json")).unwrap(), "new");

		fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn history_resolution_prefers_cli_then_dot_env_and_warns_for_legacy_env() {
		let dir = temp_dir("env");
		let dot_default = dir.join("dot/history");
		let legacy_default = dir.join("nala/history");
		let (path, notices) = resolve_history_dir(
			Some("/cli/history"),
			Some("/dot-env"),
			Some("/legacy-env"),
			&dot_default,
			&legacy_default,
		);
		assert_eq!(path, PathBuf::from("/cli/history"));
		assert!(notices.is_empty());

		let (path, notices) = resolve_history_dir(
			None,
			Some("/dot-env"),
			Some("/legacy-env"),
			&dot_default,
			&legacy_default,
		);
		assert_eq!(path, PathBuf::from("/dot-env"));
		assert!(notices.is_empty());

		let (path, notices) = resolve_history_dir(
			None,
			None,
			Some("/legacy-env"),
			&dot_default,
			&legacy_default,
		);
		assert_eq!(path, PathBuf::from("/legacy-env"));
		assert_eq!(
			notices,
			vec![HistoryNotice::LegacyEnv {
				path: "/legacy-env".to_string()
			}]
		);
		fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn failed_migration_falls_back_to_legacy_history_path_with_notice() {
		let dir = temp_dir("fallback");
		let blocker = dir.join("blocked");
		fs::write(&blocker, "not a directory").unwrap();
		let dot_default = blocker.join("history");
		let legacy_default = dir.join("legacy/history");
		fs::create_dir_all(&legacy_default).unwrap();
		fs::write(legacy_default.join("1.json"), "{}").unwrap();

		let (path, notices) = resolve_history_dir(None, None, None, &dot_default, &legacy_default);
		assert_eq!(path, legacy_default);
		assert!(matches!(
			notices.as_slice(),
			[HistoryNotice::MigrationFailed { .. }]
		));
		assert!(legacy_default.join("1.json").is_file());
		fs::remove_dir_all(dir).unwrap();
	}
}
