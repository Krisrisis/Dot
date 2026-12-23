pub mod color;
pub mod configuration;
pub mod file;
pub mod keys;
pub mod logger;
pub mod paths;
pub(crate) mod solver;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::parser::ValueSource;
use clap::{ColorChoice, FromArgMatches};
pub use color::Theme;
pub use configuration::Config;
pub use logger::Level;
pub use paths::Paths;
use serde::{Deserialize, Serialize};

use crate::util::UnitStr;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq, Default)]
pub enum Switch {
	#[default]
	Auto,
	Always,
	Never,
}

impl From<ColorChoice> for Switch {
	fn from(value: ColorChoice) -> Self {
		match value {
			ColorChoice::Auto => Self::Auto,
			ColorChoice::Always => Self::Always,
			ColorChoice::Never => Self::Never,
		}
	}
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(untagged)]
pub enum OptType {
	Bool(bool),
	Int(u8),
	Int64(u64),
	Switch(Switch),
	UnitStr(UnitStr),
	// Strings have to be last in the enum
	// as almost anything will match them
	String(String),
	VecString(Vec<String>),
}

impl OptType {
	pub fn as_bool(&self) -> Option<bool> {
		if let Self::Bool(value) = self {
			return Some(*value);
		}
		None
	}

	pub fn as_int(&self) -> Option<u8> {
		if let Self::Int(value) = self {
			return Some(*value);
		}
		None
	}

	pub fn as_switch(&self) -> Option<Switch> {
		if let Self::Switch(value) = self {
			return Some(*value);
		}
		None
	}

	pub fn as_string(&self) -> Option<&str> {
		if let Self::String(value) = self {
			return Some(value);
		}
		None
	}

	pub fn as_vec_string(&self) -> Option<&Vec<String>> {
		if let Self::VecString(value) = self {
			return Some(value);
		}
		None
	}
}

pub(crate) const DEFAULT_CONFIG_PATH: &str = "/etc/dot/dot.conf";
pub(crate) const LEGACY_CONFIG_PATH: &str = "/etc/nala/nala.conf";

/// Loads an explicit config path, or the default `dot` path, with a read-only
/// fallback to the legacy `nala` config path and its retired fields.
pub(crate) fn load_config_from_paths(
	explicit: Option<&Path>,
	dot_path: &Path,
	legacy_path: &Path,
) -> Result<(Config, Option<PathBuf>)> {
	if let Some(path) = explicit {
		return Ok((Config::new(path)?, None));
	}
	if dot_path
		.try_exists()
		.with_context(|| crate::t!("file-read", "path" => dot_path.display().to_string()))?
	{
		return Ok((Config::new(dot_path)?, None));
	}
	if legacy_path
		.try_exists()
		.with_context(|| crate::t!("file-read", "path" => legacy_path.display().to_string()))?
	{
		return Ok((
			Config::new_legacy(legacy_path)?,
			Some(legacy_path.to_path_buf()),
		));
	}
	Ok((Config::default(), None))
}

fn print_history_notice(notice: &paths::HistoryNotice, debug: bool) {
	let message = match notice {
		paths::HistoryNotice::Migrated { from, to } => crate::t!(
			"history-legacy-migrated",
			"from" => from.clone(),
			"to" => to.clone()
		),
		paths::HistoryNotice::LegacyEnv { path } => crate::t!(
			"history-legacy-env",
			"var" => "NALA_HISTORY_DIR",
			"replacement" => "DOT_HISTORY_DIR",
			"path" => path.clone()
		),
		paths::HistoryNotice::MigrationFailed {
			from,
			to,
			error,
			path,
		} => crate::t!(
			"history-legacy-fallback",
			"from" => from.clone(),
			"to" => to.clone(),
			"error" => error.clone(),
			"path" => path.clone()
		),
	};
	if debug {
		let width = crate::render::capability::stderr_columns();
		for line in crate::render::text::fit_lines(&message, width) {
			eprintln!("{line}");
		}
	}
}

