//! Debian version parsing and comparison (dpkg semantics).
//!
//! A version has the shape `[epoch:]upstream_version[-debian_revision]` and
//! is compared with dpkg's `verrevcmp` algorithm: epoch first, then the
//! upstream part and the Debian revision using alternating non-digit/digit
//! runs where `~` sorts before everything, the end of the string sorts before
//! any other character, letters sort before non-letters and digit runs are
//! compared numerically without their leading zeros.

use std::cmp::Ordering;
use std::fmt;

use anyhow::{Result, bail};

/// Characters allowed in the upstream version (`[0-9A-Za-z.+~:-]`, with `-`
/// only allowed when a Debian revision is present).
fn valid_upstream_char(byte: u8) -> bool {
	byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-' | b'~' | b':')
}

fn valid_revision_char(byte: u8) -> bool {
	byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'~')
}

/// Weight of one byte in dpkg's `order()` function.
fn order(byte: Option<u8>) -> i32 {
	match byte {
		None => 0,
		Some(byte) if byte.is_ascii_digit() => 0,
		Some(byte) if byte.is_ascii_alphabetic() => i32::from(byte),
		Some(b'~') => -1,
		Some(byte) => i32::from(byte) + 256,
	}
}

/// Compares two version fragments using dpkg's `verrevcmp`.
fn version_part_cmp(a: &str, b: &str) -> Ordering {
	let a = a.as_bytes();
	let b = b.as_bytes();
	let (mut i, mut j) = (0usize, 0usize);

	while i < a.len() || j < b.len() {
		let mut first_diff: Option<Ordering> = None;

		// Non-digit run: compare byte weights (including the virtual
		// end-of-string byte with weight 0).
		while (i < a.len() && !a[i].is_ascii_digit()) || (j < b.len() && !b[j].is_ascii_digit()) {
			let left = order(a.get(i).copied());
			let right = order(b.get(j).copied());
			if left != right {
				return left.cmp(&right);
			}
			if i < a.len() {
				i += 1;
			}
			if j < b.len() {
				j += 1;
			}
		}

		// Digit run: ignore leading zeros, remember the first textual
		// difference (used only when the numeric lengths are equal), and
		// compare remaining length first.
		while i < a.len() && a[i] == b'0' {
			i += 1;
		}
		while j < b.len() && b[j] == b'0' {
			j += 1;
		}
		while i < a.len() && a[i].is_ascii_digit() && j < b.len() && b[j].is_ascii_digit() {
			if first_diff.is_none() {
				first_diff = Some(a[i].cmp(&b[j]));
			}
			i += 1;
			j += 1;
		}
		if i < a.len() && a[i].is_ascii_digit() {
			return Ordering::Greater;
		}
		if j < b.len() && b[j].is_ascii_digit() {
			return Ordering::Less;
		}
		if let Some(diff) = first_diff
			&& diff != Ordering::Equal
		{
			return diff;
		}
	}
	Ordering::Equal
}

/// A parsed Debian package version.
#[derive(Clone, Debug)]
pub struct DebianVersion {
	epoch: u64,
	upstream: String,
	revision: Option<String>,
	raw: String,
}

impl DebianVersion {
	/// Parses `[epoch:]upstream[-revision]`. Returns an error for empty or
	/// structurally invalid input instead of guessing.
	pub fn parse(input: &str) -> Result<Self> {
		let raw = input.trim();
		if raw.is_empty() {
			bail!("empty Debian version");
		}
		if raw.bytes().any(|byte| byte.is_ascii_whitespace()) {
			bail!("invalid Debian version '{input}': contains whitespace");
		}

		let (epoch, rest) = match raw.split_once(':') {
			Some((epoch, rest)) => {
				if epoch.is_empty() || !epoch.bytes().all(|byte| byte.is_ascii_digit()) {
					bail!("invalid Debian epoch in '{input}'");
				}
				let epoch = epoch
					.parse::<u64>()
					.map_err(|_| anyhow::anyhow!("invalid Debian epoch in '{input}'"))?;
				(epoch, rest)
			},
			None => (0, raw),
		};

		// The Debian revision, when present, is everything after the last '-'.
		let (upstream, revision) = match rest.rsplit_once('-') {
			Some((upstream, revision)) => (upstream, Some(revision.to_string())),
			None => (rest, None),
		};
		if upstream.is_empty() {
			bail!("invalid Debian version '{input}': missing upstream version");
		}
		if !upstream.bytes().all(valid_upstream_char) {
			bail!("invalid Debian upstream version in '{input}'");
		}
		if let Some(revision) = &revision {
			if revision.is_empty() || !revision.bytes().all(valid_revision_char) {
				bail!("invalid Debian revision in '{input}'");
			}
		}

		Ok(Self {
			epoch,
			upstream: upstream.to_string(),
			revision,
			raw: raw.to_string(),
		})
	}

	pub fn epoch(&self) -> u64 { self.epoch }

	pub fn upstream(&self) -> &str { &self.upstream }

	pub fn revision(&self) -> Option<&str> { self.revision.as_deref() }

	/// Returns the version string as it was parsed.
	pub fn as_str(&self) -> &str { &self.raw }
}

impl PartialEq for DebianVersion {
	fn eq(&self, other: &Self) -> bool { self.cmp(other) == Ordering::Equal }
}

