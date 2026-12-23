//! Shared progress runtime.
//!
//! This module owns the progress state model used by call sites, the plain
//! progress renderer, and the selection of the ratatui progress backend.

use std::cell::Cell;
use std::collections::VecDeque;
use std::env;
use std::io::{IsTerminal, Write, stderr};
use std::time::SystemTime;

use anyhow::Result;
use rust_apt::util::time_str;

use crate::config::color::{self as theme_color, Target};
use crate::config::{Config, Theme};
use crate::render::capability::{GlyphSet, OutputMode, progress_plain_context};
use crate::render::frame::{BoxFrame, MIN_BOX_WIDTH};
use crate::render::progress::{BAR_WIDTH, bar_cells, progress_metrics, progress_percent};
use crate::render::steps::{StepIcon, step_header};
use crate::render::text::display_width;
use crate::t;
use crate::terminal::use_enhanced_ui;
use crate::tui::progress::TuiProgressRenderer;
use crate::util::{NumSys, UnitStr};

pub(crate) const MAX_VISIBLE_MIRRORS: usize = 3;

/// Sliding window used to estimate transfer speed and ETA. A lifetime average
/// reacts far too slowly after a burst or a stall, so rate/ETA are computed
/// from the bytes counted in the last few seconds only.
const RATE_WINDOW_SECS: f64 = 5.0;
/// Minimum spacing between rate samples; bursts of small `inc` calls collapse
/// into one sample so the estimate does not chase per-chunk noise.
const RATE_SAMPLE_INTERVAL_SECS: f64 = 0.1;
const MAX_RATE_SAMPLES: usize = 96;

/// A step counter shown in the progress frame title, e.g.
/// `🔄 (1 / 6) : Updating Package List`. Command step plans supply real
/// numbers; standalone progress views (download/fetch score) use `(1 / 1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProgressStep {
	pub icon: StepIcon,
	pub index: usize,
	pub total: usize,
}

impl ProgressStep {
	pub fn new(icon: StepIcon, index: usize, total: usize) -> Self { Self { icon, index, total } }
}

#[derive(Clone)]
pub(crate) struct ProgressMessage {
	header: String,
	theme: Theme,
	msg: Vec<String>,
}

impl ProgressMessage {
	pub fn new<T: ToString>(header: T, msg: Vec<String>) -> Self {
		Self {
			header: header.to_string(),
			theme: Theme::Primary,
			msg,
		}
	}

	pub fn theme(mut self, theme: Theme) -> Self {
		self.theme = theme;
		self
	}

	pub fn regular(self) -> Self { self.theme(Theme::Regular) }

	pub fn header(&self) -> &str { &self.header }

	pub fn theme_value(&self) -> Theme { self.theme }

	pub fn segments(&self) -> &[String] { &self.msg }

