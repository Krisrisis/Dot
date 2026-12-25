//! Flat multi-action syntax, tokenization, and step orchestration.
//!
//! The CLI accepts one or more actions in a single command line:
//! `dot [GLOBAL-OPTS] <action> [action-args...] [<action> [action-args...]]...`
//!
//! A token that matches a known action name starts a new action segment while
//! scanning an action's arguments; the first token must be an action name.
//! Global options go before the first action. Action segments keep their own
//! flags and execute in the given order.
//!
//! Disambiguation for package names that collide with action names:
//! - prefix the token with `./` (for example `dot install ./remove`), or
//! - use `--` to make the rest of the command line literal arguments for the
//!   current action (`dot install -- remove`).

use std::ffi::{OsStr, OsString};

use crate::steps::{StepKind, StepPlan};

/// Known action names that start a segment in flat multi-action syntax.
pub const ACTION_NAMES: &[&str] = &[
	"install",
	"remove",
	"uninstall",
	"purge",
	"upgrade",
	"full-upgrade",
	"dist-upgrade",
	"safe-upgrade",
	"autoremove",
	"autopurge",
	"update",
	"download",
];

/// Value-taking options accepted before the first action.
const GLOBAL_VALUE_LONG: &[&str] = &[
	"config",
	"history-dir",
	"alias",
	"option",
	"color",
	"target-release",
];

/// Value-taking options accepted before the first action.
const GLOBAL_VALUE_SHORT: &[&str] = &["c", "o", "t"];

/// Value-taking options accepted inside an action segment.
const ACTION_VALUE_LONG: &[&str] = &[
	"config",
	"history-dir",
	"alias",
	"option",
	"color",
	"target-release",
	"exclude",
	"country",
	"debian",
	"ubuntu",
	"devuan",
];

/// Value-taking options accepted inside an action segment.
const ACTION_VALUE_SHORT: &[&str] = &["c", "o", "t"];

pub fn is_action_name(token: &str) -> bool { ACTION_NAMES.contains(&token) }

fn takes_value(token: &str, long: &[&str], short: &[&str]) -> bool {
	if !token.starts_with('-') || token == "-" || token == "--" {
		return false;
	}
	if let Some(name) = token.strip_prefix("--") {
		!name.contains('=') && long.contains(&name)
	} else {
		let body = &token[1..];
		body.len() == 1 && short.contains(&body)
	}
}

fn global_takes_value(token: &str) -> bool {
	takes_value(token, GLOBAL_VALUE_LONG, GLOBAL_VALUE_SHORT)
}

fn action_takes_value(token: &str) -> bool {
	takes_value(token, ACTION_VALUE_LONG, ACTION_VALUE_SHORT)
}

/// Strips the `./` escape prefix from a package name that collides with a
/// known action name. Other `./` paths (such as local `.deb` files) are kept
/// unchanged.
fn unescape_action_token(token: &OsStr) -> Option<OsString> {
	let text = token.to_str()?;
	let rest = text.strip_prefix("./")?;
	is_action_name(rest).then(|| OsString::from(rest))
}

/// Result of splitting a raw command line into flat action segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tokenized {
	/// Zero or one action: the normalized tokens can be parsed by the regular
	/// clap subcommand parser unchanged.
	Single(Vec<OsString>),
	/// Two or more action segments with global options before the first one.
	Multi {
		prefix: Vec<OsString>,
		segments: Vec<Vec<OsString>>,
	},
}

