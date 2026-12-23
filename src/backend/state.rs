//! Reader for the dpkg status database (`/var/lib/dpkg/status`).
//!
//! Like the APT layer replacement, the new backend only *reads* package state;
//! dpkg remains the owner and writer of the status database.

use std::path::Path;

use anyhow::{Context, Result, bail};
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

fn format_fields(fields: &IndexMap<String, String>) -> String {
	let mut out = String::new();
	for (key, value) in fields {
		let mut lines = value.lines();
		let first = lines.next().unwrap_or("");
		if first.is_empty() {
			out.push_str(&format!("{key}:\n"));
		} else {
			out.push_str(&format!("{key}: {first}\n"));
		}
		for line in lines {
			if line.is_empty() {
				out.push_str(" .\n");
			} else {
				out.push_str(&format!(" {line}\n"));
			}
		}
	}
	out.push('\n');
	out
}

/// Serializes installed package records in dpkg status format. This is a pure
/// helper for the future native writer; actual writes still go through dpkg.
pub fn format_status(packages: &[InstalledPackage]) -> String {
	let mut out = String::new();
	for package in packages {
		let mut fields = package.fields.clone();
		fields.insert("Package".to_string(), package.package.clone());
		fields.insert("Version".to_string(), package.version.as_str().to_string());
		fields.insert("Architecture".to_string(), package.architecture.clone());
		fields.insert("Status".to_string(), package.status.clone());
		out.push_str(&format_fields(&fields));
	}
	out
}

/// Serializes extended_states records in dpkg extended_states format.
pub fn format_extended_states(states: &[ExtendedState]) -> String {
	let mut out = String::new();
	for state in states {
		let mut fields = state.fields.clone();
		fields.insert("Package".to_string(), state.package.clone());
		fields.insert("Architecture".to_string(), state.architecture.clone());
		if state.auto_installed {
			fields.insert("Auto-Installed".to_string(), "1".to_string());
		} else {
			fields.shift_remove("Auto-Installed");
		}
		out.push_str(&format_fields(&fields));
	}
	out
}

/// Boundary for writing the dpkg-format status database. In the 0.20.x line
/// dpkg remains the only writer; the interface exists so a native writer can
/// be added later without changing callers.
pub trait StateWriter {
	fn name(&self) -> &'static str;

	/// Whether this implementation may write status files directly.
	fn direct_write_supported(&self) -> bool;

	fn write_status(&mut self, path: &Path, packages: &[InstalledPackage]) -> Result<()>;

	fn write_extended_states(&mut self, path: &Path, states: &[ExtendedState]) -> Result<()>;
}

/// Active boundary implementation: actual writes stay with dpkg.
#[derive(Clone, Copy, Debug, Default)]
pub struct DpkgStateWriter;

impl StateWriter for DpkgStateWriter {
	fn name(&self) -> &'static str { "dpkg (status database owner)" }

	fn direct_write_supported(&self) -> bool { false }

	fn write_status(&mut self, path: &Path, _packages: &[InstalledPackage]) -> Result<()> {
		bail!(
			"direct status database writing is not enabled; dpkg remains the writer ({})",
			path.display()
		)
	}

	fn write_extended_states(&mut self, path: &Path, _states: &[ExtendedState]) -> Result<()> {
		bail!(
			"direct extended_states writing is not enabled; dpkg remains the writer ({})",
			path.display()
		)
	}
}

