//! Minimal Deb822 / RFC822-style stanza parser shared by the new backend.
//!
//! `sources.list.d/*.sources`, `Release`/`InRelease` and `Packages` indexes all
//! use "Field: value" blocks separated by blank lines. Continuation lines
//! start with a space or tab and are appended to the previous field.

use anyhow::{Result, bail};
use indexmap::IndexMap;

/// One Deb822 stanza: field name as written in the file mapped to its value.
pub type Stanza = IndexMap<String, String>;

/// Strictly parses all stanzas in `text`. Comments (`#` at column 0), blank
/// lines and continuation lines are supported; malformed lines are errors.
pub fn parse_stanzas(text: &str) -> Result<Vec<Stanza>> {
	let mut stanzas = Vec::new();
	let mut current = Stanza::new();
	let mut last_key: Option<String> = None;

	for (offset, raw_line) in text.lines().enumerate() {
		let line_no = offset + 1;
		let line = raw_line.trim_end_matches('\r');
		if line.starts_with('#') {
			continue;
		}
		if line.trim().is_empty() {
			if !current.is_empty() {
				stanzas.push(std::mem::take(&mut current));
			}
			last_key = None;
			continue;
		}
		if line.starts_with(' ') || line.starts_with('\t') {
			let Some(key) = last_key.as_ref() else {
				bail!("line {line_no}: continuation line without a field");
			};
			let value = current.get_mut(key).expect("last key exists");
			if !value.is_empty() {
				value.push('\n');
			}
			value.push_str(line.trim());
			continue;
		}
		let Some((key, value)) = line.split_once(':') else {
			bail!("line {line_no}: expected 'Field: value'");
		};
		let key = key.trim();
		if key.is_empty() || key.chars().any(char::is_whitespace) {
			bail!("line {line_no}: invalid field name '{key}'");
		}
		current.insert(key.to_string(), value.trim().to_string());
		last_key = Some(key.to_string());
	}

	if !current.is_empty() {
		stanzas.push(current);
	}
	Ok(stanzas)
}

/// Tolerant variant for package indexes and the dpkg status file: malformed
/// lines are ignored instead of failing the whole file.
pub fn stanzas_lenient(text: &str) -> Vec<Stanza> {
	let mut stanzas = Vec::new();
	let mut current = Stanza::new();
	let mut last_key: Option<String> = None;

	for raw_line in text.lines() {
		let line = raw_line.trim_end_matches('\r');
		if line.starts_with('#') {
			continue;
		}
		if line.trim().is_empty() {
			if !current.is_empty() {
				stanzas.push(std::mem::take(&mut current));
			}
			last_key = None;
			continue;
		}
		if line.starts_with(' ') || line.starts_with('\t') {
			if let Some(key) = last_key.as_ref()
				&& let Some(value) = current.get_mut(key)
			{
				if !value.is_empty() {
					value.push('\n');
				}
				value.push_str(line.trim());
			}
			continue;
		}
		if let Some((key, value)) = line.split_once(':') {
			let key = key.trim();
			if key.is_empty() || key.chars().any(char::is_whitespace) {
				continue;
			}
			current.insert(key.to_string(), value.trim().to_string());
			last_key = Some(key.to_string());
		}
	}

	if !current.is_empty() {
		stanzas.push(current);
	}
	stanzas
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_fields_and_continuation_lines() {
		let text = "# comment\nTypes: deb\nURIs: https://one.example/\n      https://two.example/\n\nOrigin: Ubuntu\nSuite: noble\n";
		let stanzas = parse_stanzas(text).unwrap();
		assert_eq!(stanzas.len(), 2);
		assert_eq!(stanzas[0]["Types"], "deb");
		assert_eq!(
			stanzas[0]["URIs"],
			"https://one.example/\nhttps://two.example/"
		);
		assert_eq!(stanzas[1]["Suite"], "noble");
	}

	#[test]
	fn rejects_malformed_lines() {
		assert!(parse_stanzas("not a field\n").is_err());
		assert!(parse_stanzas(" leading continuation\n").is_err());
		assert!(parse_stanzas("bad key: value\n").is_err());
	}

	#[test]
	fn lenient_parser_skips_garbage_and_keeps_stanzas() {
		let text = "Package: a\nVersion: 1\n\n:\nbroken line\n\nPackage: b\nVersion: 2\n";
		let stanzas = stanzas_lenient(text);
		assert_eq!(stanzas.len(), 2);
		assert_eq!(stanzas[0]["Package"], "a");
		assert_eq!(stanzas[1]["Version"], "2");
	}
}