/// Splits raw CLI tokens (without the program name) using the flat action
/// syntax. If the first non-option token is not a known action name, the
/// original tokens are returned as `Single` so clap reports its usual error
/// or handles help/version output.
pub fn tokenize_flat(tokens: &[OsString]) -> Tokenized {
	let mut index = 0;
	while index < tokens.len() {
		let Some(text) = tokens[index].to_str() else {
			break;
		};
		if text == "--" {
			index += 1;
			break;
		}
		if text.starts_with('-') && text != "-" {
			let mut skip = 1;
			if global_takes_value(text) {
				skip = 2;
			}
			index += skip;
			continue;
		}
		break;
	}
	if index >= tokens.len() {
		return Tokenized::Single(tokens.to_vec());
	}
	let first = match tokens[index].to_str() {
		Some(text) if is_action_name(text) => text,
		_ => return Tokenized::Single(tokens.to_vec()),
	};
	let _ = first;
	let prefix = tokens[..index].to_vec();
	let mut segments: Vec<Vec<OsString>> = vec![vec![tokens[index].clone()]];
	let mut pending_value = false;
	let mut literal = false;

	for token in &tokens[index + 1..] {
		if literal {
			segments.last_mut().expect("segment exists").push(token.clone());
			continue;
		}
		if pending_value {
			segments.last_mut().expect("segment exists").push(token.clone());
			pending_value = false;
			continue;
		}
		let Some(text) = token.to_str() else {
			segments.last_mut().expect("segment exists").push(token.clone());
			continue;
		};
		if text == "--" {
			segments.last_mut().expect("segment exists").push(token.clone());
			literal = true;
			continue;
		}
		if let Some(escaped) = unescape_action_token(token) {
			segments.last_mut().expect("segment exists").push(escaped);
			continue;
		}
		if is_action_name(text) {
			segments.push(vec![token.clone()]);
			continue;
		}
		segments.last_mut().expect("segment exists").push(token.clone());
		if action_takes_value(text) {
			pending_value = true;
		}
	}

	if segments.len() == 1 {
		let mut normalized = prefix;
		normalized.extend(segments.pop().expect("one segment"));
		Tokenized::Single(normalized)
	} else {
		Tokenized::Multi { prefix, segments }
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
	Update,
	Install,
	Upgrade,
	UpgradeFull,
	UpgradeSafe,
	Remove,
	Purge,
	AutoRemove,
	AutoPurge,
	Download,
}

impl ActionKind {
	fn is_transaction(self) -> bool {
		matches!(
			self,
			Self::Install
				| Self::Upgrade
				| Self::UpgradeFull
				| Self::UpgradeSafe
				| Self::Remove
				| Self::Purge
				| Self::AutoRemove
				| Self::AutoPurge
		)
	}

	/// Default update-early policy when the user did not specify `--update` or
	/// `--no-update` for this action segment.
	fn default_update_early(self) -> bool {
		matches!(
			self,
			Self::Upgrade | Self::UpgradeFull | Self::UpgradeSafe
		)
	}
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionOptions {
	/// Per-action update override (`--update` / `--no-update`).
	pub update: Option<bool>,
	pub download_only: bool,
	pub print_uris: bool,
	pub purge: bool,
	pub only_upgrade: bool,
	pub assume_yes: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionSpec {
	pub kind: ActionKind,
	pub packages: Vec<String>,
	pub options: ActionOptions,
}

impl ActionSpec {
	#[cfg(test)]
	pub fn new(kind: ActionKind) -> Self {
		Self {
			kind,
			packages: Vec::new(),
			options: ActionOptions::default(),
		}
	}

	#[cfg(test)]
	pub fn with_packages(mut self, packages: &[&str]) -> Self {
		self.packages = packages.iter().map(|p| (*p).to_string()).collect();
		self
	}

	fn wants_update_early(&self) -> bool {
		if self.kind == ActionKind::Update {
			return false;
		}
		self.options
			.update
			.unwrap_or_else(|| self.kind.default_update_early())
	}
}

/// One step in the composite plan, tied back to its owning action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedStep {
	pub action_index: usize,
	pub kind: StepKind,
}

/// Complete ordered plan for a multi-action command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPlan {
	pub planned_steps: Vec<PlannedStep>,
	/// Shared step plan for headers/total numbering.
	pub step_plan: StepPlan,
	/// True when the leading Update step was inserted implicitly because a
	/// later transaction action requested fresh package lists.
	pub implicit_update: bool,
}

impl Default for ActionPlan {
	fn default() -> Self {
		Self {
			planned_steps: Vec::new(),
			step_plan: StepPlan::empty(),
			implicit_update: false,
		}
	}
}

impl ActionPlan {
	/// Ordered action indices corresponding to each transaction/update phase.
	#[cfg(test)]
	pub fn actions_order(&self) -> Vec<usize> {
		let mut seen = Vec::new();
		for step in &self.planned_steps {
			if !seen.contains(&step.action_index) {
				seen.push(step.action_index);
			}
		}
		seen
	}
}

/// Builds an ordered step plan for multiple actions.
///
/// Rules:
/// - User action order is preserved.
/// - At most one leading Update step is inserted, before the first action that
///   requests an early update; an explicit standalone Update stays in place
///   and suppresses an adjacent implicit leading update.
/// - Each transaction action gets Dependency, Review, Download, optional
///   Install (omitted for download-only), and the shared plan gets one final
///   Done step. `print_uris` actions contribute no transaction steps.
pub fn plan_actions(actions: &[ActionSpec]) -> ActionPlan {
	let mut planned_steps = Vec::new();
	let mut step_kinds = Vec::new();
	let mut has_update_step = false;
	let mut last_step_owner: Option<usize> = None;
	let mut implicit_update = false;

	let push_step = |planned: &mut Vec<PlannedStep>, kinds: &mut Vec<StepKind>, index: usize, kind: StepKind| {
		planned.push(PlannedStep { action_index: index, kind });
		kinds.push(kind);
	};

	// If any transaction action needs fresh lists and no explicit Update action
	// precedes it, refresh once at the very start before all other actions.
	let first_early_owner = actions
		.iter()
		.enumerate()
		.find(|(index, action)| {
			action.wants_update_early()
				&& !actions[..=*index]
					.iter()
					.any(|item| item.kind == ActionKind::Update)
		})
		.map(|(index, _)| index);
	if let Some(owner) = first_early_owner {
		push_step(&mut planned_steps, &mut step_kinds, owner, StepKind::Update);
		has_update_step = true;
		implicit_update = true;
		last_step_owner = Some(owner);
	}

	for (index, action) in actions.iter().enumerate() {
		if action.kind == ActionKind::Update {
			if !has_update_step {
				push_step(&mut planned_steps, &mut step_kinds, index, StepKind::Update);
				has_update_step = true;
				last_step_owner = Some(index);
			}
			continue;
		}
		if !action.kind.is_transaction() || action.options.print_uris {
			// `download` writes files directly and has no transaction steps;
			// URI printing is not a transaction step either.
			continue;
		}
		for kind in [StepKind::Dependency, StepKind::Review, StepKind::Download] {
			push_step(&mut planned_steps, &mut step_kinds, index, kind);
			last_step_owner = Some(index);
		}
		if !action.options.download_only {
			push_step(&mut planned_steps, &mut step_kinds, index, StepKind::Install);
			last_step_owner = Some(index);
		}
	}

	let has_non_uri_action = actions.iter().any(|action| {
		action.kind == ActionKind::Update
			|| (action.kind != ActionKind::Download && !action.options.print_uris)
	});
	if has_non_uri_action
		&& let Some(owner) = last_step_owner
	{
		push_step(&mut planned_steps, &mut step_kinds, owner, StepKind::Done);
	}

	ActionPlan {
		planned_steps,
		step_plan: StepPlan::new(step_kinds),
		implicit_update,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::steps::StepTracker;

	fn os(items: &[&str]) -> Vec<OsString> {
		items.iter().map(OsString::from).collect()
	}

	fn split(items: &[&str]) -> (Vec<OsString>, Vec<Vec<OsString>>) {
		match tokenize_flat(&os(items)) {
			Tokenized::Multi { prefix, segments } => (prefix, segments),
			Tokenized::Single(normalized) => {
				panic!("expected multi invocation, got single {normalized:?}")
			},
		}
	}

	#[test]
	fn flat_syntax_splits_on_known_action_names_and_keeps_order() {
		let (prefix, segments) = split(&[
			"install",
			"pkgA",
			"remove",
			"--purge",
			"pkgB",
			"upgrade",
			"--exclude",
			"linux-*",
		]);
		assert!(prefix.is_empty());
		assert_eq!(
			segments,
			vec![
				os(&["install", "pkgA"]),
				os(&["remove", "--purge", "pkgB"]),
				os(&["upgrade", "--exclude", "linux-*"]),
			]
		);
	}

	#[test]
	fn options_that_take_values_do_not_split_or_steal_arguments() {
		let (prefix, segments) = split(&[
			"upgrade",
			"--exclude",
			"install",
			"update",
			"install",
			"-t",
			"remove",
			"pkgA",
		]);
		assert!(prefix.is_empty());
		assert_eq!(
			segments,
			vec![
				os(&["upgrade", "--exclude", "install"]),
				os(&["update"]),
				os(&["install", "-t", "remove", "pkgA"]),
			]
		);
	}

	#[test]
	fn global_prefix_options_with_values_are_not_treated_as_actions() {
		let (prefix, segments) = split(&[
			"-t",
			"update",
			"--color",
			"always",
			"--assume-yes",
			"install",
			"pkgA",
			"remove",
			"pkgB",
		]);
		assert_eq!(
			prefix,
			os(&["-t", "update", "--color", "always", "--assume-yes"])
		);
		assert_eq!(segments, vec![os(&["install", "pkgA"]), os(&["remove", "pkgB"])]);
	}

	#[test]
	fn aliases_and_download_start_segments() {
		let (_, segments) =
			split(&["install", "pkgA", "dist-upgrade", "uninstall", "pkgB", "download", "pkgC"]);
		assert_eq!(
			segments,
			vec![
				os(&["install", "pkgA"]),
				os(&["dist-upgrade"]),
				os(&["uninstall", "pkgB"]),
				os(&["download", "pkgC"]),
			]
		);
	}

	#[test]
	fn dot_slash_escape_keeps_colliding_package_names_literal() {
		assert_eq!(
			tokenize_flat(&os(&["install", "./remove", "./update"])),
			Tokenized::Single(os(&["install", "remove", "update"]))
		);
		// Local .deb paths that are not action names are left untouched.
		assert_eq!(
			tokenize_flat(&os(&["install", "./demo.deb"])),
			Tokenized::Single(os(&["install", "./demo.deb"]))
		);
		let (_, segments) =
			split(&["install", "./remove", "remove", "pkgA"]);
		assert_eq!(
			segments,
			vec![os(&["install", "remove"]), os(&["remove", "pkgA"])]
		);
	}

	#[test]
	fn double_dash_makes_the_rest_of_the_command_literal() {
		assert_eq!(
			tokenize_flat(&os(&["install", "--", "remove", "update", "install"])),
			Tokenized::Single(os(&["install", "--", "remove", "update", "install"]))
		);
		assert_eq!(
			tokenize_flat(&os(&["install", "pkgA", "install", "pkgB"])),
			Tokenized::Multi {
				prefix: os(&[]),
				segments: vec![os(&["install", "pkgA"]), os(&["install", "pkgB"])],
			}
		);
	}

	#[test]
	fn unknown_first_token_stays_on_the_regular_clap_path() {
		assert_eq!(
			tokenize_flat(&os(&["list", "install"])),
			Tokenized::Single(os(&["list", "install"]))
		);
		assert_eq!(
			tokenize_flat(&os(&["do", "update", "::", "install", "pkgA"])),
			Tokenized::Single(os(&["do", "update", "::", "install", "pkgA"]))
		);
	}

	#[test]
	fn multi_action_plan_preserves_order_and_per_action_flags() {
		let mut install = ActionSpec::new(ActionKind::Install);
		install.packages = vec!["ripgrep".into()];
		install.options.assume_yes = Some(true);
		let mut remove = ActionSpec::new(ActionKind::Remove);
		remove.packages = vec!["nano".into()];
		remove.options.download_only = true;
		let plan = plan_actions(&[
			ActionSpec::new(ActionKind::Update),
			install,
			remove,
		]);
		assert_eq!(
			plan.actions_order(),
			vec![0, 1, 2]
		);
		let kinds = plan
			.planned_steps
			.iter()
			.map(|step| (step.action_index, step.kind))
			.collect::<Vec<_>>();
		assert_eq!(
			kinds,
			vec![
				(0, StepKind::Update),
				(1, StepKind::Dependency),
				(1, StepKind::Review),
				(1, StepKind::Download),
				(1, StepKind::Install),
				(2, StepKind::Dependency),
				(2, StepKind::Review),
				(2, StepKind::Download),
				(2, StepKind::Done),
			]
		);
	}

	#[test]
	fn update_is_inserted_once_before_an_early_update_transaction() {
		let plan = plan_actions(&[
			ActionSpec::new(ActionKind::Install).with_packages(&["foo"]),
			ActionSpec::new(ActionKind::Upgrade),
			ActionSpec::new(ActionKind::AutoRemove),
		]);
		let updates = plan
			.planned_steps
			.iter()
			.filter(|step| step.kind == StepKind::Update)
			.count();
		assert_eq!(updates, 1);
		assert_eq!(plan.planned_steps[0].kind, StepKind::Update);
		assert_eq!(plan.planned_steps[0].action_index, 1);
		assert_eq!(plan.planned_steps.last().unwrap().kind, StepKind::Done);
	}

	#[test]
	fn no_update_flag_skips_implicit_update_and_print_uris_adds_no_transaction() {
		let mut upgrade = ActionSpec::new(ActionKind::Upgrade);
		upgrade.options.update = Some(false);
		let mut install = ActionSpec::new(ActionKind::Install);
		install.options.print_uris = true;
		let plan = plan_actions(&[upgrade, install]);
		assert!(plan.planned_steps.iter().all(|step| step.kind != StepKind::Update));
		assert!(plan.planned_steps.iter().all(|step| step.action_index != 1));
		assert_eq!(plan.planned_steps.last().unwrap().kind, StepKind::Done);
		let mut tracker = StepTracker::new(plan.step_plan);
		assert_eq!(tracker.advance(StepKind::Dependency).unwrap().index, 1);
		assert!(!tracker.is_finished());
	}

	#[test]
	fn update_only_gets_one_done_and_print_uris_only_has_no_steps() {
		let update = plan_actions(&[ActionSpec::new(ActionKind::Update)]);
		assert_eq!(
			update.planned_steps.iter().map(|s| s.kind).collect::<Vec<_>>(),
			vec![StepKind::Update, StepKind::Done]
		);
		let mut upgrade = ActionSpec::new(ActionKind::Upgrade);
		upgrade.options.print_uris = true;
		upgrade.options.update = Some(false);
		let uris = plan_actions(&[upgrade]);
		assert!(uris.planned_steps.is_empty());
		assert!(uris.step_plan.is_empty());

		let mut upgrade_with_update = ActionSpec::new(ActionKind::Upgrade);
		upgrade_with_update.options.print_uris = true;
		let uris = plan_actions(&[upgrade_with_update]);
		assert_eq!(
			uris.planned_steps.iter().map(|s| s.kind).collect::<Vec<_>>(),
			vec![StepKind::Update]
		);
	}

	#[test]
	fn empty_plan_has_no_steps() {
		let plan = plan_actions(&[]);
		assert!(plan.planned_steps.is_empty());
		assert!(plan.step_plan.is_empty());
	}
}
