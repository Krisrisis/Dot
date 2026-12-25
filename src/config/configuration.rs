use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
#[cfg(test)]
use clap::parser::ValueSource;
#[cfg(test)]
use clap::{ArgMatches, ColorChoice};
use rust_apt::config::Config as AptConfig;

use super::color::setup_color;
use super::file::{ConfigFile, UiMode};
use super::paths::PathSpec;
use super::{Level, OptType, Paths, Switch, keys, logger};
use crate::cli::DotParser;
use crate::cli::commands::{Commands, List};
use crate::cli::flags::{
	AutoRemoveFlags, FixBrokenFlags, InfoFlags, InstallFlags, TransactionFlags,
};
use crate::config::color::{Style, Theme};
use crate::render::text::EmojiWidth;
use crate::util::UnitStr;
use crate::{t, warn};

#[derive(Debug)]
pub struct Config {
	file: ConfigFile,
	overrides: HashMap<String, OptType>,
	pub apt: AptConfig,
	pub command: String,
}

impl Default for Config {
	fn default() -> Self { Self::from_file(ConfigFile::default()) }
}

impl Config {
	pub fn new(conf_file: &Path) -> Result<Self> {
		let file = ConfigFile::read(conf_file)?;
		Ok(Self::from_file(file))
	}

	pub(crate) fn new_legacy(conf_file: &Path) -> Result<Self> {
		let file = ConfigFile::read_legacy(conf_file)?;
		Ok(Self::from_file(file))
	}

	pub fn from_file(file: ConfigFile) -> Self {
		Self {
			file,
			overrides: HashMap::new(),
			apt: AptConfig::new(),
			command: "Command Not Given Yet".to_string(),
		}
	}

	pub fn file(&self) -> &ConfigFile { &self.file }

	pub fn style<T: AsRef<Theme>>(&self, theme: T) -> &Style { self.file.color.style(theme) }

	#[cfg(test)]
	pub fn load_command(&mut self, name: &str, args: &ArgMatches) -> Result<()> {
		self.command = name.to_string();
		self.load_args(args)?;
		self.apply_log_level();
		Ok(())
	}

	/// Loads configuration overrides directly from the typed clap structure.
	///
	/// This avoids re-walking `ArgMatches` and probing every id for every
	/// possible value type during startup.
	pub(crate) fn load_parsed(
		&mut self,
		name: &str,
		cli: &DotParser,
		command: &Commands,
	) -> Result<()> {
		self.command = name.to_string();
		self.apply_global_args(cli);
		self.apply_transaction_flags(&cli.transaction);
		let before_command = self.overrides.clone();
		self.apply_command_args(command);
		Self::clear_overridden_pairs(&mut self.overrides, &before_command);
		self.apply_overrides()?;
		self.apply_log_level();
		Ok(())
	}

	/// Loads global options placed before the first flat action. Action
	/// segments are loaded on top of this base via `action_config`.
	pub(crate) fn load_global(&mut self, cli: &DotParser, command: &str) -> Result<()> {
		self.command = command.to_string();
		self.apply_global_args(cli);
		self.apply_transaction_flags(&cli.transaction);
		self.apply_overrides()?;
		self.apply_log_level();
		Ok(())
	}

	/// Clears the opposite side of paired boolean flags when the action
	/// segment explicitly set one side on top of global options.
	fn clear_overridden_pairs(
		current: &mut HashMap<String, OptType>,
		before: &HashMap<String, OptType>,
	) {
		const PAIRS: [(&str, &str); 7] = [
			(keys::ASSUME_YES, keys::ASSUME_NO),
			(keys::UPDATE, keys::NO_UPDATE),
			(keys::FIX_BROKEN, "no_fix_broken"),
			(keys::INSTALL_RECOMMENDS, "no_install_recommends"),
			(keys::INSTALL_SUGGESTS, "no_install_suggests"),
			(keys::AUTO_REMOVE, keys::NO_AUTO_REMOVE),
			(keys::FULL, "no_full"),
		];
		for (positive, negative) in PAIRS {
			let pos_changed = current.get(positive) != before.get(positive);
			let neg_changed = current.get(negative) != before.get(negative);
			if pos_changed && !neg_changed {
				current.remove(negative);
			} else if neg_changed && !pos_changed {
				current.remove(positive);
			}
		}
	}

	/// Builds an independent configuration for one flat action segment:
	/// global overrides are inherited, segment-level options and action flags
	/// overlay them, and conflicting paired flags from the global level are
	/// cleared when the action explicitly selects the opposite side.
	pub(crate) fn action_config(
		&self,
		name: &str,
		cli: &DotParser,
		command: &Commands,
	) -> Result<Self> {
		let base_overrides = self.overrides.clone();
		let mut cfg = Self {
			file: self.file.clone(),
			overrides: base_overrides,
			apt: AptConfig::new(),
			command: name.to_string(),
		};
		cfg.apply_global_args(cli);
		let before_command = cfg.overrides.clone();
		cfg.apply_command_args(command);
		Self::clear_overridden_pairs(&mut cfg.overrides, &before_command);
		cfg.apply_overrides()?;
		cfg.apply_log_level();
		Ok(cfg)
	}

	pub(crate) fn set_color_switch(&mut self, switch: Switch) {
		self.overrides
			.insert(keys::COLOR.to_string(), OptType::Switch(switch));
	}