/// Parse CLI, resolve the config path, and load it. Built-in defaults are used
/// only when the default configuration file does not exist.
pub fn bootstrap() -> Result<(crate::cli::DotParser, Config)> {
	let command = crate::cli::help_command();
	let args = match command.clone().try_get_matches() {
		Ok(args) => args,
		Err(err) => {
			use clap::error::ErrorKind;
			if matches!(
				err.kind(),
				ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
			) {
				// clap trims the leading blank line from help templates, so add
				// the separating blank line that every other heading uses.
				let rendered = err.render();
				let text = if crate::render::help::color_enabled() {
					rendered.ansi().to_string()
				} else {
					rendered.to_string()
				};
				let width = crate::render::capability::stdout_columns();
				let fitted = crate::render::help::fit_help_text(&text, width);
				println!();
				print!("{fitted}");
				if !fitted.ends_with('\n') {
					println!();
				}
				use std::io::Write;
				let _ = std::io::stdout().flush();
				std::process::exit(0);
			}
			err.exit();
		},
	};
	let derived = crate::cli::DotParser::from_arg_matches(&args)?;

	let (mut config, legacy_config) = load_config_from_paths(
		derived.config.as_deref(),
		Path::new(DEFAULT_CONFIG_PATH),
		Path::new(LEGACY_CONFIG_PATH),
	)?;
	if let Some(path) = legacy_config {
		if derived.debug {
			let message = crate::t!(
				"config-legacy-fallback",
				"path" => path.display().to_string(),
				"target" => DEFAULT_CONFIG_PATH
			);
			let width = crate::render::capability::stderr_columns();
			for line in crate::render::text::fit_lines(&message, width) {
				eprintln!("{line}");
			}
		}
		if derived.config.is_none() {
			let target = Path::new(DEFAULT_CONFIG_PATH);
			if !target.exists() {
				let migrate = || -> Result<()> {
					if let Some(parent) = target.parent() {
						std::fs::create_dir_all(parent)?;
					}
					let content = toml::to_string_pretty(config.file())?;
					std::fs::write(target, content)?;
					Ok(())
				};
				if let Err(err) = migrate()
					&& derived.debug
				{
					let message = format!("Could not migrate legacy configuration: {err}");
					let width = crate::render::capability::stderr_columns();
					for line in crate::render::text::fit_lines(&message, width) {
						eprintln!("{line}");
					}
				}
			}
		}
	}

	if args.value_source("color") == Some(ValueSource::CommandLine) {
		config.set_color_switch(derived.color.into());
	}

	// `dot` without a subcommand prints the startup banner. Do not touch
	// history storage or migrate legacy files in that case.
	if derived.command.is_none() {
		config.set_history_dir(paths::DEFAULT_HISTORY_DIR.to_string());
		return Ok((derived, config));
	}

	let dot_env = std::env::var("DOT_HISTORY_DIR").ok();
	let legacy_env = std::env::var("NALA_HISTORY_DIR").ok();
	let cli_history = derived
		.history_dir
		.as_deref()
		.map(|path| path.to_string_lossy());
	let (history_dir, notices) = paths::resolve_history_dir(
		cli_history.as_deref(),
		dot_env.as_deref(),
		legacy_env.as_deref(),
		Path::new(paths::DEFAULT_HISTORY_DIR),
		Path::new(paths::LEGACY_HISTORY_DIR),
	);
	config.set_history_dir(history_dir.to_string_lossy().into_owned());
	for notice in &notices {
		print_history_notice(notice, derived.debug);
	}

	Ok((derived, config))
}

#[cfg(test)]
mod tests {
	use std::fs;
	use std::time::{SystemTime, UNIX_EPOCH};

	use super::*;
	use crate::t;

	fn temp_dir(label: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let dir = std::env::temp_dir().join(format!(
			"dot-config-test-{label}-{}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	const LEGACY_CONF: &str = r#"
[Nala]
scrolling_text = false
simple_summary = true
auto_remove = false
filesize_binary = true
transfer_speed_bits = true
"#;

	#[test]
	fn missing_dot_config_falls_back_to_legacy_config_with_notice() {
		let dir = temp_dir("fallback");
		let dot_path = dir.join("dot.conf");
		let legacy_path = dir.join("nala.conf");
		fs::write(&legacy_path, LEGACY_CONF).unwrap();

		let (config, fallback) = load_config_from_paths(None, &dot_path, &legacy_path).unwrap();
		assert_eq!(fallback.as_deref(), Some(legacy_path.as_path()));
		assert!(!config.get_bool("auto_remove", true));
		assert!(config.get_bool("simple", false));
		assert_eq!(config.ui_mode(), crate::config::file::UiMode::Plain);
		assert_eq!(config.unit_format().base(), crate::util::NumSys::Binary);
		assert!(t!("config-legacy-fallback", "path" => legacy_path.display().to_string(), "target" => dot_path.display().to_string()).contains("legacy"));

		fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn existing_dot_config_wins_over_legacy_and_explicit_path_skips_fallback() {
		let dir = temp_dir("precedence");
		let dot_path = dir.join("dot.conf");
		let legacy_path = dir.join("nala.conf");
		let explicit_path = dir.join("explicit.conf");
		fs::write(&dot_path, "[dot]\nauto_remove = false\n").unwrap();
		fs::write(&legacy_path, LEGACY_CONF).unwrap();
		fs::write(&explicit_path, "[dot]\nassume_yes = true\n").unwrap();

		let (config, fallback) = load_config_from_paths(None, &dot_path, &legacy_path).unwrap();
		assert!(fallback.is_none());
		assert!(!config.get_bool("auto_remove", true));
		assert!(!config.get_bool("simple", false));

		// An explicit legacy file is still parsed strictly by Config::new when
		// requested.
		let (config, fallback) =
			load_config_from_paths(Some(&explicit_path), &dot_path, &legacy_path).unwrap();
		assert!(fallback.is_none());
		assert!(config.get_bool("assume_yes", false));

		fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn missing_config_paths_use_defaults() {
		let dir = temp_dir("defaults");
		let (config, fallback) =
			load_config_from_paths(None, &dir.join("dot.conf"), &dir.join("nala.conf")).unwrap();
		assert!(fallback.is_none());
		assert!(config.get_bool("auto_remove", true));
		assert_eq!(config.unit_format().base(), crate::util::NumSys::Decimal);
		fs::remove_dir_all(dir).unwrap();
	}
}
