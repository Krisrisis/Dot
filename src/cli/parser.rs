use std::path::PathBuf;

use clap::{ColorChoice, Parser};

use super::commands::Commands;
use super::flags::TransactionFlags;

#[derive(Parser, Debug)]
#[clap(name = "dot")]
#[clap(author = "Blake Lee <blake@volian.org>")]
#[clap(version)]
#[clap(about = "Independent package manager for Debian/Ubuntu systems", long_about = None)]
pub struct DotParser {
	/// Disable scrolling text and print extra information
	#[clap(global = true, short, long, action)]
	pub verbose: bool,
	/// Print debug statements for solving issues
	#[clap(global = true, long, action)]
	pub debug: bool,

	/// Specify a different configuration file
	#[clap(short, long, value_parser, value_name = "FILE")]
	pub config: Option<PathBuf>,

	/// Override the history directory for tests and isolated fixtures
	#[clap(global = true, long, hide = true, value_name = "DIR")]
	pub history_dir: Option<PathBuf>,

	/// Tag history entries with an alias
	#[clap(global = true, long, value_name = "NAME")]
	pub alias: Option<String>,

	/// Enable optional full-screen interfaces
	#[clap(global = true, long, action, conflicts_with = "no_tui")]
	pub tui: bool,

	/// Disable optional full-screen interfaces
	#[clap(global = true, long, action, conflicts_with = "tui")]
	pub no_tui: bool,

	/// Passthrough Apt configurations
	#[clap(global = true, short = 'o', long, action)]
	pub option: Vec<String>,

	/// Set color mode (always, never, auto).
	#[clap(global = true, long, default_value = "auto")]
	pub color: ColorChoice,

	/// Disable color output.
	#[clap(global = true, long, action, conflicts_with = "color")]
	pub no_color: bool,

	#[clap(flatten)]
	pub transaction: TransactionFlags,

	#[clap(subcommand)]
	pub command: Option<Commands>,
}

#[cfg(test)]
mod tests {
	use clap::CommandFactory;

	use super::*;
	use crate::cli::commands::{HistoryCommand, HistorySelector};
	use crate::cli::help::help_command;
	use crate::render::test_support::assert_snapshot;

	#[test]
	fn history_info_aliases_parse() {
		for command in ["info", "show"] {
			let parsed = DotParser::try_parse_from(["dot", "history", command, "7"]).unwrap();
			let Some(Commands::History(args)) = parsed.command else {
				panic!("expected history command");
			};
			let Some(HistoryCommand::Info(target)) = args.command else {
				panic!("expected history info command");
			};

			assert_eq!(target.history_id, HistorySelector::Id(7));
		}
	}

	#[test]
	fn alias_option_parses_as_global_flag() {
		let parsed = DotParser::try_parse_from(["dot", "--alias", "workstation", "list"]).unwrap();
		assert_eq!(parsed.alias.as_deref(), Some("workstation"));
	}

	#[test]
	fn install_reinstall_flag_parses() {
		let parsed = DotParser::try_parse_from(["dot", "install", "--reinstall", "demo"]).unwrap();

		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};