	fn set_cli_bool(&mut self, key: &str, value: bool) {
		if value {
			self.overrides.insert(key.to_string(), OptType::Bool(true));
		}
	}

	fn set_cli_string(&mut self, key: &str, value: &Option<String>) {
		if let Some(value) = value {
			self.overrides
				.insert(key.to_string(), OptType::String(value.clone()));
		}
	}

	fn set_cli_vec(&mut self, key: &str, values: &[String]) {
		if !values.is_empty() {
			self.overrides
				.insert(key.to_string(), OptType::VecString(values.to_vec()));
		}
	}

	fn apply_global_args(&mut self, cli: &DotParser) {
		self.set_cli_bool(keys::VERBOSE, cli.verbose);
		self.set_cli_bool(keys::DEBUG, cli.debug);
		self.set_cli_bool(keys::TUI, cli.tui);
		self.set_cli_bool(keys::NO_TUI, cli.no_tui);
		self.set_cli_bool(keys::NO_COLOR, cli.no_color);
		self.set_cli_string(keys::ALIAS, &cli.alias);
		self.set_cli_vec(keys::OPTION, &cli.option);
	}

	fn apply_transaction_flags(&mut self, flags: &TransactionFlags) {
		self.set_cli_string(keys::TARGET_RELEASE, &flags.target_release);
		self.set_cli_bool(keys::UPDATE, flags.update);
		self.set_cli_bool(keys::NO_UPDATE, flags.no_update);
		self.set_cli_bool(keys::SIMPLE, flags.simple);
		self.set_cli_bool(keys::ALLOW_UNAUTHENTICATED, flags.allow_unauthenticated);
		self.set_cli_bool(keys::ASSUME_YES, flags.assume_yes);
		self.set_cli_bool(keys::ASSUME_NO, flags.assume_no);
		self.set_cli_bool(keys::REMOVE_ESSENTIAL, flags.remove_essential);
		self.set_cli_bool(keys::PURGE, flags.purge);
		self.set_cli_bool("download_only", flags.download_only);
	}

	fn apply_fix_broken_flags(&mut self, flags: &FixBrokenFlags) {
		self.set_cli_bool(keys::FIX_BROKEN, flags.fix_broken);
		self.set_cli_bool("no_fix_broken", flags.no_fix_broken);
	}

	fn apply_install_flags(&mut self, flags: &InstallFlags) {
		self.set_cli_bool(keys::INSTALL_RECOMMENDS, flags.install_recommends);
		self.set_cli_bool("no_install_recommends", flags.no_install_recommends);
		self.set_cli_bool(keys::INSTALL_SUGGESTS, flags.install_suggests);
		self.set_cli_bool("no_install_suggests", flags.no_install_suggests);
	}

	fn apply_auto_remove_flags(&mut self, flags: &AutoRemoveFlags) {
		self.set_cli_bool(keys::AUTO_REMOVE, flags.auto_remove);
		self.set_cli_bool(keys::NO_AUTO_REMOVE, flags.no_auto_remove);
	}

	fn apply_info_flags(&mut self, flags: &InfoFlags) {
		self.set_cli_bool("all_versions", flags.all_versions);
		self.set_cli_bool(keys::ALL_ARCHES, flags.all_arches);
	}

