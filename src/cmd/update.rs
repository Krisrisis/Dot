use std::io::{IsTerminal, stdin, stdout};
use std::time::Duration;

use anyhow::Result;
use rust_apt::progress::{AcquireProgress, DynAcquireProgress, ReleaseInfoChanges};
use rust_apt::raw::{AcqTextStatus, ItemDesc, ItemState, PkgAcquire};
use rust_apt::{Cache, PackageSort, new_cache};
use tokio::sync::{mpsc, oneshot};

use crate::config::{Config, Theme, color, keys};
use crate::libdot::cache_with_policy;
use crate::progress::{Progress, ProgressMessage};
use crate::render::capability::{RenderContext, plain_stdout_context};
use crate::render::frame::BoxFrame;
use crate::render::steps::{StepIcon, big_heading, title_with_icon};
use crate::render::text::{Align, strip_ansi, truncate_with_ellipsis, wrap_to_width};
use crate::steps::{StepKind, StepOutput, StepSlot, StepTracker};
use crate::terminal::{poll_exit_event, use_enhanced_ui};
use crate::util::confirm_with_default;
use crate::{t, table, tui};

pub enum Message {
	Print(String),
	Messages(Vec<String>),
	UpdatePosition((u64, u64)),
	Fetched((String, u64)),
	ReleaseInfoChanges {
		info: ReleaseInfoChanges,
		reply: oneshot::Sender<bool>,
	},
}

/// Runs APT's synchronous update operation on a blocking thread.
pub fn update_thread(acquire: DotAcquireProgress) -> Result<()> {
	let cache = new_cache!()?;
	cache.update(&mut AcquireProgress::new(acquire))?;
	Ok(())
}

fn release_info_decision(
	config: &Config,
	progress: &mut Progress,
	info: &ReleaseInfoChanges,
) -> Result<bool> {
	for change in &info.changes {
		progress.print(&change.message)?;
	}

	if info.changes.iter().all(|change| change.default_action) {
		return Ok(true);
	}

	let decision = if config.get_bool(keys::ASSUME_NO, false) {
		false
	} else if config.get_bool(keys::ASSUME_YES, false) {
		true
	} else if !stdin().is_terminal() || !stdout().is_terminal() {
		progress.print(&t!("release-info-noninteractive"))?;
		false
	} else {
		progress.suspend()?;
		let decision = if use_enhanced_ui(config) {
			tui::release_info::confirm(config, info)
		} else {
			confirm_with_default(config, &t!("release-info-confirm"), false)
		};
		progress.resume()?;
		decision?
	};

	let repository = format!("{} {}", info.uri, info.dist);
	let message = if decision {
		t!("release-info-accepted", "repository" => repository)
	} else {
		t!("release-info-rejected", "repository" => repository)
	};
	progress.print(&message)?;
	Ok(decision)
}

