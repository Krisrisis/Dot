//! `Release` / `InRelease` metadata parsing and SHA-256 verification.
//!
//! Stage 1 of the Rust backend covers parsing the Release metadata and
//! verifying file checksums locally. Fetching and OpenPGP signature
//! verification remain with libapt until a later backend stage.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use indexmap::IndexMap;
use sha2::{Digest, Sha256, Sha512};

use super::deb822::parse_stanzas;

/// One checksum entry from the `SHA256` field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChecksum {
	pub hash: String,
	pub size: u64,
}

/// Parsed repository `Release` metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseFile {
	pub origin: Option<String>,
	pub label: Option<String>,
	pub suite: Option<String>,
	pub codename: Option<String>,
	pub components: Vec<String>,
	pub architectures: Vec<String>,
	pub sha256: BTreeMap<String, FileChecksum>,
	pub sha512: BTreeMap<String, FileChecksum>,
	pub fields: IndexMap<String, String>,
}

fn words(value: Option<&String>) -> Vec<String> {
	value
		.map(|text| text.split_whitespace().map(str::to_string).collect())
		.unwrap_or_default()
}

fn parse_checksums(value: Option<&String>) -> BTreeMap<String, FileChecksum> {
	let mut map = BTreeMap::new();
	let Some(value) = value else {
		return map;
	};
	for line in value.lines() {
		let mut parts = line.split_whitespace();
		let (Some(hash), Some(size), Some(path), None) =
			(parts.next(), parts.next(), parts.next(), parts.next())
		else {
			continue;
		};
		let Ok(size) = size.parse::<u64>() else {
			continue;
		};
		map.insert(
			path.to_string(),
			FileChecksum {
				hash: hash.to_ascii_lowercase(),
				size,
			},
		);
	}
	map
}

/// Strips the OpenPGP cleartext armor from an `InRelease` body.
pub fn inrelease_body(text: &str) -> Option<&str> {
	let (_, rest) = text.split_once("-----BEGIN PGP SIGNED MESSAGE-----")?;
	let (_, body) = rest.split_once("\n\n")?;
	let (signed, _) = body.split_once("-----BEGIN PGP SIGNATURE-----")?;
	Some(signed)
}

/// Parses a `Release` file. `InRelease` content is accepted too.
pub fn parse_release(text: &str) -> Result<ReleaseFile> {
	let text = if text.contains("-----BEGIN PGP SIGNED MESSAGE-----") {
		inrelease_body(text).ok_or_else(|| anyhow::anyhow!("invalid InRelease body"))?
	} else {
		text
	};
	let stanzas = parse_stanzas(text)?;
	let [stanza] = stanzas.as_slice() else {
		bail!("Release file must contain exactly one stanza");
	};

	let release = ReleaseFile {
		origin: stanza.get("Origin").cloned(),
		label: stanza.get("Label").cloned(),
		suite: stanza.get("Suite").cloned(),
		codename: stanza.get("Codename").cloned(),
		components: words(stanza.get("Components")),
		architectures: words(stanza.get("Architectures")),
		sha256: parse_checksums(stanza.get("SHA256")),
		sha512: parse_checksums(stanza.get("SHA512")),
		fields: stanza.clone(),
	};
	if release.suite.is_none()
		|| release.components.is_empty()
		|| release.architectures.is_empty()
		|| release.sha256.is_empty()
	{
		bail!("Release file is missing required fields");
	}
	Ok(release)
}

fn hex(bytes: &[u8]) -> String {
	let mut output = String::with_capacity(bytes.len() * 2);
	for byte in bytes {
		use std::fmt::Write as _;
		let _ = write!(&mut output, "{byte:02x}");
	}
	output
}

impl ReleaseFile {
	pub fn checksum(&self, path: &str) -> Option<&FileChecksum> { self.sha256.get(path) }

	/// Returns true when `data` matches the listed SHA-256 hash and size.
	pub fn verify_sha256(&self, path: &str, data: &[u8]) -> bool {
		let Some(expected) = self.sha256.get(path) else {
			return false;
		};
		if expected.size != data.len() as u64 {
			return false;
		}
		hex(&Sha256::digest(data)) == expected.hash
	}

	pub fn checksum_sha512(&self, path: &str) -> Option<&FileChecksum> { self.sha512.get(path) }

	/// Returns true when `data` matches the listed SHA-512 hash and size.
	pub fn verify_sha512(&self, path: &str, data: &[u8]) -> bool {
		let Some(expected) = self.sha512.get(path) else {
			return false;
		};
		if expected.size != data.len() as u64 {
			return false;
		}
		hex(&Sha512::digest(data)) == expected.hash
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const RELEASE: &str = "Origin: Ubuntu\nLabel: Ubuntu\nSuite: noble\nCodename: \
	                       noble\nArchitectures: amd64 arm64\nComponents: main \
	                       restricted\nSHA256:\n \
	                       8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4 2 \
	                       main/binary-amd64/Packages.gz\n \
	                       0000000000000000000000000000000000000000000000000000000000000000 5 \
	                       main/binary-arm64/Packages.gz\n";

	#[test]
	fn parses_release_fields_and_checksums() {
		let release = parse_release(RELEASE).unwrap();
		assert_eq!(release.origin.as_deref(), Some("Ubuntu"));
		assert_eq!(release.suite.as_deref(), Some("noble"));
		assert_eq!(release.codename.as_deref(), Some("noble"));
		assert_eq!(release.architectures, ["amd64", "arm64"]);
		assert_eq!(release.components, ["main", "restricted"]);
		let checksum = release.checksum("main/binary-amd64/Packages.gz").unwrap();
		assert_eq!(checksum.size, 2);
		assert_eq!(
			checksum.hash,
			"8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4"
		);
	}

	#[test]
	fn verifies_sha256_and_size() {
		let release = parse_release(RELEASE).unwrap();
		assert!(release.verify_sha256("main/binary-amd64/Packages.gz", b"hi"));
		assert!(!release.verify_sha256("main/binary-amd64/Packages.gz", b"no"));
		assert!(!release.verify_sha256("main/binary-arm64/Packages.gz", b"hello"));
		assert!(!release.verify_sha256("missing", b"hi"));
	}

	#[test]
	fn parses_and_verifies_sha512_checksums() {
		let release_text = "Origin: Debian\nSuite: bookworm\nArchitectures: amd64\nComponents: main\nSHA256:\n \
		                     8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4 2 \
		                     main/binary-amd64/Packages\nSHA512:\n \
		                     150a14ed5bea6cc731cf86c41566ac427a8db48ef1b9fd626664b3bfbb99071fa4c922f33dde38719b8c8354e2b7ab9d77e0e67fc12843920a712e73d558e197 2 \
		                     main/binary-amd64/Packages\n";
		let release = parse_release(release_text).unwrap();
		assert!(release.verify_sha256("main/binary-amd64/Packages", b"hi"));
		assert!(release.verify_sha512("main/binary-amd64/Packages", b"hi"));
		assert!(!release.verify_sha512("main/binary-amd64/Packages", b"no"));
		assert!(!release.verify_sha512("missing", b"hi"));
		assert_eq!(
			release.checksum_sha512("main/binary-amd64/Packages").unwrap().size,
			2
		);
	}

	#[test]
	fn rejects_non_release_stanzas_and_accepts_inrelease() {
		assert!(parse_release("Origin: X\n").is_err());
		let inrelease = format!(
			"-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\n{RELEASE}\n-----BEGIN PGP \
			 SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----\n"
		);
		let release = parse_release(&inrelease).unwrap();
		assert_eq!(release.suite.as_deref(), Some("noble"));
	}
}
