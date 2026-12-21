//! Detect user's geographical region from locale environment variables.
//! Falls back to no-region (global mirror list) when no country can be inferred.

use std::collections::HashSet;

/// Derive an ISO 3166-1 alpha-2 country code from the preferred locale.
/// Precedence: LC_ALL > LC_MESSAGES > LANG > LANGUAGE (first non-empty).
/// Tokens like `en_US.UTF-8`, `pt-BR`, `zh_CN` → `US`/`BR`/`CN`.
/// `C`, `POSIX`, `en` (no region token) → `None`.
pub fn detect_country_from_locale() -> Option<String> {
	["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"]
		.iter()
		.find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
		.and_then(|locale| country_from_locale(&locale))
}

fn country_from_locale(locale: &str) -> Option<String> {
	// Strip encoding suffixes (`.UTF-8`, `.utf8`, `@variant`, etc.) and take
	// the first entry of a colon-separated LANGUAGE list.
	let base = locale.split('.').next().unwrap_or(locale);
	let base = base.split('@').next().unwrap_or(base);
	let primary = base.split(':').next().unwrap_or(base);
	let mut parts = primary.split(['_', '-']).filter(|part| !part.is_empty());
	parts.next()?;
	let region = parts.next()?.trim();
	if region.len() < 2 || region.len() > 3 || !region.chars().all(|c| c.is_ascii_alphabetic()) {
		return None;
	}
	let upper = region.to_ascii_uppercase();
	if upper == "C" || upper == "POSIX" {
		return None;
	}
	Some(upper)
}

/// Return the set of effective countries to use for mirror filtering.
/// If the user supplied `--country` on the CLI, that takes absolute priority.
/// Otherwise, fall back to auto-detection from the locale environment.
/// Always returns at least `None` (meaning "no region filter / global list").
pub fn effective_countries(
	config_countries: Option<&HashSet<String>>,
) -> Option<HashSet<String>> {
	if let Some(countries) = config_countries {
		return Some(countries.clone());
	}
	let detected = detect_country_from_locale()?;
	let mut set = HashSet::new();
	set.insert(detected);
	Some(set)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn locale_country_detection_handles_common_locales() {
		assert_eq!(country_from_locale("en_US.UTF-8"), Some("US".into()));
		assert_eq!(country_from_locale("pt_BR.UTF-8"), Some("BR".into()));
		assert_eq!(country_from_locale("zh_CN.utf8"), Some("CN".into()));
		assert_eq!(country_from_locale("pt-BR"), Some("BR".into()));
		assert_eq!(country_from_locale("fr_FR:en_US"), Some("FR".into()));
		assert_eq!(country_from_locale("de_DE@euro"), Some("DE".into()));
	}

	#[test]
	fn locale_country_detection_rejects_locales_without_a_region() {
		assert_eq!(country_from_locale("C.UTF-8"), None);
		assert_eq!(country_from_locale("POSIX"), None);
		assert_eq!(country_from_locale("en"), None);
		assert_eq!(country_from_locale("pt"), None);
		assert_eq!(country_from_locale(""), None);
		assert_eq!(country_from_locale("en_1234"), None);
	}
}
