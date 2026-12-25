//! Runtime CLI invocation parsing for single and flat multi-action commands.

use std::ffi::OsString;

use clap::FromArgMatches;
use clap::parser::ValueSource;

use super::actions::{Tokenized, tokenize_flat};
use super::commands::Commands;
use super::help::help_command;
use super::parser::DotParser;

/// One action parsed from a flat multi-action command line.
pub struct MultiAction {
	/// Root parser populated with global prefix options and this segment's
	/// options (used to apply segment-level globals to the action config).
	pub cli: DotParser,
	pub command: Commands,
}

/// Parsed command line invocation.
pub enum Invocation {
	/// No action was given (`dot`, `dot --no-color`, ...): print the banner.
	Bare {
		cli: DotParser,
		color_from_cli: bool,
	},
	/// A single action, parsed by the regular clap subcommand parser.
	Single {
		cli: DotParser,
		command: Commands,
		color_from_cli: bool,
	},
	/// Two or more flat actions.
	Multi {
		global: DotParser,
		actions: Vec<MultiAction>,
		color_from_cli: bool,
	},
}

impl Invocation {
	pub fn primary_cli(&self) -> &DotParser {
		match self {
			Self::Bare { cli, .. } | Self::Single { cli, .. } => cli,
			Self::Multi { global, .. } => global,
		}
	}

	pub fn color_from_cli(&self) -> bool {
		match self {
			Self::Bare { color_from_cli, .. }
			| Self::Single { color_from_cli, .. }
			| Self::Multi { color_from_cli, .. } => *color_from_cli,
		}
	}

	pub fn has_actions(&self) -> bool {
		!matches!(self, Self::Bare { .. })
	}
}

fn parse_matches(argv: Vec<OsString>) -> Result<(clap::ArgMatches, DotParser), clap::Error> {
	let command = help_command();
	let matches = command.try_get_matches_from(argv)?;
	let cli = DotParser::from_arg_matches(&matches)?;
	Ok((matches, cli))
}

fn argv_with(prefix: &[OsString], rest: &[OsString]) -> Vec<OsString> {
	let mut argv = Vec::with_capacity(1 + prefix.len() + rest.len());
	argv.push(OsString::from("dot"));
	argv.extend(prefix.iter().cloned());
	argv.extend(rest.iter().cloned());
	argv
}

pub fn parse_invocation_from(tokens: Vec<OsString>) -> Result<Invocation, clap::Error> {
	match tokenize_flat(&tokens) {
		Tokenized::Single(normalized) => {
			let (matches, mut cli) = parse_matches(argv_with(&[], &normalized))?;
			let color_from_cli =
				matches.value_source("color") == Some(ValueSource::CommandLine);
			match cli.command.take() {
				Some(command) => Ok(Invocation::Single {
					cli,
					command,
					color_from_cli,
				}),
				None => Ok(Invocation::Bare { cli, color_from_cli }),
			}
		},
		Tokenized::Multi { prefix, segments } => {
			let (prefix_matches, prefix_cli) = parse_matches(argv_with(&[], &prefix))?;
			let color_from_cli =
				prefix_matches.value_source("color") == Some(ValueSource::CommandLine);
			let mut actions = Vec::with_capacity(segments.len());
			for segment in segments {
				let (_matches, mut cli) = parse_matches(argv_with(&prefix, &segment))?;
				let Some(command) = cli.command.take() else {
					return Err(clap::Error::raw(
						clap::error::ErrorKind::InvalidValue,
						"expected an action",
					));
				};
				actions.push(MultiAction { cli, command });
			}
			Ok(Invocation::Multi {
				global: prefix_cli,
				actions,
				color_from_cli,
			})
		},
	}
}

pub fn parse_invocation() -> Result<Invocation, clap::Error> {
	let tokens: Vec<OsString> = std::env::args_os().skip(1).collect();
	parse_invocation_from(tokens)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn args(items: &[&str]) -> Vec<OsString> {
		items.iter().map(OsString::from).collect()
	}

	#[test]
	fn single_and_multi_invocations_are_distinguished() {
		let single = parse_invocation_from(args(&["install", "--reinstall", "demo"])).unwrap();
		let Invocation::Single { command, .. } = single else {
			panic!("expected single");
		};
		let Commands::Install(install) = command else {
			panic!("expected install");
		};
		assert!(install.reinstall);
		assert_eq!(install.pkg_names, vec!["demo"]);

		let multi = parse_invocation_from(args(&[
			"--assume-yes",
			"install",
			"--no-recommends",
			"pkgA",
			"remove",
			"--purge",
			"pkgB",
		]))
		.unwrap();
		let Invocation::Multi { global, actions, .. } = multi else {
			panic!("expected multi");
		};
		assert!(global.transaction.assume_yes);
		assert_eq!(actions.len(), 2);
		assert!(matches!(actions[0].command, Commands::Install(_)));
		assert!(matches!(actions[1].command, Commands::Remove(_)));
	}

	#[test]
	fn bare_and_help_invocations_stay_on_the_regular_parser() {
		assert!(!parse_invocation_from(args(&[])).unwrap().has_actions());
		let help = parse_invocation_from(args(&["help", "install"]));
		let error = help.err().expect("help is rendered as a clap help error");
		assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
	}

	#[test]
	fn colliding_package_names_are_disambiguated_with_dot_slash_or_double_dash() {
		for tokens in [
			vec!["install", "./remove"],
			vec!["install", "--", "remove"],
		] {
			let invocation = parse_invocation_from(args(&tokens)).unwrap();
			let Invocation::Single { command, .. } = invocation else {
				panic!("expected single invocation for {tokens:?}");
			};
			let Commands::Install(install) = command else {
				panic!("expected install for {tokens:?}");
			};
			assert_eq!(install.pkg_names, vec!["remove"], "{tokens:?}");
		}
	}

	#[test]
	fn an_unescaped_action_name_starts_the_next_action() {
		let invocation = parse_invocation_from(args(&["install", "remove"])).unwrap();
		let Invocation::Multi { actions, .. } = invocation else {
			panic!("expected multi invocation");
		};
		assert_eq!(actions.len(), 2);
		let Commands::Install(install) = &actions[0].command else {
			panic!("expected install");
		};
		assert!(install.pkg_names.is_empty());
		assert!(matches!(actions[1].command, Commands::Remove(_)));
	}

	#[test]
	fn dot_do_is_removed_and_double_colon_is_not_a_separator() {
		let error = parse_invocation_from(args(&["do", "update", "::", "install", "pkgA"]))
			.err()
			.expect("`dot do` must be rejected");
		assert_ne!(error.kind(), clap::error::ErrorKind::DisplayHelp);

		let invocation =
			parse_invocation_from(args(&["install", "pkgA", "::", "remove", "pkgB"])).unwrap();
		let Invocation::Multi { actions, .. } = invocation else {
			panic!("expected multi invocation");
		};
		let Commands::Install(install) = &actions[0].command else {
			panic!("expected install");
		};
		// `::` is now just a literal argument of the current action instead of
		// splitting actions.
		assert_eq!(install.pkg_names, vec!["pkgA", "::"]);
		assert!(matches!(actions[1].command, Commands::Remove(_)));
	}
}