	fn plain_line(&self) -> String {
		let mut line = String::with_capacity(
			self.header.len() + self.msg.iter().map(String::len).sum::<usize>(),
		);
		line.push_str(&self.header);
		for msg in &self.msg {
			line.push_str(msg);
		}
		line
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProgressView {
	Update,
	Download { mirrors: usize },
	Install,
	MirrorScore,
}

impl ProgressView {
	fn step_icon(self) -> StepIcon {
		match self {
			Self::Update => StepIcon::Update,
			Self::Download { .. } => StepIcon::Download,
			Self::Install => StepIcon::Install,
			Self::MirrorScore => StepIcon::Mirror,
		}
	}

	fn default_step(self) -> ProgressStep { ProgressStep::new(self.step_icon(), 1, 1) }

	fn title(self) -> String {
		match self {
			Self::Update => t!("progress-update-title"),
			Self::Download { .. } => t!("progress-download-title"),
			Self::Install => t!("progress-install-title"),
			Self::MirrorScore => t!("progress-score-title"),
		}
	}

	fn mirror_table_lines(self) -> usize {
		match self {
			Self::Download { mirrors } if mirrors > 0 => {
				let visible = mirrors.min(MAX_VISIBLE_MIRRORS);
				1 + visible + usize::from(mirrors > MAX_VISIBLE_MIRRORS)
			},
			_ => 0,
		}
	}

	fn viewport_lines(self) -> u16 {
		// Outer frame (2) + message (1) + bar line (1) + info rows + mirror
		// table.
		let info_rows = match self {
			Self::Update | Self::Download { .. } => 2,
			Self::Install | Self::MirrorScore => 1,
		};
		(2 + 1 + 1 + info_rows + self.mirror_table_lines()) as u16
	}

	pub(crate) fn is_transfer(self) -> bool { matches!(self, Self::Update | Self::Download { .. }) }
}

pub(crate) fn progress_title(state: &ProgressState, glyphs: GlyphSet) -> String {
	let step = state.step();
	step_header(
		step.icon,
		step.index,
		step.total,
		&state.view().title(),
		glyphs,
	)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MirrorState {
	Starting,
	Downloading,
	Idle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MirrorProgress {
	name: String,
	active: usize,
	limit: usize,
	rate: Option<u64>,
	state: MirrorState,
}

impl MirrorProgress {
	pub(crate) fn new(
		name: String,
		active: usize,
		limit: usize,
		rate: Option<u64>,
		seen: bool,
	) -> Self {
		let state = if active > 0 && rate.is_some() {
			MirrorState::Downloading
		} else if active > 0 || !seen {
			MirrorState::Starting
		} else {
			MirrorState::Idle
		};

		Self {
			name,
			active,
			limit,
			rate,
			state,
		}
	}

	pub(crate) fn name(&self) -> &str { &self.name }

	pub(crate) fn active(&self) -> usize { self.active }

	pub(crate) fn limit(&self) -> usize { self.limit }

	pub(crate) fn rate(&self) -> Option<u64> { self.rate }

	pub(crate) fn state(&self) -> MirrorState { self.state }
}

pub(crate) struct ProgressState {
	length: u64,
	position: u64,
	transferred: u64,
	/// Wall-clock anchor. ETA must follow real time so the countdown keeps
	/// moving even when the process is briefly unresponsive.
	started: SystemTime,
	/// Monotonic floor: a wall-clock adjustment must never rewind the display.
	last_elapsed: Cell<f64>,
	/// Projected finish time (in wall-clock elapsed seconds). During a stall
	/// the rate is zero, so this deadline is kept and the remaining countdown
	/// continues to tick down instead of freezing.
	eta_deadline: Cell<Option<f64>>,
	/// `(elapsed_secs, transferred)` samples for the sliding-window rate.
	rate_samples: VecDeque<(f64, u64)>,
	view: ProgressView,
	step: ProgressStep,
	message: Option<ProgressMessage>,
	item: Option<String>,
	items: Option<(usize, usize)>,
	mirrors: Vec<MirrorProgress>,
	hidden: bool,
	unit: UnitStr,
	revision: u64,
	#[cfg(test)]
	frozen_elapsed: Option<std::time::Duration>,
}

impl ProgressState {
	fn new(view: ProgressView) -> Self {
		Self {
			length: 0,
			position: 0,
			transferred: 0,
			started: SystemTime::now(),
			last_elapsed: Cell::new(0.0),
			eta_deadline: Cell::new(None),
			rate_samples: VecDeque::new(),
			view,
			step: view.default_step(),
			message: None,
			item: None,
			items: None,
			mirrors: vec![],
			hidden: false,
			unit: UnitStr::new(1, NumSys::Decimal),
			revision: 0,
			#[cfg(test)]
			frozen_elapsed: None,
		}
	}

	fn touch(&mut self) { self.revision = self.revision.wrapping_add(1); }

	pub(crate) fn revision(&self) -> u64 { self.revision }

	pub(crate) fn step(&self) -> ProgressStep { self.step }

	pub(crate) fn set_step(&mut self, step: ProgressStep) {
		if self.step != step {
			self.step = step;
			self.touch();
		}
	}

	fn set_length(&mut self, len: u64) {
		if self.length != len {
			self.length = len;
			self.touch();
		}
	}

	fn inc_length(&mut self, delta: u64) {
		if delta != 0 {
			self.length = self.length.saturating_add(delta);
			self.touch();
		}
	}

	fn inc(&mut self, delta: u64) {
		if delta != 0 {
			self.position = self.position.saturating_add(delta);
			self.transferred = self.transferred.saturating_add(delta);
			self.record_rate_sample();
			self.touch();
		}
	}

	fn record_rate_sample(&mut self) {
		let elapsed = self.elapsed_secs();
		if let Some(&(last_elapsed, _)) = self.rate_samples.back()
			&& elapsed - last_elapsed < RATE_SAMPLE_INTERVAL_SECS
		{
			return;
		}
		if self.rate_samples.len() >= MAX_RATE_SAMPLES {
			self.rate_samples.pop_front();
		}
		self.rate_samples.push_back((elapsed, self.transferred));
	}

	fn inc_cached(&mut self, delta: u64) {
		if delta != 0 {
			self.position = self.position.saturating_add(delta);
			self.touch();
		}
	}

	fn dec(&mut self, delta: u64) {
		if delta != 0 {
			self.position = self.position.saturating_sub(delta);
			self.transferred = self.transferred.saturating_sub(delta);
			self.rate_samples.clear();
			self.eta_deadline.set(None);
			self.touch();
		}
	}

	fn set_position(&mut self, pos: u64) {
		if self.position != pos || self.transferred != pos {
			if pos >= self.position {
				self.position = pos;
				self.transferred = pos;
				self.record_rate_sample();
			} else {
				self.position = pos;
				self.transferred = pos;
				self.rate_samples.clear();
				self.eta_deadline.set(None);
			}
			self.touch();
		}
	}

	fn finish(&mut self) {
		if self.position != self.length {
			self.position = self.length;
			self.touch();
		}
	}

	pub(crate) fn view(&self) -> ProgressView { self.view }

	pub(crate) fn message(&self) -> Option<&ProgressMessage> { self.message.as_ref() }

	fn set_message(&mut self, message: ProgressMessage) {
		self.message = Some(message);
		self.touch();
	}

	pub(crate) fn item(&self) -> Option<&str> { self.item.as_deref() }

	fn set_item(&mut self, item: String) {
		if self.item.as_deref() != Some(item.as_str()) {
			self.item = Some(item);
			self.touch();
		}
	}

	pub(crate) fn items(&self) -> Option<(usize, usize)> { self.items }

	fn set_items(&mut self, current: usize, total: usize) {
		if self.items != Some((current, total)) {
			self.items = Some((current, total));
			self.touch();
		}
	}

	pub(crate) fn mirrors(&self) -> &[MirrorProgress] { &self.mirrors }

	fn set_mirrors(&mut self, mirrors: Vec<MirrorProgress>) {
		if self.mirrors != mirrors {
			self.mirrors = mirrors;
			self.touch();
		}
	}

	pub(crate) fn hidden(&self) -> bool { self.hidden }

	fn set_hidden(&mut self, hidden: bool) {
		if self.hidden != hidden {
			self.hidden = hidden;
			self.touch();
		}
	}

	pub(crate) fn unit_str(&self, size: u64) -> String { self.unit.str(size) }

	pub(crate) fn current_total(&self) -> String {
		if self.view.is_transfer() {
			format!(
				"{}/{}",
				self.unit.str(self.position),
				self.unit.str(self.length),
			)
		} else {
			format!("{}/{}", self.position, self.length)
		}
	}

	fn elapsed_secs(&self) -> f64 {
		#[cfg(test)]
		if let Some(elapsed) = self.frozen_elapsed {
			return elapsed.as_secs_f64();
		}
		let wall = self
			.started
			.elapsed()
			.unwrap_or_default()
			.as_secs_f64();
		let last = self.last_elapsed.get();
		if wall < last {
			last
		} else {
			self.last_elapsed.set(wall);
			wall
		}
	}

	pub(crate) fn elapsed(&self) -> u64 { self.elapsed_secs().ceil() as u64 }

	/// Record a rate sample from the clock alone. Called on every renderer tick
	/// so a stall shows up as elapsed time with no new bytes, instead of leaving
	/// the window stale until the next chunk arrives.
	pub(crate) fn sample_now(&mut self) { self.record_rate_sample(); }

	pub(crate) fn rate(&self) -> u64 {
		if let Some(rate) = self.window_rate() {
			return rate;
		}
		let elapsed = self.elapsed_secs();
		if elapsed <= 0.0 {
			return self.transferred;
		}
		(self.transferred as f64 / elapsed).ceil() as u64
	}

	/// Recent transfer speed over the trailing sliding window. When a gap
	/// crosses the window edge (for example during a brief stall) the byte
	/// count at the edge is linearly interpolated between the surrounding
	/// samples so a single long gap does not stretch the estimate over the
	/// whole gap. Returns `None` until at least two samples span a positive
	/// amount of time.
	fn window_rate(&self) -> Option<u64> {
		let &(last_elapsed, last_bytes) = self.rate_samples.back()?;
		let &(first_elapsed, first_bytes) = self.rate_samples.front()?;
		if last_elapsed <= first_elapsed {
			return None;
		}
		let cutoff = last_elapsed - RATE_WINDOW_SECS;
		let (base_elapsed, base_bytes) = if first_elapsed >= cutoff {
			(first_elapsed as f64, first_bytes as f64)
		} else {
			let mut previous = (first_elapsed, first_bytes);
			let mut interpolated = (cutoff, first_bytes as f64);
			for &(elapsed, bytes) in &self.rate_samples {
				if elapsed > cutoff {
					if elapsed > previous.0 {
						let fraction = ((cutoff - previous.0) / (elapsed - previous.0)).clamp(0.0, 1.0);
						let bytes_at_edge = previous.1 as f64
							+ (bytes as f64 - previous.1 as f64) * fraction;
						interpolated = (cutoff, bytes_at_edge);
					}
					break;
				}
				previous = (elapsed, bytes);
			}
			interpolated
		};
		let elapsed = last_elapsed - base_elapsed;
		if elapsed <= 0.0 {
			return None;
		}
		let bytes = (last_bytes as f64 - base_bytes).max(0.0);
		Some((bytes / elapsed).ceil() as u64)
	}

	pub(crate) fn eta(&self) -> Option<u64> {
		if self.position == 0 || self.position >= self.length {
			return None;
		}

		let now = self.elapsed_secs();
		let rate = self.rate();
		if rate > 0 {
			let remaining = (self.length - self.position) as f64;
			self.eta_deadline.set(Some(now + remaining / rate as f64));
		}

		// A zero window rate means a stall. Keep the last projected finish
		// time and tick the countdown down against the wall clock instead of
		// freezing the display until the next chunk arrives.
		self.eta_deadline
			.get()
			.map(|deadline| (deadline - now).max(0.0).ceil() as u64)
	}

	pub(crate) fn ratio(&self) -> f64 {
		if self.length == 0 {
			return 0.0;
		}
		(self.position as f64 / self.length as f64).min(1.0)
	}

	fn finished_string(&self) -> String {
		if self.length > 1 {
			let rate = self.rate();
			t!(
				"progress-fetched",
				"size" => self.unit.str(self.length),
				"time" => time_str(self.elapsed()),
				"rate" => self.unit.str(rate),
			)
		} else {
			t!("progress-nothing")
		}
	}
}

fn mirror_state_label(state: MirrorState) -> String {
	match state {
		MirrorState::Starting => t!("progress-starting"),
		MirrorState::Downloading => t!("progress-downloading"),
		MirrorState::Idle => t!("progress-idle"),
	}
}

fn placeholder_dash(glyphs: GlyphSet) -> &'static str {
	match glyphs {
		GlyphSet::Unicode => "—",
		GlyphSet::Ascii => "-",
	}
}

fn ascii_compat(text: String, glyphs: GlyphSet) -> String {
	if glyphs == GlyphSet::Unicode {
		text
	} else {
		text.replace('·', "|").replace('—', "-").replace('…', "...")
	}
}

fn bar_width_for(inner_width: usize, reserved: usize) -> usize {
	BAR_WIDTH.min(inner_width.saturating_sub(reserved)).max(4)
}

/// Builds the full plain progress frame for the given state. This is a pure
/// function so interactive snapshots can be compared after stripping cursor
/// controls, and non-interactive/ASCII tests can reuse the same source.
#[cfg(test)]
pub(crate) fn plain_frame(state: &ProgressState, width: usize, glyphs: GlyphSet) -> Vec<String> {
	plain_frame_colored(state, width, glyphs, false)
}

fn plain_frame_colored(
	state: &ProgressState,
	width: usize,
	glyphs: GlyphSet,
	colorize: bool,
) -> Vec<String> {
	let width = width.max(MIN_BOX_WIDTH);
	let inner_width = width.saturating_sub(4);
	let title = progress_title(state, glyphs);
	let mut lines = Vec::new();

	let message = state
		.message()
		.map_or_else(|| t!("progress-working"), ProgressMessage::plain_line);
	lines.push(message);

	let transfer = state.view().is_transfer();
	let total = state.current_total();
	let rate = transfer.then(|| state.unit_str(state.rate()));
	let reserved = 4 + 3 + display_width(&total);
	let bar_width = bar_width_for(inner_width, reserved.min(inner_width.saturating_sub(4)));
	if colorize {
		let (filled, unfilled) = bar_cells(state.ratio(), bar_width);
		let (filled_glyph, unfilled_glyph) = match glyphs {
			GlyphSet::Unicode => ("█", "░"),
			GlyphSet::Ascii => ("#", " "),
		};
		let bar = format!(
			"[{}{}]",
			theme_color::color_str_with_target(
				Theme::ProgressFilled,
				filled_glyph.repeat(filled),
				Target::Stderr
			),
			theme_color::color_str_with_target(
				Theme::ProgressUnfilled,
				unfilled_glyph.repeat(unfilled),
				Target::Stderr
			),
		);
		let mut line = format!("{bar} {}", progress_percent(state.ratio()));
		line.push(' ');
		line.push_str(&total);
		if let Some(rate) = rate.as_deref().filter(|value| !value.is_empty()) {
			line.push_str(&format!(" ({rate}/s)"));
		}
		lines.push(line);
	} else {
		lines.push(progress_metrics(
			state.ratio(),
			bar_width,
			Some(&total),
			rate.as_deref(),
			glyphs,
		));
	}

	let mut extras: Vec<(String, String)> = Vec::new();
	match state.view() {
		ProgressView::Update => {
			if let Some((current, total)) = state.items() {
				extras.push((t!("progress-packages"), format!("{current}/{total}")));
			}
		},
		ProgressView::Download { .. } => {
			if let Some((current, total)) = state.items() {
				extras.push((t!("progress-packages"), format!("{current}/{total}")));
			}
			if let Some(item) = state.item() {
				extras.push((t!("progress-package"), item.to_string()));
			}
		},
		ProgressView::Install => {
			if let Some(item) = state.item() {
				extras.push((t!("progress-package"), item.to_string()));
			}
		},
		ProgressView::MirrorScore => {
			extras.push((t!("progress-mirrors"), total.clone()));
		},
	}
	extras.push((t!("progress-elapsed"), time_str(state.elapsed())));

	let label_width = extras
		.iter()
		.map(|(label, _)| display_width(label))
		.max()
		.unwrap_or_default();
	for (label, value) in extras {
		let padding = label_width.saturating_sub(display_width(&label)) + 1;
		lines.push(format!("{label}:{}{value}", " ".repeat(padding)));
	}

	if let ProgressView::Download { mirrors } = state.view()
		&& mirrors > 0
	{
		let visible = mirrors.min(MAX_VISIBLE_MIRRORS);
		for index in 0..visible {
			if let Some(mirror) = state.mirrors().get(index) {
				let rate = mirror.rate().map_or_else(
					|| placeholder_dash(glyphs).to_string(),
					|rate| format!("{}/s", state.unit_str(rate)),
				);
				lines.push(format!(
					"{} {}/{} {} {}",
					mirror.name(),
					mirror.active(),
					mirror.limit(),
					rate,
					mirror_state_label(mirror.state()),
				));
			} else {
				lines.push(String::new());
			}
		}
		if mirrors > visible {
			let hidden = mirrors - visible;
			let active = state
				.mirrors()
				.iter()
				.map(MirrorProgress::active)
				.sum::<usize>();
			lines.push(ascii_compat(
				t!("progress-more-mirrors", "mirrors" => hidden, "connections" => active),
				glyphs,
			));
		}
	}

	let rendered = BoxFrame::new(title, lines, width, glyphs).render();
	if !colorize {
		return rendered;
	}
	let last = rendered.len().saturating_sub(1);
	rendered
		.into_iter()
		.enumerate()
		.map(|(index, line)| {
			if index == 0 || index == last {
				theme_color::color_str_with_target(Theme::Secondary, line, Target::Stderr)
			} else {
				line
			}
		})
		.collect()
}

fn plain_progress_env() -> (bool, GlyphSet, usize) {
	let is_tty = stderr().is_terminal();
	let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
		.iter()
		.find_map(|key| env::var(key).ok().filter(|value| !value.is_empty()));
	let width = is_tty.then(rust_apt::util::terminal_width);
	let ctx = progress_plain_context(is_tty, env::var("TERM").ok(), locale, width);
	(
		ctx.output == OutputMode::PlainInteractive,
		ctx.glyphs,
		ctx.width,
	)
}

pub(crate) struct PlainProgress {
	interactive: bool,
	glyphs: GlyphSet,
	width: usize,
	frame_lines: usize,
	rendered: bool,
}

impl PlainProgress {
	fn new() -> Self {
		let (interactive, glyphs, width) = plain_progress_env();
		Self {
			interactive,
			glyphs,
			width,
			frame_lines: 0,
			rendered: false,
		}
	}

	fn frame(&self, state: &ProgressState) -> Vec<String> {
		plain_frame_colored(state, self.width, self.glyphs, true)
	}

	fn clear_frame(&mut self) -> Result<()> {
		if self.interactive && self.rendered {
			if self.frame_lines > 0 {
				write!(stderr(), "\x1b[{}A\r\x1b[J", self.frame_lines)?;
				stderr().flush()?;
			}
			self.rendered = false;
			self.frame_lines = 0;
		}
		Ok(())
	}

	fn clear_line(&mut self) -> Result<()> { self.clear_frame() }

	fn print(&mut self, state: &ProgressState, msg: &str) {
		if state.hidden() {
			return;
		}

		let _ = self.clear_frame();
		for line in crate::render::text::fit_lines(msg, self.width) {
			eprintln!("{line}");
		}
	}

	fn render(&mut self, state: &ProgressState) -> Result<()> {
		if !self.interactive || state.hidden() {
			return Ok(());
		}

		if self.rendered && self.frame_lines > 0 {
			write!(stderr(), "\x1b[{}A\r\x1b[J", self.frame_lines)?;
		}
		let frame = self.frame(state);
		for line in &frame {
			writeln!(stderr(), "{line}")?;
		}
		stderr().flush()?;
		self.frame_lines = frame.len();
		self.rendered = true;
		Ok(())
	}
}

enum ProgressKind<'a> {
	Tui(TuiProgressRenderer<'a>),
	Plain(PlainProgress),
}

pub(crate) struct Progress<'a> {
	state: ProgressState,
	kind: ProgressKind<'a>,
}

impl<'a> Progress<'a> {
	fn new(config: &'a Config, view: ProgressView) -> Result<Self> {
		let mut state = ProgressState::new(view);
		state.unit = UnitStr::new(1, config.unit_format().base());
		let kind = if use_enhanced_ui(config) {
			match TuiProgressRenderer::new(config, view.viewport_lines()) {
				Ok(renderer) => ProgressKind::Tui(renderer),
				Err(error) => {
					crate::debug!("Enhanced progress unavailable; using plain output: {error:#}");
					ProgressKind::Plain(PlainProgress::new())
				},
			}
		} else {
			ProgressKind::Plain(PlainProgress::new())
		};

		Ok(Self { state, kind })
	}

	pub fn update(config: &'a Config) -> Result<Self> { Self::new(config, ProgressView::Update) }

	pub fn download(config: &'a Config, mirrors: usize) -> Result<Self> {
		Self::new(config, ProgressView::Download { mirrors })
	}

	pub fn install(config: &'a Config) -> Result<Self> { Self::new(config, ProgressView::Install) }

	pub fn mirror_score(config: &'a Config) -> Result<Self> {
		Self::new(config, ProgressView::MirrorScore)
	}

	pub fn set_step(&mut self, step: ProgressStep) { self.state.set_step(step); }

	pub(crate) fn glyphs(&self) -> GlyphSet {
		match &self.kind {
			ProgressKind::Tui(_) => GlyphSet::Unicode,
			ProgressKind::Plain(inner) => inner.glyphs,
		}
	}

	pub(crate) fn is_plain(&self) -> bool { matches!(self.kind, ProgressKind::Plain(_)) }

	pub fn set_length(&mut self, len: u64) { self.state.set_length(len) }

	pub fn inc_length(&mut self, delta: u64) { self.state.inc_length(delta) }

	pub fn inc(&mut self, delta: u64) { self.state.inc(delta) }

	pub fn inc_cached(&mut self, delta: u64) { self.state.inc_cached(delta) }

	pub fn dec(&mut self, delta: u64) { self.state.dec(delta) }

	pub fn set_position(&mut self, pos: u64) { self.state.set_position(pos) }

	pub fn finish(&mut self) { self.state.finish() }

	pub fn unit_str(&self, size: u64) -> String { self.state.unit_str(size) }

	pub fn set_message(&mut self, message: ProgressMessage) { self.state.set_message(message) }

	pub fn set_item(&mut self, item: String) { self.state.set_item(item) }

	pub fn set_items(&mut self, current: usize, total: usize) {
		self.state.set_items(current, total)
	}

	pub fn set_mirrors(&mut self, mirrors: Vec<MirrorProgress>) { self.state.set_mirrors(mirrors) }

	pub fn revision(&self) -> u64 { self.state.revision() }

	pub fn elapsed(&self) -> u64 { self.state.elapsed() }

	/// Take a clock-only rate sample so stalls are reflected in the ETA even
	/// when no bytes arrive.
	pub fn sample(&mut self) { self.state.sample_now(); }

	pub fn hidden(&self) -> bool { self.state.hidden() }

	pub fn hide(&mut self) -> Result<()> {
		if self.state.hidden() {
			return Ok(());
		}

		match &mut self.kind {
			ProgressKind::Tui(renderer) => renderer.hide()?,
			ProgressKind::Plain(inner) => inner.clear_line()?,
		}

		self.state.set_hidden(true);
		Ok(())
	}

	pub fn unhide(&mut self) -> Result<()> {
		if !self.state.hidden() {
			return Ok(());
		}

		if let ProgressKind::Tui(renderer) = &mut self.kind {
			renderer.resume()?;
		}

		self.state.set_hidden(false);
		Ok(())
	}

	pub fn suspend(&mut self) -> Result<()> {
		if self.state.hidden() {
			return Ok(());
		}

		match &mut self.kind {
			ProgressKind::Tui(renderer) => renderer.suspend()?,
			ProgressKind::Plain(inner) => inner.clear_line()?,
		}

		self.state.set_hidden(true);
		Ok(())
	}

	pub fn resume(&mut self) -> Result<()> {
		if !self.state.hidden() {
			return Ok(());
		}

		if let ProgressKind::Tui(renderer) = &mut self.kind {
			renderer.resume()?;
		}

		self.state.set_hidden(false);
		self.render()
	}

	fn switch_to_plain(&mut self, error: &anyhow::Error) {
		crate::debug!("Enhanced progress failed; using plain output: {error:#}");
		let previous = std::mem::replace(&mut self.kind, ProgressKind::Plain(PlainProgress::new()));
		if let ProgressKind::Tui(mut renderer) = previous {
			let _ = renderer.suspend();
		}
	}

	pub fn print(&mut self, msg: &str) -> Result<()> {
		let error = match &mut self.kind {
			ProgressKind::Tui(renderer) => renderer.print(&self.state, msg).err(),
			ProgressKind::Plain(inner) => {
				inner.print(&self.state, msg);
				return Ok(());
			},
		};

		if let Some(error) = error {
			self.switch_to_plain(&error);
			let ProgressKind::Plain(inner) = &mut self.kind else {
				unreachable!();
			};
			inner.print(&self.state, msg);
		}
		Ok(())
	}

	pub fn render(&mut self) -> Result<()> {
		let error = match &mut self.kind {
			ProgressKind::Tui(renderer) => renderer.render(&self.state).err(),
			ProgressKind::Plain(inner) => return inner.render(&self.state),
		};

		if let Some(error) = error {
			self.switch_to_plain(&error);
			let ProgressKind::Plain(inner) = &mut self.kind else {
				unreachable!();
			};
			return inner.render(&self.state);
		}
		Ok(())
	}

	pub fn clean_up(&mut self) -> Result<()> {
		match &mut self.kind {
			ProgressKind::Tui(renderer) => renderer.suspend(),
			ProgressKind::Plain(inner) => inner.clear_line(),
		}
	}

	pub fn finished_string(&self) -> String { self.state.finished_string() }
}

#[cfg(test)]
mod preview;

#[cfg(test)]
mod tests {
	use std::time::{Duration, SystemTime};

	use ratatui::buffer::Buffer;
	use ratatui::layout::Rect;
	use unicode_width::UnicodeWidthStr;

	use super::{
		MAX_VISIBLE_MIRRORS, MirrorProgress, MirrorState, ProgressMessage, ProgressState,
		ProgressStep, ProgressView, plain_frame, progress_title,
	};
	use crate::config::Config;
	use crate::render::capability::GlyphSet;
	use crate::render::steps::StepIcon;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;
	use crate::t;
	use crate::tui::progress::render_progress_view;

	const MIB: u64 = 1024 * 1024;

	fn lines(buf: &Buffer) -> Vec<String> {
		(0..buf.area.height)
			.map(|y| {
				let mut line = String::new();
				let mut skip_cells = 0usize;
				for x in 0..buf.area.width {
					if skip_cells > 0 {
						skip_cells -= 1;
						continue;
					}
					let symbol = buf.cell((x, y)).unwrap().symbol();
					line.push_str(symbol);
					let width = UnicodeWidthStr::width(symbol);
					if width > 1 {
						skip_cells = width - 1;
					}
				}
				line.trim_end().to_string()
			})
			.collect()
	}

	fn frozen_state(
		view: ProgressView,
		length: u64,
		position: u64,
		elapsed_secs: f64,
	) -> ProgressState {
		let mut state = ProgressState::new(view);
		state.set_length(length);
		state.set_position(position);
		state.frozen_elapsed = Some(Duration::from_secs_f64(elapsed_secs));
		state
	}

	fn mirror(name: &str, active: usize, rate_mib: Option<u64>, seen: bool) -> MirrorProgress {
		MirrorProgress::new(
			name.into(),
			active,
			3,
			rate_mib.map(|rate| rate * MIB),
			seen,
		)
	}

	fn standard_mirrors() -> Vec<MirrorProgress> {
		vec![
			mirror("deb.debian.org", 3, Some(12), true),
			mirror("deb.volian.org", 2, Some(7), true),
			mirror("mirror.example", 0, None, false),
			mirror("fallback.example", 0, None, true),
		]
	}

	fn download_state(
		configured: usize,
		mirrors: Vec<MirrorProgress>,
		length: u64,
		position: u64,
		elapsed_secs: f64,
	) -> ProgressState {
		let mut state = frozen_state(
			ProgressView::Download {
				mirrors: configured,
			},
			length,
			position,
			elapsed_secs,
		);
		state.set_step(ProgressStep::new(StepIcon::Download, 4, 6));
		state.set_items(43, 80);
		state.set_message(ProgressMessage::new(
			"Last completed: ",
			vec!["libssl3t64_3.5.1-1_amd64.deb".into()],
		));
		state.set_mirrors(mirrors);
		state
	}

	fn render_tui(state: &ProgressState, width: u16) -> Vec<String> {
		let area = Rect::new(0, 0, width, state.view().viewport_lines());
		let mut buf = Buffer::empty(area);
		render_progress_view(&mut buf, area, &Config::default(), state);
		lines(&buf)
	}

	fn tui_snapshot(name: &str, state: &ProgressState, width: u16) {
		let rendered = render_tui(state, width);
		let text = format!("{}\n", rendered.join("\n"));
		assert!(!text.contains('\x1b'));
		assert_snapshot(name, &text);
	}

	fn plain_snapshot(name: &str, state: &ProgressState, width: usize, glyphs: GlyphSet) {
		let rendered = plain_frame(state, width, glyphs);
		assert!(rendered.iter().all(|line| display_width(line) == width));
		let text = format!("{}\n", rendered.join("\n"));
		assert!(!text.contains('\x1b'));
		assert_snapshot(name, &text);
	}

	#[test]
	fn download_view_has_no_unused_rows() {
		let state = download_state(4, standard_mirrors(), 33 * MIB, 19 * MIB, 3.0);
		let rendered = render_tui(&state, 80);

		assert_eq!(rendered.len(), usize::from(state.view().viewport_lines()));
		assert_eq!(rendered.len(), 11);
		assert!(rendered[0].contains("⬇️ (4 / 6) : Downloading Packages"));
		assert!(rendered[1].contains("libssl3t64_3.5.1-1_amd64.deb"));
		assert!(rendered[2].contains("[█"));
		assert!(rendered[2].contains("57%"));
		assert!(rendered[2].contains("19.9 MB/34.6 MB"));
		assert!(rendered[3].contains(&format!("{}:", t!("progress-packages"))));
		assert!(rendered[3].contains("43/80"));
		assert!(rendered[3].contains(&format!("{}:", t!("progress-speed"))));
		assert!(rendered[4].contains(&format!("{}:", t!("progress-remaining"))));
		assert!(rendered[4].contains(&format!("{}:", t!("progress-elapsed"))));
		assert!(rendered[5].contains(&t!("progress-mirrors")));
		assert!(rendered[5].contains(&t!("progress-connections")));
		assert!(rendered[5].contains(&t!("progress-average")));
		assert!(rendered[5].contains(&t!("progress-state")));
		assert!(rendered[6].contains("deb.debian.org"));
		assert!(rendered[7].contains("deb.volian.org"));
		assert!(rendered[8].contains("mirror.example"));
		assert!(rendered[9].contains(&t!(
			"progress-more-mirrors",
			"mirrors" => 1,
			"connections" => 5
		)));
		assert!(rendered[10].starts_with('╰'));
		tui_snapshot("progress/tui_download_overflow_80.txt", &state, 80);
	}

	#[test]
	fn download_height_follows_known_mirror_count() {
		assert_eq!(ProgressView::Download { mirrors: 0 }.viewport_lines(), 6);
		assert_eq!(ProgressView::Download { mirrors: 1 }.viewport_lines(), 8);
		assert_eq!(ProgressView::Download { mirrors: 3 }.viewport_lines(), 10);
		assert_eq!(ProgressView::Download { mirrors: 8 }.viewport_lines(), 11);
		assert_eq!(ProgressView::Update.viewport_lines(), 6);
		assert_eq!(ProgressView::Install.viewport_lines(), 5);
		assert_eq!(ProgressView::MirrorScore.viewport_lines(), 5);
		assert_eq!(MAX_VISIBLE_MIRRORS, 3);
	}

	#[test]
	fn mirror_state_comes_from_real_activity() {
		assert_eq!(
			MirrorProgress::new("new".into(), 0, 3, None, false).state(),
			MirrorState::Starting
		);
		assert_eq!(
			MirrorProgress::new("active".into(), 1, 3, Some(5), true).state(),
			MirrorState::Downloading
		);
		assert_eq!(
			MirrorProgress::new("done".into(), 0, 3, Some(5), true).state(),
			MirrorState::Idle
		);
	}

	#[test]
	fn cached_bytes_advance_progress_without_inflating_speed() {
		let mut state = ProgressState::new(ProgressView::Download { mirrors: 1 });
		state.inc_cached(1024);

		assert_eq!(state.position, 1024);
		assert_eq!(state.transferred, 0);
		assert_eq!(state.rate(), 0);

		state.inc(512);
		assert_eq!(state.position, 1536);
		assert_eq!(state.transferred, 512);
	}

	#[test]
	fn revision_only_changes_on_real_state_changes() {
		let mut state = ProgressState::new(ProgressView::Update);
		let initial = state.revision();
		state.set_step(state.step());
		assert_eq!(state.revision(), initial);

		state.set_items(1, 2);
		let after_items = state.revision();
		assert!(after_items > initial);
		state.set_items(1, 2);
		assert_eq!(state.revision(), after_items);

		state.set_length(100);
		let after_length = state.revision();
		state.set_length(100);
		assert_eq!(state.revision(), after_length);
		assert_eq!(state.unit_str(2 * MIB), "2.1 MB");
	}

	#[test]
	fn step_title_formats_unicode_and_ascii() {
		let mut state = ProgressState::new(ProgressView::Install);
		state.set_step(ProgressStep::new(StepIcon::Install, 5, 6));
		assert_eq!(
			progress_title(&state, GlyphSet::Unicode),
			"🔧 (5 / 6) : Installing Packages"
		);
		assert_eq!(
			progress_title(&state, GlyphSet::Ascii),
			"[5/6] Installing Packages"
		);
	}

	#[test]
	fn narrow_download_view_keeps_the_mirror_state_legible() {
		let state = download_state(
			1,
			vec![mirror("deb.debian.org", 2, Some(1), true)],
			0,
			0,
			2.0,
		);
		let rendered = render_tui(&state, 60);

		assert_eq!(rendered.len(), 8);
		assert!(rendered[5].contains(&t!("progress-active")));
		assert!(rendered[5].contains(&t!("progress-state")));
		assert!(rendered[6].contains("deb.debian.org"));
		assert!(rendered[6].contains("2/3"));
		assert!(rendered[6].contains(&t!("progress-downloading")));
	}

	#[test]
	fn wide_terminal_keeps_the_progress_view_left_aligned_and_eighty_columns_wide() {
		let state = download_state(
			1,
			vec![mirror("deb.debian.org", 2, Some(1), true)],
			0,
			0,
			2.0,
		);
		let area = Rect::new(0, 0, 140, state.view().viewport_lines());
		let mut buf = Buffer::empty(area);
		render_progress_view(&mut buf, area, &Config::default(), &state);

		assert_eq!(buf.cell((0, 0)).unwrap().symbol(), "╭");
		assert_eq!(buf.cell((79, 0)).unwrap().symbol(), "╮");
		assert_eq!(buf.cell((80, 0)).unwrap().symbol(), " ");
	}

	#[test]
	fn install_view_shows_current_package_and_status() {
		let mut state = frozen_state(ProgressView::Install, 100, 40, 7.5);
		state.set_step(ProgressStep::new(StepIcon::Install, 5, 6));
		state.set_item("hello".into());
		state.set_message(ProgressMessage::new(
			"Status: ",
			vec!["Configuring hello".into()],
		));
		let rendered = render_tui(&state, 80);

		assert_eq!(rendered.len(), 5);
		assert!(rendered[0].contains("🔧 (5 / 6) : Installing Packages"));
		assert!(rendered[1].contains("Configuring hello"));
		assert!(rendered[2].contains("[█"));
		assert!(rendered[2].contains("40%"));
		assert!(rendered[2].contains("40/100"));
		assert!(rendered[3].contains(&format!("{}:", t!("progress-package"))));
		assert!(rendered[3].contains("hello"));
		assert!(rendered[3].contains(&format!("{}:", t!("progress-elapsed"))));
		assert!(rendered[4].starts_with('╰'));
	}

	#[test]
	fn tui_progress_snapshots_zero_full_unknown_rate_zero() {
		let mut zero = frozen_state(ProgressView::Update, 2 * MIB, 0, 2.0);
		zero.set_step(ProgressStep::new(StepIcon::Update, 1, 6));
		assert!(render_tui(&zero, 80)[2].contains("0%"));
		tui_snapshot("progress/tui_update_zero.txt", &zero, 80);

		let mut full = frozen_state(ProgressView::Update, 2 * MIB, 2 * MIB, 2.0);
		full.set_step(ProgressStep::new(StepIcon::Update, 1, 6));
		full.set_message(ProgressMessage::new(
			"Updated: ",
			vec!["http://deb.debian.org/debian stable InRelease".into()],
		));
		assert!(render_tui(&full, 80)[2].contains("100%"));
		tui_snapshot("progress/tui_update_full.txt", &full, 80);

		let mut unknown = frozen_state(ProgressView::Download { mirrors: 0 }, 0, 0, 2.0);
		unknown.set_step(ProgressStep::new(StepIcon::Download, 4, 6));
		assert!(render_tui(&unknown, 80)[2].contains("0%"));
		tui_snapshot("progress/tui_unknown_total.txt", &unknown, 80);

		let mut rate_zero = frozen_state(ProgressView::Download { mirrors: 0 }, 2 * MIB, MIB, 2.0);
		rate_zero.set_step(ProgressStep::new(StepIcon::Download, 4, 6));
		rate_zero.transferred = 0;
		let rendered = render_tui(&rate_zero, 80);
		assert!(rendered[2].contains("50%"));
		assert!(rendered[3].contains("0 B/s"));
		tui_snapshot("progress/tui_rate_zero.txt", &rate_zero, 80);
	}

	#[test]
	fn tui_progress_snapshots_mirrors_narrow_and_wide() {
		let overflow = download_state(4, standard_mirrors(), 33 * MIB, 19 * MIB, 3.0);
		let wide = render_tui(&overflow, 120);
		assert_eq!(wide.len(), 11);
		assert_eq!(display_width(&wide[0]), 80);
		tui_snapshot("progress/tui_download_wide_120.txt", &overflow, 120);

		let narrow = download_state(
			1,
			vec![mirror(
				"very-long-mirror-domain.example.org",
				2,
				Some(3),
				true,
			)],
			2 * MIB,
			MIB,
			2.0,
		);
		let narrow_lines = render_tui(&narrow, 40);
		assert_eq!(narrow_lines.len(), 8);
		assert!(narrow_lines.iter().all(|line| display_width(line) <= 40));
		assert!(narrow_lines[7].starts_with('╰'));
		assert!(narrow_lines[6].contains("..."));
		tui_snapshot("progress/tui_download_narrow_40.txt", &narrow, 40);

		let mut install = frozen_state(ProgressView::Install, 100, 43, 7.0);
		install.set_step(ProgressStep::new(StepIcon::Install, 5, 6));
		install.set_item("dot-progress-very-long-package-name:amd64".into());
		install.set_message(ProgressMessage::new(
			"Status: ",
			vec!["Configuring dot-progress-very-long-package-name:amd64".into()],
		));
		let install_lines = render_tui(&install, 40);
		assert_eq!(install_lines.len(), 5);
		assert!(install_lines.iter().all(|line| display_width(line) <= 40));
		assert!(install_lines[4].starts_with('╰'));
		tui_snapshot("progress/tui_install_long_40.txt", &install, 40);
	}

	#[test]
	fn progress_views_fit_required_widths_and_keep_all_content() {
		for width in [40, 60, 120, 200] {
			let state = download_state(2, standard_mirrors(), 33 * MIB, 19 * MIB, 3.0);
			let plain = plain_frame(&state, width, GlyphSet::Unicode);
			assert!(plain.iter().all(|line| display_width(line) <= width));
			let joined = plain.join("\n");
			for expected in ["Downloading Packages", "Packages:", "Elapsed:", "57%"] {
				assert!(joined.contains(expected), "missing {expected} at width {width}");
			}

			let tui = render_tui(&state, width as u16);
			let tui_limit = width.min(80);
			assert!(
				tui.iter().all(|line| display_width(line) <= tui_limit),
				"tui overflow at width {width}"
			);
			let joined = tui.join("\n");
			for expected in ["Downloading Packages", "Packages:", "Remaining:", "Elapsed:", "57%"] {
				assert!(joined.contains(expected), "missing tui {expected} at width {width}");
			}
		}
	}

	#[test]
	fn plain_progress_frames_snapshot_all_states_and_widths() {
		let mut zero = frozen_state(ProgressView::Update, 2 * MIB, 0, 2.0);
		zero.set_step(ProgressStep::new(StepIcon::Update, 1, 6));
		let zero_lines = plain_frame(&zero, 80, GlyphSet::Unicode);
		assert!(zero_lines[0].contains("🔄 (1 / 6) : Updating Package Lists"));
		assert!(
			zero_lines
				.iter()
				.any(|line| line.contains("0%") && line.contains("(0 B/s)"))
		);
		plain_snapshot(
			"progress/plain_update_zero.txt",
			&zero,
			80,
			GlyphSet::Unicode,
		);

		let mut full = frozen_state(ProgressView::Update, 2 * MIB, 2 * MIB, 2.0);
		full.set_step(ProgressStep::new(StepIcon::Update, 1, 6));
		full.set_message(ProgressMessage::new(
			"Updated: ",
			vec!["http://deb.debian.org/debian stable InRelease".into()],
		));
		let full_lines = plain_frame(&full, 120, GlyphSet::Unicode);
		assert!(
			full_lines
				.iter()
				.any(|line| line.contains("100%") && line.contains("2.1 MB"))
		);
		plain_snapshot(
			"progress/plain_update_100_120.txt",
			&full,
			120,
			GlyphSet::Unicode,
		);

		let mut unknown = frozen_state(ProgressView::Download { mirrors: 0 }, 0, 0, 2.0);
		unknown.set_step(ProgressStep::new(StepIcon::Download, 4, 6));
		let unknown_lines = plain_frame(&unknown, 80, GlyphSet::Unicode);
		assert!(
			unknown_lines
				.iter()
				.any(|line| line.contains("0%") && line.contains("0 B/0 B"))
		);
		plain_snapshot(
			"progress/plain_unknown_total.txt",
			&unknown,
			80,
			GlyphSet::Unicode,
		);

		let mut rate_zero = frozen_state(ProgressView::Download { mirrors: 0 }, 2 * MIB, MIB, 2.0);
		rate_zero.set_step(ProgressStep::new(StepIcon::Download, 4, 6));
		rate_zero.transferred = 0;
		let rate_zero_lines = plain_frame(&rate_zero, 80, GlyphSet::Unicode);
		assert!(
			rate_zero_lines
				.iter()
				.any(|line| line.contains("50%") && line.contains("(0 B/s)"))
		);
		plain_snapshot(
			"progress/plain_rate_zero.txt",
			&rate_zero,
			80,
			GlyphSet::Unicode,
		);
	}

	#[test]
	fn plain_progress_frames_snapshot_mirrors_and_long_package() {
		let three = download_state(
			3,
			standard_mirrors().into_iter().take(3).collect(),
			32 * MIB,
			16 * MIB,
			3.0,
		);
		let three_lines = plain_frame(&three, 80, GlyphSet::Unicode);
		assert!(
			three_lines
				.iter()
				.any(|line| line.contains("50%") && line.contains("(5.6 MB/s)"))
		);
		assert!(
			three_lines
				.iter()
				.any(|line| line.contains("Packages:") && line.contains("43/80"))
		);
		assert!(
			three_lines
				.iter()
				.any(|line| line.contains("deb.debian.org"))
		);
		plain_snapshot(
			"progress/plain_download_50.txt",
			&three,
			80,
			GlyphSet::Unicode,
		);

		let overflow = download_state(8, standard_mirrors(), 33 * MIB, 19 * MIB, 3.0);
		let overflow_lines = plain_frame(&overflow, 120, GlyphSet::Unicode);
		assert!(
			overflow_lines.iter().any(
				|line| line.contains("5 more mirrors") && line.contains("5 active connections")
			)
		);
		plain_snapshot(
			"progress/plain_download_overflow_120.txt",
			&overflow,
			120,
			GlyphSet::Unicode,
		);

		let ascii_lines = plain_frame(&overflow, 40, GlyphSet::Ascii);
		assert!(ascii_lines.iter().all(|line| line.is_ascii()));
		assert!(ascii_lines.iter().all(|line| display_width(line) == 40));
		assert!(ascii_lines[0].starts_with('+'));
		plain_snapshot(
			"progress/plain_ascii_40.txt",
			&overflow,
			40,
			GlyphSet::Ascii,
		);

		let mut install = frozen_state(ProgressView::Install, 100, 43, 7.0);
		install.set_step(ProgressStep::new(StepIcon::Install, 5, 6));
		let long_pkg = "dot-progress-very-long-package-name-that-keeps-going-and-going-and-going-and-going-and-going:amd64";
		install.set_item(long_pkg.into());
		install.set_message(ProgressMessage::new(
			"Status: ",
			vec![format!("Configuring {long_pkg}")],
		));
		let install_lines = plain_frame(&install, 80, GlyphSet::Unicode);
		assert!(
			install_lines
				.iter()
				.any(|line| line.contains("43%") && line.contains("43/100"))
		);
		assert!(
			install_lines
				.iter()
				.any(|line| line.contains("Package:") && line.contains("..."))
		);
		plain_snapshot(
			"progress/plain_install_long.txt",
			&install,
			80,
			GlyphSet::Unicode,
		);
	}

	#[test]
	fn finished_string_uses_decimal_units_and_semicolon() {
		let state = frozen_state(ProgressView::Update, 2048, 2048, 2.0);
		assert_eq!(state.finished_string(), "Fetched 2.0 kB in 2s (1.0 kB/s) ;");
	}

	fn advance(state: &mut ProgressState, elapsed_secs: f64, bytes: u64, length: u64) {
		state.set_length(length);
		state.frozen_elapsed = Some(Duration::from_secs_f64(elapsed_secs));
		state.inc(bytes);
	}

	#[test]
	fn rate_and_eta_follow_the_recent_window_instead_of_the_lifetime_average() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 0.0);
		// Fast burst: 10 MB in the first second.
		advance(&mut state, 1.0, 10_000_000, 20_000_000);
		// Long stall, then a slow trickle: 100 kB over the next 0.5 s.
		advance(&mut state, 10.5, 100_000, 20_000_000);
		advance(&mut state, 11.0, 100_000, 20_000_000);

		// Lifetime average would be ~927 kB/s; the recent window is ~40 kB/s.
		let rate = state.rate();
		assert!(rate > 0 && rate < 100_000, "unexpected window rate: {rate}");
		let eta = state.eta().unwrap();
		let remaining = 20_000_000 - 10_200_000;
		assert_eq!(eta, (remaining as f64 / rate as f64).ceil() as u64);
		// The estimate must not regress to the optimistic burst figure.
		assert!(eta > remaining / 1_000_000, "eta too optimistic: {eta}");
	}

	#[test]
	fn rapid_progress_updates_do_not_resample_the_rate_estimator() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 0.0);
		state.set_length(1_000_000);
		state.frozen_elapsed = Some(Duration::from_secs_f64(1.0));
		for _ in 0..50 {
			state.inc(1_000);
		}
		assert_eq!(state.rate_samples.len(), 1);
		// With only one sample the estimator falls back to the lifetime
		// average.
		assert_eq!(state.rate(), 50_000);
		assert_eq!(state.eta(), Some(19));

		// A rollback invalidates the samples so the next estimate starts fresh.
		state.dec(10_000);
		assert!(state.rate_samples.is_empty());
	}

