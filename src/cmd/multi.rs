//! Executor for flat multi-action commands.

use anyhow::{Result, bail};
use rust_apt::cache::Upgrade;

use crate::cli::actions::{ActionKind, ActionOptions, ActionSpec, plan_actions};
use crate::cli::flags::TransactionFlags;
use crate::cli::{Commands, MultiAction};
use crate::cmd::CommandSetup;
use crate::cmd::{mark_cli_pkgs, report_upgradable, run_update};
use crate::config::{Config, keys};
use crate::libdot::{Operation, cache_with_policy};
use crate::steps::{StepKind, StepOutput, StepTracker};
use crate::t;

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
		Commands::Download(args) => (ActionKind::Download, args.pkg_names.clone()),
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
		Commands::Download(_) => {
			crate::download::download(config).await?;
		},
		other => bail!(
			"{}",
			t!("do-unsupported-action", "action" => other.name())
		),
	}
	Ok(())
}

/// Executes two or more flat actions in order on top of a base configuration
/// that already loaded the global options from before the first action.
pub async fn run_actions(
	config: &mut Config,
	global: &crate::cli::DotParser,
	actions: Vec<MultiAction>,
) -> Result<()> {
	let global_tx = &global.transaction;
	let mut prepared = Vec::with_capacity(actions.len());
	let mut specs = Vec::with_capacity(actions.len());
	for action in actions {
		let name = action.command.name();
		let mut action_config = config.action_config(name, &action.cli, &action.command)?;
		let _setup = CommandSetup::new(&action.command, &mut action_config);
		specs.push(action_spec(&action.command, global_tx)?);
		prepared.push((action.command, action_config));
	}

	let plan = plan_actions(&specs);
	let mut tracker = StepTracker::new(plan.step_plan.clone());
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

	for (index, (command, action_config)) in prepared.iter_mut().enumerate() {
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
		execute_action(command, action_config, &mut tracker, &mut refreshed_cache).await?;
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
	use std::ffi::OsString;

	use super::*;
	use crate::cli::invoke::parse_invocation_from;
	use crate::cli::Invocation;

	fn args(items: &[&str]) -> Vec<OsString> {
		items.iter().map(OsString::from).collect()
	}

	fn multi_specs(items: &[&str]) -> (Vec<ActionSpec>, Vec<ActionOptions>) {
		let invocation = parse_invocation_from(args(items)).unwrap();
		let Invocation::Multi { global, actions, .. } = invocation else {
			panic!("expected multi invocation");
		};
		let specs = actions
			.iter()
			.map(|action| action_spec(&action.command, &global.transaction).unwrap())
			.collect::<Vec<_>>();
		let options = specs.iter().map(|spec| spec.options.clone()).collect();
		(specs, options)
	}

	#[test]
	fn flat_arguments_are_attributed_to_the_right_action() {
		let (specs, options) = multi_specs(&[
			"install",
			"--no-recommends",
			"pkgA",
			"remove",
			"--purge",
			"pkgB",
		]);
		assert_eq!(specs.len(), 2);
		assert_eq!(specs[0].kind, ActionKind::Install);
		assert_eq!(specs[0].packages, vec!["pkgA"]);
		assert_eq!(specs[1].kind, ActionKind::Remove);
		assert_eq!(specs[1].packages, vec!["pkgB"]);
		assert!(options[1].purge);
	}

	#[test]
	fn global_prefix_flags_and_action_overrides_are_applied() {
		let invocation = parse_invocation_from(args(&[
			"--update",
			"--assume-yes",
			"--download-only",
			"install",
			"ripgrep",
			"upgrade",
			"--no-update",
			"--assume-no",
		]))
		.unwrap();
		let Invocation::Multi { global, actions, .. } = invocation else {
			panic!("expected multi invocation");
		};
		let install = action_spec(&actions[0].command, &global.transaction).unwrap();
		let upgrade = action_spec(&actions[1].command, &global.transaction).unwrap();
		assert_eq!(install.options.update, Some(true));
		assert_eq!(install.options.assume_yes, Some(true));
		assert!(install.options.download_only);
		assert_eq!(upgrade.options.update, Some(false));
		assert_eq!(upgrade.options.assume_yes, Some(false));
		assert!(upgrade.options.download_only);

		let base = Config::default();
		let action = base
			.action_config("upgrade", &actions[1].cli, &actions[1].command)
			.unwrap();
		assert!(action.get_bool(keys::NO_UPDATE, false));
		assert!(!action.get_bool(keys::UPDATE, false));
		assert!(action.get_bool(keys::ASSUME_NO, false));
		assert!(!action.get_bool(keys::ASSUME_YES, false));
	}

	#[test]
	fn aliases_and_download_are_supported_actions() {
		let invocation =
			parse_invocation_from(args(&["install", "pkgA", "dist-upgrade", "uninstall", "pkgB"]))
				.unwrap();
		let Invocation::Multi { global, actions, .. } = invocation else {
			panic!("expected multi");
		};
		assert_eq!(actions.len(), 3);
		assert!(matches!(actions[1].command, Commands::FullUpgrade(_)));
		assert_eq!(
			action_spec(&actions[1].command, &global.transaction).unwrap().kind,
			ActionKind::UpgradeFull
		);
		assert!(matches!(actions[2].command, Commands::Remove(_)));

		let download = parse_invocation_from(args(&[
			"download",
			"pkgA",
			"download",
			"pkgB",
		]))
		.unwrap();
		let Invocation::Multi { global, actions, .. } = download else {
			panic!("expected multi");
		};
		let specs = actions
			.iter()
			.map(|action| action_spec(&action.command, &global.transaction).unwrap())
			.collect::<Vec<_>>();
		let plan = plan_actions(&specs);
		assert!(plan.planned_steps.is_empty());
	}

	#[test]
	fn print_uris_and_download_only_boundaries_are_planned() {
		let (specs, _) = multi_specs(&[
			"upgrade",
			"--print-uris",
			"install",
			"--download-only",
			"ripgrep",
		]);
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
