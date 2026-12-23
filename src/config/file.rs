use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::color::ColorConfig;
use super::{Switch, keys};
use crate::render::text::EmojiWidth;
use crate::t;
use crate::util::{NumSys, UnitStr};

/// APT backend selection (`[dot] backend = "auto" | "rust" | "legacy"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendChoice {
	/// Use the Rust backend where implemented, falling back to libapt on error.
	#[default]
	Auto,
	/// Force the Rust backend implementation.
	Rust,
	/// Force the legacy libapt implementation everywhere.
	Legacy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiMode {
	/// Inline progress and required interactive screens.
	#[default]
	Auto,
	/// Static, line-oriented output.
	Plain,
	/// Auto mode plus optional full-screen interfaces.
	Tui,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigFile {
	#[serde(rename = "dot", default)]
	pub dot: DotConfig,

	#[serde(rename = "Ui", default, alias = "ui")]
	pub ui: UiConfig,

	#[serde(rename = "Color", default, alias = "color")]
	pub color: ColorConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DotConfig {
	#[serde(default = "default_true")]
	pub auto_remove: bool,

	#[serde(default = "default_true")]
	pub auto_update: bool,

	#[serde(default)]
	pub update_show_packages: bool,

	#[serde(default)]
	pub full_upgrade: bool,

	#[serde(default)]
	pub simple: bool,

	#[serde(default)]
	pub assume_yes: bool,

	#[serde(default)]
	pub alias: Option<String>,

	/// APT backend selection (`auto`, `rust`, `legacy`).
	#[serde(default)]
	pub backend: BackendChoice,
}

impl Default for DotConfig {
	fn default() -> Self {
		Self {
			auto_remove: true,
			auto_update: true,
			update_show_packages: false,
			full_upgrade: false,
			simple: false,
			assume_yes: false,
			alias: None,
			backend: BackendChoice::Auto,
		}
	}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
	#[serde(default)]
	pub mode: UiMode,

	#[serde(default)]
	pub unit: NumSys,

	#[serde(default)]
	pub emoji_width: EmojiWidth,
}

impl Default for UiConfig {
	fn default() -> Self {
		Self {
			mode: UiMode::Auto,
			unit: NumSys::Decimal,
			emoji_width: EmojiWidth::Auto,
		}
	}
}

fn default_true() -> bool { true }

impl ConfigFile {
	pub fn read(conf_file: &Path) -> Result<Self> {
		let conf = fs::read_to_string(conf_file)
			.with_context(|| t!("file-read", "path" => conf_file.display().to_string()))?;

		Self::parse(&conf).with_context(|| {
			t!(
				"config-parse",
				"path" => conf_file.display().to_string()
			)
		})
	}

	/// Reads a legacy pre-rename configuration such as `/etc/nala/nala.conf`.
	/// Legacy section names and retired fields are mapped to the current model;
	/// current `dot.conf` files keep strict unknown-field validation.
	pub fn read_legacy(conf_file: &Path) -> Result<Self> {
		let conf = fs::read_to_string(conf_file)
			.with_context(|| t!("file-read", "path" => conf_file.display().to_string()))?;

		Self::parse_legacy(&conf).with_context(|| {
			t!(
				"config-parse",
				"path" => conf_file.display().to_string()
			)
		})
	}

	fn parse_legacy(conf: &str) -> Result<Self> {
		let mut root: toml::Table = toml::from_str(conf)?;
		let mut dot = toml::Table::new();
		let mut filesize_binary = false;
		let mut scrolling_text_disabled = false;

		for section in ["dot", "Dot", "Nala", "nala"] {
			let Some(toml::Value::Table(table)) = root.remove(section) else {
				continue;
			};
			for (key, value) in table {
				match key.as_str() {
					"simple_summary" => {
						dot.insert("simple".to_string(), value);
					},
					"filesize_binary" => {
						if let Some(value) = value.as_bool() {
							filesize_binary = value;
						}
					},
					"scrolling_text" => {
						if let Some(value) = value.as_bool() {
							scrolling_text_disabled = !value;
						}
					},
					"transfer_speed_bits" => {
						// Retired setting: transfer rates are always bytes per
						// second.
					},
					_ => {
						dot.insert(key, value);
					},
				}
			}
		}

		let mut cleaned = toml::Table::new();
		if !dot.is_empty() {
			cleaned.insert("dot".to_string(), toml::Value::Table(dot));
		}

		let mut ui = match root.remove("Ui").or_else(|| root.remove("ui")) {
			Some(toml::Value::Table(table)) => table,
			Some(other) => {
				cleaned.insert("Ui".to_string(), other);
				toml::Table::new()
			},
			None => toml::Table::new(),
		};
		if filesize_binary {
			ui.entry("unit".to_string())
				.or_insert_with(|| toml::Value::String("Binary".to_string()));
		}
		if scrolling_text_disabled {
			ui.entry("mode".to_string())
				.or_insert_with(|| toml::Value::String("Plain".to_string()));
		}
		if !ui.is_empty() {
			cleaned.insert("Ui".to_string(), toml::Value::Table(ui));
		}

		if let Some(color) = root.remove("Color").or_else(|| root.remove("color")) {
			cleaned.insert("Color".to_string(), color);
		}

		let file: Self = toml::Value::Table(cleaned).try_into()?;
		Ok(file)
	}

	pub fn bool(&self, key: &str) -> Option<bool> {
		match key {
			keys::ASSUME_YES => Some(self.dot.assume_yes),
			keys::AUTO_REMOVE => Some(self.dot.auto_remove),
			keys::AUTO_UPDATE => Some(self.dot.auto_update),
			keys::FULL => Some(self.dot.full_upgrade),
			keys::SIMPLE => Some(self.dot.simple),
			keys::UPDATE_SHOW_PACKAGES => Some(self.dot.update_show_packages),
			_ => None,
		}
	}

	pub fn color_mode(&self) -> Switch { self.color.mode }

	pub fn unit_format(&self) -> UnitStr { UnitStr::new(0, self.ui.unit) }

	fn parse(conf: &str) -> Result<Self> { Ok(toml::from_str(conf)?) }
}

#[cfg(test)]
mod tests {
	use super::{ConfigFile, UiMode};
	use crate::config::Switch;
	use crate::config::color::{ColorCode, Modifiers, ThemePalette};
	use crate::render::text::EmojiWidth;
	use crate::util::NumSys;

	#[test]
	fn parses_target_toml_shape() {
		let conf = include_str!("../../dot.conf");
		let file = ConfigFile::parse(conf).unwrap();
		assert!(file.dot.auto_remove);
		assert!(file.dot.auto_update);
		assert!(!file.dot.update_show_packages);
		assert!(!file.dot.full_upgrade);
		assert!(!file.dot.simple);
		assert!(!file.dot.assume_yes);
		assert_eq!(file.ui.mode, UiMode::Auto);
		assert_eq!(file.ui.unit, NumSys::Decimal);
		assert_eq!(file.ui.emoji_width, EmojiWidth::Auto);
		assert!(file.dot.alias.is_none());
		assert_eq!(file.color.mode, Switch::Auto);
		assert_eq!(file.color.theme.primary.fg, ColorCode::LightGreen);
		assert!(file.color.theme.primary.modifier.contains(Modifiers::BOLD));
		assert_eq!(file.color.theme.error.fg, ColorCode::LightRed);
		assert_eq!(file.color.theme, ThemePalette::default());
	}

	#[test]
	fn parses_alias_and_emoji_width_options() {
		let file = ConfigFile::parse("[dot]\nalias = \"laptop\"\n[Ui]\nemoji_width = \"Narrow\"\n")
			.unwrap();
		assert_eq!(file.dot.alias.as_deref(), Some("laptop"));
		assert_eq!(file.ui.emoji_width, EmojiWidth::Narrow);
		assert!(ConfigFile::parse("[Ui]\nemoji_width = \"Huge\"\n").is_err());
	}

	#[test]
	fn missing_sections_use_defaults() {
		let file = ConfigFile::parse("").unwrap();
		assert_eq!(file.ui.mode, UiMode::Auto);
		assert!(file.dot.auto_remove);
		assert_eq!(file.color.mode, Switch::Auto);
	}

	#[test]
	fn rejects_unknown_and_hcl_fields() {
		for conf in [
			"[Unknown]",
			"[dot]\ntypo = true",
			"[Ui]\ntypo = true",
			"[Color]\ntypo = true",
			"[Color.theme]\nPrimary = { fg = \"Green\", typo = true }",
			"dot = { auto_remove = true auto_update = true }",
		] {
			assert!(ConfigFile::parse(conf).is_err(), "accepted: {conf}");
		}
	}

	#[test]
	fn legacy_config_maps_retired_fields_and_preserves_current_validation() {
		let legacy = r#"
[Nala]
scrolling_text = false
simple_summary = true
auto_remove = false
auto_update = false
full_upgrade = true
update_show_packages = true
assume_yes = true
filesize_binary = true
transfer_speed_bits = true
"#;
		let file = ConfigFile::parse_legacy(legacy).unwrap();
		assert!(!file.dot.auto_remove);
		assert!(!file.dot.auto_update);
		assert!(file.dot.full_upgrade);
		assert!(file.dot.update_show_packages);
		assert!(file.dot.assume_yes);
		assert!(file.dot.simple);
		assert_eq!(file.ui.unit, NumSys::Binary);
		assert_eq!(file.ui.mode, UiMode::Plain);

		// Current dot.conf files remain strict about retired fields.
		assert!(ConfigFile::parse("[dot]\nfilesize_binary = true\n").is_err());
		assert!(ConfigFile::parse("[Nala]\nauto_remove = false\n").is_err());
	}

	#[test]
	fn legacy_config_accepts_dot_section_with_legacy_fields() {
		let legacy = "[dot]\nfilesize_binary = true\nscrolling_text = true\nsimple = false\n";
		let file = ConfigFile::parse_legacy(legacy).unwrap();
		assert_eq!(file.ui.unit, NumSys::Binary);
		assert_eq!(file.ui.mode, UiMode::Auto);
		assert!(!file.dot.simple);
	}
}
