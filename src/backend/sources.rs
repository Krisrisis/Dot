//! APT source list parsing: one-line `sources.list` and Deb822 `.sources`.
//!
//! Stage 1 of the Rust backend replaces the libapt/tagfile based parsing of
//! source entries that the frontend needs (for example the preferred mirror
//! list in `dot.sources` and the duplicate-source check in `dot fetch`).

use anyhow::{Result, bail};

use super::deb822::parse_stanzas;

/// One parsed APT source entry after expanding Deb822 multi-value fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceEntry {
	pub types: Vec<String>,
	pub uris: Vec<String>,
	pub suites: Vec<String>,
	pub components: Vec<String>,
	pub enabled: bool,
	pub signed_by: Option<String>,
}

impl SourceEntry {
	pub fn is_binary(&self) -> bool { self.types.iter().any(|kind| kind == "deb") }

	pub fn is_source(&self) -> bool { self.types.iter().any(|kind| kind == "deb-src") }
}

fn words(value: Option<&String>) -> Vec<String> {
	value
		.map(|text| {
			text.split_whitespace()
				.map(str::to_string)
				.collect::<Vec<_>>()
		})
		.unwrap_or_default()
}

/// Parses a Deb822 `.sources` file (`Types:`, `URIs:`, `Suites:`,
/// `Components:`, optional `Enabled:` and `Signed-By:`).
pub fn parse_deb822(text: &str) -> Result<Vec<SourceEntry>> {
	let mut entries = Vec::new();
	for stanza in parse_stanzas(text)? {
		let types = words(stanza.get("Types"));
		if types.is_empty() {
			bail!("deb822 source is missing 'Types'");
		}
		let uris = words(stanza.get("URIs"));
		if uris.is_empty() {
			bail!("deb822 source is missing 'URIs'");
		}
		let suites = words(stanza.get("Suites"));
		if suites.is_empty() {
			bail!("deb822 source is missing 'Suites'");
		}
		let enabled = match stanza
			.get("Enabled")
			.map(|value| value.trim().to_ascii_lowercase())
		{
			Some(value) if ["no", "false", "0"].contains(&value.as_str()) => false,
			_ => true,
		};
		entries.push(SourceEntry {
			types,
			uris,
			suites,
			components: words(stanza.get("Components")),
			enabled,
			signed_by: stanza
				.get("Signed-By")
				.map(|value| value.trim().to_string()),
		});
	}
	Ok(entries)
}

/// Parses a one-line `sources.list` (`deb [arch=amd64 signed-by=/key] URI
/// suite component...`).
pub fn parse_one_line(text: &str) -> Result<Vec<SourceEntry>> {
	let mut entries = Vec::new();
	for (offset, raw_line) in text.lines().enumerate() {
		let line_no = offset + 1;
		let line = raw_line.split('#').next().unwrap_or("").trim();
		if line.is_empty() {
			continue;
		}
		let tokens = line.split_whitespace().collect::<Vec<_>>();
		let kind = tokens[0];
		if !matches!(kind, "deb" | "deb-src") {
			bail!("line {line_no}: unsupported source type '{kind}'");
		}
		let mut index = 1;
		let mut signed_by = None;
		if tokens
			.get(index)
			.is_some_and(|token| token.starts_with('['))
		{
			let start = index;
			let mut end = start;
			while end < tokens.len() && !tokens[end].ends_with(']') {
				end += 1;
			}
			if end >= tokens.len() {
				bail!("line {line_no}: unterminated '[' options block");
			}
			let joined = tokens[start..=end].join(" ");
			let options = joined.trim_start_matches('[').trim_end_matches(']');
			for option in options.split_whitespace() {
				if let Some((key, value)) = option.split_once('=')
					&& key.eq_ignore_ascii_case("signed-by")
				{
					signed_by = Some(value.to_string());
				}
			}
			index = end + 1;
		}
		let Some(uri) = tokens.get(index) else {
			bail!("line {line_no}: missing URI");
		};
		let Some(suite) = tokens.get(index + 1) else {
			bail!("line {line_no}: missing suite");
		};
		entries.push(SourceEntry {
			types: vec![kind.to_string()],
			uris: vec![(*uri).to_string()],
			suites: vec![(*suite).to_string()],
			components: tokens[index + 2..]
				.iter()
				.map(|token| (*token).to_string())
				.collect(),
			enabled: true,
			signed_by,
		});
	}
	Ok(entries)
}

