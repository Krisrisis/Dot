//! Executor for the multi-action `dot do` command.

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use rust_apt::cache::Upgrade;

use crate::cli::DotParser;
use crate::cli::actions::{
	ActionKind, ActionOptions, ActionSpec, plan_actions,
};
use crate::cli::commands::{Commands, Do};
use crate::cli::flags::TransactionFlags;
use crate::cmd::{mark_cli_pkgs, report_upgradable, run_update};
use crate::cmd::CommandSetup;
use crate::config::{Config, keys};
use crate::libdot::{Operation, cache_with_policy};
use crate::steps::{StepKind, StepOutput, StepTracker};
use crate::t;

/// Splits `dot do` tokens into `<action> [args...]` segments at exact `::`
/// separators. Empty or leading/trailing separators are rejected.
fn split_segments(tokens: &[String]) -> Result<Vec<Vec<String>>> {
	if tokens.is_empty() {
		bail!("{}", t!("do-no-actions"));
	}
	let mut segments: Vec<Vec<String>> = Vec::new();
	let mut current: Vec<String> = Vec::new();
	for token in tokens {
		if token == "::" {
			if current.is_empty() {
				bail!("{}", t!("do-empty-action"));
			}
			segments.push(std::mem::take(&mut current));
		} else {
			current.push(token.clone());
		}
	}
	if current.is_empty() {
		bail!("{}", t!("do-empty-action"));
	}
	segments.push(current);
	Ok(segments)
}

/// Parses one action segment using the same clap definition as a standalone
/// subcommand so every per-action flag/conflict behaves identically.
fn parse_segment(segment: &[String]) -> Result<Commands> {
	let name = segment.first().context("empty action segment")?;
	let mut argv = Vec::with_capacity(segment.len() + 1);
	argv.push("dot".to_string());
	argv.extend(segment.iter().cloned());
	let parsed = DotParser::try_parse_from(argv.iter().map(String::as_str)).map_err(|err| {
		anyhow!("{}", err.render().to_string().trim_end())
	})?;
	let Some(command) = parsed.command else {
		bail!("{}", t!("do-unsupported-action", "action" => name.as_str()));
	};
	if matches!(command, Commands::Do(_)) {
		bail!("{}", t!("do-unsupported-action", "action" => name.as_str()));
	}
	Ok(command)
}

fn is_supported(command: &Commands) -> bool {
	matches!(
		command,
		Commands::Update(_)
			| Commands::Install(_)
			| Commands::Remove(_)
			| Commands::Purge(_)
			| Commands::Upgrade(_)
			| Commands::FullUpgrade(_)
			| Commands::SafeUpgrade(_)
			| Commands::AutoRemove(_)
			| Commands::AutoPurge(_)
	)
}

fn transaction_of(command: &Commands) -> Option<&TransactionFlags> {
	match command {
		Commands::Install(args) => Some(&args.transaction),
		Commands::Remove(args) | Commands::Purge(args) => Some(&args.transaction),
		Commands::Upgrade(args) | Commands::FullUpgrade(args) | Commands::SafeUpgrade(args) => {
			Some(&args.transaction)
		},
		Commands::AutoRemove(args) | Commands::AutoPurge(args) => Some(&args.transaction),
		_ => None,
	}
}

fn options_for(command: &Commands, global: &TransactionFlags) -> ActionOptions {
	let tx = transaction_of(command);
	let update = match tx {
		Some(tx) if tx.no_update => Some(false),
		Some(tx) if tx.update => Some(true),
		Some(_) if global.no_update => Some(false),
		Some(_) if global.update => Some(true),
		_ => None,
	};
	let download_only = tx.is_some_and(|tx| tx.download_only) || global.download_only;
	let mut options = ActionOptions {
		update,
		download_only,
		print_uris: matches!(
			command,
			Commands::Upgrade(args) | Commands::FullUpgrade(args) | Commands::SafeUpgrade(args)
				if args.print_uris
		),
		..ActionOptions::default()
	};
	if let Some(tx) = tx {
		options.purge = tx.purge;
		options.assume_yes = if tx.assume_no {
			Some(false)
		} else if tx.assume_yes || global.assume_yes {
			Some(true)
		} else if global.assume_no {
			Some(false)
		} else {
			None
		};
	}
	if let Commands::Install(args) = command {
		options.only_upgrade = args.only_upgrade;
	}
	options
}

