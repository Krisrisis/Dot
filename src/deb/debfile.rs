use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor};

use anyhow::{Result, anyhow};
use ar::Archive;
use rust_apt::tagfile;
use serde::{Deserialize, Serialize};
use tar::Archive as Tarchive;

use super::{Decompress, Reader};
use crate::t;

#[derive(Debug, Serialize, Deserialize)]
pub struct DebFile {
	pub path: String,
	/// Parsed control fields from the archive's control tarball
	pub control: HashMap<String, String>,
}

/// Reads only the control tarball member from the `.deb` ar archive.
///
/// The archive is streamed from disk. `data.tar*` members are never buffered,
/// and the loop stops as soon as a control archive has been found, so the
/// memory cost stays bounded by the (small) control archive size regardless of
/// how large the payload is.
fn read_control_member(path: &str) -> Result<(String, Vec<u8>)> {
	let file = File::open(path)?;
	let mut archive = Archive::new(BufReader::new(file));

	while let Some(entry) = archive.next_entry() {
		let mut entry = entry?;
		let tarball = std::str::from_utf8(entry.header().identifier())?.to_string();
		if !tarball.starts_with("control.tar") {
			// Dropping the entry consumes the member without buffering it in
			// memory (debian-binary or an unusually ordered data.tar*).
			continue;
		}
		let data = entry.read_vec()?;
		return Ok((tarball, data));
	}

	Err(anyhow!(t!("deb-control-missing", "path" => path)))
}

fn parse_control_tar(data: &[u8]) -> Result<Option<HashMap<String, String>>> {
	let mut tar = Tarchive::new(Cursor::new(data));
	for file in tar.entries()? {
		let mut entry = file?;
		let path = entry.path()?;
		if path.as_os_str() != "./control" && path.as_os_str() != "control" {
			continue;
		}

		return Ok(tagfile::parse_tagfile(&entry.read_string()?)?
			.into_iter()
			.next()
			.map(Into::into));
	}
	Ok(None)
}

impl DebFile {
	pub async fn new(path: String) -> Result<DebFile> {
		let path_for_read = path.clone();
		let (tarball, data) =
			tokio::task::spawn_blocking(move || read_control_member(&path_for_read)).await??;
		let data = if tarball == "control.tar" { data } else { data.decompress().await? };
		let control = parse_control_tar(&data)?
			.ok_or_else(|| anyhow!(t!("deb-control-missing", "path" => &path)))?;

		Ok(DebFile { path, control })
	}

	pub fn name(&self) -> &str {
		self.control
			.get("Package")
			.map(String::as_str)
			.unwrap_or("")
	}

	pub fn version(&self) -> &str {
		self.control
			.get("Version")
			.map(String::as_str)
			.unwrap_or("")
	}
}

#[cfg(test)]
mod tests {
	use std::io::Cursor;
	use std::path::PathBuf;
	use std::time::{SystemTime, UNIX_EPOCH};

	use async_compression::tokio::write::{GzipEncoder, XzEncoder, ZstdEncoder};
	use tokio::fs;
	use tokio::io::AsyncWriteExt;

	use super::*;

	enum ControlArchive {
		Raw,
		Gzip,
		Xz,
		Zstd,
	}

	impl ControlArchive {
		fn filename(&self) -> &'static [u8] {
			match self {
				Self::Raw => b"control.tar",
				Self::Gzip => b"control.tar.gz",
				Self::Xz => b"control.tar.xz",
				Self::Zstd => b"control.tar.zst",
			}
		}

