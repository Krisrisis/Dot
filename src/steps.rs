//! Transaction step plans and trackers.
//!
//! Plans are built by the command layer from the phases that will actually run.
//! `StepTracker` advances through the plan in order and yields `StepSlot`s with
//! 1-based numbering and the real total for progress titles and plain headers.

use std::io::{self, Write};

use crate::config::{Config, Theme, color};
use crate::progress::ProgressStep;
use crate::render::capability::{GlyphSet, plain_stdout_context};
use crate::render::steps::{StepIcon, step_header};
use crate::render::text::truncate_with_ellipsis;
use crate::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
	Update,
	Dependency,
	Review,
	Download,
	Install,
	Done,
}

impl StepKind {
	pub fn icon(self) -> StepIcon {
		match self {
			Self::Update => StepIcon::Update,
			Self::Dependency => StepIcon::Tree,
			Self::Review => StepIcon::Package,
			Self::Download => StepIcon::Download,
			Self::Install => StepIcon::Install,
			Self::Done => StepIcon::Done,
		}
	}

	pub fn title(self) -> String {
		match self {
			Self::Update => t!("progress-update-title"),
			Self::Dependency => t!("tree-analyzing"),
			Self::Review => t!("summary-step-title"),
			Self::Download => t!("progress-download-title"),
			Self::Install => t!("progress-install-title"),
			Self::Done => t!("progress-done-title"),
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepSlot {
	pub kind: StepKind,
	pub index: usize,
	pub total: usize,
}

impl StepSlot {
	pub fn header(self, glyphs: GlyphSet) -> String {
		step_header(
			self.kind.icon(),
			self.index,
			self.total,
			&self.kind.title(),
			glyphs,
		)
	}

	pub fn progress_step(self) -> ProgressStep {
		ProgressStep::new(self.kind.icon(), self.index, self.total)
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepPlan {
	steps: Vec<StepKind>,
}

impl StepPlan {
	pub fn new(steps: impl IntoIterator<Item = StepKind>) -> Self {
		Self {
			steps: steps.into_iter().collect(),
		}
	}

	pub fn empty() -> Self { Self::new([]) }

	/// Plan for the `update` command: refresh package lists, then finish.
	pub fn update_command() -> Self { Self::new([StepKind::Update, StepKind::Done]) }

	/// Plan for commands that commit a transaction.
	///
	/// `update_early` adds the leading Update phase, `download_only` omits
	/// Install, and `print_uris` omits all transaction phases and Done so the
	/// command only emits JSON URIs.
	pub fn transaction(update_early: bool, download_only: bool, print_uris: bool) -> Self {
		let mut steps = Vec::new();
		if update_early {
			steps.push(StepKind::Update);
		}
		if !print_uris {
			steps.push(StepKind::Dependency);
			steps.push(StepKind::Review);
			steps.push(StepKind::Download);
			if !download_only {
				steps.push(StepKind::Install);
			}
			steps.push(StepKind::Done);
		}
		Self::new(steps)
	}

	pub fn len(&self) -> usize { self.steps.len() }

	#[cfg(test)]
	pub fn steps(&self) -> &[StepKind] { &self.steps }

	#[cfg(test)]
	pub fn is_empty(&self) -> bool { self.steps.is_empty() }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepTracker {
	plan: StepPlan,
	next: usize,
	defer_done: bool,
}

impl StepTracker {
	pub fn new(plan: StepPlan) -> Self {
		Self {
			plan,
			next: 0,
			defer_done: false,
		}
	}

	/// Lets a composite command suppress intermediate automatic `Done`
	/// printing; the caller prints the single final `Done` step itself.
	pub fn set_defer_done(&mut self, defer: bool) { self.defer_done = defer; }

	#[cfg(test)]
	pub fn started(&self) -> usize { self.next }

	pub fn next_kind(&self) -> Option<StepKind> { self.plan.steps.get(self.next).copied() }

	#[cfg(test)]
	pub fn is_finished(&self) -> bool { self.next >= self.plan.len() }

	pub(crate) fn position(&self) -> usize { self.next }

	/// Skips the next planned step without printing anything. Used when a
	/// composite action is a no-op (for example `--only-upgrade` skips every
	/// requested package) so later actions stay aligned with their own steps.
	pub(crate) fn skip_next(&mut self) -> Option<StepKind> {
		let kind = self.next_kind()?;
		self.next += 1;
		Some(kind)
	}

	/// Advances to `kind` when it is the next planned step.
	pub fn advance(&mut self, kind: StepKind) -> Option<StepSlot> {
		if kind == StepKind::Done && self.defer_done {
			return None;
		}
		if self.next_kind() != Some(kind) {
			return None;
		}
		self.next += 1;
		Some(StepSlot {
			kind,
			index: self.next,
			total: self.plan.len(),
		})
	}

	#[cfg(test)]
	pub fn advance_next(&mut self) -> Option<StepSlot> {
		let kind = self.next_kind()?;
		self.advance(kind)
	}
}

/// Prints plain step headers and the final `All Done.` line to stdout.
pub struct StepOutput {
	glyphs: GlyphSet,
	width: usize,
}

impl StepOutput {
	pub fn from_config(config: &Config) -> Self {
		let ctx = plain_stdout_context(config.color_mode(), false);
		Self {
			glyphs: ctx.glyphs,
			width: ctx.width,
		}
	}

	fn fitted_header(&self, slot: StepSlot) -> String {
		truncate_with_ellipsis(&slot.header(self.glyphs), self.width)
	}

	/// Plain/static steps get a header line; `trailing_blank` separates a
	/// header whose body is always non-empty from that body.
	pub fn header(&self, slot: StepSlot, leading_blank: bool, trailing_blank: bool) {
		if leading_blank {
			println!();
		}
		println!(
			"{}",
			color::color!(Theme::Primary, self.fitted_header(slot))
		);
		if trailing_blank {
			println!();
		}
		let _ = io::stdout().flush();
	}

	pub fn done(&self, slot: StepSlot) {
		if slot.index > 1 {
			println!();
		}
		println!(
			"{}",
			color::color!(Theme::Primary, self.fitted_header(slot))
		);
		let _ = io::stdout().flush();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::capability::GlyphSet;

	fn advance_all(plan: StepPlan) -> Vec<StepSlot> {
		let mut tracker = StepTracker::new(plan);
		let mut slots = Vec::new();
		while let Some(slot) = tracker.advance_next() {
			slots.push(slot);
		}
		slots
	}

	fn slot_texts(slots: &[StepSlot], glyphs: GlyphSet) -> Vec<String> {
		slots.iter().map(|slot| slot.header(glyphs)).collect()
	}

	#[test]
	fn step_plan_normal_transaction_uses_review_download_install_done() {
		let slots = advance_all(StepPlan::transaction(false, false, false));
		assert_eq!(
			slots
				.iter()
				.map(|slot| (slot.kind, slot.index, slot.total))
				.collect::<Vec<_>>(),
			vec![
				(StepKind::Dependency, 1, 5),
				(StepKind::Review, 2, 5),
				(StepKind::Download, 3, 5),
				(StepKind::Install, 4, 5),
				(StepKind::Done, 5, 5),
			]
		);
		assert_eq!(
			slot_texts(&slots, GlyphSet::Unicode),
			vec![
				"🌳 (1 / 5) : Analyzing Dependency Tree",
				"📦 (2 / 5) : Reviewing Changes",
				"⬇️ (3 / 5) : Downloading Packages",
				"🔧 (4 / 5) : Installing Packages",
				"✅ (5 / 5) : All Done.",
			]
		);
		assert_eq!(
			slot_texts(&slots, GlyphSet::Ascii),
			vec![
				"[1/5] Analyzing Dependency Tree",
				"[2/5] Reviewing Changes",
				"[3/5] Downloading Packages",
				"[4/5] Installing Packages",
				"[5/5] All Done.",
			]
		);
	}

	#[test]
	fn step_plan_upgrade_with_early_update_counts_update_first() {
		let slots = advance_all(StepPlan::transaction(true, false, false));
		assert_eq!(
			slots
				.iter()
				.map(|slot| (slot.kind, slot.index, slot.total))
				.collect::<Vec<_>>(),
			vec![
				(StepKind::Update, 1, 6),
				(StepKind::Dependency, 2, 6),
				(StepKind::Review, 3, 6),
				(StepKind::Download, 4, 6),
				(StepKind::Install, 5, 6),
				(StepKind::Done, 6, 6),
			]
		);
		assert_eq!(
			slots[0].header(GlyphSet::Unicode),
			"🔄 (1 / 6) : Updating Package Lists"
		);
		assert_eq!(
			slots[2].header(GlyphSet::Unicode),
			"📦 (3 / 6) : Reviewing Changes"
		);
		assert_eq!(slots[5].header(GlyphSet::Unicode), "✅ (6 / 6) : All Done.");
	}

	#[test]
	fn step_plan_dependency_step_explains_its_title_and_icon() {
		assert_eq!(StepKind::Dependency.icon(), StepIcon::Tree);
		assert_eq!(StepKind::Dependency.title(), t!("tree-analyzing"));
	}

	#[test]
	fn step_plan_update_only_has_update_and_done() {
		let slots = advance_all(StepPlan::update_command());
		assert_eq!(
			slots
				.iter()
				.map(|slot| (slot.kind, slot.index, slot.total))
				.collect::<Vec<_>>(),
			vec![(StepKind::Update, 1, 2), (StepKind::Done, 2, 2)]
		);
		assert_eq!(
			slots[0].header(GlyphSet::Unicode),
			"🔄 (1 / 2) : Updating Package Lists"
		);
		assert_eq!(slots[1].header(GlyphSet::Ascii), "[2/2] All Done.");
	}

	#[test]
	fn step_plan_download_only_omits_install() {
		let plan = StepPlan::transaction(false, true, false);
		assert_eq!(
			plan.steps(),
			&[
				StepKind::Dependency,
				StepKind::Review,
				StepKind::Download,
				StepKind::Done
			]
		);
		let mut tracker = StepTracker::new(plan);
		let dependency = tracker.advance(StepKind::Dependency).unwrap();
		let review = tracker.advance(StepKind::Review).unwrap();
		let download = tracker.advance(StepKind::Download).unwrap();
		assert_eq!((dependency.index, dependency.total), (1, 4));
		assert_eq!((review.index, review.total), (2, 4));
		assert_eq!((download.index, download.total), (3, 4));
		assert_eq!(tracker.advance(StepKind::Install), None);
		let done = tracker.advance(StepKind::Done).unwrap();
		assert_eq!((done.index, done.total), (4, 4));
		assert_eq!(done.header(GlyphSet::Unicode), "✅ (4 / 4) : All Done.");
	}

	#[test]
	fn step_plan_no_op_never_advances_or_prints_done() {
		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		assert_eq!(tracker.started(), 0);
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert_eq!(tracker.next_kind(), Some(StepKind::Dependency));
		assert!(!tracker.is_finished());
	}

	#[test]
	fn step_plan_print_uris_has_no_transaction_steps_or_done() {
		let plan = StepPlan::transaction(false, false, true);
		assert!(plan.is_empty());
		let mut tracker = StepTracker::new(plan);
		assert_eq!(tracker.advance(StepKind::Review), None);
		assert_eq!(tracker.advance(StepKind::Download), None);
		assert_eq!(tracker.advance(StepKind::Install), None);
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert!(tracker.is_finished());

		let plan = StepPlan::transaction(true, false, true);
		assert_eq!(plan.steps(), &[StepKind::Update]);
		let mut tracker = StepTracker::new(plan);
		assert_eq!(
			tracker
				.advance(StepKind::Update)
				.unwrap()
				.header(GlyphSet::Unicode),
			"🔄 (1 / 1) : Updating Package Lists"
		);
		assert_eq!(tracker.advance(StepKind::Done), None);
	}

	#[test]
	fn step_plan_failure_stops_before_done() {
		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		tracker.advance(StepKind::Dependency).unwrap();
		tracker.advance(StepKind::Review).unwrap();
		tracker.advance(StepKind::Download).unwrap();
		// Download failed: Install is still pending and Done cannot be
		// announced.
		assert_eq!(tracker.next_kind(), Some(StepKind::Install));
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert_eq!(tracker.started(), 3);

		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		tracker.advance(StepKind::Dependency).unwrap();
		tracker.advance(StepKind::Review).unwrap();
		tracker.advance(StepKind::Download).unwrap();
		tracker.advance(StepKind::Install).unwrap();
		// Install failed before Done.
		assert_eq!(tracker.next_kind(), Some(StepKind::Done));
		assert!(!tracker.is_finished());
	}

	#[test]
	fn step_plan_confirmation_refusal_stops_after_review() {
		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		tracker.advance(StepKind::Dependency).unwrap();
		let review = tracker.advance(StepKind::Review).unwrap();
		assert_eq!(
			review.header(GlyphSet::Unicode),
			"📦 (2 / 5) : Reviewing Changes"
		);
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert_eq!(tracker.next_kind(), Some(StepKind::Download));
		assert_eq!(tracker.started(), 2);
	}

	#[test]
	fn step_plan_held_and_excluded_upgrade_keeps_numbering_and_readonly_stops_after_review() {
		// Held/excluded rows still share the upgrade plan numbering when a real
		// transaction runs.
		let slots = advance_all(StepPlan::transaction(true, false, false));
		assert_eq!(
			slots
				.iter()
				.map(|slot| (slot.kind, slot.index, slot.total))
				.collect::<Vec<_>>(),
			vec![
				(StepKind::Update, 1, 6),
				(StepKind::Dependency, 2, 6),
				(StepKind::Review, 3, 6),
				(StepKind::Download, 4, 6),
				(StepKind::Install, 5, 6),
				(StepKind::Done, 6, 6),
			]
		);

		// When every upgrade is held/excluded, pkgs is empty and only the
		// readonly review summary is shown; Dependency/Download/Install/Done
		// never run.
		let mut tracker = StepTracker::new(StepPlan::transaction(true, false, false));
		tracker.advance(StepKind::Update).unwrap();
		tracker.advance(StepKind::Dependency).unwrap();
		let review = tracker.advance(StepKind::Review).unwrap();
		assert_eq!(
			review.header(GlyphSet::Unicode),
			"📦 (3 / 6) : Reviewing Changes"
		);
		assert_eq!(tracker.next_kind(), Some(StepKind::Download));
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert_eq!(tracker.started(), 3);
	}

	#[test]
	fn deferred_done_is_suppressed_until_the_composite_finishes() {
		let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
		tracker.set_defer_done(true);
		for kind in [
			StepKind::Dependency,
			StepKind::Review,
			StepKind::Download,
			StepKind::Install,
		] {
			tracker.advance(kind).unwrap();
		}
		assert_eq!(tracker.advance(StepKind::Done), None);
		assert_eq!(tracker.next_kind(), Some(StepKind::Done));
		tracker.set_defer_done(false);
		let done = tracker.advance(StepKind::Done).unwrap();
		assert_eq!((done.index, done.total), (5, 5));
	}
}