	#[test]
	fn eta_stays_stable_when_progress_continues_at_a_steady_rate() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 0.0);
		let mut eta = Vec::new();
		for step in 1..=10 {
			advance(&mut state, step as f64 * 0.5, 1_000_000, 20_000_000);
			if let Some(value) = state.eta() {
				eta.push(value);
			}
		}
		// Steady 2 MB/s with 20 MB total: ETA decreases monotonically.
		assert!(eta.windows(2).all(|pair| pair[1] <= pair[0]));
		assert!(eta.last().is_some_and(|eta| *eta <= 7));
	}

	#[test]
	fn eta_countdown_keeps_ticking_during_a_stall_on_the_wall_clock() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 0.0);
		state.set_length(10_000_000);
		state.frozen_elapsed = Some(Duration::from_secs_f64(1.0));
		state.inc(1_000_000);
		let before = state.eta().unwrap();
		assert_eq!(before, 9);

		// Four seconds pass with no bytes: renderer ticks still sample the
		// clock, so the window rate drops to zero and the deadline is kept.
		state.frozen_elapsed = Some(Duration::from_secs_f64(5.0));
		state.sample_now();
		let during = state.eta().unwrap();
		assert!(during > 0 && during < before);
		assert_eq!(before - during, 4, "countdown must follow wall-clock time");

		// Once bytes resume the estimate is recomputed from the recent rate.
		state.frozen_elapsed = Some(Duration::from_secs_f64(6.0));
		state.inc(1_000_000);
		assert_ne!(state.eta().unwrap(), during);
	}

	#[test]
	fn clock_ticks_record_rate_samples_without_new_bytes() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 1.0);
		state.set_length(1_000_000);
		state.inc(500_000);
		assert_eq!(state.rate_samples.len(), 1);
		state.frozen_elapsed = Some(Duration::from_secs_f64(1.2));
		state.sample_now();
		assert_eq!(state.rate_samples.len(), 2);
		assert_eq!(state.rate_samples.back().unwrap().1, 500_000);
		assert_eq!(state.rate(), 0);
	}

	#[test]
	fn window_rate_interpolates_the_window_edge_across_a_gap() {
		let mut state = frozen_state(ProgressView::Download { mirrors: 1 }, 0, 0, 0.0);
		state.set_length(20_000_000);
		// Burst, then a long stall sample, then 500 kB in the last 0.5 s.
		advance(&mut state, 1.0, 10_000_000, 20_000_000);
		state.frozen_elapsed = Some(Duration::from_secs_f64(10.5));
		state.sample_now();
		advance(&mut state, 11.0, 500_000, 20_000_000);
		// Nothing moved between 1.0 and 10.5, so the trailing 5 s window has
		// 500 kB / 5 s = 100 kB/s; a whole-gap average would be 50 kB/s.
		assert_eq!(state.rate(), 100_000);
	}

	#[test]
	fn elapsed_never_rewinds_when_the_wall_clock_is_adjusted() {
		let mut state = ProgressState::new(ProgressView::Install);
		assert!(state.elapsed() <= 1);
		// Simulate a clock correction moving the wall clock backwards. The
		// display must not jump a full hour forward (only the sub-second
		// monotonic floor may round up to one second).
		state.started = SystemTime::now() + Duration::from_secs(3600);
		assert!(state.elapsed() <= 1, "wall-clock rewind changed elapsed");
	}

	#[test]
	fn plain_progress_uses_solid_blocks_and_theme_colors_when_enabled() {
		use crate::config::Switch;
		use crate::config::color::{Color, ThemePalette, setup_color};
		let state = frozen_state(ProgressView::Install, 100, 50, 1.0);
		setup_color(Color::new(Switch::Always, ThemePalette::default()));
		let lines = super::plain_frame_colored(&state, 60, GlyphSet::Unicode, true);
		setup_color(Color::default());
		let joined = lines.join("\n");
		assert!(joined.contains('█'));
		assert!(joined.contains('░'));
		assert!(joined.contains("\x1b["));
		assert!(!joined.contains("[#"));
		let ascii = super::plain_frame(&state, 60, GlyphSet::Ascii).join("\n");
		assert!(ascii.contains("[##"));
		assert!(!ascii.contains('█'));
	}
}