	fn apply_list_args(&mut self, args: &List) {
		self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
		self.set_cli_bool("description", args.description);
		self.set_cli_bool("summary", args.summary);
		self.apply_info_flags(&args.info);
		self.set_cli_bool("installed", args.installed);
		self.set_cli_bool("upgradable", args.upgradable);
		self.set_cli_bool(keys::VIRTUAL, args.r#virtual);
		self.set_cli_bool(keys::MACHINE, args.machine);
	}

	fn apply_command_args(&mut self, command: &Commands) {
		match command {
			Commands::List(args) => self.apply_list_args(args),
			Commands::Search(args) => {
				self.set_cli_bool("names_only", args.names_only);
				self.apply_list_args(&args.list_args);
			},
			Commands::Show(args) => {
				self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
				self.apply_info_flags(&args.info);
				self.set_cli_bool(keys::MACHINE, args.machine);
			},
			Commands::Policy(args) => {
				self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
				self.set_cli_bool(keys::MACHINE, args.machine);
			},
			Commands::Tree(args) => {
				self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
			},
			Commands::Backend(args) => {
				self.set_cli_bool(keys::MACHINE, args.machine);
			},
			Commands::Clean(args) => {
				self.set_cli_bool("lists", args.lists);
				self.set_cli_bool("fetch", args.fetch);
			},
			Commands::Download(args) => self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names),
			Commands::History(_) => {},
			Commands::Fetch(args) => {
				self.set_cli_bool("non_free", args.non_free);
				self.set_cli_bool("https_only", args.https_only);
				self.set_cli_bool("sources", args.sources);
				if let Some(auto) = args.auto {
					self.overrides
						.insert(keys::AUTO.to_string(), OptType::Int(auto));
				}
				self.set_cli_vec(keys::COUNTRY, &args.country);
				self.set_cli_string("debian", &args.debian);
				self.set_cli_string("ubuntu", &args.ubuntu);
				self.set_cli_string("devuan", &args.devuan);
			},
			Commands::Update(_) => {},
			Commands::Upgrade(args) => {
				self.set_cli_bool("print_uris", args.print_uris);
				self.set_cli_vec(keys::EXCLUDE, &args.exclude);
				self.set_cli_bool(keys::FULL, args.full);
				self.set_cli_bool("no_full", args.no_full);
				self.set_cli_bool(keys::SAFE, args.safe);
				self.apply_transaction_flags(&args.transaction);
				self.apply_install_flags(&args.recommends);
				self.apply_auto_remove_flags(&args.auto_remove);
			},
			Commands::FullUpgrade(args) | Commands::SafeUpgrade(args) => {
				self.set_cli_bool("print_uris", args.print_uris);
				self.set_cli_vec(keys::EXCLUDE, &args.exclude);
				self.set_cli_bool(keys::FULL, args.full);
				self.set_cli_bool("no_full", args.no_full);
				self.set_cli_bool(keys::SAFE, args.safe);
				self.apply_transaction_flags(&args.transaction);
				self.apply_install_flags(&args.recommends);
				self.apply_auto_remove_flags(&args.auto_remove);
			},
			Commands::Install(args) => {
				self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
				self.set_cli_bool("reinstall", args.reinstall);
				self.set_cli_bool(keys::ONLY_UPGRADE, args.only_upgrade);
				self.apply_transaction_flags(&args.transaction);
				self.apply_fix_broken_flags(&args.fix_broken);
				self.apply_install_flags(&args.recommends);
				self.apply_auto_remove_flags(&args.auto_remove);
			},
			Commands::Remove(args) | Commands::Purge(args) => {
				self.set_cli_vec(keys::PKG_NAMES, &args.pkg_names);
				self.apply_transaction_flags(&args.transaction);
				self.apply_fix_broken_flags(&args.fix_broken);
				self.apply_auto_remove_flags(&args.auto_remove);
			},
			Commands::AutoRemove(args) | Commands::AutoPurge(args) => {
				self.set_cli_bool("remove_config", args.remove_config);
				self.apply_transaction_flags(&args.transaction);
			},
			Commands::Moo(args) => {
				self.set_cli_bool("help", args.help);
				self.set_cli_bool(keys::UPDATE, args.update);
				self.set_cli_bool(keys::NO_UPDATE, args.no_update);
			},
		}
	}

	pub fn apply_solver_default(&self) -> Result<()> {
		if !self.apt.find("APT::Solver", "").is_empty() {
			return Ok(());
		}

		// libapt does not load the solver defaults added by APT's CLI.
		// `config::solver` safely caches the apt-config result across
		// invocations.
		let options = self
			.get_vec(keys::OPTION)
			.map(Vec::as_slice)
			.unwrap_or_default();
		match super::solver::resolve(
			&self.apt,
			options,
			super::solver::default_cache_path().as_deref(),
		)? {
			super::solver::QueryOutcome::Resolved(Some(solver)) => {
				self.apt.set("APT::Solver", &solver)
			},
			super::solver::QueryOutcome::Resolved(None) => {},
			super::solver::QueryOutcome::Unavailable => {
				warn!("apt-config was not found; using libapt's existing default solver");
			},
		}
		Ok(())
	}

	#[cfg(test)]
	pub fn load_args(&mut self, args: &ArgMatches) -> Result<()> {
		for id in args.ids() {
			let key = id.as_str().to_string();
			if Some(ValueSource::CommandLine) != args.value_source(&key) {
				continue;
			}

			if let Ok(Some(value)) = args.try_get_one::<bool>(&key) {
				self.overrides.insert(key, OptType::Bool(*value));
				continue;
			}

			if let Ok(Some(value)) = args.try_get_one::<ColorChoice>(&key) {
				self.overrides.insert(key, OptType::Switch((*value).into()));
				continue;
			}

			if let Ok(Some(value)) = args.try_get_occurrences::<String>(&key) {
				let mut values: Vec<_> = value.flatten().cloned().collect();
				if values.len() == 1
					&& ![keys::PKG_NAMES, keys::OPTION, keys::COUNTRY, keys::EXCLUDE]
						.contains(&key.as_str())
				{
					let value = values.pop().unwrap();
					self.overrides.insert(key, OptType::String(value));
				} else {
					self.overrides.insert(key, OptType::VecString(values));
				}
				continue;
			}

			if let Ok(Some(value)) = args.try_get_one::<u8>(&key) {
				self.overrides.insert(key, OptType::Int(*value));
				continue;
			}

			if let Ok(Some(value)) = args.try_get_one::<u64>(&key) {
				self.overrides.insert(key, OptType::Int64(*value));
			}
		}

		self.apply_overrides()
	}

	fn apply_overrides(&mut self) -> Result<()> {
		setup_color(self.file.color.with_mode(self.color_mode()));
		crate::render::text::set_emoji_width(self.emoji_width());

		if let Some(options) = self.get_vec(keys::OPTION) {
			for raw_opt in options {
				let Some((key, value)) = raw_opt.split_once("=") else {
					bail!("{}", t!("config-option", "option" => raw_opt));
				};
				if let Some(key) = key.strip_suffix("::") {
					self.apt.set_vector(key, &vec![value]);
				} else {
					self.apt.set(key, value);
				}
			}
		}

		for (key, apt_key) in [
			(keys::INSTALL_RECOMMENDS, "APT::Install-Recommends"),
			(keys::INSTALL_SUGGESTS, "APT::Install-Suggests"),
			(keys::ONLY_UPGRADE, "APT::Get::Only-Upgrade"),
		] {
			if self.get_bool(&format!("no_{key}"), false) {
				self.apt.set(apt_key, "0");
			} else if self.get_bool(key, false) {
				self.apt.set(apt_key, "1");
			}
		}

		if let Some(release) = self.get_str(keys::TARGET_RELEASE) {
			self.apt.set("APT::Default-Release", release);
		}

		Ok(())
	}

