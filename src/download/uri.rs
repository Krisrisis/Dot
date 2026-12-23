use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rust_apt::Version;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use super::Downloader;
use super::auth::AuthConf;
use super::downloader::Message;
use crate::config::{Config, Paths, Theme, color};
use crate::download::DomainMap;
use crate::fs::AsyncFs;
use crate::hashsum::{self, HashSum};
use crate::t;
use crate::util::{DOMAIN, get_pkg_name};

#[derive(Debug)]
pub(crate) struct HttpStatusFailure {
	pub status: u16,
}

impl std::fmt::Display for HttpStatusFailure {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "HTTP status {}", self.status)
	}
}

impl std::error::Error for HttpStatusFailure {}

#[derive(Serialize)]
pub struct Uri {
	pub uris: VecDeque<String>,
	pub size: usize,
	pub archive: PathBuf,
	pub partial: PathBuf,
	pub hash: Option<HashSum>,
	pub filename: String,
	retries: usize,
	#[serde(skip)]
	bytes_downloaded: usize,
	#[serde(skip)]
	pub client: reqwest::Client,
	#[serde(skip)]
	auth: AuthConf,
	#[serde(skip)]
	pub tx: mpsc::UnboundedSender<Message>,
}

impl Uri {
	pub(crate) async fn required_download_size(&self) -> Result<u64> {
		if !self.archive.exists() {
			return Ok(self.size as u64);
		}

		let Some(hash) = &self.hash else {
			return Ok(self.size as u64);
		};

		let actual = HashSum::from_path(&self.archive, hash.str_type()).await?;
		Ok(if &actual == hash { 0 } else { self.size as u64 })
	}

