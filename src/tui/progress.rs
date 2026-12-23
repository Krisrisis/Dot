//! Inline TUI progress view built on Ratatui.

use anyhow::Result;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph, Widget, Wrap};
use rust_apt::util::time_str;

use crate::config::color::ansi_to_text;
use crate::config::{Config, Theme};
use crate::progress::{
	MAX_VISIBLE_MIRRORS, MirrorProgress, MirrorState, ProgressMessage, ProgressState, ProgressStep,
	ProgressView, progress_title,
};
use crate::render::capability::GlyphSet;
use crate::render::progress::{BAR_WIDTH, bar_cells, progress_percent};
use crate::render::text::{Align, display_width, fit_to_width, truncate_with_ellipsis};
use crate::t;
use crate::terminal::InlineTerminalGuard;

const WIDE_LAYOUT: usize = 72;
const MAX_VIEW_WIDTH: u16 = 80;

pub(crate) struct TuiProgressRenderer<'a> {
	terminal: InlineTerminalGuard,
	config: &'a Config,
	title_key: Option<(ProgressView, ProgressStep)>,
	title: String,
}

impl<'a> TuiProgressRenderer<'a> {
	pub(crate) fn new(config: &'a Config, lines: u16) -> Result<Self> {
		Ok(Self {
			terminal: InlineTerminalGuard::new(lines)?,
			config,
			title_key: None,
			title: String::new(),
		})
	}

	pub(crate) fn hide(&mut self) -> Result<()> { self.terminal.hide() }

	pub(crate) fn suspend(&mut self) -> Result<()> { self.terminal.suspend() }

	pub(crate) fn resume(&mut self) -> Result<()> { self.terminal.resume() }

	pub(crate) fn print(&mut self, state: &ProgressState, msg: &str) -> Result<()> {
		if state.hidden() {
			return Ok(());
		}

		let terminal = self.terminal.terminal_mut();
		terminal.autoresize()?;
		let text = ansi_to_text(msg);
		let width = terminal.get_frame().area().width;
		let lines = message_height(&text, width);
		let paragraph = Paragraph::new(text)
			.left_aligned()
			.wrap(Wrap::default())
			.style(super::style::style(self.config, Theme::Regular));

		terminal.insert_before(lines, move |buf| {
			paragraph.render(buf.area, buf);
		})?;
		self.render(state)
	}

	pub(crate) fn render(&mut self, state: &ProgressState) -> Result<()> {
		if state.hidden() {
			return Ok(());
		}

		let key = (state.view(), state.step());
		if self.title_key != Some(key) {
			self.title = progress_title(state, GlyphSet::Unicode);
			self.title_key = Some(key);
		}
		let title = self.title.clone();
		let config = self.config;
		self.terminal.terminal_mut().draw(|frame| {
			let area = frame.area();
			render_progress_view_titled(frame.buffer_mut(), area, config, state, &title)
		})?;

		Ok(())
	}
}

fn style(config: &Config, theme: Theme) -> Style { super::style::reset(config, theme) }

fn message_height(text: &Text, width: u16) -> u16 {
	let width = usize::from(width).max(1);
	text.lines
		.iter()
		.map(|line| line.width().div_ceil(width).max(1))
		.sum::<usize>()
		.min(usize::from(u16::MAX)) as u16
}

fn progress_line(msg: &ProgressMessage, config: &Config) -> Line<'static> {
	let mut line = Line::default();
	line.push_span(Span::from(msg.header().to_string()).style(style(config, msg.theme_value())));

	for segment in msg.segments() {
		line.push_span(Span::from(segment.to_string()).style(style(config, Theme::Regular)));
	}

	line
}

/// Test/preview entry point: renders the same view as the live renderer after
/// computing the step title.
#[cfg(test)]
pub(crate) fn render_progress_view(
	buf: &mut Buffer,
	area: Rect,
	config: &Config,
	state: &ProgressState,
) {
	let title = progress_title(state, GlyphSet::Unicode);
	render_progress_view_titled(buf, area, config, state, &title);
}

fn render_progress_view_titled(
	buf: &mut Buffer,
	mut area: Rect,
	config: &Config,
	state: &ProgressState,
	title: &str,
) {
	if area.width < 6 || area.height < 2 {
		return;
	}
	area.width = area.width.min(MAX_VIEW_WIDTH);
	let title = truncate_with_ellipsis(title, usize::from(area.width.saturating_sub(4)));
	let block = Block::bordered()
		.border_type(BorderType::Rounded)
		.padding(Padding::horizontal(1))
		.style(style(config, Theme::Primary))
		.title(Line::styled(format!("  {title}  "), style(config, Theme::Highlight)).centered())
		.title_alignment(Alignment::Center);
	let inner = block.inner(area);
	block.render(area, buf);
	if inner.is_empty() {
		return;
	}

	let lines = build_progress_lines(config, state, usize::from(inner.width));
	Paragraph::new(Text::from(lines)).render(inner, buf);
}

