//! APT default solver discovery with a validated cross-process cache.
//!
//! `apt-config` owns the built-in `APT::Solver` default, so libapt's in-process
//! configuration does not expose it. Querying it via a subprocess on every
//! transaction start costs a few milliseconds. The query result is therefore
//! cached in `/run/dot`, keyed by a content fingerprint of the apt-config
//! binary, relevant config files, `APT_CONFIG` and all `-o` overrides. Any
//! mismatch, unreadable cache, or missing `apt-config` simply falls back to the
//! authoritative subprocess query.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use rust_apt::config::Config as AptConfig;
use sha2::{Digest, Sha256};

const CACHE_MAGIC: &str = "dot-apt-solver-default-v1";
const CACHE_PATH: &str = "/run/dot/apt-solver-default.v1";
const FORMAT: &[u8] = b"dot-solver-fingerprint-v1\0";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueryOutcome {
	/// `apt-config` is not installed; keep libapt's existing configuration.
	Unavailable,
	/// Query succeeded; `Some` is a non-empty solver name.
	Resolved(Option<String>),
}

pub(crate) fn default_cache_path() -> Option<PathBuf> {
	Path::new("/run").is_dir().then(|| PathBuf::from(CACHE_PATH))
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
	hasher.update((bytes.len() as u64).to_le_bytes());
	hasher.update(bytes);
}

fn hash_file(hasher: &mut Sha256, label: &str, path: &Path) {
	hash_bytes(hasher, label.as_bytes());
	match fs::read(path) {
		Ok(bytes) => {
			hasher.update([1_u8]);
			hash_bytes(hasher, &bytes);
		},
		Err(_) => hasher.update([0_u8]),
	}
}

fn hash_dir(hasher: &mut Sha256, dir: &Path) -> std::io::Result<()> {
	let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
	entries.sort_by_key(|entry| entry.file_name());
	for entry in entries {
		let path = entry.path();
		let name = entry.file_name();
		let name = name.to_string_lossy();
		if path.is_dir() {
			hash_bytes(hasher, b"dir");
			hash_bytes(hasher, name.as_bytes());
			hash_dir(hasher, &path)?;
		} else if path.is_file() {
			hash_bytes(hasher, b"file");
			hash_bytes(hasher, name.as_bytes());
			hash_file(hasher, "", &path);
		}
	}
	Ok(())
}

fn resolve_executable(name: &str) -> Option<PathBuf> {
	let path = std::env::var_os("PATH")?;
	std::env::split_paths(&path)
		.map(|dir| dir.join(name))
		.find(|candidate| candidate.is_file())
}

fn fingerprint_from(
	apt_config_bin: &Path,
	options: &[String],
	main_conf: &Path,
	parts_dir: &Path,
	apt_config_env: Option<&OsStr>,
) -> [u8; 32] {
	let mut hasher = Sha256::new();
	hasher.update(FORMAT);

	// Argument order and duplicate -o values are significant to apt-config.
	hasher.update((options.len() as u64).to_le_bytes());
	for option in options {
		hash_bytes(&mut hasher, option.as_bytes());
	}

	// The executable and config files are content-hashed, not just stat'ed, so
	// even an atomic replace that preserves mtimes invalidates the cache.
	hash_file(&mut hasher, "apt-config", apt_config_bin);
	hash_file(&mut hasher, "main", main_conf);
	match hash_dir(&mut hasher, parts_dir) {
		Ok(()) => hasher.update([1_u8]),
		Err(_) => hasher.update([0_u8]),
	}
	match apt_config_env {
		Some(value) => {
			hasher.update([1_u8]);
			hash_bytes(&mut hasher, value.as_encoded_bytes());
			if !value.is_empty() {
				hash_file(&mut hasher, "APT_CONFIG", Path::new(value));
			}
		},
		None => hasher.update([0_u8]),
	}

	hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len() * 2);
	for byte in bytes {
		use std::fmt::Write as _;
		let _ = write!(out, "{byte:02x}");
	}
	out
}

fn fingerprint(apt: &AptConfig, options: &[String]) -> Option<[u8; 32]> {
	let apt_config_bin = resolve_executable("apt-config")?;
	let main_conf = apt.file("Dir::Etc::main", "/etc/apt/apt.conf");
	let parts_dir = apt.dir("Dir::Etc::parts", "/etc/apt/apt.conf.d/");
	Some(fingerprint_from(
		&apt_config_bin,
		options,
		Path::new(&main_conf),
		Path::new(&parts_dir),
		std::env::var_os("APT_CONFIG").as_deref(),
	))
}

fn read_cache(path: &Path, expected_fingerprint: &str) -> Option<Option<String>> {
	let data = fs::read_to_string(path).ok()?;
	let mut lines = data.lines();
	if lines.next()? != CACHE_MAGIC {
		return None;
	}
	let fingerprint_line = lines.next()?;
	if fingerprint_line.strip_prefix("fingerprint=")? != expected_fingerprint {
		return None;
	}
	let solver = lines.next()?.strip_prefix("solver=")?;
	if lines.next().is_some() || solver.chars().any(char::is_control) {
		return None;
	}
	Some((!solver.is_empty()).then(|| solver.to_string()))
}