/// Stable state-writer factory. Every mode keeps dpkg as the actual writer
/// until the native writer is implemented and validated.
pub fn state_writer_for(_mode: super::BackendMode) -> Box<dyn StateWriter> {
	Box::new(DpkgStateWriter)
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

	#[test]
	fn real_status_and_extended_states_match_dpkg_when_available() {
		let status_path = Path::new("/var/lib/dpkg/status");
		if !status_path.is_file() {
			return;
		}
		let Ok(output) = std::process::Command::new("dpkg-query")
			.args(["-W", "-f=${Package}\t${Architecture}\t${Version}\t${Status}\n"])
			.output()
		else {
			return;
		};
		if !output.status.success() {
			return;
		}
		let mut expected = String::from_utf8_lossy(&output.stdout)
			.lines()
			.filter_map(|line| {
				let mut parts = line.split('\t');
				let package = parts.next()?.to_string();
				let architecture = parts.next()?.to_string();
				let version = parts.next()?.to_string();
				let status = parts.next()?.to_string();
				if package.is_empty() || version.is_empty() || architecture.is_empty() {
					return None;
				}
				Some((package, architecture, version, status))
			})
			.collect::<Vec<_>>();
		let mut actual = read_status(status_path)
			.unwrap()
			.into_iter()
			.map(|pkg| {
				(
					pkg.package,
					pkg.architecture,
					pkg.version.as_str().to_string(),
					pkg.status,
				)
			})
			.collect::<Vec<_>>();
		expected.sort();
		actual.sort();
		assert_eq!(actual, expected);

		let extended_path = Path::new("/var/lib/apt/extended_states");
		if !extended_path.is_file() {
			return;
		}
		let Ok(auto_output) = std::process::Command::new("apt-mark")
			.arg("showauto")
			.output()
		else {
			return;
		};
		if !auto_output.status.success() {
			return;
		}
		let mut expected_auto = String::from_utf8_lossy(&auto_output.stdout)
			.lines()
			.map(str::trim)
			.filter(|line| !line.is_empty())
			.map(str::to_string)
			.collect::<Vec<_>>();
		let mut actual_auto = read_extended_states(extended_path)
			.unwrap()
			.into_iter()
			.filter(|state| state.auto_installed)
			.map(|state| state.package)
			.collect::<Vec<_>>();
		expected_auto.sort();
		actual_auto.sort();
		assert_eq!(actual_auto, expected_auto);
	}

	#[test]
	fn status_and_extended_states_serialization_round_trips() {
		let status_text = "Package: bash\nStatus: install ok installed\nArchitecture: \
		                    amd64\nVersion: 5.2-2\nDescription: GNU shell\n First line.\n .\n \
		                    Second paragraph.\n\n";
		let packages = parse_status(status_text);
		let formatted = format_status(&packages);
		let reparsed = parse_status(&formatted);
		assert_eq!(reparsed.len(), 1);
		assert_eq!(reparsed[0].package, "bash");
		assert_eq!(reparsed[0].version.as_str(), "5.2-2");
		assert_eq!(reparsed[0].architecture, "amd64");
		assert_eq!(reparsed[0].status, "install ok installed");
		assert!(reparsed[0].fields["Description"].contains("Second paragraph."));

		let extended = parse_extended_states(
			"Package: auto\nArchitecture: amd64\nAuto-Installed: 1\n\nPackage: manual\nArchitecture: all\n",
		);
		let formatted = format_extended_states(&extended);
		let reparsed = parse_extended_states(&formatted);
		assert_eq!(reparsed.len(), 2);
		assert!(reparsed[0].auto_installed);
		assert!(!reparsed[1].auto_installed);
	}

	#[test]
	fn state_writer_boundary_keeps_dpkg_as_the_only_writer() {
		for mode in [
			super::super::BackendMode::Auto,
			super::super::BackendMode::Rust,
			super::super::BackendMode::Legacy,
		] {
			let mut writer = state_writer_for(mode);
			assert_eq!(writer.name(), "dpkg (status database owner)");
			assert!(!writer.direct_write_supported());
			let err = writer
				.write_status(Path::new("/tmp/dot-test-status"), &[])
				.unwrap_err()
				.to_string();
			assert!(err.contains("dpkg"));
			let err = writer
				.write_extended_states(Path::new("/tmp/dot-test-extended"), &[])
				.unwrap_err()
				.to_string();
			assert!(err.contains("dpkg"));
		}
	}
}