	pub async fn from_version<'a>(
		downloader: &mut Downloader,
		version: &'a Version<'a>,
		archive: &Path,
	) -> Result<Uri> {
		let uris = downloader
			.filter
			.uris(version, archive, &downloader.client, &downloader.auth)
			.await?;
		let size = version.size() as usize;
		let filename = get_pkg_name(version);
		let hash = hashsum::get_hash(version)?;
		Ok(Self::new(downloader, uris, size, filename, Some(hash)))
	}

	pub fn new(
		downloader: &Downloader,
		uris: VecDeque<String>,
		size: usize,
		filename: String,
		hash: Option<HashSum>,
	) -> Uri {
		let archive = downloader.archive_dir.join(&filename);
		let partial = downloader.partial_dir.join(&filename);
		Self {
			uris,
			size,
			archive,
			partial,
			hash,
			filename,
			retries: 0,
			bytes_downloaded: 0,
			client: downloader.client.clone(),
			auth: downloader.auth.clone(),
			tx: downloader.tx.clone(),
		}
	}

	pub fn to_json(&self) -> Result<String> { Ok(serde_json::to_string_pretty(self)?) }

	/// Warning: If URI has None for hash_value this will not error
	/// Ensure that you make sure that it has Some(hash_string)
	async fn check_hash(&self, other: &HashSum) -> Result<()> {
		let Some(hash) = &self.hash else {
			return Ok(());
		};

		self.tx.send(Message::Debug(format!(
			"'{}':\n    Expected: {hash:?}\n    Downloaded: {other:?}",
			self.filename
		)))?;

		if other == hash {
			self.tx.send(Message::Debug("hash matched!".to_string()))?;
			return Ok(());
		}
		self.partial.remove().await?;

		self.tx.send(Message::Exit)?;
		bail!("{}", t!("download-checksum", "file" => &self.filename));
	}

	pub(crate) fn candidate_domains(&self) -> Vec<String> {
		let mut domains = Vec::new();
		for url in &self.uris {
			if let Some(domain) = DOMAIN
				.captures(url)
				.and_then(|captures| captures.get(1))
				.map(|domain| domain.as_str().to_string())
				&& !domains.contains(&domain)
			{
				domains.push(domain);
			}
		}
		domains
	}

	/// Waits until one of this package's mirrors has an available connection.
	async fn acquire_uri(&mut self, domains: &DomainMap) -> Option<(String, Arc<str>)> {
		let candidates = self.candidate_domains();
		let domain = domains.acquire(&self.filename, &candidates).await?;
		let Some(index) = self.uris.iter().position(|url| {
			DOMAIN
				.captures(url)
				.and_then(|captures| captures.get(1))
				.is_some_and(|candidate| candidate.as_str() == domain)
		}) else {
			domains.remove(&domain, &self.filename).await;
			return None;
		};
		let url = self.uris.remove(index)?;
		Some((url, domain.into()))
	}

	pub async fn download(mut self, domains: DomainMap) -> Result<Uri> {
		// First check if the file already exists on disk.
		if self.archive.exists() {
			if let Some(hash) = &self.hash {
				self.tx.send(Message::Debug(format!(
					"{:?} exists, checking hash",
					self.archive
				)))?;

				if hash == &HashSum::from_path(&self.archive, hash.str_type()).await? {
					if self.size == 0 {
						self.size = usize::try_from(std::fs::metadata(&self.archive)?.len())?;
						self.tx.send(Message::AddTotal(self.size))?;
					}
					self.tx.send(Message::Update {
						bytes: self.size,
						domain: None,
					})?;
					domains.cancel(&self.filename).await;
					self.tx.send(Message::Finished(self.filename.clone()))?;
					return Ok(self);
				}
			}
			// Async remove hangs for some reason.
			// Remove the file unconditionally since it's planned to download
			std::fs::remove_file(&self.archive)
				.with_context(|| t!("file-remove", "path" => format!("{:?}", self.archive)))?;
		}

		let mut final_errors: Vec<(String, String)> = Vec::new();
		while let Some((url, domain)) = self.acquire_uri(&domains).await {
			self.retries = 0;

			self.tx.send(Message::Debug(t!(
				"download-select-domain",
				"domain" => &*domain,
				"file" => &self.filename
			)))?;

			let mut mirror_unhealthy = false;
			while self.retries <= 3 {
				self.tx.send(Message::Verbose(t!(
					"download-start",
					"uri" => &url,
					"retries" => self.retries
				)))?;
				self.bytes_downloaded = 0;
				match self.download_file(&url).await {
					Ok(hash) => {
						domains.remove(&domain, &self.filename).await;

						// Compare the hash from downloaded file against a known
						// good hash. Removes the file on disk if it
						// doesn't match.
						self.check_hash(&hash).await?;

						// Move the good file from partial to the archive dir.
						self.partial.rename(&self.archive).await?;
						self.tx.send(Message::Verbose(t!(
							"download-finished",
							"uri" => &url
						)))?;

						self.tx.send(Message::Finished(self.filename.clone()))?;
						return Ok(self);
					},
					Err(err) => {
						let status = err
							.chain()
							.find_map(|cause| cause.downcast_ref::<HttpStatusFailure>())
							.map(|failure| failure.status);
						let protocol_error = err.chain().any(|cause| cause.is::<reqwest::Error>());
						let deterministic =
							matches!(status, Some(400 | 401 | 403 | 404 | 405 | 410 | 451));
						self.retries += 1;
						let error_key = super::downloader::download_error_key(&err);
						final_errors.push((domain.to_string(), error_key));
						self.tx.send(Message::NonFatal {
							error: err,
							bytes: self.bytes_downloaded,
							domain: domain.clone(),
						})?;

						// Deterministic HTTP errors (for example 403 Forbidden)
						// will not improve by retrying the same URL. Network
						// and server failures fail over to the next mirror
						// immediately.
						if deterministic || protocol_error || status.is_some() {
							mirror_unhealthy = true;
							break;
						}
						continue;
					},
				}
			}
			domains.remove(&domain, &self.filename).await;
			if mirror_unhealthy {
				domains.mark_unhealthy(&domain).await;
			}
		}
		// Only a URI that exhausted every mirror is a real failure.
		// Intermediate failed attempts (recovered by a retry or mirror
		// failover) are reported to the run loop only for byte accounting,
		// never as final errors.
		if !final_errors.is_empty() {
			self.tx
				.send(Message::Failed(std::mem::take(&mut final_errors)))?;
		}
		self.tx.send(Message::Exit)?;
		bail!("{}", t!("download-no-uris", "file" => &self.filename))
	}

	/// Downloads the file and returns the hash
	pub async fn download_file(&mut self, url: &str) -> Result<HashSum> {
		let domain = DOMAIN
			.captures(url)
			.and_then(|captures| captures.get(1))
			.map(|domain| Arc::<str>::from(domain.as_str()));

		// Initiate http(s) connection
		let mut response = self
			.auth
			.get(&self.client, url)
			.send()
			.await
			.context(t!("download-get"))?;
		if !response.status().is_success() {
			let status = response.status().as_u16();
			return Err(anyhow::Error::new(HttpStatusFailure { status })
				.context(t!("download-request-failed", "uri" => url)));
		}

		if self.size == 0
			&& let Some(size) = response
				.content_length()
				.and_then(|size| usize::try_from(size).ok())
		{
			self.size = size;
			self.tx.send(Message::AddTotal(size))?;
		}

		// Get a mutable writer for our outfile.
		let mut writer = self.partial.open_writer().await?;

		let default_hash = HashSum::Sha512(String::new());
		let hash_type = self.hash.as_ref().unwrap_or(&default_hash).str_type();
		let mut hasher = hashsum::get_hasher(hash_type)?;

		// Accumulate incoming chunks and only write them to disk and report
		// them to the progress channel when a size or time bound is reached.
		// Disk writes and speed samples therefore happen in coarse batches
		// instead of chasing every network chunk, which keeps throughput and
		// ETA estimates stable. Bytes are counted only after the batched write
		// succeeds, so rollback accounting in the main loop stays exact.
		const WRITE_BATCH_BYTES: usize = 256 * 1024;
		const WRITE_BATCH_INTERVAL: Duration = Duration::from_millis(100);
		let mut batch: Vec<u8> = Vec::with_capacity(WRITE_BATCH_BYTES);
		let mut last_flush = Instant::now();
		let stream_result: Result<()> = async {
			while let Some(chunk) = response
				.chunk()
				.await
				.with_context(|| t!("download-stream-failed", "uri" => url))?
			{
				batch.extend_from_slice(&chunk);
				if batch.len() >= WRITE_BATCH_BYTES || last_flush.elapsed() >= WRITE_BATCH_INTERVAL
				{
					flush_download_batch(
						&mut batch,
						&mut writer,
						&mut hasher,
						&mut self.bytes_downloaded,
						&self.tx,
						&domain,
					)
					.await?;
					last_flush = Instant::now();
				}
			}
			Ok(())
		}
		.await;

		if stream_result.is_ok() && !batch.is_empty() {
			flush_download_batch(
				&mut batch,
				&mut writer,
				&mut hasher,
				&mut self.bytes_downloaded,
				&self.tx,
				&domain,
			)
			.await?;
		}
		stream_result?;
		writer.flush().await?;

		if self.size == 0 {
			self.size = self.bytes_downloaded;
			self.tx.send(Message::AddTotal(self.size))?;
		}

		Ok(hasher.finalize_hashsum())
	}
}

