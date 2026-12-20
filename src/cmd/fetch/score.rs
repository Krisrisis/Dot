use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use reqwest::Client;
use rust_apt::tagfile::parse_tagfile;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Duration;

use super::net;
use crate::config::Config;
use crate::progress::{Progress, ProgressMessage};
use crate::t;
use crate::terminal::poll_exit_event;

/// Client used for Release/InRelease probes. Short connect/short total
/// timeout keeps mirror scoring fast; retries are handled by `net`.
pub(super) fn probe_client() -> Result<Client> {
	Ok(Client::builder()
		.connect_timeout(Duration::from_secs(2))
		.timeout(Duration::from_secs(4))
		.retry(reqwest::retry::never())
		.pool_max_idle_per_host(0)
		.build()?)
}

/// Default mirrors used when the public mirror list cannot be fetched even
/// after retries. They are still validated by the normal Release health check.
pub(super) fn fallback_mirrors(distro: &str) -> Vec<String> {
	match distro {
		"debian" => vec![
			"http://deb.debian.org/debian/".to_string(),
			"http://security.debian.org/debian-security/".to_string(),
		],
		"ubuntu" => vec![
			"http://archive.ubuntu.com/ubuntu/".to_string(),
			"http://security.ubuntu.com/ubuntu/".to_string(),
		],
		"devuan" => vec!["http://deb.devuan.org/merged/".to_string()],
		_ => Vec::new(),
	}
}

pub(super) async fn score_mirrors(
	config: &Config,
	mirrors: HashSet<String>,
	release: &str,
) -> Result<Vec<(String, u128)>> {
	let mut pb = Progress::mirror_score(config)?;
	pb.set_length(mirrors.len() as u64);

	let client = probe_client()?;

	let limit = Arc::new(Semaphore::new(10));
	let mut set = JoinSet::new();
	for url in &mirrors {
		set.spawn(score_mirror(
			client.clone(),
			limit.clone(),
			config.get_bool("https_only", false),
			url.strip_suffix('/').unwrap_or(url).to_string(),
			release.to_string(),
		));
	}

	let mut scores = vec![];
	while let Some(res) = set.join_next().await {
		if let Ok(Ok(response)) = res {
			pb.set_message(ProgressMessage::new(
				format!("{} ", t!("progress-finished")),
				vec![response.0.to_string()],
			));
			scores.push(response)
		}
		pb.inc(1);
		pb.render()?;
		if poll_exit_event()? {
			pb.clean_up()?;
			set.shutdown().await;
			bail!("{}", t!("download-exit"));
		}
	}
	pb.clean_up()?;

	scores.sort_by_key(|k| k.1);
	Ok(scores)
}

async fn score_mirror(
	client: Client,
	limit: Arc<Semaphore>,
	https_only: bool,
	url: String,
	release: String,
) -> Result<(String, u128)> {
	let _permit = limit.acquire_owned().await?;
	let url = score_url(&url, https_only);

	let before = std::time::Instant::now();
	check_mirror(&client, &url, &release).await?;
	let after = before.elapsed().as_millis();
	Ok((url, after))
}

/// Verifies that a mirror serves a valid Release (or InRelease) for `release`.
/// This is both the score probe and the health check used before writing
/// `dot.sources`.
pub(super) async fn check_mirror(client: &Client, url: &str, release: &str) -> Result<()> {
	let base = url.trim_end_matches('/');
	let mut last_error = None;
	for (file, attempts) in [("Release", net::MIRROR_HEALTH_ATTEMPTS), ("InRelease", 1)] {
		let target = format!("{base}/dists/{release}/{file}");
		match net::get_bytes(client, &target, attempts).await {
			Ok(body) => {
				let valid = if file == "Release" {
					validate_release(&body)
				} else {
					validate_inrelease(&body)
				};
				match valid {
					Ok(()) => return Ok(()),
					Err(error) => last_error = Some(error),
				}
			},
			Err(error) => last_error = Some(error),
		}
	}
	Err(last_error.unwrap_or_else(|| anyhow::anyhow!("mirror did not serve a Release file")))
}

fn validate_release(body: &[u8]) -> Result<()> {
	let sections = parse_tagfile(std::str::from_utf8(body)?)?;
	let [release] = sections.as_slice() else {
		bail!("invalid Release file")
	};

	ensure!(
		release.get("Architectures").is_some()
			&& release.get("Components").is_some()
			&& release.get("Suite").is_some()
			&& release.get("Origin").is_some()
			&& ["SHA256", "SHA512"]
				.iter()
				.any(|field| release.get(field).is_some()),
		"invalid Release file"
	);
	Ok(())
}

/// Extracts the signed text from an InRelease file and validates it like a
/// cleartext Release file.
fn validate_inrelease(body: &[u8]) -> Result<()> {
	let text = std::str::from_utf8(body)?;
	let after_header = text
		.split_once("-----BEGIN PGP SIGNED MESSAGE-----")
		.map(|(_, rest)| rest)
		.ok_or_else(|| anyhow::anyhow!("invalid InRelease file"))?;
	let (_, after_headers) = after_header
		.split_once("\n\n")
		.ok_or_else(|| anyhow::anyhow!("invalid InRelease file"))?;
	let signed = after_headers
		.split_once("-----BEGIN PGP SIGNATURE-----")
		.map(|(signed, _)| signed)
		.ok_or_else(|| anyhow::anyhow!("invalid InRelease file"))?;
	validate_release(signed.as_bytes())
}

fn score_url(url: &str, https_only: bool) -> String {
	if https_only {
		return url.replacen("http://", "https://", 1);
	}
	url.to_string()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn release_validation_rejects_non_release_content() {
		let release = b"Origin: Debian\nSuite: stable\nArchitectures: amd64 arm64\nComponents: main\nSHA256:\n abc 123 file\n";
		let weak_release = b"Origin: Debian\nSuite: stable\nArchitectures: amd64 arm64\nComponents: main\nMD5Sum:\n abc 123 file\n";
		let html = b"<!doctype html>\n<html><body>Domain for sale</body></html>";
		let garbage = b"Title: Domain for sale\nDescription: This is valid RFC 822, but not a Release file.\n";

		assert!(validate_release(release).is_ok());
		assert!(validate_release(weak_release).is_err());
		assert!(validate_release(html).is_err());
		assert!(validate_release(garbage).is_err());
	}

	#[test]
	fn inrelease_validation_unwraps_the_cleartext_signature() {
		let inrelease = b"-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nOrigin: Ubuntu\nSuite: noble\nArchitectures: amd64\nComponents: main\nSHA256:\n abc 123 main/binary-amd64/Packages\n-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----\n";
		let unsigned = b"Origin: Ubuntu\nSuite: noble\nArchitectures: amd64\nComponents: main\nSHA256:\n abc 123 main/binary-amd64/Packages\n";
		let garbage = b"-----BEGIN PGP SIGNED MESSAGE-----\n\n<html></html>\n-----BEGIN PGP SIGNATURE-----\n";

		assert!(validate_inrelease(inrelease).is_ok());
		assert!(validate_inrelease(unsigned).is_err());
		assert!(validate_inrelease(garbage).is_err());
	}

	#[test]
	fn fallback_mirrors_cover_supported_distros() {
		for distro in ["debian", "ubuntu", "devuan"] {
			let mirrors = fallback_mirrors(distro);
			assert!(!mirrors.is_empty(), "{distro} has no fallback mirrors");
			assert!(mirrors.iter().all(|mirror| mirror.ends_with('/')));
		}
		assert!(fallback_mirrors("unknown").is_empty());
	}
}