fn action_spec(command: &Commands, global: &TransactionFlags) -> Result<ActionSpec> {
	let (kind, packages) = match command {
		Commands::Update(_) => (ActionKind::Update, Vec::new()),
		Commands::Install(args) => (ActionKind::Install, args.pkg_names.clone()),
		Commands::Remove(args) => (ActionKind::Remove, args.pkg_names.clone()),
		Commands::Purge(args) => (ActionKind::Purge, args.pkg_names.clone()),
		Commands::Upgrade(_) => (ActionKind::Upgrade, Vec::new()),
		Commands::FullUpgrade(_) => (ActionKind::UpgradeFull, Vec::new()),
		Commands::SafeUpgrade(_) => (ActionKind::UpgradeSafe, Vec::new()),
		Commands::AutoRemove(_) => (ActionKind::AutoRemove, Vec::new()),
		Commands::AutoPurge(_) => (ActionKind::AutoPurge, Vec::new()),
		other => bail!(
			"{}",
			t!("do-unsupported-action", "action" => other.name())
		),
	};
	Ok(ActionSpec {
		kind,
		packages,
		options: options_for(command, global),
	})
}

fn upgrade_mode(config: &Config) -> Upgrade {
	if config.get_bool(keys::SAFE, false) {
		Upgrade::SafeUpgrade
	} else if config.get_no_bool(keys::FULL, false) {
		Upgrade::FullUpgrade
	} else {
		Upgrade::Upgrade
	}
}

async fn execute_action(
	command: &Commands,
	config: &mut Config,
	tracker: &mut StepTracker,
	refreshed_cache: &mut Option<rust_apt::Cache>,
) -> Result<()> {
	match command {
		Commands::Update(_) => {
			let slot = tracker.advance(StepKind::Update);
			let cache = run_update(config, slot).await?;
			report_upgradable(config, &cache);
			*refreshed_cache = Some(cache);
		},
		Commands::Upgrade(_) | Commands::FullUpgrade(_) | Commands::SafeUpgrade(_) => {
			let mode = upgrade_mode(config);
			crate::cmd::upgrade(config, mode, refreshed_cache.take(), tracker).await?;
			*refreshed_cache = None;
		},
		Commands::Install(args) => {
			if args.pkg_names.is_empty() && config.get_bool(keys::FIX_BROKEN, false) {
				crate::cmd::fix_broken(config, refreshed_cache.take(), tracker).await?;
			} else {
				let operation = if args.reinstall {
					Operation::Reinstall
				} else {
					Operation::Install
				};
				mark_cli_pkgs(config, operation, refreshed_cache.take(), tracker).await?;
			}
			*refreshed_cache = None;
		},
		Commands::Remove(_) | Commands::Purge(_) => {
			mark_cli_pkgs(config, Operation::Remove, refreshed_cache.take(), tracker).await?;
			*refreshed_cache = None;
		},
		Commands::AutoRemove(_) | Commands::AutoPurge(_) => {
			let cache = match refreshed_cache.take() {
				Some(cache) => cache,
				None => cache_with_policy(&[])?,
			};
			crate::summary::commit_with_tracker(cache, config, tracker).await?;
			*refreshed_cache = None;
		},
		other => bail!(
			"{}",
			t!("do-unsupported-action", "action" => other.name())
		),
	}
	Ok(())
}