/// Writes one buffered transfer batch to disk and only then counts, hashes and
/// reports it. Keeping these steps together means a failed write never inflates
/// the reported progress or the bytes eligible for rollback.
async fn flush_download_batch(
	batch: &mut Vec<u8>,
	writer: &mut tokio::io::BufWriter<tokio::fs::File>,
	hasher: &mut hashsum::Hasher,
	bytes_downloaded: &mut usize,
	tx: &mpsc::UnboundedSender<Message>,
	domain: &Option<Arc<str>>,
) -> Result<()> {
	if batch.is_empty() {
		return Ok(());
	}
	writer.write_all(batch).await?;
	let bytes = batch.len();
	*bytes_downloaded += bytes;
	hasher.update(batch);
	tx.send(Message::Update {
		bytes,
		domain: domain.clone(),
	})?;
	batch.clear();
	Ok(())
}

/// Joins a mirror/source base with a package path without producing duplicate
/// or missing slashes. `base` keeps its scheme and host intact.
fn join_uri_path(base: &str, path: &str) -> String {
	format!(
		"{}/{}",
		base.trim_end_matches('/'),
		path.trim_start_matches('/')
	)
}

/// Decodes percent-encoded RFC 3986 unreserved characters (notably `%7e`
/// for `~`) so mirrors that treat encoded and literal forms differently do
/// not reject a valid package path. Reserved characters stay encoded.
fn normalize_uri_encoding(uri: &str) -> String {
	fn hex(byte: u8) -> Option<u8> {
		match byte {
			b'0'..=b'9' => Some(byte - b'0'),
			b'a'..=b'f' => Some(byte - b'a' + 10),
			b'A'..=b'F' => Some(byte - b'A' + 10),
			_ => None,
		}
	}
	fn is_unreserved(byte: u8) -> bool {
		byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
	}
	let bytes = uri.as_bytes();
	let mut out = String::with_capacity(uri.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%' && i + 2 < bytes.len()
			&& let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
		{
			let decoded = (high << 4) | low;
			if is_unreserved(decoded) {
				out.push(decoded as char);
				i += 3;
				continue;
			}
		}
		// Copy one UTF-8 scalar (or byte) unchanged.
		let ch = uri[i..].chars().next().expect("valid char boundary");
		out.push(ch);
		i += ch.len_utf8();
	}
	out
}