impl Eq for DebianVersion {}

impl PartialOrd for DebianVersion {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for DebianVersion {
	fn cmp(&self, other: &Self) -> Ordering {
		self.epoch
			.cmp(&other.epoch)
			.then_with(|| version_part_cmp(&self.upstream, &other.upstream))
			.then_with(|| {
				version_part_cmp(
					self.revision.as_deref().unwrap_or(""),
					other.revision.as_deref().unwrap_or(""),
				)
			})
	}
}

impl fmt::Display for DebianVersion {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.raw) }
}

#[cfg(test)]
mod tests {
	use std::cmp::Ordering;

	use super::*;

	fn cmp(left: &str, right: &str) -> Ordering {
		DebianVersion::parse(left)
			.unwrap()
			.cmp(&DebianVersion::parse(right).unwrap())
	}

	#[test]
	fn parses_epoch_upstream_and_revision() {
		let version = DebianVersion::parse("2:1.5~rc1-3ubuntu2").unwrap();
		assert_eq!(version.epoch(), 2);
		assert_eq!(version.upstream(), "1.5~rc1");
		assert_eq!(version.revision(), Some("3ubuntu2"));
		assert_eq!(version.as_str(), "2:1.5~rc1-3ubuntu2");

		let plain = DebianVersion::parse("1.0").unwrap();
		assert_eq!(plain.epoch(), 0);
		assert_eq!(plain.upstream(), "1.0");
		assert_eq!(plain.revision(), None);
	}

	#[test]
	fn rejects_structurally_invalid_versions() {
		for invalid in ["", " ", "1.0 2", "a:1.0", ":1.0", "1.0-", "-1", "1.0_1"] {
			assert!(
				DebianVersion::parse(invalid).is_err(),
				"'{invalid}' should be rejected"
			);
		}
	}

	#[test]
	fn compares_like_dpkg() {
		// Each tuple is ordered from lowest to highest.
		let chains: &[&[&str]] = &[
			&["1.0~~", "1.0~~a", "1.0~", "1.0~rc1", "1.0a", "1.0+"],
			&["1.0-1", "1.0-1+b1", "1.0-2", "1.0-10"],
			&["1:0.1", "1:1.0", "2:0.1"],
			&["1.0", "1.0a", "1.0a.1", "1.0.1", "1.0.10", "1.1"],
			&["1.0~beta1", "1.0~rc1", "1.0", "1.0-1"],
			&["2.39-0ubuntu8.1", "2.39-0ubuntu8.3", "2.39-0ubuntu8.10"],
			&["1.2.3", "1.2.3-1", "1.2.3-1.1", "1.2.4", "1.10"],
		];
		for chain in chains {
			for (index, left) in chain.iter().enumerate() {
				for (other_index, right) in chain.iter().enumerate() {
					let expected = index.cmp(&other_index);
					assert_eq!(
						cmp(left, right),
						expected,
						"expected '{left}' vs '{right}' to be {expected:?}"
					);
				}
			}
		}
	}

	#[test]
	fn missing_revision_equals_zero_revision() {
		assert_eq!(
			DebianVersion::parse("1.0").unwrap(),
			DebianVersion::parse("1.0-0").unwrap()
		);
		assert_eq!(
			DebianVersion::parse("0:1.0").unwrap(),
			DebianVersion::parse("1.0").unwrap()
		);
	}

	#[test]
	fn comparison_agrees_with_dpkg_compare_versions() {
		let Ok(status) = std::process::Command::new("dpkg")
			.arg("--compare-versions")
			.arg("1.0")
			.arg("eq")
			.arg("1.0")
			.status()
		else {
			// dpkg is unavailable (non-Debian host); the static table above
			// still covers the semantics.
			return;
		};
		assert!(status.success());

		let samples: &[(&str, &str, &str)] = &[
			("1.0~~", "lt", "1.0~~a"),
			("1.0~~a", "lt", "1.0~"),
			("1.0~", "lt", "1.0"),
			("1.0", "eq", "1.0-0"),
			("0:1.0", "eq", "1.0"),
			("1.0-0", "lt", "1.0a"),
			("1.0a", "lt", "1.0+"),
			("1.0-1", "lt", "1.0-1+b1"),
			("1.0-1+b1", "lt", "1.0-2"),
			("1.0-2", "lt", "1.0-10"),
			("1:1.0", "lt", "2:0.1"),
			("2.39-0ubuntu8.1", "lt", "2.39-0ubuntu8.3"),
			("2.39-0ubuntu8.3", "lt", "2.39-0ubuntu8.10"),
			("1.0", "lt", "1.0.1"),
			("1.0a", "lt", "1.0.1"),
		];
		for (left, op, right) in samples {
			let expected = match *op {
				"lt" => Ordering::Less,
				"gt" => Ordering::Greater,
				_ => Ordering::Equal,
			};
			assert_eq!(
				cmp(left, right),
				expected,
				"native comparison disagrees for '{left}' {op} '{right}'"
			);
			let ok = std::process::Command::new("dpkg")
				.args(["--compare-versions", left, op, right])
				.status()
				.is_ok_and(|status| status.success());
			assert!(ok, "dpkg disagrees for '{left}' {op} '{right}'");
		}
	}
}