	fn apply_log_level(&self) {
		let mut logger_guard = logger::get_logger().lock().unwrap();
		logger_guard.set_level(Level::Info);
		for (enabled, level) in [
			(self.verbose(), Level::Verbose),
			(self.debug(), Level::Debug),
		] {
			if enabled {
				logger_guard.set_level(level);
			}
		}
	}

	pub fn get_bool(&self, key: &str, default: bool) -> bool {
		self.overrides
			.get(key)
			.and_then(OptType::as_bool)
			.or_else(|| self.file.bool(key))
			.unwrap_or(default)
	}

	pub fn set_bool(&mut self, key: &str, value: bool) {
		self.overrides.insert(key.to_string(), OptType::Bool(value));
	}

	pub fn set_history_dir<S: Into<String>>(&mut self, dir: S) {
		self.overrides
			.insert(keys::HISTORY_DIR.to_string(), OptType::String(dir.into()));
	}

	pub fn history_alias(&self) -> Option<&str> {
		self.get_str(keys::ALIAS)
			.or(self.file.dot.alias.as_deref())
			.map(str::trim)
			.filter(|alias| !alias.is_empty())
	}

	pub fn get_str(&self, key: &str) -> Option<&str> {
		self.overrides.get(key).and_then(|opt| {
			opt.as_vec_string()
				.and_then(|v| v.first().map(|s| s.as_str()))
				.or(opt.as_string())
		})
	}

	pub fn get_vec(&self, key: &str) -> Option<&Vec<String>> {
		self.overrides.get(key).and_then(OptType::as_vec_string)
	}

	pub fn get_mut_vec(&mut self, key: &str) -> Option<&mut Vec<String>> {
		if let OptType::VecString(vec) = self.overrides.get_mut(key)? {
			return Some(vec);
		}
		None
	}

	pub fn get_path(&self, dir: &Paths) -> PathBuf {
		match dir.spec() {
			PathSpec::Fixed(path) if matches!(dir, Paths::History) => self
				.get_str(keys::HISTORY_DIR)
				.map(PathBuf::from)
				.unwrap_or_else(|| PathBuf::from(path)),
			PathSpec::Fixed(path) => PathBuf::from(path),
			PathSpec::Apt { key, default } => PathBuf::from(self.apt.file(key, default)),
		}
	}

	pub fn get_file(&self, file: &Paths) -> String { self.get_path(file).to_string_lossy().into() }

	pub fn ui_mode(&self) -> UiMode {
		if self.get_bool(keys::NO_TUI, false) {
			return match self.file.ui.mode {
				UiMode::Tui => UiMode::Auto,
				mode => mode,
			};
		}

		if self.get_bool(keys::TUI, false) {
			return UiMode::Tui;
		}

		self.file.ui.mode
	}

	pub fn color_mode(&self) -> Switch {
		if self.get_bool(keys::NO_COLOR, false)
			|| std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
		{
			return Switch::Never;
		}

		self.overrides
			.get(keys::COLOR)
			.and_then(OptType::as_switch)
			.unwrap_or_else(|| self.file.color_mode())
	}

	pub fn unit_format(&self) -> UnitStr { self.file.unit_format() }

	pub fn emoji_width(&self) -> EmojiWidth {
		if let Ok(value) = std::env::var("DOT_EMOJI_WIDTH") {
			match value.trim().to_ascii_lowercase().as_str() {
				"1" | "narrow" | "single" => return EmojiWidth::Narrow,
				"2" | "wide" | "double" => return EmojiWidth::Wide,
				_ => {},
			}
		}
		self.file.ui.emoji_width
	}

	pub fn unit_str(&self, unit: u64) -> String { self.unit_format().str(unit) }

	pub fn get_no_bool(&self, key: &str, default: bool) -> bool {
		let mut no_option = String::from("no_");
		no_option += key;
		if self.get_bool(&no_option, false) {
			return false;
		}
		self.get_bool(key, default)
	}

	pub fn pkg_names(&self) -> Result<Vec<String>> {
		let Some(pkg_names) = self.get_vec(keys::PKG_NAMES) else {
			bail!("{}", t!("pkg-required"));
		};

		let mut deduped = pkg_names.clone();
		deduped.sort();
		deduped.dedup();

		Ok(deduped)
	}

	pub fn arches(&self) -> Vec<String> {
		if self.get_bool(keys::ALL_ARCHES, false) {
			self.apt.get_architectures()
		} else {
			vec![self.apt.get_architectures().into_iter().next().unwrap()]
		}
	}

	pub fn countries(&self) -> Option<&Vec<String>> { self.get_vec(keys::COUNTRY) }

	pub fn auto(&self) -> Option<u8> { self.overrides.get(keys::AUTO).and_then(OptType::as_int) }

	pub fn allow_unauthenticated(&self) -> bool {
		self.get_bool(keys::ALLOW_UNAUTHENTICATED, false)
			|| self.apt.bool("APT::Get::AllowUnauthenticated", false)
	}