fn write_cache(path: &Path, fingerprint: &str, solver: Option<&str>) -> Result<()> {
	let parent = path.parent().context("solver cache path has no parent")?;
	fs::create_dir_all(parent)?;
	let tmp = path.with_file_name(format!(
		"{}.{}.tmp",
		path.file_name().and_then(OsStr::to_str).unwrap_or("solver-cache"),
		std::process::id()
	));
	let contents = format!(
		"{CACHE_MAGIC}\nfingerprint={fingerprint}\nsolver={}\n",
		solver.unwrap_or("")
	);
	let result = (|| -> Result<()> {
		fs::write(&tmp, contents)?;
		fs::rename(&tmp, path)?;
		Ok(())
	})();
	if result.is_err() {
		let _ = fs::remove_file(&tmp);
	}
	result
}

fn query(options: &[String]) -> Result<QueryOutcome> {
	let mut command = Command::new("apt-config");
	for option in options {
		command.arg("-o").arg(option);
	}
	let output = match command.args(["dump", "--format", "%f=%v%n", "APT::Solver"]).output() {
		Ok(output) => output,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
			return Ok(QueryOutcome::Unavailable);
		},
		Err(error) => return Err(error).context("Unable to query APT's default solver"),
	};
	ensure!(
		output.status.success(),
		"apt-config failed ({}): {}",
		output.status,
		String::from_utf8_lossy(&output.stderr).trim()
	);

	let mut solver = None;
	for line in std::str::from_utf8(&output.stdout)?.lines() {
		let Some((key, value)) = line.split_once('=') else {
			bail!("Malformed apt-config output: {line:?}");
		};
		if key.eq_ignore_ascii_case("APT::Solver") {
			ensure!(
				!value.chars().any(char::is_control),
				"Malformed APT::Solver value in apt-config output: {value:?}"
			);
			ensure!(
				solver.is_none(),
				"Duplicate APT::Solver in apt-config output"
			);
			solver = Some(value.to_string());
		} else {
			ensure!(
				key.to_ascii_lowercase().starts_with("apt::solver::"),
				"Unexpected apt-config output: {line:?}"
			);
		}
	}
	Ok(QueryOutcome::Resolved(
		solver.filter(|value| !value.is_empty()),
	))
}

/// Looks up or queries apt-config's default solver. Cache I/O failures never
/// make the command fail; they only skip the cache.
pub(crate) fn resolve(
	apt: &AptConfig,
	options: &[String],
	cache_path: Option<&Path>,
) -> Result<QueryOutcome> {
	let fingerprint = fingerprint(apt, options);
	let fingerprint_hex = fingerprint.map(|value| hex(&value));
	if let (Some(path), Some(expected)) = (cache_path, fingerprint_hex.as_deref())
		&& let Some(solver) = read_cache(path, expected)
	{
		return Ok(QueryOutcome::Resolved(solver));
	}

	let outcome = query(options)?;
	if let (QueryOutcome::Resolved(solver), Some(path), Some(expected)) =
		(&outcome, cache_path, fingerprint_hex.as_deref())
		&& let Err(error) = write_cache(path, expected, solver.as_deref())
	{
		crate::debug!("Unable to cache apt-config solver default: {error:#}");
	}
	Ok(outcome)
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::time::{SystemTime, UNIX_EPOCH};

	fn temp_dir(label: &str) -> PathBuf {
		let id = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let path = std::env::temp_dir().join(format!("dot-solver-{label}-{}-{id}", std::process::id()));
		fs::create_dir_all(&path).unwrap();
		path
	}

	#[test]
	fn cache_roundtrip_and_rejects_mismatched_fingerprint() {
		let dir = temp_dir("cache");
		let cache = dir.join("solver.cache");
		write_cache(&cache, "abc", Some("3.0")).unwrap();
		assert_eq!(read_cache(&cache, "abc"), Some(Some("3.0".to_string())));
		assert_eq!(read_cache(&cache, "other"), None);

		write_cache(&cache, "abc", None).unwrap();
		assert_eq!(read_cache(&cache, "abc"), Some(None));
		fs::write(&cache, "garbage").unwrap();
		assert_eq!(read_cache(&cache, "abc"), None);
		fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn fingerprint_tracks_options_and_config_contents() {
		let dir = temp_dir("fp");
		let bin = dir.join("apt-config");
		let main = dir.join("apt.conf");
		let parts = dir.join("apt.conf.d");
		fs::create_dir_all(&parts).unwrap();
		fs::write(&bin, b"binary-v1").unwrap();
		fs::write(&main, b"APT::Solver \"3.0\";").unwrap();
		fs::write(parts.join("10-a.conf"), b"Acquire::Retries \"1\";").unwrap();

		let base = fingerprint_from(&bin, &["Dir=/tmp/a/".into()], &main, &parts, None);
		let option_changed =
			fingerprint_from(&bin, &["Dir=/tmp/b/".into()], &main, &parts, None);
		assert_ne!(base, option_changed);

		fs::write(parts.join("10-a.conf"), b"Acquire::Retries \"2\";").unwrap();
		let config_changed = fingerprint_from(&bin, &["Dir=/tmp/a/".into()], &main, &parts, None);
		assert_ne!(base, config_changed);

		fs::write(parts.join("20-new.conf"), b"Acquire::Languages \"none\";").unwrap();
		let file_added = fingerprint_from(&bin, &["Dir=/tmp/a/".into()], &main, &parts, None);
		assert_ne!(config_changed, file_added);

		fs::write(&bin, b"binary-v2").unwrap();
		let binary_changed =
			fingerprint_from(&bin, &["Dir=/tmp/a/".into()], &main, &parts, None);
		assert_ne!(file_added, binary_changed);

		fs::remove_dir_all(&dir).unwrap();
	}
}
