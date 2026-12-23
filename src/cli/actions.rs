//! Multi-action syntax and orchestration skeleton.
//!
//! Proposed CLI shape (not wired to clap yet, pending confirmation):
//! `dot do [GLOBAL-OPTS] <action> [action-args...] [:: <action> [action-args...]]...`
//! Actions keep their own flags and execute in the given order. This module
//! only plans the resulting step sequence; it does not execute commands or
//! alter existing CLI behaviour.
#![allow(dead_code)]

use crate::steps::{StepKind, StepPlan};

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
}

impl ActionKind {
	fn is_transaction(self) -> bool {
		!matches!(self, Self::Update)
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
	pub fn new(kind: ActionKind) -> Self {
		Self {
			kind,
			packages: Vec::new(),
			options: ActionOptions::default(),
		}
	}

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
		if action.options.print_uris {
			// URI printing is not a transaction step.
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

	let has_non_uri_action = actions
		.iter()
		.any(|action| action.kind == ActionKind::Update || !action.options.print_uris);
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