fn build_progress_lines(
	config: &Config,
	state: &ProgressState,
	width: usize,
) -> Vec<Line<'static>> {
	let mut lines = Vec::new();
	let default_label = match state.view() {
		ProgressView::Download { .. } => t!("progress-last-completed"),
		_ => t!("progress-status"),
	};
	lines.push(fit_progress_line(
		message_line(config, state.message(), &default_label),
		width,
	));
	lines.push(bar_line(config, state, width));
	append_info_lines(config, state, width, &mut lines);
	append_mirror_lines(config, state, width, &mut lines);
	lines
}

fn fit_progress_line(line: Line<'static>, max_width: usize) -> Line<'static> {
	if line.width() <= max_width {
		return line;
	}
	let plain = line
		.spans
		.iter()
		.map(|span| span.content.as_ref())
		.collect::<String>();
	let fitted = truncate_with_ellipsis(&plain, max_width.max(1));
	let style = line
		.spans
		.first()
		.map(|span| span.style)
		.unwrap_or_default();
	Line::from(Span::styled(fitted, style))
}

fn message_line(
	config: &Config,
	message: Option<&ProgressMessage>,
	default_label: &str,
) -> Line<'static> {
	match message {
		Some(message) => progress_line(message, config),
		None => Line::from(vec![
			Span::styled(format!("{default_label}: "), style(config, Theme::Primary)),
			Span::styled("—", style(config, Theme::Regular)),
		]),
	}
}

fn bar_line(config: &Config, state: &ProgressState, width: usize) -> Line<'static> {
	let percent = progress_percent(state.ratio());
	let total = state.current_total();
	let percent_width = display_width(&percent);
	let size_budget = width.saturating_sub(2 + 1 + percent_width + 1);
	let size = if size_budget == 0 {
		String::new()
	} else {
		truncate_with_ellipsis(&total, size_budget)
	};
	let suffix_width =
		1 + percent_width + usize::from(!size.is_empty()) * (1 + display_width(&size));
	let bar_width = BAR_WIDTH.min(width.saturating_sub(2 + suffix_width)).max(4);
	let (filled, unfilled) = bar_cells(state.ratio(), bar_width);

	let mut spans = vec![
		Span::styled("[", style(config, Theme::Highlight)),
		Span::styled("█".repeat(filled), style(config, Theme::ProgressFilled)),
		Span::styled("░".repeat(unfilled), style(config, Theme::ProgressUnfilled)),
		Span::styled("]", style(config, Theme::Highlight)),
		Span::styled(format!(" {percent}"), style(config, Theme::Highlight)),
	];
	if !size.is_empty() {
		spans.push(Span::styled(
			format!(" {size}"),
			style(config, Theme::Regular),
		));
	}
	Line::from(spans)
}

fn append_info_lines(
	config: &Config,
	state: &ProgressState,
	width: usize,
	lines: &mut Vec<Line<'static>>,
) {
	let eta = state.eta().map_or_else(|| "—".to_string(), time_str);
	let speed = format!("{}/s", state.unit_str(state.rate()));
	let elapsed = time_str(state.elapsed());
	let current_total = state.current_total();

	let (left, right): (Vec<(String, String)>, Vec<(String, String)>) = match state.view() {
		ProgressView::Update => (
			vec![
				(t!("progress-data"), current_total),
				(t!("progress-remaining"), eta),
			],
			vec![
				(t!("progress-speed"), speed),
				(t!("progress-elapsed"), elapsed),
			],
		),
		ProgressView::Download { .. } => (
			vec![
				(
					t!("progress-packages"),
					state.items().map_or_else(
						|| "—".to_string(),
						|(current, total)| format!("{current}/{total}"),
					),
				),
				(t!("progress-remaining"), eta),
			],
			vec![
				(t!("progress-speed"), speed),
				(t!("progress-elapsed"), elapsed),
			],
		),
		ProgressView::Install => (
			vec![(
				t!("progress-package"),
				state.item().unwrap_or("—").to_string(),
			)],
			vec![(t!("progress-elapsed"), elapsed)],
		),
		ProgressView::MirrorScore => (
			vec![(t!("progress-mirrors"), current_total)],
			vec![(t!("progress-elapsed"), elapsed)],
		),
	};

	let label_width = left
		.iter()
		.chain(&right)
		.map(|(label, _)| display_width(label))
		.max()
		.unwrap_or_default();
	let left_width = width / 2;
	let right_width = width - left_width;
	// Keep at least one blank cell between the two columns so a truncated left
	// value never runs into the right label.
	let left_reserve = usize::from(width >= 2 && !right.is_empty());
	for index in 0..left.len().max(right.len()) {
		let mut spans = Vec::new();
		push_info_cell(
			&mut spans,
			left.get(index),
			label_width,
			left_width,
			left_reserve,
			config,
		);
		push_info_cell(
			&mut spans,
			right.get(index),
			label_width,
			right_width,
			0,
			config,
		);
		lines.push(Line::from(spans));
	}
}