/// Parses either one-line or Deb822 content based on the first meaningful
/// line: a `Types:`/`URIs:` field means Deb822, `deb`/`deb-src` means
/// one-line.
pub fn parse_auto(text: &str) -> Result<Vec<SourceEntry>> {
	let first = text
		.lines()
		.map(|line| line.trim())
		.find(|line| !line.is_empty() && !line.starts_with('#'));
	match first {
		None => Ok(Vec::new()),
		Some(line)
			if line.starts_with("deb ")
				|| line.starts_with("deb-src ")
				|| line == "deb"
				|| line == "deb-src" =>
		{
			parse_one_line(text)
		},
		Some(_) => parse_deb822(text),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_deb822_sources_with_multiple_values_and_enabled_flag() {
		let text = "# dot\nTypes: deb deb-src\nURIs: https://mirror.example/ubuntu/\n      http://backup.example/ubuntu/\nSuites: noble noble-updates\nComponents: main restricted\nSigned-By: /usr/share/keyrings/ubuntu.gpg\n\nTypes: deb\nURIs: http://disabled.example/debian/\nSuites: stable\nComponents: main\nEnabled: no\n";
		let entries = parse_deb822(text).unwrap();
		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].types, ["deb", "deb-src"]);
		assert_eq!(
			entries[0].uris,
			[
				"https://mirror.example/ubuntu/",
				"http://backup.example/ubuntu/"
			]
		);
		assert_eq!(entries[0].suites, ["noble", "noble-updates"]);
		assert_eq!(entries[0].components, ["main", "restricted"]);
		assert_eq!(
			entries[0].signed_by.as_deref(),
			Some("/usr/share/keyrings/ubuntu.gpg")
		);
		assert!(entries[0].enabled);
		assert!(!entries[1].enabled);
	}

	#[test]
	fn parses_one_line_sources_with_options() {
		let text = "deb [arch=amd64 signed-by=/usr/share/keyrings/demo.gpg] http://deb.example/debian stable main contrib # comment\ndeb-src http://deb.example/debian stable main\n# disabled\n";
		let entries = parse_one_line(text).unwrap();
		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].types, ["deb"]);
		assert_eq!(entries[0].uris, ["http://deb.example/debian"]);
		assert_eq!(entries[0].suites, ["stable"]);
		assert_eq!(entries[0].components, ["main", "contrib"]);
		assert_eq!(
			entries[0].signed_by.as_deref(),
			Some("/usr/share/keyrings/demo.gpg")
		);
		assert!(entries[1].is_source());
	}

	#[test]
	fn rejects_incomplete_sources() {
		assert!(parse_deb822("Types: deb\nSuites: stable\n").is_err());
		assert!(parse_deb822("URIs: http://x/\nSuites: stable\n").is_err());
		assert!(parse_one_line("rpm http://x/ stable\n").is_err());
		assert!(parse_one_line("deb http://x/\n").is_err());
	}

	#[test]
	fn auto_detects_one_line_and_deb822() {
		assert_eq!(parse_auto("deb http://a/ stable main\n").unwrap().len(), 1);
		assert_eq!(
			parse_auto("Types: deb\nURIs: http://a/\nSuites: stable\nComponents: main\n")
				.unwrap()
				.len(),
			1
		);
		assert!(parse_auto("# only comments\n").unwrap().is_empty());
	}
}