fn normalized_base(base: &str) -> String {
	let trimmed = base.trim().trim_end_matches('/');
	if let Ok(url) = reqwest::Url::parse(trimmed) {
		let host = url.host_str().unwrap_or("").to_ascii_lowercase();
		let mut normalized = format!(
			"{}://{}",
			url.scheme().to_ascii_lowercase(),
			host
		);
		if let Some(port) = url.port() {
			normalized.push_str(&format!(":{port}"));
		}
		normalized.push_str(url.path().trim_end_matches('/'));
		normalized
	} else {
		trimmed.to_ascii_lowercase()
	}
}

fn bases_match(a: &str, b: &str) -> bool { normalized_base(a) == normalized_base(b) }

/// Orders download candidates so preferred (`dot fetch`) mirrors come first,
/// while keeping every other configured source as a failover candidate.
fn order_candidates(
	candidates: Vec<(String, String, bool)>,
	preferred: &[String],
) -> VecDeque<String> {
	let preferred_active = !preferred.is_empty()
		&& candidates.iter().any(|(base, _, local)| {
			!local && preferred.iter().any(|item| bases_match(base, item))
		});
	let mut preferred_uris = VecDeque::new();
	let mut fallback_uris = VecDeque::new();
	let mut seen = HashSet::new();
	for (base, uri, local) in candidates {
		let uri = normalize_uri_encoding(&uri);
		if !seen.insert(uri.clone()) {
			continue;
		}
		if preferred_active && !local && preferred.iter().any(|item| bases_match(&base, item)) {
			preferred_uris.push_back(uri);
		} else {
			fallback_uris.push_back(uri);
		}
	}
	preferred_uris.extend(fallback_uris);
	preferred_uris
}

pub struct UriFilter {
	mirrors: HashMap<String, String>,
	pub untrusted: HashSet<String>,
	preferred: Vec<String>,
}

impl UriFilter {
	pub fn with_preferred(preferred: Vec<String>) -> UriFilter {
		UriFilter {
			mirrors: HashMap::new(),
			untrusted: HashSet::new(),
			preferred,
		}
	}

	pub fn add_untrusted(&mut self, item: &str) {
		self.untrusted
			.insert(color::color!(Theme::Error, item).to_string());
	}

