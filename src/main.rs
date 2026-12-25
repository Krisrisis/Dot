use std::process::ExitCode;

use anyhow::Result;
use clap::CommandFactory;
use cmd::Operation;
use rust_apt::cache::Upgrade;
use rust_apt::error::AptErrors;

mod backend;
mod cli;
mod cmd;
mod config;
mod deb;
mod download;
mod dpkg;
mod fs;
mod glob;
mod hashsum;
mod i18n;
mod libdot;
mod progress;
mod render;
mod steps;
mod summary;
mod table;
mod terminal;
mod tui;
mod util;

use rust_apt::Cache;

use crate::cli::{Commands, DotParser, Invocation};
use crate::cmd::{
	backend, clean, fetch, fix_broken, history, list, mark_cli_pkgs, moo, policy,
	report_upgradable, run_actions, run_update, show, tree, update, upgrade,
};
use crate::config::{Config, keys};
use crate::download::download;
use crate::libdot::cache_with_policy;
use crate::steps::{StepKind, StepPlan, StepTracker};

fn main() -> ExitCode {
	// CompleteEnv::complete() collects argv and queries the cwd before checking
	// its trigger variable. Avoid that syscall/work on the normal path.
	if std::env::var_os("COMPLETE").is_some_and(|value| !value.is_empty() && value != "0") {
		clap_complete::CompleteEnv::with_factory(DotParser::command).complete();
	}

	let (invocation, mut config) = match config::bootstrap() {
		Ok(conf) => conf,
		Err(err) => {
			use crate::config::color::{Color, Target, ThemePalette};
			use crate::config::Theme;
			let width = crate::render::capability::stderr_columns();
			let plain = format!("{} {err:?}", t!("log-error"));
			let color = Color::new(
				crate::render::help::color_mode(),
				ThemePalette::default(),
			);
			for fitted in crate::render::text::fit_lines(&plain, width) {
				eprintln!(
					"{}",
					color.color_with_target(Theme::Error, fitted, Target::Stderr)
				);
			}
			return ExitCode::FAILURE;
		},
	};

	// TODO: We should probably have a notification system
	// to pipe messages that aren't critical back to here
	// to display before the program exists. For example
	// Notice: 'pkg' was not found
	// Notice: There are 2 additional records.
	// This can simplify some parts of the code like list/search

	// For all other errors use the color defined in the config.
	if let Err(err) = main_dot(invocation, &mut config) {
		// Guard clause in cause it is not AptErrors
		// In this case just print it nicely
		if let Some(apt_errors) = err.downcast_ref::<AptErrors>() {
			for error in apt_errors.iter() {
				if error.is_error {
					error!("{}", error.msg.replace("E: ", ""));
				} else {
					warn!("{}", error.msg.replace("W: ", ""));
				};
			}
		} else if format!("{err:?}") != t!("subcommand-missing") {
			error!("{err:?}");
		}
		return ExitCode::FAILURE;
	}
	ExitCode::SUCCESS
}

#[tokio::main]
async fn main_dot(invocation: Invocation, config: &mut Config) -> Result<()> {
	match invocation {
		Invocation::Bare { .. } => {
			// Bare `dot` is a greeting, not an error: refresh the colour state
			// the banner needs and print the isometric wordmark with the version.
			crate::config::color::setup_color(config.file().color.with_mode(config.color_mode()));
			render::banner::print();
			Ok(())
		},
		Invocation::Single { cli, command, .. } => run_single(&cli, &command, config).await,
		Invocation::Multi { global, actions, .. } => {
			let first_name = actions.first().map_or("dot", |action| action.command.name());
			config.load_global(&global, first_name)?;
			let setup = cmd::CommandSetup::for_actions(
				actions.iter().map(|action| &action.command),
				config,
			);
			let _apt_lock = setup.acquire(config)?;
			if config.debug() {
				debug!("{config:?}");
			}
			run_actions(config, &global, actions).await
		},
	}
}

async fn run_single(cli: &DotParser, command: &Commands, config: &mut Config) -> Result<()> {
	config.load_parsed(command.name(), cli, command)?;
	let setup = cmd::CommandSetup::new(command, config);
	let _apt_lock = setup.acquire(config)?;

	if config.debug() {
		debug!("{config:?}");
	}

	let print_uris = config.get_bool("print_uris", false);
	let download_only = config.get_bool("download_only", false);
	let plan = match command {
		Commands::Update(_) => StepPlan::update_command(),
		Commands::Upgrade(_)
		| Commands::FullUpgrade(_)
		| Commands::SafeUpgrade(_)
		| Commands::Install(_)
		| Commands::Remove(_)
		| Commands::Purge(_)
		| Commands::AutoRemove(_)
		| Commands::AutoPurge(_) => StepPlan::transaction(setup.update_early, download_only, print_uris),
		_ => StepPlan::empty(),
	};
	let mut tracker = StepTracker::new(plan);

	let mut refreshed_cache: Option<Cache> = None;
	if setup.update_early {
		let update_slot = tracker.advance(StepKind::Update);
		let cache = run_update(config, update_slot).await?;
		report_upgradable(config, &cache);
		refreshed_cache = Some(cache);
	}

	match command {
		Commands::List(_) | Commands::Search(_) => list(config)?,
		Commands::Show(_) => show(config).await?,
		Commands::Policy(_) => policy(config)?,
		Commands::Tree(_) => tree(config)?,
		Commands::Backend(_) => backend(config).await?,
		Commands::Clean(_) => clean(config)?,
		Commands::Download(_) => download(config).await?,
		Commands::History(args) => history(config, args).await?,
		Commands::Fetch(_) => fetch(config).await?,
		Commands::Update(_) => update(config, &mut tracker).await?,
		Commands::Upgrade(_) | Commands::FullUpgrade(_) | Commands::SafeUpgrade(_) => {
			upgrade(config, upgrade_mode(config), refreshed_cache, &mut tracker).await?
		},
		Commands::Install(args) => {
			if args.pkg_names.is_empty() && config.get_bool(keys::FIX_BROKEN, false) {
				fix_broken(config, refreshed_cache, &mut tracker).await?;
			} else {
				let operation =
					if args.reinstall { Operation::Reinstall } else { Operation::Install };
				mark_cli_pkgs(config, operation, refreshed_cache, &mut tracker).await?;
			}
		},
		Commands::Remove(_) | Commands::Purge(_) => {
			mark_cli_pkgs(config, Operation::Remove, refreshed_cache, &mut tracker).await?
		},
		Commands::AutoRemove(_) | Commands::AutoPurge(_) => {
			let cache = match refreshed_cache {
				Some(cache) => cache,
				None => cache_with_policy(&[])?,
			};
			crate::summary::commit_with_tracker(cache, config, &mut tracker).await?;
		},
		Commands::Moo(args) => moo(args)?,
	}
	Ok(())
}

fn upgrade_mode(config: &Config) -> Upgrade {
	// SafeUpgrade takes precedence.
	if config.get_bool("safe", false) {
		Upgrade::SafeUpgrade
	} else if config.get_no_bool("full", false) {
		Upgrade::FullUpgrade
	} else {
		Upgrade::Upgrade
	}
}