/// Runs APT update and returns the freshly built cache for reuse by the caller.
///
/// The pre-update cache is consumed by `rust-apt`'s `update` API, so one new
/// cache build after the lists are refreshed is unavoidable through the public
/// API. Callers such as `upgrade` can however reuse this returned cache instead
/// of building yet another identical one.
pub(crate) async fn run_update(config: &Config, slot: Option<StepSlot>) -> Result<Cache> {
	let output = StepOutput::from_config(config);
	if let Some(slot) = slot {
		// Keep the step header permanently visible even when an interactive
		// progress viewport is drawn and later cleared.
		output.header(slot, slot.index > 1, true);
	}

	// Build the progress view before starting the blocking libapt update so a
	// terminal setup failure cannot drop the receiver while the worker runs.
	let mut progress = Progress::update(config)?;
	if let Some(slot) = slot {
		progress.set_step(slot.progress_step());
	}

	// Setup channel to talk between threads
	let (tx, mut rx) = mpsc::unbounded_channel();
	// Setup the acquire struct and send it to the update thread
	let acquire = DotAcquireProgress::new(tx);
	let task = tokio::task::spawn_blocking(move || update_thread(acquire));
	let mut messages: Vec<String> = Vec::new();
	let ctx = plain_stdout_context(config.color_mode(), false);
	let mut tick = tokio::time::interval(Duration::from_millis(200));
	tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
	let mut rendered_elapsed: Option<u64> = None;

	loop {
		tokio::select! {
			msg = rx.recv() => {
				let Some(msg) = msg else {
					break;
				};
				match msg {
					Message::UpdatePosition((total, current)) => {
						progress.set_length(total);
						progress.set_position(current);
					},
					Message::Print(msg) => {
						push_update_message(&mut messages, &mut progress, msg, ctx.width)?;
					},
					Message::Fetched((msg, file_size)) => {
						let line = if file_size > 0 {
							format!("{msg} [{}]", progress.unit_str(file_size))
						} else {
							msg
						};
						push_update_message(&mut messages, &mut progress, line, ctx.width)?;
					},
					Message::Messages(msgs) => {
						let mut iter = msgs.into_iter();
						// First string is the header when APT has active work.
						if let Some(header) = iter.next() {
							progress.set_message(ProgressMessage::new(header, iter.collect()).regular());
						}
						progress.render()?;
					},
					Message::ReleaseInfoChanges { info, reply } => {
						let decision = release_info_decision(config, &mut progress, &info)
							.inspect_err(|err| crate::error!("{err}"))
							.unwrap_or(false);
						let _ = reply.send(decision);
					},
				}
			},
			_ = tick.tick() => {
				// Wall-clock driven redraw: a stalled transfer keeps its ETA
				// countdown moving even while no progress messages arrive.
				progress.sample();
				let elapsed = progress.elapsed();
				if rendered_elapsed != Some(elapsed) {
					progress.render()?;
					rendered_elapsed = Some(elapsed);
				}
			},
		}

		// The blocking libapt update has no cancellation callback. Exiting the
		// process is the only way to stop it without leaving it running
		// unlocked.
		if poll_exit_event()? {
			progress.clean_up()?;
			std::process::exit(1);
		}
	}

	progress.clean_up()?;

	let update_result = task.await?;
	// Keep the collected No Change/Updated/Error lines (including Fetched
	// items) visible even when the update itself reports a failure.
	if !messages.is_empty() {
		for line in render_update_message_box(&messages, &ctx) {
			println!("{line}");
		}
	}
	update_result?;
	println!("{}", color::highlight!(&progress.finished_string()));

	cache_with_policy(&[])
}

/// Shows the latest acquire item in the frame while collecting all messages
/// for the static plain message box.
fn push_update_message(
	messages: &mut Vec<String>,
	progress: &mut Progress<'_>,
	line: String,
	width: usize,
) -> Result<()> {
	let plain = strip_ansi(&line);
	let short = truncate_with_ellipsis(plain.trim(), width.saturating_sub(4).max(1));
	progress.set_message(ProgressMessage::new(short, Vec::new()).regular());
	progress.render()?;
	messages.push(line);
	Ok(())
}