	/// Filter Uris from a package version.
	/// This will normalize different kinds of possible Uris
	/// Which are not http.
	async fn uris<'a>(
		&mut self,
		version: &'a Version<'a>,
		archive: &Path,
		client: &reqwest::Client,
		auth: &AuthConf,
	) -> Result<VecDeque<String>> {
		let mut candidates: Vec<(String, String, bool)> = Vec::new();

		for vf in version.version_files() {
			let pf = vf.package_file();

			if !pf.is_downloadable() {
				continue;
			}

			// Make sure the File is trusted.
			if !pf.index_file().is_trusted() {
				// Erroring is handled later if there are any untrusted URIs
				self.add_untrusted(version.parent().name());
			}

			let package_filename = vf.lookup().filename();
			let archive_base = pf.index_file().archive_uri("");
			let uri = pf.index_file().archive_uri(&package_filename);
			let local = uri.starts_with("file:");

			// Any real files should be copied into the Archive directory for
			// use
			if let Some(path) = uri.strip_prefix("file:").map(Path::new) {
				let Some(filename) = path.file_name() else {
					bail!("{}", t!("download-filename", "path" => format!("{path:?}")))
				};
				path.cp(archive.join(filename)).await?;
			}

			if let Some(location) = mirror_location(&archive_base)
				&& let Some(package_path) = uri.strip_prefix(&archive_base)
			{
				if !self.mirrors.contains_key(&location) {
					self.add_to_mirrors(client, auth, &location).await?;
				};

				if let Some(mirrors) = self.mirrors.get(&location) {
					let mut expanded = VecDeque::new();
					add_mirror_uris(mirrors, package_path.trim_start_matches('/'), &mut expanded);
					for mirror_uri in expanded {
						candidates.push((archive_base.clone(), mirror_uri, false));
					}
					continue;
				}
			}
			// If none of the conditions meet then we just add it to the uris
			candidates.push((archive_base, uri, local));
		}

		Ok(order_candidates(candidates, &self.preferred))
	}

	async fn add_to_mirrors(
		&mut self,
		client: &reqwest::Client,
		auth: &AuthConf,
		location: &str,
	) -> Result<()> {
		self.mirrors.insert(
			location.to_string(),
			match location.strip_prefix("file:") {
				Some(path) => Path::new(path).read_string().await?,
				None => {
					auth.get(client, location)
						.send()
						.await?
						.error_for_status()?
						.text()
						.await?
				},
			},
		);
		Ok(())
	}
}

fn add_mirror_uris(mirrors: &str, package_filename: &str, uris: &mut VecDeque<String>) {
	for line in mirrors.lines() {
		if let Some(mirror) = line.split_ascii_whitespace().next()
			&& !mirror.starts_with('#')
		{
			let joined = join_uri_path(mirror, package_filename);
			uris.push_back(normalize_uri_encoding(&joined));
		}
	}
}

fn mirror_location(uri: &str) -> Option<String> {
	let location = uri.trim_end_matches('/');

	if let Some(location) = location.strip_prefix("mirror://") {
		return Some(format!("http://{location}"));
	}

	location
		.strip_prefix("mirror+")
		.filter(|location| {
			location.starts_with("http://")
				|| location.starts_with("https://")
				|| location.starts_with("file:")
		})
		.map(str::to_string)
}

/// Reads the selected URIs from `/etc/apt/sources.list.d/dot.sources` so
/// package downloads prefer the mirrors chosen by `dot fetch`.
pub(crate) fn preferred_mirror_bases(config: &Config) -> Vec<String> {
	let path = config.get_path(&Paths::DotSources);
	let Ok(data) = std::fs::read_to_string(path) else {
		return Vec::new();
	};
	parse_preferred_bases(&data, crate::backend::mode(config))
}

fn parse_preferred_bases(data: &str, mode: crate::backend::BackendMode) -> Vec<String> {
	// Prefer the Rust backend parser (0.20.0+); fall back to the libapt based
	// tagfile parser when the new parser rejects the file.
	let rust_uris = if mode.uses_rust() {
		match crate::backend::sources::parse_deb822(data) {
			Ok(entries) => Some(
				entries
					.into_iter()
					.filter(|entry| entry.enabled)
					.flat_map(|entry| entry.uris)
					.collect::<Vec<_>>(),
			),
			Err(error) => {
				crate::debug!("Rust source parser rejected dot.sources, falling back: {error:#}");
				None
			},
		}
	} else {
		None
	};
	let uris = match rust_uris {
		Some(uris) => uris,
		None => parse_legacy_bases(data),
	};

	let mut bases: Vec<String> = Vec::new();
	for uri in uris {
		if !(uri.starts_with("http://") || uri.starts_with("https://")) {
			continue;
		}
		let normalized = format!("{}/", uri.trim_end_matches('/'));
		if !bases.contains(&normalized) {
			bases.push(normalized);
		}
	}
	bases
}