/// Entry point for `dot do`.
pub async fn do_actions(config: &mut Config, args: &Do) -> Result<()> {
	let segments = split_segments(&args.tokens)?;
	let mut commands = Vec::with_capacity(segments.len());
	let mut specs = Vec::with_capacity(segments.len());
	for segment in &segments {
		let command = parse_segment(segment)?;
		if !is_supported(&command) {
			bail!(
				"{}",
				t!("do-unsupported-action", "action" => segment[0].as_str())
			);
		}
		specs.push(action_spec(&command, &args.transaction)?);
		commands.push(command);
	}

	let plan = plan_actions(&specs);
	let mut tracker = StepTracker::new(plan.step_plan);
	tracker.set_defer_done(true);
	let mut refreshed_cache: Option<rust_apt::Cache> = None;

	// A leading update requested by any transaction action runs once before
	// all actions and uses the global options.
	if plan.implicit_update
		&& let Some(slot) = tracker.advance(StepKind::Update)
	{
		let cache = run_update(config, Some(slot)).await?;
		report_upgradable(config, &cache);
		refreshed_cache = Some(cache);
	}

	for (index, command) in commands.iter().enumerate() {
		if matches!(command, Commands::Update(_))
			&& !plan
				.planned_steps
				.iter()
				.any(|step| step.action_index == index && step.kind == StepKind::Update)
		{
			// The single Update step was already executed implicitly or by
			// another explicit Update action in this composite command.
			continue;
		}
		let name = command.name();
		let mut action_config = config.action_config(name, command)?;
		let _setup = CommandSetup::new(command, &mut action_config);
		execute_action(command, &mut action_config, &mut tracker, &mut refreshed_cache).await?;
		// A no-op action (nothing selected / already up to date) returns before
		// advancing all of its planned steps. Skip its remaining non-Done steps
		// so the next action keeps correct numbering and content.
		loop {
			let Some(step) = plan.planned_steps.get(tracker.position()) else {
				break;
			};
			if step.action_index != index || step.kind == StepKind::Done {
				break;
			}
			tracker.skip_next();
		}
	}

	// The composite command prints exactly one final Done step after every
	// action (including URI-only actions) has completed.
	tracker.set_defer_done(false);
	if let Some(done) = tracker.advance(StepKind::Done) {
		StepOutput::from_config(config).done(done);
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::cli::flags::TransactionFlags;

	fn tokens(items: &[&str]) -> Vec<String> {
		items.iter().map(|item| (*item).to_string()).collect()
	}

	#[test]
	fn splits_segments_at_exact_double_colon_and_rejects_empty_ones() {
		let segments = split_segments(&tokens(&[
			"update",
			"::",
			"install",
			"--only-upgrade",
			"ripgrep",
			"::",
			"remove",
			"--purge",
			"nano",
		]))
		.unwrap();
		assert_eq!(segments.len(), 3);
		assert_eq!(segments[1], tokens(&["install", "--only-upgrade", "ripgrep"]));
		for bad in [
			tokens(&[]),
			tokens(&["::", "update"]),
			tokens(&["update", "::"]),
			tokens(&["update", "::", "::", "remove"]),
		] {
			assert!(split_segments(&bad).is_err(), "{bad:?}");
		}
	}

	#[test]
	fn parses_each_action_with_its_own_flags_and_global_options() {
		let parsed = DotParser::try_parse_from(tokens(&[
			"dot",
			"do",
			"--assume-yes",
			"update",
			"::",
			"install",
			"--only-upgrade",
			"ripgrep",
			"::",
			"remove",
			"--purge",
			"nano",
		]))
		.unwrap();
		let Some(Commands::Do(args)) = parsed.command else {
			panic!("expected do command");
		};
		assert!(args.transaction.assume_yes);
		assert_eq!(args.tokens[0], "update");
		let segments = split_segments(&args.tokens).unwrap();
		let first = parse_segment(&segments[0]).unwrap();
		let second = parse_segment(&segments[1]).unwrap();
		let third = parse_segment(&segments[2]).unwrap();
		let Commands::Install(install) = second else { panic!("install") };
		assert!(install.only_upgrade);
		assert_eq!(install.pkg_names, tokens(&["ripgrep"]));
		let Commands::Remove(remove) = third else { panic!("remove") };
		assert!(remove.transaction.purge);
		assert_eq!(remove.pkg_names, tokens(&["nano"]));
		let spec = action_spec(&first, &args.transaction).unwrap();
		assert_eq!(spec.kind, ActionKind::Update);
	}

	#[test]
	fn root_global_flags_before_first_action_are_still_parsed() {
		let parsed = DotParser::try_parse_from(tokens(&[
			"dot",
			"do",
			"--no-color",
			"--no-tui",
			"update",
			"::",
			"install",
			"ripgrep",
		]))
		.unwrap();
		assert!(parsed.no_color);
		assert!(parsed.no_tui);
		let Some(Commands::Do(args)) = parsed.command else {
			panic!("expected do command");
		};
		assert_eq!(args.tokens[0], "update");
	}

	#[test]
	fn action_segment_flags_override_global_transaction_flags() {
		let parsed = DotParser::try_parse_from(tokens(&[
			"dot",
			"do",
			"--update",
			"--assume-yes",
			"install",
			"::",
			"upgrade",
			"--no-update",
			"--assume-no",
		]))
		.unwrap();
		let Some(Commands::Do(args)) = parsed.command else { panic!("do") };
		let segments = split_segments(&args.tokens).unwrap();
		let upgrade = parse_segment(&segments[1]).unwrap();
		let spec = action_spec(&upgrade, &args.transaction).unwrap();
		assert_eq!(spec.options.update, Some(false));
		assert_eq!(spec.options.assume_yes, Some(false));
		assert_eq!(spec.options.download_only, args.transaction.download_only);

		let base = Config::default();
		let action = base.action_config("upgrade", &upgrade).unwrap();
		assert!(action.get_bool(keys::NO_UPDATE, false));
		assert!(!action.get_bool(keys::UPDATE, false));
		assert!(action.get_bool(keys::ASSUME_NO, false));
		assert!(!action.get_bool(keys::ASSUME_YES, false));
	}

	#[test]
	fn unsupported_actions_are_rejected_but_supported_aliases_work() {
		let parsed = DotParser::try_parse_from(tokens(&["dot", "do", "list"]))
			.map(|p| p.command.unwrap())
			.unwrap();
		assert!(!is_supported(&parsed));
		let alias = parse_segment(&tokens(&["dist-upgrade"])).unwrap();
		assert!(matches!(alias, Commands::FullUpgrade(_)));
		assert_eq!(
			action_spec(&alias, &TransactionFlags::default()).unwrap().kind,
			ActionKind::UpgradeFull
		);
	}

	#[test]
	fn print_uris_and_download_only_boundaries_are_planned() {
		let parsed = DotParser::try_parse_from(tokens(&[
			"dot",
			"do",
			"upgrade",
			"--print-uris",
			"::",
			"install",
			"--download-only",
			"ripgrep",
		]))
		.unwrap();
		let Some(Commands::Do(args)) = parsed.command else { panic!("do") };
		let segments = split_segments(&args.tokens).unwrap();
		let commands = segments
			.iter()
			.map(|segment| parse_segment(segment).unwrap())
			.collect::<Vec<_>>();
		let specs = commands
			.iter()
			.map(|command| action_spec(command, &args.transaction).unwrap())
			.collect::<Vec<_>>();
		let plan = plan_actions(&specs);
		assert!(plan.implicit_update);
		assert_eq!(
			plan.planned_steps
				.iter()
				.map(|step| (step.action_index, step.kind))
				.collect::<Vec<_>>(),
			vec![
				(0, StepKind::Update),
				(1, StepKind::Dependency),
				(1, StepKind::Review),
				(1, StepKind::Download),
				(1, StepKind::Done),
			]
		);
	}
}