/// Renders collected `No Change:`/`Updated:`/`Error:` lines in a fixed-width
/// rounded/ASCII message box. Long URLs are truncated with `...` inside it.
fn render_update_message_box(messages: &[String], ctx: &RenderContext) -> Vec<String> {
	if messages.is_empty() {
		return Vec::new();
	}
	BoxFrame::new(
		t!("progress-update-title"),
		messages.to_vec(),
		ctx.width,
		ctx.glyphs,
	)
	.render()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UpgradableRow {
	package: String,
	old_version: String,
	new_version: String,
	size: u64,
}

fn render_upgradable_table(
	rows: &[UpgradableRow],
	config: &Config,
	ctx: &RenderContext,
) -> Vec<String> {
	let mut lines = big_heading(
		Some(StepIcon::Upgrade),
		&t!("update-upgradable-title"),
		ctx.width,
		ctx.glyphs,
	);

	let headers = [
		t!("table-package"),
		t!("table-old-version"),
		t!("table-new-version"),
		t!("table-size"),
	];
	let mut table = table::get_table_with(
		&headers,
		&[Align::Left, Align::Left, Align::Left, Align::Right],
		ctx.glyphs,
		ctx.width,
	);
	for row in rows {
		table.add_row([
			row.package.clone(),
			row.old_version.clone(),
			row.new_version.clone(),
			config.unit_str(row.size),
		]);
	}
	lines.extend(table.render());
	lines
}

fn render_upgradable_count(count: usize, ctx: &RenderContext) -> Vec<String> {
	let base = t!("update-upgradable-title");
	let title = title_with_icon(Some(StepIcon::Upgrade), &base, ctx.glyphs);
	let command = color::primary!("dot list --upgradable");
	let message = t!(
		"update-upgradable",
		"count" => count,
		"command" => command
	);
	let content = wrap_to_width(&message, ctx.width.saturating_sub(4).max(1));
	BoxFrame::new(title, content, ctx.width, ctx.glyphs).render()
}

/// Prints the upgradable summary for an already refreshed cache.
pub(crate) fn report_upgradable(config: &Config, cache: &Cache) {
	let sort = PackageSort::default().upgradable();
	let rows = cache
		.packages(&sort)
		.filter_map(|pkg| {
			let (Some(installed), Some(candidate)) = (pkg.installed(), pkg.candidate()) else {
				return None;
			};
			Some(UpgradableRow {
				package: pkg.to_string(),
				old_version: installed.version().to_string(),
				new_version: candidate.version().to_string(),
				size: candidate.size(),
			})
		})
		.collect::<Vec<_>>();
	if rows.is_empty() {
		return;
	}

	let ctx = plain_stdout_context(config.color_mode(), false);
	let lines = if config.get_bool(keys::UPDATE_SHOW_PACKAGES, false) {
		render_upgradable_table(&rows, config, &ctx)
	} else {
		render_upgradable_count(rows.len(), &ctx)
	};
	println!();
	for line in lines {
		println!("{line}");
	}
}

pub async fn update(config: &Config, tracker: &mut StepTracker) -> Result<()> {
	let slot = tracker.advance(StepKind::Update);
	let cache = run_update(config, slot).await?;
	report_upgradable(config, &cache);
	if let Some(done) = tracker.advance(StepKind::Done) {
		StepOutput::from_config(config).done(done);
	}
	Ok(())
}

/// AptAcquireProgress is the default struct for the update method on the cache.
///
/// This struct mimics the output of `apt update`.
pub struct DotAcquireProgress {
	apt_config: rust_apt::config::Config,
	pulse_interval: usize,
	tx: mpsc::UnboundedSender<Message>,
}

impl DotAcquireProgress {
	/// Returns a new default progress instance.
	pub fn new(tx: mpsc::UnboundedSender<Message>) -> Self {
		Self {
			apt_config: rust_apt::config::Config::new(),
			pulse_interval: 0,
			tx,
		}
	}
}

impl DynAcquireProgress for DotAcquireProgress {
	/// Used to send the pulse interval to the apt progress class.
	///
	/// Pulse Interval is in microseconds.
	///
	/// Example: 1 second = 1000000 microseconds.
	///
	/// Apt default is 500000 microseconds or 0.5 seconds.
	///
	/// The higher the number, the less frequent pulse updates will be.
	///
	/// Pulse Interval set to 0 assumes the apt defaults.
	fn pulse_interval(&self) -> usize { self.pulse_interval }

	fn release_info_changes(&mut self, info: ReleaseInfoChanges) -> bool {
		// libapt needs the answer before acquisition can continue. The update
		// runs on a blocking thread, leaving Tokio free to display the prompt
		// here.
		let (reply, response) = oneshot::channel();
		if self
			.tx
			.send(Message::ReleaseInfoChanges { info, reply })
			.is_err()
		{
			return false;
		}

		response.blocking_recv().unwrap_or(false)
	}

	/// Called when an item is confirmed to be up-to-date.
	///
	/// Prints out the short description and the expected size.
	fn hit(&mut self, item: &ItemDesc) {
		self.tx
			.send(Message::Print(t!(
				"update-item",
				"state" => color::primary!(t!("update-no-change")),
				"description" => item.description()
			)))
			.unwrap();
	}

	/// Called when an Item has started to download
	///
	/// Prints out the short description and the expected size.
	fn fetch(&mut self, item: &ItemDesc) {
		self.tx
			.send(Message::Fetched((
				t!(
					"update-item",
					"state" => color::secondary!(t!("update-updated")),
					"description" => item.description()
				),
				item.owner().file_size(),
			)))
			.unwrap();
	}

	/// Called when an item is successfully and completely fetched.
	///
	/// We don't print anything here to remain consistent with apt.
	fn done(&mut self, _: &ItemDesc) {}

	/// Called when progress has started.
	///
	/// Start does not pass information into the method.
	///
	/// We do not print anything here to remain consistent with apt.
	fn start(&mut self) {}

	/// Called when progress has finished.
	///
	/// Stop does not pass information into the method.
	///
	/// prints out the bytes downloaded and the overall average line speed.
	fn stop(&mut self, _: &AcqTextStatus) {}

	/// Called when an Item fails to download.
	///
	/// Print out the ErrorText for the Item.
	fn fail(&mut self, item: &ItemDesc) {
		let mut show_error = self
			.apt_config
			.bool("Acquire::Progress::Ignore::ShowErrorText", true);
		let error_text = item.owner().error_text();

		let header = match item.owner().status() {
			ItemState::StatIdle | ItemState::StatDone => {
				if error_text.is_empty() {
					show_error = false;
				}
				color::color!(Theme::Notice, t!("update-ignored"))
			},
			_ => color::color!(Theme::Error, t!("error")),
		};

		self.tx
			.send(Message::Print(t!(
				"update-item",
				"state" => header,
				"description" => item.description()
			)))
			.unwrap();

		if show_error {
			self.tx.send(Message::Print(error_text)).unwrap();
		}
	}

	/// Called periodically to provide the overall progress information
	///
	/// Draws the current progress.
	/// Each line has an overall percent meter and a per active item status
	/// meter along with an overall bandwidth and ETA indicator.
	fn pulse(&mut self, status: &AcqTextStatus, owner: &PkgAcquire) {
		self.tx
			.send(Message::UpdatePosition((
				status.total_bytes(),
				status.current_bytes(),
			)))
			.unwrap();

		let mut string: Vec<String> = vec![];

		for worker in owner.workers().iter() {
			let Ok(item) = worker.item() else {
				continue;
			};

			let owner = item.owner();
			if owner.status() != ItemState::StatFetching {
				continue;
			}

			let mut work_string = owner.active_subprocess();
			if work_string.is_empty() {
				work_string = t!("update-downloading")
			} else if work_string == "store" {
				work_string = t!("update-processing")
			}
			work_string += ": ";

			if let Some(dest_file) = owner.dest_file().split_terminator('/').next_back() {
				// Decide on protocol.
				let proto = if item.uri().starts_with("https") { "https://" } else { "http://" };
				// Build the correct URI by destination file.
				// item.uri() returns the /by-hash link.
				let mut uri = dest_file.replace('_', "/");
				uri.insert_str(0, proto);

				string.push(work_string);

				string.push(uri);
				break;
			};
		}

		self.tx.send(Message::Messages(string)).unwrap();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Switch;
	use crate::render::capability::{CapabilityInput, GlyphSet};
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn update_context(unicode: bool, width: usize) -> RenderContext {
		CapabilityInput {
			stdout_is_tty: unicode,
			stderr_is_tty: unicode,
			term: Some(if unicode { "xterm-256color" } else { "dumb" }.to_string()),
			locale: Some("en_US.UTF-8".to_string()),
			enhanced_ui: false,
			color: Switch::Never,
			no_color: false,
			width: Some(width),
		}
		.resolve()
	}

	fn sample_update_messages() -> Vec<String> {
		vec![
			t!(
				"update-item",
				"state" => t!("update-no-change"),
				"description" => "http://archive.ubuntu.com/ubuntu/dists/resolute/InRelease"
			),
			format!(
				"{} [212 kB]",
				t!(
					"update-item",
					"state" => t!("update-updated"),
					"description" => "http://security.ubuntu.com/ubuntu/dists/resolute-security/InRelease"
				)
			),
			t!(
				"update-item",
				"state" => t!("error"),
				"description" => "https://mirror.example.invalid/ubuntu/dists/resolute/main/binary-amd64/Packages.xz"
			),
			"404  File not found".to_string(),
		]
	}

	#[test]
	fn update_message_box_snapshot_unicode_and_ascii_truncates_long_urls() {
		let messages = sample_update_messages();
		let unicode = render_update_message_box(&messages, &update_context(true, 80));
		assert!(unicode.iter().all(|line| display_width(line) <= 80));
		assert!(unicode[0].contains("Updating Package Lists"));
		let rendered = format!("{}\n", unicode.join("\n"));
		assert!(rendered.contains("No Change:"));
		assert!(rendered.contains("Updated:"));
		assert!(rendered.contains("Error:"));
		assert!(rendered.contains("404  File not found"));
		assert!(rendered.contains("..."));
		assert_snapshot("update/messages_80_unicode.txt", &rendered);

		let ascii = render_update_message_box(&messages, &update_context(false, 40));
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		assert!(ascii[0].starts_with("+-"));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(rendered.contains("No Change:"));
		assert!(rendered.contains("..."));
		assert_snapshot("update/messages_ascii_40.txt", &rendered);
	}

	fn sample_upgradable_rows() -> Vec<UpgradableRow> {
		vec![
			UpgradableRow {
				package: "dot-bench-pkg-000".to_string(),
				old_version: "0.9".to_string(),
				new_version: "1.0".to_string(),
				size: 2_097_152,
			},
			UpgradableRow {
				package: "中文包名称很长".to_string(),
				old_version: "1.0".to_string(),
				new_version: "2.0".to_string(),
				size: 2048,
			},
		]
	}

	#[test]
	fn upgradable_table_snapshot_unicode_and_ascii() {
		let config = Config::default();
		let rows = sample_upgradable_rows();
		let ctx = update_context(true, 80);
		let lines = render_upgradable_table(&rows, &config, &ctx);
		assert!(lines.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", lines.join("\n"));
		for expected in [
			"Upgradable Packages",
			"Package",
			"Old Version",
			"New Version",
			"Size",
			"2 MB",
			"2 kB",
			"中文包名称很长",
		] {
			assert!(rendered.contains(expected), "missing {expected}");
		}
		assert_snapshot("update/upgradable_table_80_unicode.txt", &rendered);

		let ascii_ctx = update_context(false, 40);
		let ascii = render_upgradable_table(&rows, &config, &ascii_ctx);
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("+--"));
		assert_snapshot("update/upgradable_table_ascii_40.txt", &rendered);
	}

	#[test]
	fn upgradable_count_box_snapshot_unicode_and_ascii() {
		let ctx = update_context(true, 80);
		let lines = render_upgradable_count(2, &ctx);
		assert!(lines.iter().all(|line| display_width(line) <= 80));
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(rendered.contains("Upgradable Packages"));
		assert!(rendered.contains("2 packages can be upgraded"));
		assert_snapshot("update/upgradable_count_80_unicode.txt", &rendered);

		let ascii_ctx = update_context(false, 40);
		let ascii = render_upgradable_count(2, &ascii_ctx);
		assert!(ascii.iter().all(|line| display_width(line) <= 40));
		let rendered = format!("{}\n", ascii.join("\n"));
		assert!(!rendered.contains('╭'));
		assert!(rendered.contains("2 packages can be upgraded"));
		assert_snapshot("update/upgradable_count_ascii_40.txt", &rendered);
	}

	#[test]
	fn updater_progress_step_uses_real_plan_numbers() {
		use crate::steps::{StepKind, StepPlan, StepTracker};
		let mut tracker = StepTracker::new(StepPlan::update_command());
		let slot = tracker.advance(StepKind::Update).unwrap();
		assert_eq!(
			slot.header(GlyphSet::Unicode),
			"🔄 (1 / 2) : Updating Package Lists"
		);
	}

	#[test]
	fn update_renderers_handle_extreme_widths_and_long_messages() {
		let messages = vec![
			"No Change: http://example.invalid/".to_string() + &"very-long/".repeat(30),
			"这是一条很长的更新错误消息".repeat(10),
		];
		for width in [1, 2, 5, 6, 10, 20, 39, 40, 60, 80, 120, 200] {
			let ctx = update_context(true, width);
			let box_lines = render_update_message_box(&messages, &ctx);
			let table =
				render_upgradable_table(&sample_upgradable_rows(), &Config::default(), &ctx);
			let count = render_upgradable_count(12345, &ctx);
			assert!(!box_lines.is_empty() && !table.is_empty() && !count.is_empty());
			if width >= 20 {
				assert!(
					box_lines
						.iter()
						.all(|line| display_width(line) <= ctx.width)
				);
				assert!(count.iter().all(|line| display_width(line) <= ctx.width));
			}
			if width >= 40 {
				assert!(table.iter().all(|line| display_width(line) <= ctx.width));
			}
		}
	}
}