fn parse_legacy_bases(data: &str) -> Vec<String> {
	let Ok(sections) = rust_apt::tagfile::parse_tagfile(data) else {
		return Vec::new();
	};
	let mut uris = Vec::new();
	for section in sections {
		let Some(value) = section.get("URIs") else {
			continue;
		};
		uris.extend(value.split_whitespace().map(str::to_string));
	}
	uris
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	#[tokio::test]
	async fn print_uris_json_golden_has_no_render_decoration() {
		use crate::render::test_support::assert_snapshot;

		let (tx, _rx) = mpsc::unbounded_channel();
		let uri = Uri {
			uris: VecDeque::from([
				"https://mirror.example/ubuntu/pool/main/d/demo/demo_1.0_amd64.deb".to_string(),
				"http://archive.ubuntu.com/ubuntu/pool/main/d/demo/demo_1.0_amd64.deb".to_string(),
			]),
			size: 2_097_152,
			archive: PathBuf::from("/var/cache/apt/archives/demo_1.0_amd64.deb"),
			partial: PathBuf::from("/var/cache/apt/archives/partial/demo_1.0_amd64.deb"),
			hash: Some(HashSum::Sha256("ab".repeat(32))),
			filename: "demo_1.0_amd64.deb".to_string(),
			retries: 0,
			bytes_downloaded: 0,
			client: reqwest::Client::new(),
			auth: AuthConf::default(),
			tx,
		};
		let json = uri.to_json().unwrap();
		assert!(serde_json::from_str::<serde_json::Value>(&json).is_ok());
		assert!(!json.contains('\x1b'));
		assert!(!json.contains('╭'));
		assert!(!json.contains('─'));
		assert_snapshot("machine/print_uris.json", &format!("{json}\n"));
	}

	use super::*;
	use crate::config::Config;

	#[test]
	fn mirror_sources_are_normalized_and_expanded() {
		for (source, expected) in [
			("mirror://host/list", "http://host/list"),
			("mirror+http://host/list", "http://host/list"),
			("mirror+https://host/list", "https://host/list"),
			("mirror+file:/tmp/list", "file:/tmp/list"),
		] {
			assert_eq!(
				mirror_location(&format!("{source}/")).as_deref(),
				Some(expected)
			);
		}

		let filename = "pool/main/z/zstd/zstd_1.5.7%2bdfsg-1_arm64.deb";
		let mut uris = VecDeque::new();
		add_mirror_uris(
			"# comment\n\n https://one/\tpriority:1\nhttp://two",
			filename,
			&mut uris,
		);

		assert_eq!(
			uris,
			VecDeque::from([
				"https://one/pool/main/z/zstd/zstd_1.5.7%2bdfsg-1_arm64.deb".to_string(),
				"http://two/pool/main/z/zstd/zstd_1.5.7%2bdfsg-1_arm64.deb".to_string(),
			])
		);
	}

	#[test]
	fn dot_sources_uris_are_extracted_as_preferred_bases() {
		use crate::backend::BackendMode;

		let data = "Types: deb\nURIs: https://mirror.example/ubuntu/ http://backup.example/ubuntu\nSuites: noble\nComponents: main\n";
		let expected = vec![
			"https://mirror.example/ubuntu/".to_string(),
			"http://backup.example/ubuntu/".to_string(),
		];
		assert_eq!(parse_preferred_bases(data, BackendMode::Rust), expected);
		assert_eq!(parse_preferred_bases(data, BackendMode::Legacy), expected);
		assert_eq!(parse_preferred_bases(data, BackendMode::Auto), expected);

		// Disabled entries are ignored by the Rust parser.
		let disabled = format!(
			"{data}\nTypes: deb\nURIs: http://disabled.example/debian/\nSuites: \
			 stable\nComponents: main\nEnabled: no\n"
		);
		assert_eq!(
			parse_preferred_bases(&disabled, BackendMode::Rust),
			expected
		);
	}

	#[test]
	fn dot_sources_falls_back_to_the_legacy_parser_on_invalid_deb822() {
		use crate::backend::BackendMode;

		// Missing Suites: the Rust deb822 parser rejects the stanza, while the
		// legacy tagfile parser still yields the URIs, so preferred mirrors
		// survive a malformed dot.sources file.
		let data = "Types: deb\nURIs: https://mirror.example/ubuntu/\nComponents: main\n";
		assert_eq!(
			parse_preferred_bases(data, BackendMode::Auto),
			vec!["https://mirror.example/ubuntu/".to_string()]
		);
	}

	#[tokio::test]
	async fn scheduler_rotates_first_choice_across_mirrors() {
		let downloader = Downloader::new(&Config::default()).unwrap();
		let domains = DomainMap::default();
		let mirrors = ["one", "two", "three", "four"];
		let urls = mirrors.map(|mirror| format!("https://{mirror}.example/pkg.deb"));
		let mut selected = HashMap::<String, usize>::new();
		for package in 0..mirrors.len() * super::super::DOMAIN_CONNECTION_LIMIT {
			let filename = format!("pkg-{package}.deb");
			let mut uri = Uri::new(
				&downloader,
				urls.iter().cloned().collect(),
				0,
				filename,
				None,
			);
			domains
				.register(&uri.filename, &uri.candidate_domains())
				.await;
			let (_, domain) =
				tokio::time::timeout(Duration::from_millis(50), uri.acquire_uri(&domains))
					.await
					.unwrap()
					.unwrap();
			*selected.entry(domain.to_string()).or_default() += 1;
			domains.remove(&domain, &uri.filename).await;
		}

		for mirror in mirrors {
			assert_eq!(
				selected.get(&format!("{mirror}.example")),
				Some(&super::super::DOMAIN_CONNECTION_LIMIT)
			);
		}
	}

	#[test]
	fn uri_join_encoding_and_base_normalization_handle_edge_cases() {
		assert_eq!(
			join_uri_path("https://mirror.example/ubuntu/", "/pool/main/a/a~b_1.0%2b1.deb"),
			"https://mirror.example/ubuntu/pool/main/a/a~b_1.0%2b1.deb"
		);
		assert_eq!(
			normalize_uri_encoding("https://mirror.example/ubuntu/pool/a%7eb_1.0.deb"),
			"https://mirror.example/ubuntu/pool/a~b_1.0.deb"
		);
		// Reserved encoding stays untouched.
		assert_eq!(
			normalize_uri_encoding("https://mirror.example/a%2bb.deb"),
			"https://mirror.example/a%2bb.deb"
		);
		assert!(bases_match(
			"HTTPS://Mirror.Example/ubuntu/",
			"https://mirror.example/ubuntu"
		));
		assert!(!bases_match(
			"https://a.example/ubuntu",
			"https://b.example/ubuntu"
		));
	}

	#[test]
	fn preferred_mirrors_are_only_reordered_so_failover_can_continue() {
		let candidates = vec![
			(
				"http://old.example/ubuntu".to_string(),
				"http://old.example/ubuntu/pool/a.deb".to_string(),
				false,
			),
			(
				"https://preferred.example/ubuntu/".to_string(),
				"https://preferred.example/ubuntu/pool/a.deb".to_string(),
				false,
			),
			(
				"https://other.example/ubuntu".to_string(),
				"https://other.example/ubuntu/pool/a.deb".to_string(),
				false,
			),
		];
		let ordered = order_candidates(
			candidates,
			&["https://preferred.example/ubuntu".to_string()],
		);
		assert_eq!(
			ordered.into_iter().collect::<Vec<_>>(),
			vec![
				"https://preferred.example/ubuntu/pool/a.deb".to_string(),
				"http://old.example/ubuntu/pool/a.deb".to_string(),
				"https://other.example/ubuntu/pool/a.deb".to_string(),
			]
		);
	}
}