	pub fn simple_summary(&self) -> bool { self.get_bool(keys::SIMPLE, false) }

	/// Whether this transaction should remove unused packages.
	///
	/// Explicit autoremove commands always do. Otherwise, assume-yes suppresses
	/// implicit removal unless the command line explicitly enabled it.
	pub fn should_auto_remove(&self) -> bool {
		if matches!(self.command.as_str(), "autoremove" | "autopurge") {
			return true;
		}

		if !self.get_no_bool(keys::AUTO_REMOVE, true) {
			return false;
		}

		!self.get_bool(keys::ASSUME_YES, false) || self.overrides.contains_key(keys::AUTO_REMOVE)
	}

	pub fn debug(&self) -> bool { self.get_bool(keys::DEBUG, false) }

	pub fn verbose(&self) -> bool { self.get_bool(keys::VERBOSE, self.debug()) }
}

#[cfg(test)]
mod test {
	use std::sync::{LazyLock, Mutex, MutexGuard};

	use clap::parser::ValueSource;
	use clap::{CommandFactory, FromArgMatches};

	use super::Config;
	use crate::cli::commands::{Install, Upgrade as UpgradeCommand};
	use crate::cli::flags::{AutoRemoveFlags, FixBrokenFlags, InstallFlags, TransactionFlags};
	use crate::cli::{Commands, DotParser};
	use crate::cmd::CommandSetup;
	use crate::config::file::{ConfigFile, UiMode};
	use crate::config::{OptType, Paths, Switch, keys};
	use crate::util::NumSys;

	static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

	fn test_lock() -> MutexGuard<'static, ()> { TEST_LOCK.lock().unwrap() }

	#[test]
	fn file_defaults_match_the_target_shape() {
		let _guard = test_lock();
		let file = ConfigFile::default();

		assert!(file.dot.auto_remove);
		assert!(file.dot.auto_update);
		assert!(!file.dot.update_show_packages);
		assert!(!file.dot.full_upgrade);
		assert!(!file.dot.simple);
		assert_eq!(file.ui.mode, UiMode::Auto);
		assert_eq!(file.ui.unit, NumSys::Decimal);
		assert_eq!(file.color.mode, Switch::Auto);
	}

	#[test]
	fn fixed_paths_are_constant() {
		let _guard = test_lock();
		let config = Config::default();

		let dot_sources = config.get_path(&Paths::DotSources);
		assert_eq!(
			dot_sources.to_string_lossy(),
			"/etc/apt/sources.list.d/dot.sources"
		);

		let history = config.get_path(&Paths::History);
		assert_eq!(history.to_string_lossy(), "/var/lib/dot/history");
	}

	#[test]
	fn history_dir_override_changes_history_path_only() {
		let _guard = test_lock();
		let mut config = Config::default();

		config.set_history_dir("/tmp/dot-history-test");

		assert_eq!(
			config.get_path(&Paths::History).to_string_lossy(),
			"/tmp/dot-history-test"
		);
		assert_eq!(
			config.get_path(&Paths::DotSources).to_string_lossy(),
			"/etc/apt/sources.list.d/dot.sources"
		);
	}

	#[test]
	fn pkg_names_are_sorted_and_deduped() {
		let _guard = test_lock();
		let mut config = Config::default();
		config.overrides.insert(
			keys::PKG_NAMES.to_string(),
			OptType::VecString(vec!["b".into(), "a".into(), "b".into(), "a".into()]),
		);

		let names = config.pkg_names().unwrap();
		assert_eq!(names, vec!["a", "b"]);
	}

	#[test]
	fn no_bool_overrides_true() {
		let _guard = test_lock();
		let mut config = Config::default();
		config.set_bool("feature", true);
		config.set_bool("no_feature", true);

		assert!(!config.get_no_bool("feature", false));
	}