		fn label(&self) -> &'static str {
			match self {
				Self::Raw => "raw",
				Self::Gzip => "gz",
				Self::Xz => "xz",
				Self::Zstd => "zst",
			}
		}
	}

	fn control_tar() -> Vec<u8> {
		let control = b"Package: demo\nVersion: 1.0\nArchitecture: all\n";
		let mut data = Vec::new();
		{
			let mut builder = tar::Builder::new(&mut data);
			let mut header = tar::Header::new_gnu();
			header.set_size(control.len() as u64);
			header.set_mode(0o644);
			header.set_cksum();
			builder
				.append_data(&mut header, "./control", control.as_slice())
				.unwrap();
			builder.finish().unwrap();
		}
		data
	}

	async fn compress_control(kind: &ControlArchive, data: &[u8]) -> Vec<u8> {
		match kind {
			ControlArchive::Raw => data.to_vec(),
			ControlArchive::Gzip => {
				let mut encoder = GzipEncoder::new(Vec::new());
				encoder.write_all(data).await.unwrap();
				encoder.shutdown().await.unwrap();
				encoder.into_inner()
			},
			ControlArchive::Xz => {
				let mut encoder = XzEncoder::new(Vec::new());
				encoder.write_all(data).await.unwrap();
				encoder.shutdown().await.unwrap();
				encoder.into_inner()
			},
			ControlArchive::Zstd => {
				let mut encoder = ZstdEncoder::new(Vec::new());
				encoder.write_all(data).await.unwrap();
				encoder.shutdown().await.unwrap();
				encoder.into_inner()
			},
		}
	}

	async fn write_deb_fixture(kind: ControlArchive) -> PathBuf {
		let control = compress_control(&kind, &control_tar()).await;
		let mut builder = ar::Builder::new(Vec::new());
		for (name, data) in [
			(b"debian-binary".as_slice(), b"2.0\n".as_slice()),
			(kind.filename(), control.as_slice()),
		] {
			let header = ar::Header::new(name.to_vec(), data.len() as u64);
			builder.append(&header, Cursor::new(data)).unwrap();
		}
		let deb = builder.into_inner().unwrap();

		let id = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let path = std::env::temp_dir().join(format!("dot-debfile-{}-{id}.deb", kind.label()));
		fs::write(&path, deb).await.unwrap();
		path
	}

	#[tokio::test]
	async fn debfile_reads_raw_control_tar() {
		let path = write_deb_fixture(ControlArchive::Raw).await;

		let deb = DebFile::new(path.to_string_lossy().into_owned())
			.await
			.unwrap();
		fs::remove_file(&path).await.unwrap();

		assert_eq!(deb.name(), "demo");
		assert_eq!(deb.version(), "1.0");
	}

	#[tokio::test]
	async fn debfile_reads_gzip_control_tar() {
		let path = write_deb_fixture(ControlArchive::Gzip).await;

		let deb = DebFile::new(path.to_string_lossy().into_owned())
			.await
			.unwrap();
		fs::remove_file(&path).await.unwrap();

		assert_eq!(deb.name(), "demo");
		assert_eq!(deb.version(), "1.0");
	}

	#[tokio::test]
	async fn debfile_reads_xz_control_tar() {
		let path = write_deb_fixture(ControlArchive::Xz).await;

		let deb = DebFile::new(path.to_string_lossy().into_owned())
			.await
			.unwrap();
		fs::remove_file(&path).await.unwrap();

		assert_eq!(deb.name(), "demo");
		assert_eq!(deb.version(), "1.0");
	}

	#[tokio::test]
	async fn debfile_reads_zstd_control_tar() {
		let path = write_deb_fixture(ControlArchive::Zstd).await;

		let deb = DebFile::new(path.to_string_lossy().into_owned())
			.await
			.unwrap();
		fs::remove_file(&path).await.unwrap();

		assert_eq!(deb.name(), "demo");
		assert_eq!(deb.version(), "1.0");
	}

	#[tokio::test]
	async fn debfile_streams_past_payload_members() {
		let control = compress_control(&ControlArchive::Gzip, &control_tar()).await;
		let payload = vec![0xAB_u8; 2 * 1024 * 1024];
		let mut builder = ar::Builder::new(Vec::new());
		for (name, data) in [
			(b"debian-binary".as_slice(), b"2.0\n".as_slice()),
			(b"data.tar".as_slice(), payload.as_slice()),
			(ControlArchive::Gzip.filename(), control.as_slice()),
		] {
			let header = ar::Header::new(name.to_vec(), data.len() as u64);
			builder.append(&header, Cursor::new(data)).unwrap();
		}
		let deb = builder.into_inner().unwrap();
		let id = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let path = std::env::temp_dir().join(format!("dot-debfile-stream-{id}.deb"));
		fs::write(&path, deb).await.unwrap();

		let deb = DebFile::new(path.to_string_lossy().into_owned())
			.await
			.unwrap();
		fs::remove_file(&path).await.unwrap();

		assert_eq!(deb.name(), "demo");
		assert_eq!(deb.version(), "1.0");
	}
}