fn push_info_cell(
	spans: &mut Vec<Span<'static>>,
	cell: Option<&(String, String)>,
	label_width: usize,
	width: usize,
	reserve: usize,
	config: &Config,
) {
	if width == 0 {
		return;
	}
	let Some((label, value)) = cell else {
		spans.push(Span::raw(" ".repeat(width)));
		return;
	};

	let label_text = format!("{label}:");
	let padding = " ".repeat(label_width.saturating_sub(display_width(label)) + 1);
	let rest = format!("{padding}{value}");
	let full_width = display_width(&label_text) + display_width(&rest);
	if full_width + reserve <= width {
		let extra = width - full_width;
		spans.push(Span::styled(label_text, style(config, Theme::Primary)));
		spans.push(Span::styled(rest, style(config, Theme::Regular)));
		if extra > 0 {
			spans.push(Span::raw(" ".repeat(extra)));
		}
	} else {
		let plain = format!("{label_text}{rest}");
		spans.push(Span::styled(
			fit_to_width(&plain, width.saturating_sub(reserve), Align::Left),
			style(config, Theme::Regular),
		));
		if reserve > 0 {
			spans.push(Span::raw(" ".repeat(reserve)));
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

fn mirror_state_theme(state: MirrorState) -> Theme {
	match state {
		MirrorState::Starting => Theme::Notice,
		MirrorState::Downloading => Theme::Primary,
		MirrorState::Idle => Theme::Secondary,
	}
}

fn append_mirror_lines(
	config: &Config,
	state: &ProgressState,
	width: usize,
	lines: &mut Vec<Line<'static>>,
) {
	let ProgressView::Download { mirrors } = state.view() else {
		return;
	};
	if mirrors == 0 {
		return;
	}

	let visible = mirrors.min(MAX_VISIBLE_MIRRORS);
	let wide = width >= WIDE_LAYOUT;
	let (fixed, headers): (&[usize], Vec<String>) = if wide {
		(
			&[16, 16, 14],
			vec![
				t!("progress-mirrors"),
				t!("progress-connections"),
				t!("progress-average"),
				t!("progress-state"),
			],
		)
	} else {
		(
			&[8, 13],
			vec![
				t!("progress-mirrors"),
				t!("progress-active"),
				t!("progress-state"),
			],
		)
	};
	let fixed_sum: usize = fixed.iter().sum();
	// One blank cell between every column keeps truncated names from touching
	// the next value.
	let gutters = fixed.len();
	let name_width = width.saturating_sub(fixed_sum + gutters).max(1);
	let mut widths = Vec::with_capacity(fixed.len() + 1);
	widths.push(name_width);
	widths.extend_from_slice(fixed);

	let header = headers
		.iter()
		.zip(&widths)
		.map(|(label, width)| {
			Span::styled(
				fit_to_width(label, *width, Align::Left),
				style(config, Theme::Primary),
			)
		})
		.collect::<Vec<_>>();
	lines.push(with_column_gutters(header));

	for index in 0..visible {
		let Some(mirror) = state.mirrors().get(index) else {
			lines.push(Line::raw(" ".repeat(width)));
			continue;
		};
		let mut spans = vec![
			Span::styled(
				fit_to_width(mirror.name(), widths[0], Align::Left),
				style(config, Theme::Regular),
			),
			Span::styled(
				fit_to_width(&mirror_row_active(mirror), widths[1], Align::Left),
				style(config, Theme::Regular),
			),
		];
		let status = mirror_state_label(mirror.state());
		if wide {
			let rate = mirror.rate().map_or_else(
				|| "—".to_string(),
				|rate| format!("{}/s", state.unit_str(rate)),
			);
			spans.push(Span::styled(
				fit_to_width(&rate, widths[2], Align::Left),
				style(config, Theme::Regular),
			));
			spans.push(Span::styled(
				fit_to_width(&status, widths[3], Align::Left),
				style(config, mirror_state_theme(mirror.state())),
			));
		} else {
			spans.push(Span::styled(
				fit_to_width(&status, widths[2], Align::Left),
				style(config, mirror_state_theme(mirror.state())),
			));
		}
		lines.push(with_column_gutters(spans));
	}

	if mirrors > visible {
		let hidden = mirrors - visible;
		let active = state
			.mirrors()
			.iter()
			.map(MirrorProgress::active)
			.sum::<usize>();
		let text = t!(
			"progress-more-mirrors",
			"mirrors" => hidden,
			"connections" => active
		);
		lines.push(Line::styled(
			truncate_with_ellipsis(&text, width),
			style(config, Theme::Secondary),
		));
	}
}

fn mirror_row_active(mirror: &MirrorProgress) -> String {
	format!("{}/{}", mirror.active(), mirror.limit())
}

/// Joins fitted cells with a single blank cell so neighbouring columns never
/// run into each other when a cell is truncated.
fn with_column_gutters(spans: Vec<Span<'static>>) -> Line<'static> {
	let mut row = Vec::with_capacity(spans.len().saturating_mul(2).saturating_sub(1));
	for (index, span) in spans.into_iter().enumerate() {
		if index > 0 {
			row.push(Span::raw(" "));
		}
		row.push(span);
	}
	Line::from(row)
}