	#[test]
	fn assume_prompt_flags_load_from_cli() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from(["dot", "install", "--assume-no", "demo"])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.get_bool(keys::ASSUME_NO, false));
	}

	#[test]
	fn assume_yes_uses_config_default() {
		let _guard = test_lock();
		let mut file = ConfigFile::default();
		file.dot.assume_yes = true;
		let config = Config::from_file(file);

		assert!(config.get_bool(keys::ASSUME_YES, false));
	}

	#[test]
	fn full_upgrade_uses_config_default() {
		let _guard = test_lock();
		let mut file = ConfigFile::default();
		file.dot.full_upgrade = true;
		let config = Config::from_file(file);

		assert!(config.get_bool(keys::FULL, false));
	}

	#[test]
	fn apt_behavior_flags_set_apt_config() {
		let _guard = test_lock();
		let mut config = Config::default();
		config.apt.clear("APT::Install-Recommends");
		config.apt.clear("APT::Install-Suggests");
		let args = DotParser::command()
			.try_get_matches_from(["dot", "install", "demo"])
			.unwrap();
		config.load_args(args.subcommand().unwrap().1).unwrap();
		assert_eq!(config.apt.find("APT::Install-Recommends", ""), "");
		assert_eq!(config.apt.find("APT::Install-Suggests", ""), "");

		for (flags, recommends, suggests) in [
			(vec![], false, true),
			(
				vec![
					"-o",
					"APT::Install-Recommends=1",
					"-o",
					"APT::Install-Suggests=0",
				],
				true,
				false,
			),
			(vec!["--install-recommends"], true, true),
			(vec!["--no-install-suggests"], false, false),
			(
				vec![
					"-o",
					"APT::Install-Recommends=1",
					"-o",
					"APT::Install-Suggests=0",
					"--no-install-recommends",
					"--install-suggests",
				],
				false,
				true,
			),
			(
				vec![
					"--install-recommends",
					"--no-install-suggests",
					"-o",
					"APT::Install-Recommends=0",
					"-o",
					"APT::Install-Suggests=1",
				],
				true,
				false,
			),
		] {
			let args = DotParser::command()
				.try_get_matches_from(["dot", "install", "demo"].into_iter().chain(flags))
				.unwrap();
			let mut config = Config::default();
			config.apt.set("APT::Install-Recommends", "0");
			config.apt.set("APT::Install-Suggests", "1");
			config.load_args(args.subcommand().unwrap().1).unwrap();
			assert_eq!(config.apt.bool("APT::Install-Recommends", true), recommends);
			assert_eq!(config.apt.bool("APT::Install-Suggests", false), suggests);
		}

		let args = DotParser::command()
			.try_get_matches_from([
				"dot",
				"install",
				"--no-install-recommends",
				"--install-suggests",
				"--target-release",
				"testing",
				"--only-upgrade",
				"--no-fix-broken",
				"demo",
			])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();
		config.apt.clear("APT::Install-Recommends");
		config.apt.clear("APT::Install-Suggests");
		config.apt.clear("APT::Default-Release");
		config.apt.clear("APT::Get::Only-Upgrade");

		config.load_args(cmd).unwrap();

		assert!(!config.apt.bool("APT::Install-Recommends", true));
		assert!(config.apt.bool("APT::Install-Suggests", false));
		assert_eq!(config.apt.find("APT::Default-Release", ""), "testing");
		assert!(!config.get_no_bool(keys::FIX_BROKEN, true));
		assert!(config.apt.bool("APT::Get::Only-Upgrade", false));
		config.apt.clear("APT::Get::Only-Upgrade");

		for command in [
			"install",
			"remove",
			"purge",
			"upgrade",
			"full-upgrade",
			"dist-upgrade",
			"safe-upgrade",
			"autoremove",
			"autopurge",
		] {
			for flag in ["-t", "--target-release"] {
				let args = DotParser::command()
					.try_get_matches_from(["dot", command, flag, "testing"])
					.unwrap();
				let (_, cmd) = args.subcommand().unwrap();
				let mut config = Config::default();
				config.apt.clear("APT::Default-Release");

				config.load_args(cmd).unwrap();

				assert_eq!(config.apt.find("APT::Default-Release", ""), "testing");
			}
		}

		config.apt.clear("APT::Install-Recommends");
		config.apt.clear("APT::Install-Suggests");
		config.apt.clear("APT::Default-Release");
	}

	#[test]
	fn apt_vector_options_append_values() {
		let _guard = test_lock();
		let key = "DPkg::Pre-Invoke";
		let args = DotParser::command()
			.try_get_matches_from([
				"dot",
				"-o",
				"DPkg::Pre-Invoke::=exit 23",
				"-o",
				"DPkg::Pre-Invoke::=exit 24",
				"install",
				"demo",
			])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();
		config.apt.clear(key);

		config.load_args(cmd).unwrap();

		assert_eq!(config.apt.find_vector(key), ["exit 23", "exit 24"]);
		config.apt.clear(key);
	}

	#[test]
	fn transaction_safety_flags_load_from_cli() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from([
				"dot",
				"remove",
				"--remove-essential",
				"--no-autoremove",
				"demo",
			])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.get_bool(keys::REMOVE_ESSENTIAL, false));
		assert!(!config.get_no_bool(keys::AUTO_REMOVE, true));
	}

	#[test]
	fn assume_yes_requires_explicit_auto_remove() {
		let _guard = test_lock();

		for (args, expected) in [
			(&["dot", "upgrade"][..], true),
			(&["dot", "upgrade", "-y"][..], false),
			(&["dot", "upgrade", "-y", "--autoremove"][..], true),
			(&["dot", "autoremove", "-y"][..], true),
		] {
			let args = DotParser::command().try_get_matches_from(args).unwrap();
			let (name, command) = args.subcommand().unwrap();
			let mut config = Config::default();
			config.load_command(name, command).unwrap();

			assert_eq!(config.should_auto_remove(), expected);
		}

		let mut file = ConfigFile::default();
		file.dot.assume_yes = true;
		assert!(!Config::from_file(file).should_auto_remove());

		let args = DotParser::command()
			.try_get_matches_from(["dot", "autoremove", "-y"])
			.unwrap();
		let (name, command) = args.subcommand().unwrap();
		let mut file = ConfigFile::default();
		file.dot.auto_remove = false;
		let mut config = Config::from_file(file);
		config.load_command(name, command).unwrap();
		assert!(config.should_auto_remove());
	}

	#[test]
	fn update_flags_load_from_cli() {
		let _guard = test_lock();
		let update_args = DotParser::command()
			.try_get_matches_from(["dot", "install", "--update", "demo"])
			.unwrap();
		let (_, cmd) = update_args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.get_bool(keys::UPDATE, false));

		let no_update_args = DotParser::command()
			.try_get_matches_from(["dot", "upgrade", "--no-update"])
			.unwrap();
		let (_, cmd) = no_update_args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.get_bool(keys::NO_UPDATE, false));
	}

	#[test]
	fn upgrade_exclude_flags_load_from_cli() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from(["dot", "upgrade", "--exclude", "foo", "--exclude", "linux-*"])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert_eq!(
			config.get_vec(keys::EXCLUDE).unwrap(),
			&vec!["foo".to_string(), "linux-*".to_string()]
		);
	}

	#[test]
	fn list_filter_flags_load_from_cli() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from(["dot", "list", "--all-arches", "--virtual"])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.get_bool(keys::ALL_ARCHES, false));
		assert!(config.get_bool(keys::VIRTUAL, false));
	}

	#[test]
	fn simple_summary_flags_load_from_cli() {
		let _guard = test_lock();
		let simple_args = DotParser::command()
			.try_get_matches_from(["dot", "install", "--simple", "demo"])
			.unwrap();
		let (_, cmd) = simple_args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert!(config.simple_summary());
	}

	#[test]
	fn simple_summary_uses_config_default() {
		let _guard = test_lock();
		let mut file = ConfigFile::default();
		file.dot.simple = true;
		let config = Config::from_file(file);

		assert!(config.simple_summary());
	}

	#[test]
	fn load_command_sets_update_flag_and_command_name() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from(["dot", "install", "--update", "demo"])
			.unwrap();
		let (name, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_command(name, cmd).unwrap();

		assert_eq!(config.command, "install");
		assert!(config.get_bool(keys::UPDATE, false));
	}

	#[test]
	fn update_early_uses_auto_update_for_upgrade_by_default() {
		let _guard = test_lock();
		let mut config = Config::default();
		let command = Commands::Upgrade(UpgradeCommand {
			print_uris: false,
			exclude: Vec::new(),
			full: false,
			no_full: false,
			safe: false,
			transaction: TransactionFlags::default(),
			recommends: InstallFlags::default(),
			auto_remove: AutoRemoveFlags::default(),
		});

		assert!(CommandSetup::new(&command, &mut config).update_early);
	}

	#[test]
	fn update_early_respects_no_update() {
		let _guard = test_lock();
		let mut config = Config::default();
		config.set_bool(keys::NO_UPDATE, true);
		let command = Commands::Upgrade(UpgradeCommand {
			print_uris: false,
			exclude: Vec::new(),
			full: false,
			no_full: false,
			safe: false,
			transaction: TransactionFlags::default(),
			recommends: InstallFlags::default(),
			auto_remove: AutoRemoveFlags::default(),
		});

		assert!(!CommandSetup::new(&command, &mut config).update_early);
	}

	#[test]
	fn update_early_runs_for_install_only_when_requested() {
		let _guard = test_lock();
		let mut config = Config::default();
		let command = Commands::Install(Install {
			pkg_names: vec!["demo".to_string()],
			reinstall: false,
			only_upgrade: false,
			transaction: TransactionFlags::default(),
			recommends: InstallFlags::default(),
			auto_remove: AutoRemoveFlags::default(),
			fix_broken: FixBrokenFlags::default(),
		});

		assert!(!CommandSetup::new(&command, &mut config).update_early);

		config.set_bool(keys::UPDATE, true);
		assert!(CommandSetup::new(&command, &mut config).update_early);
	}

	#[test]
	fn unit_format_uses_ui_section() {
		let _guard = test_lock();
		let file = ConfigFile::default();
		let config = Config::from_file(file);
		assert_eq!(config.unit_format().base(), NumSys::Decimal);
		assert_eq!(config.unit_str(2_048), "2 kB");

		let mut binary_file = ConfigFile::default();
		binary_file.ui.unit = NumSys::Binary;
		let binary = Config::from_file(binary_file);
		assert_eq!(binary.unit_str(2_048), "2 KiB");
	}

	#[test]
	fn ui_mode_respects_runtime_overrides() {
		let _guard = test_lock();
		let mut config = Config::default();

		assert_eq!(config.ui_mode(), UiMode::Auto);

		config.set_bool(keys::NO_TUI, true);
		assert_eq!(config.ui_mode(), UiMode::Auto);

		config.set_bool(keys::NO_TUI, false);
		config.set_bool(keys::TUI, true);
		assert_eq!(config.ui_mode(), UiMode::Tui);
	}

	#[test]
	fn no_tui_disables_only_optional_fullscreen_interfaces() {
		let _guard = test_lock();
		let mut file = ConfigFile::default();
		file.ui.mode = UiMode::Tui;
		let mut config = Config::from_file(file);

		config.set_bool(keys::NO_TUI, true);
		assert_eq!(config.ui_mode(), UiMode::Auto);

		let mut file = ConfigFile::default();
		file.ui.mode = UiMode::Plain;
		let mut config = Config::from_file(file);

		config.set_bool(keys::NO_TUI, true);
		assert_eq!(config.ui_mode(), UiMode::Plain);
	}

	#[test]
	fn no_color_overrides_the_configured_mode() {
		let _guard = test_lock();
		let args = DotParser::command()
			.try_get_matches_from(["dot", "search", "--no-color", "demo"])
			.unwrap();
		let (_, cmd) = args.subcommand().unwrap();
		let mut config = Config::default();

		config.load_args(cmd).unwrap();

		assert_eq!(config.color_mode(), Switch::Never);
	}

	#[test]
	fn no_color_env_value_rules() {
		let disables =
			|value: Option<&std::ffi::OsStr>| value.is_some_and(|value| !value.is_empty());
		assert!(disables(Some(std::ffi::OsStr::new("1"))));
		assert!(disables(Some(std::ffi::OsStr::new("true"))));
		assert!(!disables(Some(std::ffi::OsStr::new(""))));
		assert!(!disables(None));
	}

	#[test]
	fn typed_loader_matches_arg_matches_loader() {
		let _guard = test_lock();
		let cases: &[&[&str]] = &[
			&["dot", "moo"],
			&["dot", "moo", "--update"],
			&["dot", "--verbose", "--debug", "moo"],
			&[
				"dot",
				"-o",
				"APT::Install-Recommends=1",
				"-o",
				"DPkg::Pre-Invoke::=true",
				"install",
				"--install-recommends",
				"--no-install-suggests",
				"--target-release",
				"testing",
				"--only-upgrade",
				"--reinstall",
				"--no-fix-broken",
				"--autoremove",
				"-y",
				"--remove-essential",
				"--purge",
				"demo",
				"demo2",
			],
			&[
				"dot",
				"install",
				"--update",
				"--download-only",
				"--allow-unauthenticated",
				"--no-auto-remove",
				"--simple",
				"demo",
			],
			&[
				"dot",
				"upgrade",
				"--print-uris",
				"--exclude",
				"a",
				"--exclude",
				"b*",
				"--full",
				"--safe",
				"--no-update",
				"--assume-no",
				"--no-install-recommends",
				"--install-suggests",
			],
			&["dot", "full-upgrade"],
			&["dot", "dist-upgrade"],
			&["dot", "safe-upgrade"],
			&[
				"dot",
				"remove",
				"--purge",
				"--remove-essential",
				"--no-autoremove",
				"-f",
				"demo",
			],
			&["dot", "purge", "demo"],
			&["dot", "autoremove", "--remove-config", "-y"],
			&["dot", "autopurge", "--config"],
			&[
				"dot",
				"list",
				"--description",
				"--summary",
				"-i",
				"-u",
				"-V",
				"-m",
				"-a",
				"-A",
				"demo",
			],
			&["dot", "search", "-n", "--installed", "foo"],
			&["dot", "search", "--names-only", "foo"],
			&["dot", "show", "--machine", "-a", "demo"],
			&["dot", "info", "demo"],
			&["dot", "policy", "-m", "demo"],
			&["dot", "policy"],
			&["dot", "clean", "--lists", "--fetch"],
			&["dot", "clean"],
			&["dot", "download", "demo"],
			&[
				"dot",
				"fetch",
				"--non-free",
				"--https-only",
				"--sources",
				"--auto",
				"5",
				"-c",
				"US",
				"--debian",
				"sid",
			],
			&["dot", "fetch", "--auto"],
			&["dot", "fetch", "--ubuntu", "noble"],
			&["dot", "history"],
			&["dot", "history", "last"],
			&["dot", "history", "clear", "--all"],
			&["dot", "--color", "always", "list", "demo"],
			&["dot", "--no-color", "list", "demo"],
			&["dot", "--tui", "--history-dir", "/tmp/x", "list", "demo"],
			&["dot", "--no-tui", "list"],
		];

		// apply_overrides() writes into libapt's process-global config. Save
		// and restore every key these cases can touch so later tests see the
		// original system configuration.
		let apt = rust_apt::config::Config::new();
		let saved_keys = [
			"APT::Install-Recommends",
			"APT::Install-Suggests",
			"APT::Get::Only-Upgrade",
			"APT::Default-Release",
			"DPkg::Pre-Invoke",
		];
		let saved_values: Vec<_> = saved_keys
			.iter()
			.map(|key| apt.contains(key).then(|| apt.find(key, "")))
			.collect();
		let saved_pre_invoke = apt.find_vector("DPkg::Pre-Invoke");

		for argv in cases {
			let matches = DotParser::command()
				.try_get_matches_from(*argv)
				.unwrap_or_else(|error| panic!("failed to parse {argv:?}: {error}"));
			let (name, arg_matches) = matches.subcommand().expect("subcommand");
			let mut legacy = Config::default();
			legacy.load_command(name, arg_matches).unwrap();

			let parsed = DotParser::from_arg_matches(&matches).unwrap();
			let command = parsed.command.as_ref().unwrap();
			let mut typed = Config::default();
			if matches.value_source("color") == Some(ValueSource::CommandLine) {
				typed.set_color_switch(parsed.color.into());
			}
			typed.load_parsed(command.name(), &parsed, command).unwrap();

			assert_eq!(
				legacy.command, typed.command,
				"command mismatch for {argv:?}"
			);
			assert_eq!(
				legacy.overrides, typed.overrides,
				"override mismatch for {argv:?}"
			);

			for (key, value) in saved_keys.iter().zip(&saved_values) {
				if let Some(value) = value {
					apt.set(key, value);
				} else {
					apt.clear(key);
				}
			}
			apt.clear("DPkg::Pre-Invoke");
			if !saved_pre_invoke.is_empty() {
				let saved_refs: Vec<&str> = saved_pre_invoke.iter().map(String::as_str).collect();
				apt.set_vector("DPkg::Pre-Invoke", &saved_refs);
			}
		}
	}
}