		assert!(args.reinstall);
		assert_eq!(args.pkg_names, vec!["demo"]);
	}

	#[test]
	fn assume_prompt_flags_parse() {
		let parsed = DotParser::try_parse_from(["dot", "install", "-y", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.transaction.assume_yes);
		assert!(!args.transaction.assume_no);

		let parsed = DotParser::try_parse_from(["dot", "install", "-n", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.transaction.assume_no);
		assert!(!args.transaction.assume_yes);

		assert!(
			DotParser::try_parse_from(["dot", "install", "--assume-yes", "--assume-no", "demo",])
				.is_err()
		);
	}

	#[test]
	fn download_only_owns_short_d_at_action_and_global_levels() {
		let parsed = DotParser::try_parse_from(["dot", "install", "-d", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.transaction.download_only);
		assert!(!parsed.transaction.download_only);

		let parsed = DotParser::try_parse_from(["dot", "-d", "install", "demo"]).unwrap();
		assert!(parsed.transaction.download_only);
		assert!(matches!(parsed.command, Some(Commands::Install(_))));

		assert!(DotParser::try_parse_from(["dot", "--debug", "install", "demo"]).is_ok());
	}

	#[test]
	fn apt_behavior_flags_parse() {
		let parsed = DotParser::try_parse_from([
			"dot",
			"install",
			"--install-recommends",
			"--no-install-suggests",
			"-t",
			"testing",
			"--no-fix-broken",
			"demo",
		])
		.unwrap();

		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.recommends.install_recommends);
		assert!(args.recommends.no_install_suggests);
		assert_eq!(args.transaction.target_release.as_deref(), Some("testing"));
		assert!(args.fix_broken.no_fix_broken);

		assert!(
			DotParser::try_parse_from([
				"dot",
				"install",
				"--install-suggests",
				"--no-install-suggests",
				"demo",
			])
			.is_err()
		);
	}

	#[test]
	fn transaction_safety_flags_parse() {
		let parsed = DotParser::try_parse_from([
			"dot",
			"remove",
			"--remove-essential",
			"--no-autoremove",
			"demo",
		])
		.unwrap();

		let Some(Commands::Remove(args)) = parsed.command else {
			panic!("expected remove command");
		};
		assert!(args.transaction.remove_essential);
		assert!(args.auto_remove.no_auto_remove);

		let parsed = DotParser::try_parse_from(["dot", "install", "--autoremove", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.auto_remove.auto_remove);

		assert!(
			DotParser::try_parse_from([
				"dot",
				"install",
				"--auto-remove",
				"--no-autoremove",
				"demo",
			])
			.is_err()
		);
	}

	#[test]
	fn update_flags_parse() {
		let parsed = DotParser::try_parse_from(["dot", "install", "--update", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.transaction.update);
		assert!(!args.transaction.no_update);

		let parsed = DotParser::try_parse_from(["dot", "upgrade", "--no-update"]).unwrap();
		let Some(Commands::Upgrade(args)) = parsed.command else {
			panic!("expected upgrade command");
		};
		assert!(args.transaction.no_update);
		assert!(!args.transaction.update);

		assert!(DotParser::try_parse_from(["dot", "upgrade", "--update", "--no-update",]).is_err());
	}

	#[test]
	fn upgrade_exclude_flags_parse() {
		let parsed = DotParser::try_parse_from([
			"dot",
			"upgrade",
			"--exclude",
			"foo",
			"--exclude",
			"linux-*",
		])
		.unwrap();

		let Some(Commands::Upgrade(args)) = parsed.command else {
			panic!("expected upgrade command");
		};

		assert_eq!(args.exclude, vec!["foo", "linux-*"]);
	}

	#[test]
	fn all_arches_flags_parse() {
		let parsed = DotParser::try_parse_from(["dot", "list", "--all-arches"]).unwrap();
		let Some(Commands::List(args)) = parsed.command else {
			panic!("expected list command");
		};
		assert!(args.info.all_arches);

		let parsed = DotParser::try_parse_from(["dot", "search", "-A", "demo"]).unwrap();
		let Some(Commands::Search(args)) = parsed.command else {
			panic!("expected search command");
		};
		assert!(args.list_args.info.all_arches);
	}

	#[test]
	fn virtual_flags_parse() {
		let parsed = DotParser::try_parse_from(["dot", "list", "--virtual"]).unwrap();
		let Some(Commands::List(args)) = parsed.command else {
			panic!("expected list command");
		};
		assert!(args.r#virtual);

		let parsed = DotParser::try_parse_from(["dot", "search", "-V", "demo"]).unwrap();
		let Some(Commands::Search(args)) = parsed.command else {
			panic!("expected search command");
		};
		assert!(args.list_args.r#virtual);
	}

	#[test]
	fn simple_summary_flags_parse() {
		let parsed = DotParser::try_parse_from(["dot", "install", "--simple", "demo"]).unwrap();
		let Some(Commands::Install(args)) = parsed.command else {
			panic!("expected install command");
		};
		assert!(args.transaction.simple);
	}

	#[test]
	fn compatibility_aliases_parse() {
		assert!(matches!(
			DotParser::try_parse_from(["dot", "dist-upgrade"])
				.unwrap()
				.command,
			Some(Commands::FullUpgrade(_))
		));
		assert!(matches!(
			DotParser::try_parse_from(["dot", "uninstall", "demo"])
				.unwrap()
				.command,
			Some(Commands::Remove(_))
		));
		assert!(matches!(
			DotParser::try_parse_from(["dot", "info", "demo"])
				.unwrap()
				.command,
			Some(Commands::Show(_))
		));

		for flag in ["-n", "--names", "--names-only"] {
			let parsed = DotParser::try_parse_from(["dot", "search", flag, "demo"]).unwrap();
			let Some(Commands::Search(args)) = parsed.command else {
				panic!("expected search command");
			};
			assert!(args.names_only);
		}

		let parsed = DotParser::try_parse_from(["dot", "autoremove", "--config"]).unwrap();
		let Some(Commands::AutoRemove(args)) = parsed.command else {
			panic!("expected autoremove command");
		};
		assert!(args.remove_config);

		let parsed = DotParser::try_parse_from(["dot", "search", "--no-color", "demo"]).unwrap();
		assert!(parsed.no_color);
	}

	#[test]
	fn retired_options_are_rejected() {
		for args in [
			vec!["dot", "--license"],
			vec!["dot", "install", "--raw-dpkg", "demo"],
			vec!["dot", "download", "--fetch", "demo"],
		] {
			assert!(DotParser::try_parse_from(args).is_err());
		}
	}

	#[test]
	fn fetch_auto_requires_a_positive_count() {
		let parsed = DotParser::try_parse_from(["dot", "fetch", "--auto"]).unwrap();
		let Some(Commands::Fetch(args)) = parsed.command else {
			panic!("expected fetch command");
		};
		assert_eq!(args.auto, Some(3));

		assert!(DotParser::try_parse_from(["dot", "fetch", "--auto", "0"]).is_err());
	}

	#[test]
	fn help_version_and_usage_use_dot_brand_and_snapshot() {
		let help = help_command().render_help().to_string();
		assert!(help.contains("dot Help"));
		assert!(!help.contains("Commandline front-end for libapt-pkg"));
		assert!(help.contains("Usage: dot [OPTIONS] [COMMAND]"));
		assert!(!help.to_lowercase().contains("nala"));
		assert_snapshot("help/dot_help.txt", &help);

		let version = DotParser::command().render_version().to_string();
		assert_eq!(version, format!("dot {}\n", env!("CARGO_PKG_VERSION")));

		let error = DotParser::try_parse_from(["dot", "install", "--not-a-real-flag"])
			.unwrap_err()
			.to_string();
		assert!(error.contains("Usage: dot install [OPTIONS] [PKG_NAMES]..."));
		assert!(!error.to_lowercase().contains("nala"));

		let catalog = include_str!("../../locales/en-US/main.ftl").to_lowercase();
		assert!(!catalog.contains("nala"));
	}
}
