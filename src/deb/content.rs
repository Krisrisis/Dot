//! Read-only inspection of a `.deb` archive's control and data members.
//!
//! This is the first piece of the future native package installer: it parses
//! `control.tar*` (control fields, `conffiles`, maintainer scripts) and walks
//! the headers of `data.tar*` to collect the file list, without extracting
//! files or executing any script.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, Cursor};

use anyhow::{Context, Result, anyhow};
use ar::Archive;
use indexmap::IndexMap;
use rust_apt::tagfile;
use tar::Archive as Tarchive;
use tar::EntryType;

use super::{Decompress, Reader};

const MAINTAINER_SCRIPTS: [&str; 5] = ["preinst", "postinst", "prerm", "postrm", "config"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentKind {
	File,
	Directory,
	Symlink,
	HardLink,
	Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentEntry {
	pub path: String,
	pub kind: ContentKind,
	pub size: u64,
	pub mode: u32,
	pub link_target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebContent {
	pub control: HashMap<String, String>,
	pub conffiles: Vec<String>,
	pub maintainer_scripts: IndexMap<String, String>,
	pub md5sums: BTreeMap<String, String>,
	pub entries: Vec<ContentEntry>,
	pub control_member: Option<String>,
	pub data_member: Option<String>,
}

impl DebContent {
	/// Reads and parses a `.deb` without extracting files or running scripts.
	pub async fn read(path: &str) -> Result<Self> {
		let path_owned = path.to_string();
		let (control_member, control_bytes, data_member, data_bytes) =
			tokio::task::spawn_blocking(move || read_members(&path_owned)).await??;

		let control_tar = decompress_if_needed(&control_member, control_bytes).await?;
		let data_tar = decompress_if_needed(&data_member, data_bytes).await?;

		let (control, conffiles, maintainer_scripts, md5sums) = parse_control_tar(&control_tar)?;
		let entries = parse_data_tar(&data_tar)?;

		Ok(Self {
			control,
			conffiles,
			maintainer_scripts,
			md5sums,
			entries,
			control_member: Some(control_member),
			data_member: Some(data_member),
		})
	}

	/// All paths present in the data archive (files, directories and links).
	pub fn paths(&self) -> Vec<&str> {
		self.entries.iter().map(|entry| entry.path.as_str()).collect()
	}

	/// Paths of regular files in the data archive.
	pub fn files(&self) -> Vec<&str> {
		self.entries
			.iter()
			.filter(|entry| entry.kind == ContentKind::File)
			.map(|entry| entry.path.as_str())
			.collect()
	}
}

fn normalize_path(path: &str) -> String {
	path.strip_prefix("./").unwrap_or(path).to_string()
}

/// Streams the ar archive once and returns the control/data member names and
/// raw bytes. The payload is not extracted; it is only buffered for the
/// header walk in this first read-only implementation.
fn read_members(path: &str) -> Result<(String, Vec<u8>, String, Vec<u8>)> {
	let file = File::open(path).with_context(|| format!("failed to open deb {path}"))?;
	let mut archive = Archive::new(BufReader::new(file));
	let mut control: Option<(String, Vec<u8>)> = None;
	let mut data: Option<(String, Vec<u8>)> = None;

	while let Some(entry) = archive.next_entry() {
		let mut entry = entry?;
		let name = std::str::from_utf8(entry.header().identifier())
			.context("invalid ar member name in deb")?
			.to_string();
		if name.starts_with("control.tar") && control.is_none() {
			control = Some((name, entry.read_vec()?));
		} else if name.starts_with("data.tar") && data.is_none() {
			data = Some((name, entry.read_vec()?));
		}
		if control.is_some() && data.is_some() {
			break;
		}
	}

	let (control_name, control_bytes) =
		control.ok_or_else(|| anyhow!("deb control archive is missing in {path}"))?;
	let (data_name, data_bytes) =
		data.ok_or_else(|| anyhow!("deb data archive is missing in {path}"))?;
	Ok((control_name, control_bytes, data_name, data_bytes))
}

async fn decompress_if_needed(name: &str, bytes: Vec<u8>) -> Result<Vec<u8>> {
	if name.ends_with(".tar") {
		Ok(bytes)
	} else {
		bytes.decompress().await
	}
}

fn parse_control_tar(
	data: &[u8],
) -> Result<(
	HashMap<String, String>,
	Vec<String>,
	IndexMap<String, String>,
	BTreeMap<String, String>,
)> {
	let mut control = HashMap::new();
	let mut conffiles = Vec::new();
	let mut scripts = IndexMap::new();
	let mut md5sums = BTreeMap::new();
	let mut tar = Tarchive::new(Cursor::new(data));

	for file in tar.entries()? {
		let mut entry = file?;
		let raw = entry.path()?.to_string_lossy().into_owned();
		let name = normalize_path(&raw);
		match name.as_str() {
			"control" => {
				let text = entry.read_string()?;
				if let Some(stanza) = tagfile::parse_tagfile(&text)?.into_iter().next() {
					control = stanza.into();
				}
			},
			"conffiles" => {
				let text = entry.read_string()?;
				conffiles = text
					.lines()
					.map(str::trim)
					.filter(|line| !line.is_empty() && !line.starts_with('#'))
					.map(|line| line.to_string())
					.collect::<Vec<String>>();
			},
			"md5sums" => {
				let text = entry.read_string()?;
				for line in text.lines() {
					let mut parts = line.split_whitespace();
					let (Some(hash), Some(path)) = (parts.next(), parts.next()) else {
						continue;
					};
					if hash.len() == 32 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
						md5sums.insert(normalize_path(path), hash.to_ascii_lowercase());
					}
				}
			},
			name if MAINTAINER_SCRIPTS.contains(&name) => {
				let bytes = entry.read_vec()?;
				scripts.insert(name.to_string(), String::from_utf8_lossy(&bytes).into_owned());
			},
			_ => {},
		}
	}

	Ok((control, conffiles, scripts, md5sums))
}

fn parse_data_tar(data: &[u8]) -> Result<Vec<ContentEntry>> {
	let mut entries = Vec::new();
	let mut tar = Tarchive::new(Cursor::new(data));
	for file in tar.entries()? {
		let entry = file?;
		let raw = entry.path()?.to_string_lossy().into_owned();
		let path = normalize_path(&raw);
		if path.is_empty() || path == "." {
			continue;
		}
		let kind = match entry.header().entry_type() {
			EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
				ContentKind::File
			},
			EntryType::Directory => ContentKind::Directory,
			EntryType::Symlink => ContentKind::Symlink,
			EntryType::Link => ContentKind::HardLink,
			_ => ContentKind::Other,
		};
		let link_target = if matches!(kind, ContentKind::Symlink | ContentKind::HardLink) {
			entry
				.link_name()?
				.map(|target| target.to_string_lossy().into_owned())
		} else {
			None
		};
		entries.push(ContentEntry {
			path,
			kind,
			size: entry.header().size().unwrap_or(0),
			mode: entry.header().mode().unwrap_or(0),
			link_target,
		});
	}
	Ok(entries)
}

#[cfg(test)]
mod tests {
	use std::io::Cursor;
	use std::path::PathBuf;
	use std::time::{SystemTime, UNIX_EPOCH};

	use async_compression::tokio::write::GzipEncoder;
	use tokio::io::AsyncWriteExt;

	use super::*;

	fn tar_with(entries: &[(&str, &[u8], EntryType)]) -> Vec<u8> {
		let mut builder = tar::Builder::new(Vec::new());
		for (path, data, kind) in entries {
			let mut header = tar::Header::new_gnu();
			header.set_size(data.len() as u64);
			header.set_mode(0o644);
			header.set_entry_type(*kind);
			if *kind == EntryType::Directory {
				header.set_size(0);
				header.set_mode(0o755);
			}
			if *kind == EntryType::Symlink {
				header.set_size(0);
				header.set_link_name("target").unwrap();
			}
			header.set_cksum();
			builder.append_data(&mut header, path, *data).unwrap();
		}
		builder.finish().unwrap();
		builder.into_inner().unwrap()
	}

	async fn gzip(data: &[u8]) -> Vec<u8> {
		let mut encoder = GzipEncoder::new(Vec::new());
		encoder.write_all(data).await.unwrap();
		encoder.shutdown().await.unwrap();
		encoder.into_inner()
	}

	async fn fixture() -> PathBuf {
		let control_tar = tar_with(&[
			(
				"./control",
				b"Package: demo\nVersion: 1.0\nArchitecture: all\n",
				EntryType::Regular,
			),
			(
				"./conffiles",
				b"/etc/demo.conf\n/etc/demo/extra.conf\n",
				EntryType::Regular,
			),
			("./postinst", b"#!/bin/sh\necho installed\n", EntryType::Regular),
			("./prerm", b"#!/bin/sh\necho removed\n", EntryType::Regular),
			(
				"./md5sums",
				b"9d7183f16acce70658f686ae7f1a4d20  usr/bin/demo\n",
				EntryType::Regular,
			),
		]);
		let data_tar = tar_with(&[
			("./usr/", b"", EntryType::Directory),
			("./usr/bin/demo", b"binary", EntryType::Regular),
			("./usr/bin/demo-link", b"", EntryType::Symlink),
		]);
		let control_gz = gzip(&control_tar).await;
		let data_gz = gzip(&data_tar).await;
		let mut builder = ar::Builder::new(Vec::new());
		for (name, data) in [
			(b"debian-binary".as_slice(), b"2.0\n".as_slice()),
			(b"control.tar.gz".as_slice(), control_gz.as_slice()),
			(b"data.tar.gz".as_slice(), data_gz.as_slice()),
		] {
			let header = ar::Header::new(name.to_vec(), data.len() as u64);
			builder.append(&header, Cursor::new(data)).unwrap();
		}
		let deb = builder.into_inner().unwrap();
		let id = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let path = std::env::temp_dir().join(format!("dot-deb-content-{id}.deb"));
		tokio::fs::write(&path, deb).await.unwrap();
		path
	}

	#[tokio::test]
	async fn reads_control_conffiles_scripts_and_data_file_list() {
		let path = fixture().await;
		let content = DebContent::read(path.to_str().unwrap()).await.unwrap();
		tokio::fs::remove_file(&path).await.ok();

		assert_eq!(content.control.get("Package").map(String::as_str), Some("demo"));
		assert_eq!(content.control.get("Version").map(String::as_str), Some("1.0"));
		assert_eq!(content.conffiles, vec!["/etc/demo.conf", "/etc/demo/extra.conf"]);
		assert!(content.maintainer_scripts.contains_key("postinst"));
		assert!(content.maintainer_scripts["postinst"].contains("echo installed"));
		assert!(content.maintainer_scripts.contains_key("prerm"));
		assert!(!content.maintainer_scripts.contains_key("preinst"));
		assert_eq!(
			content.md5sums.get("usr/bin/demo").map(String::as_str),
			Some("9d7183f16acce70658f686ae7f1a4d20")
		);
		assert_eq!(content.files(), vec!["usr/bin/demo"]);
		assert!(content.paths().contains(&"usr/bin/demo-link"));
		let link = content
			.entries
			.iter()
			.find(|entry| entry.path == "usr/bin/demo-link")
			.unwrap();
		assert_eq!(link.kind, ContentKind::Symlink);
		assert_eq!(link.link_target.as_deref(), Some("target"));
		assert_eq!(content.control_member.as_deref(), Some("control.tar.gz"));
		assert_eq!(content.data_member.as_deref(), Some("data.tar.gz"));
	}
}
