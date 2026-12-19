use std::fs;

use anyhow::Result;
use reqwest::Client;
use tokio::task::JoinSet;
use tokio::time::Duration;

use crate::config::{Config, Paths};
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::steps::status_line;
use crate::render::text::truncate_with_ellipsis;
use crate::{debug, t};

fn normalize_mirror_url(url: &str) -> String {
	if url.ends_with('/') { url.to_string() } else { format!("{url}/") }
}

async fn check_non_free(
	config: &Config,
	chosen: &[String],
	mut component: String,
	release: &str,
) -> Result<String> {
	let mut set = JoinSet::new();

	if !config.get_bool("non_free", false) {
		return Ok(component);
	}

	let client = Client::builder()
		.connect_timeout(Duration::from_secs(1))
		.timeout(Duration::from_secs(1))
		.build()?;

	for url in chosen.iter() {
		set.spawn(
			client
				.get(format!(
					"{}dists/{release}/non-free-firmware/",
					normalize_mirror_url(url)
				))
				.send(),
		);
	}

	let mut values = Vec::with_capacity(set.len());
	// Run all of the futures.
	while let Some(res) = set.join_next().await {
		values.push(res.is_ok_and(|r| r.is_ok_and(|r| r.error_for_status().is_ok())));
	}

	// Debatable that we should add separate entries if it exists or not
	if values.iter().all(|b| *b) {
		component += " non-free-firmware";
		return Ok(component);
	}
	Ok(component)
}

fn render_fetch_written(file: &str, ctx: &RenderContext) -> String {
	let line = status_line(
		"OK",
		&t!("fetch-sources-written", "file" => file),
		ctx.glyphs,
	);
	truncate_with_ellipsis(&line, ctx.width)
}

pub(super) async fn write_dot_sources(
	config: &Config,
	chosen: &[String],
	component: String,
	release: &str,
	keyring: &str,
) -> Result<()> {
	debug!("Building dot sources file");
	let mut dot_sources = "# Sources file built for dot\n\n".to_string();
	// Types: deb deb-src
	// URIs: https://deb.volian.org/volian/
	// Suites: scar
	// Components: main
	// Signed-By: /usr/share/keyrings/volian-archive-scar-unstable.gpg
	dot_sources += if config.get_bool("sources", false) {
		"Types: deb deb-src\n"
	} else {
		"Types: deb\n"
	};

	dot_sources += "URIs: ";
	for (i, mirror) in chosen.iter().enumerate() {
		if i > 0 {
			dot_sources += "      ";
		}
		dot_sources += &format!("{}\n", normalize_mirror_url(mirror));
	}
	dot_sources += &format!("Suites: {release}\n");
	dot_sources += &format!(
		"Components: {}\n",
		check_non_free(config, chosen, component, release).await?
	);
	dot_sources += &format!("Signed-By: {keyring}\n");

	debug!("Writing the following to file:\n\n{dot_sources}");

	let file = config.get_file(&Paths::DotSources);
	fs::write(&file, dot_sources)?;
	let ctx = plain_stdout_context(config.color_mode(), false);
	println!("{}", render_fetch_written(&file, &ctx));
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Switch;
	use crate::render::capability::CapabilityInput;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn context(unicode: bool, width: usize) -> RenderContext {
		CapabilityInput {
			stdout_is_tty: unicode,
			stderr_is_tty: unicode,
			term: Some(if unicode { "xterm-256color" } else { "dumb" }.to_string()),
			locale: Some("en_US.UTF-8".to_string()),
			enhanced_ui: false,
			color: Switch::Never,
			no_color: false,
			width: Some(width),
		}
		.resolve()
	}

	#[test]
	fn mirror_urls_are_normalized_with_trailing_slash() {
		assert_eq!(
			normalize_mirror_url("https://mirror.example/ubuntu"),
			"https://mirror.example/ubuntu/"
		);
		assert_eq!(
			normalize_mirror_url("https://mirror.example/ubuntu/"),
			"https://mirror.example/ubuntu/"
		);
	}

	#[test]
	fn fetch_written_status_line_snapshots_unicode_and_ascii() {
		let file = "/etc/apt/sources.list.d/dot.sources";
		let unicode = render_fetch_written(file, &context(true, 80));
		assert!(display_width(&unicode) <= 80);
		assert!(unicode.starts_with("[ OK ] Sources have been written to"));
		assert!(unicode.ends_with(" ,"));
		assert_snapshot("fetch/written_80_unicode.txt", &format!("{unicode}\n"));

		let ascii = render_fetch_written(file, &context(false, 40));
		assert!(display_width(&ascii) <= 40);
		assert!(ascii.starts_with("[OK] "));
		assert_snapshot("fetch/written_ascii_40.txt", &format!("{ascii}\n"));
	}
}
