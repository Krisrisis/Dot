//! `Packages` index parsing (stage 1 of the Rust APT backend).
//!
//! Reads uncompressed or gzip/xz/zstd compressed `Packages` files produced by
//! `apt update` and turns each stanza into a typed [`PackageRecord`]. Stanzas
//! without a parseable `Package`/`Version`/`Architecture` triple are counted
//! as skipped instead of aborting the whole index.

use std::path::Path;

use anyhow::{Context, Result};
use indexmap::IndexMap;

use super::deb822::stanzas_lenient;
use super::version::DebianVersion;
use crate::deb::Decompress;

/// One binary package entry from a `Packages` index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageRecord {
	pub package: String,
	pub version: DebianVersion,
	pub architecture: String,
	pub filename: Option<String>,
	pub size: Option<u64>,
	pub sha256: Option<String>,
	pub depends: Option<String>,
	pub fields: IndexMap<String, String>,
}

/// Result of parsing one index file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedIndex {
	pub packages: Vec<PackageRecord>,
	pub skipped: usize,
}

/// Parses plain-text `Packages` content.
pub fn parse_packages(text: &str) -> ParsedIndex {
	let mut index = ParsedIndex::default();
	for stanza in stanzas_lenient(text) {
		let Some(package) = stanza.get("Package").cloned() else {
			index.skipped += 1;
			continue;
		};
		let Some(version) = stanza
			.get("Version")
			.and_then(|value| DebianVersion::parse(value).ok())
		else {
			index.skipped += 1;
			continue;
		};
		let Some(architecture) = stanza.get("Architecture").cloned() else {
			index.skipped += 1;
			continue;
		};
		index.packages.push(PackageRecord {
			package,
			version,
			architecture,
			filename: stanza.get("Filename").cloned(),
			size: stanza
				.get("Size")
				.and_then(|value| value.trim().parse::<u64>().ok()),
			sha256: stanza.get("SHA256").cloned(),
			depends: stanza.get("Depends").cloned(),
			fields: stanza,
		});
	}
	index
}

fn is_compressed(bytes: &[u8]) -> bool {
	bytes.starts_with(&[0x1F, 0x8B])
		|| bytes.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00])
		|| bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD])
}

/// Reads and parses a `Packages` index file (plain, `.gz`, `.xz` or `.zst`).
pub async fn read_index(path: &Path) -> Result<ParsedIndex> {
	let raw = tokio::fs::read(path)
		.await
		.with_context(|| format!("failed to read package index {}", path.display()))?;
	let bytes = if is_compressed(&raw) {
		raw.decompress()
			.await
			.with_context(|| format!("failed to decompress package index {}", path.display()))?
	} else {
		raw
	};
	let text = std::str::from_utf8(&bytes)
		.with_context(|| format!("package index {} is not valid UTF-8", path.display()))?;
	Ok(parse_packages(text))
}

#[cfg(test)]
mod tests {
	use super::*;

	const SAMPLE: &str = "Package: bash\nVersion: 5.2-2+deb12u1\nArchitecture: amd64\nFilename: \
	                      pool/main/b/bash/bash_5.2-2+deb12u1_amd64.deb\nSize: 1447856\nSHA256: \
	                      abc123\nDepends: base-files (>= 2.1), libc6 (>= 2.36)\nDescription: GNU \
	                      Bourne Again SHell\n Bash is an sh-compatible command language.\n .\n \
	                      More text.\n\nPackage: broken\nVersion: not a version\nArchitecture: \
	                      amd64\n\nPackage: hello\nVersion: 1:2.10-3\nArchitecture: \
	                      all\nFilename: pool/main/h/hello/hello_2.10-3_all.deb\nSize: 54234\n";

	#[test]
	fn parses_packages_stanzas_and_skips_invalid_entries() {
		let index = parse_packages(SAMPLE);
		assert_eq!(index.packages.len(), 2);
		assert_eq!(index.skipped, 1);

		let bash = &index.packages[0];
		assert_eq!(bash.package, "bash");
		assert_eq!(bash.version.as_str(), "5.2-2+deb12u1");
		assert_eq!(bash.architecture, "amd64");
		assert_eq!(bash.size, Some(1_447_856));
		assert_eq!(bash.sha256.as_deref(), Some("abc123"));
		assert_eq!(
			bash.depends.as_deref(),
			Some("base-files (>= 2.1), libc6 (>= 2.36)")
		);
		assert!(bash.fields["Description"].contains("sh-compatible"));
		assert!(bash.fields["Description"].contains("More text."));

		let hello = &index.packages[1];
		assert_eq!(hello.version.epoch(), 1);
		assert_eq!(hello.version.upstream(), "2.10");
		assert_eq!(hello.version.revision(), Some("3"));
	}

	#[tokio::test]
	async fn reads_gzip_compressed_index() {
		use async_compression::tokio::write::GzipEncoder;
		use tokio::io::AsyncWriteExt;

		let mut encoder = GzipEncoder::new(Vec::new());
		encoder.write_all(SAMPLE.as_bytes()).await.unwrap();
		encoder.shutdown().await.unwrap();
		let compressed = encoder.into_inner();

		let dir = std::env::temp_dir().join(format!("dot-backend-index-{}", std::process::id()));
		tokio::fs::create_dir_all(&dir).await.unwrap();
		let path = dir.join("Packages.gz");
		tokio::fs::write(&path, compressed).await.unwrap();
		let index = read_index(&path).await.unwrap();
		tokio::fs::remove_dir_all(&dir).await.ok();

		assert_eq!(index.packages.len(), 2);
		assert_eq!(index.skipped, 1);
	}
}
