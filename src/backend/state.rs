//! Reader for the dpkg status database (`/var/lib/dpkg/status`).
//!
//! Like the APT layer replacement, the new backend only *reads* package state;
//! dpkg remains the owner and writer of the status database.

use std::path::Path;

use anyhow::{Context, Result};
use indexmap::IndexMap;

use super::deb822::stanzas_lenient;
use super::version::DebianVersion;

/// One installed (or half-configured / config-files) package record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackage {
	pub package: String,
	pub version: DebianVersion,
	pub architecture: String,
	pub status: String,
	pub fields: IndexMap<String, String>,
}

impl InstalledPackage {
	/// True when the package is fully installed (`install ok installed`).
	pub fn is_installed(&self) -> bool { self.status == "install ok installed" }
}

/// One record from `/var/lib/dpkg/extended_states` (auto-install markers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtendedState {
	pub package: String,
	pub architecture: String,
	pub auto_installed: bool,
	pub fields: IndexMap<String, String>,
}

fn truthy(value: &str) -> bool {
	matches!(
		value.trim().to_ascii_lowercase().as_str(),
		"1" | "yes" | "true"
	)
}

/// Parses `extended_states` content, ignoring malformed stanzas. A missing
/// `Auto-Installed` field (or a false value) means the package was explicitly
/// installed.
pub fn parse_extended_states(text: &str) -> Vec<ExtendedState> {
	let mut states = Vec::new();
	for stanza in stanzas_lenient(text) {
		let Some(package) = stanza.get("Package").cloned() else {
			continue;
		};
		let architecture = stanza.get("Architecture").cloned().unwrap_or_default();
		let auto_installed = stanza
			.get("Auto-Installed")
			.is_some_and(|value| truthy(value));
		states.push(ExtendedState {
			package,
			architecture,
			auto_installed,
			fields: stanza,
		});
	}
	states
}

/// Reads and parses an `extended_states` file.
pub fn read_extended_states(path: &Path) -> Result<Vec<ExtendedState>> {
	let text = std::fs::read_to_string(path)
		.with_context(|| format!("failed to read extended states {}", path.display()))?;
	Ok(parse_extended_states(&text))
}

/// Parses dpkg status file content, skipping incomplete or malformed stanzas.
pub fn parse_status(text: &str) -> Vec<InstalledPackage> {
	let mut packages = Vec::new();
	for stanza in stanzas_lenient(text) {
		let (Some(package), Some(version), Some(architecture)) = (
			stanza.get("Package").cloned(),
			stanza
				.get("Version")
				.and_then(|value| DebianVersion::parse(value).ok()),
			stanza.get("Architecture").cloned(),
		) else {
			continue;
		};
		let status = stanza.get("Status").cloned().unwrap_or_default();
		packages.push(InstalledPackage {
			package,
			version,
			architecture,
			status,
			fields: stanza,
		});
	}
	packages
}

/// Reads and parses a dpkg status database file.
pub fn read_status(path: &Path) -> Result<Vec<InstalledPackage>> {
	let text = std::fs::read_to_string(path)
		.with_context(|| format!("failed to read dpkg status {}", path.display()))?;
	Ok(parse_status(&text))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_installed_and_config_files_entries() {
		let text = "Package: bash\nStatus: install ok installed\nArchitecture: amd64\nVersion: \
		            5.2-2+deb12u1\nDescription: GNU Bourne Again SHell\n First line.\n .\n Second \
		            paragraph.\n\nPackage: old-pkg\nStatus: deinstall ok \
		            config-files\nArchitecture: all\nVersion: 1.0\n\nPackage: \
		            incomplete\nArchitecture: amd64\n\n";
		let packages = parse_status(text);
		assert_eq!(packages.len(), 2);

		assert_eq!(packages[0].package, "bash");
		assert_eq!(packages[0].version.as_str(), "5.2-2+deb12u1");
		assert_eq!(packages[0].architecture, "amd64");
		assert!(packages[0].is_installed());
		assert!(packages[0].fields["Description"].contains("Second paragraph."));

		assert_eq!(packages[1].package, "old-pkg");
		assert!(!packages[1].is_installed());
	}

	#[test]
	fn parses_extended_states_auto_installed_markers() {
		let text = "Package: libfoo\nArchitecture: amd64\nAuto-Installed: 1\n\nPackage: manual\nArchitecture: \
		            amd64\n\nPackage: false-flag\nArchitecture: all\nAuto-Installed: 0\n\nArchitecture: \
		            amd64\nAuto-Installed: 1\n";
		let states = parse_extended_states(text);
		assert_eq!(states.len(), 3);
		assert_eq!(states[0].package, "libfoo");
		assert!(states[0].auto_installed);
		assert_eq!(states[1].package, "manual");
		assert!(!states[1].auto_installed);
		assert_eq!(states[2].package, "false-flag");
		assert!(!states[2].auto_installed);
	}
}
