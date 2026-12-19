mod row;

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Constraint::{self, Length, Max, Min};
use ratatui::layout::{Alignment, Flex, Layout, Margin, Rect};
use ratatui::style::Styled;
use ratatui::text::Text;
use ratatui::widgets::{
	Block, BorderType, Cell, HighlightSpacing, Padding, Paragraph, Row, Scrollbar,
	ScrollbarOrientation, ScrollbarState, StatefulWidget, Table, TableState, Tabs, Widget, Wrap,
};
pub(crate) use row::SummaryRow;
use rust_apt::Cache;
use rust_apt::util::DiskSpace;

use super::style as tui_style;
use crate::config::{Config, Theme};
use crate::libdot::{Operation, PackageTransition};
use crate::render::capability::GlyphSet;
use crate::render::steps::operation_icon;
use crate::render::text::display_width;
use crate::t;
use crate::terminal::TerminalGuard;

fn width_u16(width: usize) -> u16 { u16::try_from(width).unwrap_or(u16::MAX) }

fn summary_help(confirm: bool) -> Vec<String> {
	vec![
		t!("tui-help-move"),
		t!("tui-help-tabs"),
		t!("tui-help-show"),
		if confirm { t!("tui-help-confirm") } else { t!("tui-help-quit") },
	]
}

pub struct App<'a> {
	state: TableState,
	scroll_state: ScrollbarState,
	config: &'a Config,
	items: Vec<SummaryRow<'a>>,
	headers: Vec<String>,
	column_constraints: Vec<Constraint>,
}

impl<'a> App<'a> {
	fn new<I>(config: &'a Config, items: I) -> Self
	where
		I: IntoIterator<Item = &'a PackageTransition>,
	{
		let items = items.into_iter().map(SummaryRow::new).collect::<Vec<_>>();
		let headers = items.first().map(SummaryRow::headers).unwrap_or_default();
		let mut widths: Vec<usize> = headers.iter().map(|header| display_width(header)).collect();
		for item in &items {
			for (index, cell) in item.items(config).iter().enumerate() {
				if let Some(width) = widths.get_mut(index) {
					*width = (*width).max(display_width(&cell.string));
				}
			}
		}
		let column_constraints = widths
			.into_iter()
			.map(|width| Length(width_u16(width)))
			.collect();
		let scroll_state = ScrollbarState::new(items.len().saturating_sub(1));
		Self {
			state: TableState::default().with_selected(0),
			scroll_state,
			config,
			items,
			headers,
			column_constraints,
		}
	}

	/// Cached display widths for each column (as `Length` constraints).
	#[cfg(test)]
	fn column_widths(&self) -> Vec<u16> {
		self.column_constraints
			.iter()
			.map(|constraint| match constraint {
				Length(width) => *width,
				_ => 0,
			})
			.collect()
	}

	fn set_state(&mut self, i: usize) {
		self.state.select(Some(i));
		self.scroll_state = self.scroll_state.position(i);
	}

	pub fn home(&mut self) { self.set_state(0); }

	pub fn end(&mut self) { self.set_state(self.items.len() - 1); }

	pub fn next(&mut self) {
		let i = self.state.selected().unwrap_or_default();
		if i >= self.items.len() - 1 {
			return;
		}
		self.set_state(i + 1);
	}

	pub fn previous(&mut self) {
		let i = self.state.selected().unwrap_or_default();
		if i == 0 {
			return;
		}
		self.set_state(i - 1);
	}

	fn render_table(&mut self, area: Rect, buf: &mut Buffer) {
		if self.items.is_empty() || self.headers.is_empty() {
			return;
		}
		let highlight = tui_style::style(self.config, Theme::Primary);
		let white = tui_style::style(self.config, Theme::Regular);

		// Headers, display-column widths and constraints are cached in
		// `App::new`; per-frame rendering only builds the cells themselves.
		let header = self
			.headers
			.iter()
			.cloned()
			.zip(self.items[0].items(self.config).iter())
			.map(|(header, item)| Cell::from(Text::from(header).alignment(item.align)))
			.collect::<Row>()
			.style(white);
		let t = Table::new(
			self.items.iter().map(|vec| {
				Row::from_iter(vec.items(self.config).iter().map(|item| item.get_cell()))
			}),
			self.column_constraints.iter().copied(),
		)
		.header(header)
		.row_highlight_style(highlight)
		.block(styled_block(self.config).padding(Padding::horizontal(1)))
		.highlight_spacing(HighlightSpacing::Never);

		StatefulWidget::render(t, area, buf, &mut self.state);
	}
}

impl StatefulWidget for &mut App<'_> {
	type State = u8;

	fn render(self, area: Rect, buf: &mut Buffer, _: &mut Self::State) {
		// The scrollbar column is only reserved when the package list does not
		// fit inside the table frame (borders + header + rows).
		let visible_rows = usize::from(area.height.saturating_sub(3));
		if self.items.len() <= visible_rows {
			self.render_table(area, buf);
			return;
		}

		let table_area = Layout::horizontal([Min(0), Length(3)]).split(area);
		self.scroll_state = self
			.scroll_state
			.content_length(self.items.len())
			.viewport_content_length(visible_rows.max(1));
		self.render_table(table_area[0], buf);

		styled_block(self.config).render(table_area[1], buf);

		StatefulWidget::render(
			Scrollbar::default()
				.orientation(ScrollbarOrientation::VerticalRight)
				.thumb_style(tui_style::style(self.config, Theme::Primary))
				.track_style(tui_style::style(self.config, Theme::Secondary))
				.begin_symbol(None)
				.end_symbol(None),
			table_area[1].inner(Margin {
				vertical: 1,
				horizontal: 1,
			}),
			buf,
			&mut self.scroll_state,
		);
	}
}

#[derive(Default)]
struct FooterLayout {
	rows: Vec<Option<(String, String)>>,
	header_len: u16,
	size_len: u16,
	help_width: u16,
}

pub struct SummaryTab<'a> {
	cache: Option<&'a Cache>,
	config: &'a Config,
	pkg_set: BTreeMap<Operation, App<'a>>,
	// Array first is the header, second is string.
	download_size: Option<Vec<String>>,
	disk_space: Option<Vec<String>>,
	i: usize,
	tabs: Vec<Operation>,
	title: String,
	help: Vec<String>,
	confirm_enabled: bool,
	// Static layout data computed once in `finish` instead of on each frame.
	tab_titles: Vec<String>,
	tab_area_width: u16,
	footer: FooterLayout,
}

impl<'a> SummaryTab<'a> {
	pub fn new(
		cache: &'a Cache,
		config: &'a Config,
		pkg_set: &'a HashMap<Operation, Vec<PackageTransition>>,
	) -> Self {
		let pkg_set = pkg_set
			.iter()
			.map(|(op, set)| (*op, App::new(config, set.iter())))
			.collect();

		let size = cache.depcache().download_size();
		let download_size = if size > 0 {
			Some(vec![t!("summary-total-download"), config.unit_str(size)])
		} else {
			None
		};

		let disk_space = Some(match cache.depcache().disk_size() {
			DiskSpace::Require(num) => vec![t!("summary-disk-required"), config.unit_str(num)],
			DiskSpace::Free(num) => vec![t!("summary-disk-free"), config.unit_str(num)],
		});

		Self {
			cache: Some(cache),
			config,
			pkg_set,
			download_size,
			disk_space,
			i: 0,
			tabs: Operation::to_vec(),
			title: format!(
				"{} {}",
				operation_icon(Operation::Upgrade).unicode(),
				t!("tui-upgrade-title")
			),
			help: summary_help(true),
			confirm_enabled: true,
			tab_titles: Vec::new(),
			tab_area_width: 0,
			footer: FooterLayout::default(),
		}
		.finish()
	}

	pub fn for_history(
		cache: &'a Cache,
		config: &'a Config,
		pkg_set: &'a HashMap<Operation, Vec<&'a PackageTransition>>,
	) -> Self {
		Self {
			cache: Some(cache),
			config,
			pkg_set: pkg_set
				.iter()
				.map(|(op, set)| (*op, App::new(config, set.iter().copied())))
				.collect(),
			download_size: None,
			disk_space: None,
			i: 0,
			tabs: Operation::to_vec(),
			title: format!(
				"{} {}",
				operation_icon(Operation::Held).unicode(),
				t!("tui-history-title")
			),
			help: summary_help(false),
			confirm_enabled: false,
			tab_titles: Vec::new(),
			tab_area_width: 0,
			footer: FooterLayout::default(),
		}
		.finish()
	}

	/// Selects the first populated tab and caches tab/footer layout values
	/// once.
	fn finish(mut self) -> Self {
		self.i = self
			.tabs
			.iter()
			.position(|tab| self.pkg_set.contains_key(tab))
			.unwrap_or(0);
		self.tab_titles = self
			.tabs
			.iter()
			.filter(|op| self.pkg_set.contains_key(op))
			.map(|op| match operation_icon(*op).glyph(GlyphSet::Unicode) {
				Some(icon) => format!("{icon} {}", op.label()),
				None => op.label(),
			})
			.collect();
		let tab_width = self
			.tab_titles
			.iter()
			.map(|title| display_width(title))
			.sum::<usize>()
			+ self.tab_titles.len()
			+ 1;
		self.tab_area_width = width_u16(tab_width);
		self.footer = self.build_footer();
		self
	}

	fn build_footer(&self) -> FooterLayout {
		let mut rows = Vec::new();
		for op in &self.tabs {
			let Some(set) = self.pkg_set.get(op) else {
				continue;
			};
			let label = match operation_icon(*op).glyph(GlyphSet::Unicode) {
				Some(icon) => format!("{icon} {}:", op.label()),
				None => format!("{}:", op.label()),
			};
			rows.push(Some((
				label,
				format!("{} {}", set.items.len(), t!("tui-pkgs")),
			)));
		}
		let sizes = [&self.download_size, &self.disk_space];
		if sizes.iter().any(|entry| entry.is_some()) {
			rows.push(None);
			for array in sizes.into_iter().flatten() {
				if let [label, value] = array.as_slice() {
					rows.push(Some((label.clone(), value.clone())));
				}
			}
		}
		let header_len = rows
			.iter()
			.flatten()
			.map(|(header, _)| display_width(header))
			.max()
			.unwrap_or_default();
		let size_len = rows
			.iter()
			.flatten()
			.map(|(_, size)| display_width(size))
			.max()
			.unwrap_or_default();
		let help_width = self
			.help
			.iter()
			.map(|help| display_width(help))
			.max()
			.unwrap_or_default();
		FooterLayout {
			rows,
			header_len: width_u16(header_len),
			size_len: width_u16(size_len),
			help_width: width_u16(help_width),
		}
	}

	pub fn current_tab(&self) -> Operation { self.tabs[self.i] }

	pub fn current(&self) -> &App<'a> { self.pkg_set.get(&self.current_tab()).unwrap() }

	pub fn current_mut(&mut self) -> &mut App<'a> {
		self.pkg_set.get_mut(&self.current_tab()).unwrap()
	}

	fn real_next(&mut self) -> bool {
		let max = self.tabs.len() - 1;
		if self.i >= max {
			self.i = max;
			return false;
		}
		self.i += 1;
		true
	}

	fn real_previous(&mut self) -> bool {
		if self.i == 0 {
			return false;
		}
		self.i -= 1;
		true
	}

	pub fn next_tab(&mut self) {
		let i = self.i;
		self.real_next();
		while !self.pkg_set.contains_key(&self.tabs[self.i]) {
			if !self.real_next() {
				self.i = i;
				return;
			}
		}
	}

	pub fn previous_tab(&mut self) {
		let i = self.i;
		self.real_previous();
		while !self.pkg_set.contains_key(&self.tabs[self.i]) {
			if !self.real_previous() {
				self.i = i;
				return;
			}
		}
	}

	fn render_tabs(&self, area: Rect, buf: &mut Buffer) {
		let position = self
			.tabs
			.iter()
			.filter(|op| self.pkg_set.contains_key(op))
			.position(|op| *op == self.current_tab())
			.unwrap_or(0);
		let new_area = Layout::horizontal([Length(self.tab_area_width)]).split(area);

		Tabs::new(self.tab_titles.iter().cloned())
			.highlight_style(tui_style::style(self.config, Theme::Primary))
			.select(position)
			.padding("", "")
			.divider(" ")
			.render(new_area[0], buf);
	}

	pub(crate) async fn run(&mut self, guard: &mut TerminalGuard) -> Result<bool> {
		guard.enable_mouse_capture()?;

		loop {
			guard
				.terminal_mut()
				.draw(|frame| frame.render_stateful_widget(&mut *self, frame.area(), &mut 0))?;

			match event::read()? {
				Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
					KeyCode::Enter => {
						let cache = self.cache;
						if let Some(cache) = cache {
							let app = self.current();
							if let Some(i) = app.state.selected() {
								app.items[i].render_changelog(cache, guard).await?;
							}
						}
					},
					KeyCode::Char('s') => {
						let cache = self.cache;
						if let Some(cache) = cache {
							let app = self.current();
							if let Some(i) = app.state.selected() {
								app.items[i].render_show(cache, self.config, guard)?;
							}
						}
					},
					code => {
						if let Some(confirmed) = self.handle_key(code) {
							return Ok(confirmed);
						}
					},
				},
				Event::Mouse(event) => match event.kind {
					MouseEventKind::ScrollDown => self.current_mut().next(),
					MouseEventKind::ScrollUp => self.current_mut().previous(),
					_ => {},
				},
				_ => {},
			}
		}
	}

	/// Handles navigation and confirmation keys; `None` means the key had no
	/// effect and the view should keep running.
	fn handle_key(&mut self, code: KeyCode) -> Option<bool> {
		match code {
			KeyCode::Char('q') | KeyCode::Esc => Some(false),
			KeyCode::Char('y') if self.confirm_enabled => Some(true),
			KeyCode::Char('l') | KeyCode::Right => {
				self.next_tab();
				None
			},
			KeyCode::Char('h') | KeyCode::Left => {
				self.previous_tab();
				None
			},
			KeyCode::Char('j') | KeyCode::Down => {
				self.current_mut().next();
				None
			},
			KeyCode::Char('k') | KeyCode::Up => {
				self.current_mut().previous();
				None
			},
			KeyCode::Home => {
				self.current_mut().home();
				None
			},
			KeyCode::End => {
				self.current_mut().end();
				None
			},
			KeyCode::PageDown => {
				for _ in 0..10 {
					self.current_mut().next();
				}
				None
			},
			KeyCode::PageUp => {
				for _ in 0..10 {
					self.current_mut().previous();
				}
				None
			},
			_ => None,
		}
	}
}

impl StatefulWidget for &mut SummaryTab<'_> {
	type State = u8;

	fn render(self, area: Rect, buf: &mut Buffer, _: &mut Self::State) {
		let block = header_block(self.config, &self.title);
		let footer_height = width_u16(self.footer.rows.len().max(self.help.len()));
		let [tab, table, footer_area] =
			Layout::vertical([Length(1), Min(0), Length(footer_height)])
				.flex(Flex::Center)
				.areas(block.inner(area));

		block.render(area, buf);

		self.render_tabs(tab, buf);

		self.pkg_set
			.get_mut(&self.current_tab())
			.unwrap()
			.render(table, buf, &mut 0);

		let footer = &self.footer;
		// Leave one column for `Table`'s inter-column spacing so the label
		// column keeps its trailing colon at full width.
		let summary_width = footer
			.header_len
			.saturating_add(footer.size_len)
			.saturating_add(1);
		let [summary_area, info_area] =
			Layout::horizontal([Max(summary_width), Max(footer.help_width)])
				.flex(Flex::SpaceAround)
				.areas(footer_area);

		let t = Table::new(
			footer.rows.iter().map(|row| match row {
				Some((label, value)) => Row::new([
					Cell::from(Text::from(label.as_str())),
					Cell::from(Text::from(value.as_str()).right_aligned()),
				]),
				None => Row::new(Vec::<Cell>::new()),
			}),
			[Length(footer.header_len), Length(footer.size_len)],
		);
		Widget::render(t, summary_area, buf);

		Paragraph::new(Text::from_iter(self.help.iter().map(String::as_str)))
			.centered()
			.style(tui_style::style(self.config, Theme::Secondary))
			.wrap(Wrap::default())
			.render(info_area, buf);
	}
}

pub fn header_block<'a>(config: &'a Config, title: &'a str) -> Block<'a> {
	basic_block(config)
		.title(format!("  {title}  ").set_style(tui_style::style(config, Theme::Highlight)))
		.title_alignment(Alignment::Center)
		.padding(Padding::horizontal(1))
}

pub fn basic_block(config: &Config) -> Block<'_> { styled_block(config) }

fn styled_block(config: &Config) -> Block<'_> {
	Block::bordered()
		.border_type(BorderType::Rounded)
		.border_style(tui_style::style(config, Theme::Primary))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Switch;
	use crate::config::color::{Color, ThemePalette, setup_color};
	use crate::libdot::{HeldReason, PackageState};
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn buffer_lines(buf: &Buffer) -> Vec<String> {
		use unicode_width::UnicodeWidthStr;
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

	fn install_transition(name: &str, version: &str) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			1024,
			Operation::Install,
			PackageState::missing(),
			PackageState {
				version: Some(version.to_string()),
				auto_installed: Some(false),
				config_files_only: false,
			},
		)
	}

	fn upgrade_transition(name: &str, old: &str, new: &str, size: u64) -> PackageTransition {
		PackageTransition::transition(
			name.to_string(),
			size,
			Operation::Upgrade,
			PackageState {
				version: Some(old.to_string()),
				auto_installed: Some(false),
				config_files_only: false,
			},
			PackageState {
				version: Some(new.to_string()),
				auto_installed: Some(false),
				config_files_only: false,
			},
		)
	}

	fn held_transition(name: &str, old: &str, new: &str, size: u64) -> PackageTransition {
		PackageTransition::held(
			name.to_string(),
			size,
			PackageState {
				version: Some(old.to_string()),
				auto_installed: Some(false),
				config_files_only: false,
			},
			PackageState {
				version: Some(new.to_string()),
				auto_installed: Some(false),
				config_files_only: false,
			},
			HeldReason::KeptBack,
		)
	}

	struct GlobalColorGuard;

	impl GlobalColorGuard {
		fn always() -> Self {
			setup_color(Color::new(Switch::Always, ThemePalette::default()));
			Self
		}
	}

	impl Drop for GlobalColorGuard {
		fn drop(&mut self) { setup_color(Color::default()); }
	}

	fn test_summary_tab<'a>(
		config: &'a Config,
		pkg_set: &'a HashMap<Operation, Vec<PackageTransition>>,
		title: &str,
		help: Vec<String>,
		confirm_enabled: bool,
		download: Option<u64>,
		disk: Option<u64>,
	) -> SummaryTab<'a> {
		let download_size =
			download.map(|size| vec![t!("summary-total-download"), config.unit_str(size)]);
		let disk_space = disk.map(|size| vec![t!("summary-disk-required"), config.unit_str(size)]);
		SummaryTab {
			cache: None,
			config,
			pkg_set: pkg_set
				.iter()
				.map(|(op, set)| (*op, App::new(config, set.iter())))
				.collect(),
			download_size,
			disk_space,
			i: 0,
			tabs: Operation::to_vec(),
			title: title.to_string(),
			help,
			confirm_enabled,
			tab_titles: Vec::new(),
			tab_area_width: 0,
			footer: FooterLayout::default(),
		}
		.finish()
	}

	#[test]
	fn history_app_uses_rounded_border_and_display_width_columns() {
		let config = Config::default();
		let transitions = vec![
			install_transition("中文包名称很长", "1.0"),
			install_transition("dot", "1.0"),
		];
		let mut app = App::new(&config, transitions.iter());
		assert_eq!(
			app.column_widths()[0],
			display_width("中文包名称很长") as u16
		);

		let area = Rect::new(0, 0, 60, 8);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut app, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		assert!(lines[0].contains('╭'));
		assert!(!lines[0].contains('┏'));
		assert!(lines.iter().any(|line| line.contains("中文包名称很长")));
		assert_snapshot(
			"history/tui_history_table.txt",
			&format!("{}\n", lines.join("\n")),
		);
	}

	#[test]
	fn summary_app_uses_rounded_border_cjk_columns_and_navigation() {
		let config = Config::default();
		let transitions = vec![
			upgrade_transition("中文包名称很长", "0.9", "1.0", 2048),
			upgrade_transition("libssl3t64", "3.2.1-3", "3.2.1-4", 4096),
		];
		let mut app = App::new(&config, transitions.iter());
		assert_eq!(
			app.column_widths()[0],
			display_width("中文包名称很长") as u16
		);
		assert_eq!(app.column_widths().len(), 4);
		assert_eq!(app.column_constraints.len(), 4);

		app.end();
		assert_eq!(app.state.selected(), Some(1));
		app.home();
		assert_eq!(app.state.selected(), Some(0));
		app.next();
		assert_eq!(app.state.selected(), Some(1));
		app.previous();
		assert_eq!(app.state.selected(), Some(0));

		let area = Rect::new(0, 0, 74, 8);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut app, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		assert!(lines[0].contains('╭'));
		assert!(!lines[0].contains('┏'));
		assert!(lines[1].contains("Package"));
		assert!(lines.iter().any(|line| line.contains("中文包名称很长")));
		assert!(lines.iter().any(|line| line.contains("3.2.1-4")));
		assert!(lines.last().unwrap().starts_with('╰'));
		assert!(!lines.iter().any(|line| line.contains('█')));
		assert_snapshot(
			"summary/tui_summary_table.txt",
			&format!("{}\n", lines.join("\n")),
		);
	}

	#[test]
	fn summary_app_shows_scrollbar_only_when_rows_overflow() {
		let config = Config::default();
		let transitions = (0..12)
			.map(|i| {
				PackageTransition::transition(
					format!("pkg-{i:02}"),
					1024,
					Operation::Install,
					PackageState::missing(),
					PackageState {
						version: Some("1.0".to_string()),
						auto_installed: Some(false),
						config_files_only: false,
					},
				)
			})
			.collect::<Vec<_>>();
		let mut app = App::new(&config, transitions.iter());
		let area = Rect::new(0, 0, 48, 8);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut app, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		assert!(lines.iter().any(|line| line.contains('█')));

		app.end();
		assert_eq!(app.state.selected(), Some(11));
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut app, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		assert!(lines.iter().any(|line| line.contains("pkg-11")));
	}

	#[test]
	fn summary_tab_renders_rounded_dot_view_and_controls() {
		let config = Config::default();
		let mut pkg_set = HashMap::new();
		pkg_set.insert(Operation::Install, vec![install_transition("demo", "1.0")]);
		pkg_set.insert(
			Operation::Upgrade,
			vec![
				upgrade_transition("libssl3t64", "3.2.1-3", "3.2.1-4", 4096),
				upgrade_transition("中文包名称很长", "0.9", "1.0", 2048),
			],
		);
		pkg_set.insert(
			Operation::Held,
			vec![held_transition("kept-pkg", "0.9", "1.0", 1024)],
		);

		let mut tab = test_summary_tab(
			&config,
			&pkg_set,
			&t!("tui-upgrade-title"),
			summary_help(true),
			true,
			Some(3_000_000),
			Some(4_000_000),
		);
		assert_eq!(tab.title, "dot Upgrade");
		assert_eq!(tab.current_tab(), Operation::Install);
		assert_eq!(tab.tab_titles.len(), 3);

		// j/k, arrows, Home/End, PageUp/PageDown and h/l/Left/Right keep
		// working.
		assert_eq!(tab.handle_key(KeyCode::Char('l')), None);
		assert_eq!(tab.current_tab(), Operation::Upgrade);
		assert_eq!(tab.current().column_widths()[0], 14);
		assert_eq!(tab.current().state.selected(), Some(0));
		assert_eq!(tab.handle_key(KeyCode::Char('j')), None);
		assert_eq!(tab.current().state.selected(), Some(1));
		assert_eq!(tab.handle_key(KeyCode::Down), None);
		assert_eq!(tab.current().state.selected(), Some(1));
		assert_eq!(tab.handle_key(KeyCode::Char('k')), None);
		assert_eq!(tab.current().state.selected(), Some(0));
		assert_eq!(tab.handle_key(KeyCode::End), None);
		assert_eq!(tab.current().state.selected(), Some(1));
		assert_eq!(tab.handle_key(KeyCode::Home), None);
		assert_eq!(tab.current().state.selected(), Some(0));
		assert_eq!(tab.handle_key(KeyCode::PageDown), None);
		assert_eq!(tab.current().state.selected(), Some(1));
		assert_eq!(tab.handle_key(KeyCode::PageUp), None);
		assert_eq!(tab.current().state.selected(), Some(0));
		assert_eq!(tab.handle_key(KeyCode::Right), None);
		assert_eq!(tab.current_tab(), Operation::Held);
		assert_eq!(tab.handle_key(KeyCode::Left), None);
		assert_eq!(tab.current_tab(), Operation::Upgrade);
		assert_eq!(tab.handle_key(KeyCode::Char('y')), Some(true));
		assert_eq!(tab.handle_key(KeyCode::Char('q')), Some(false));
		assert_eq!(tab.handle_key(KeyCode::Esc), Some(false));
		tab.confirm_enabled = false;
		assert_eq!(tab.handle_key(KeyCode::Char('y')), None);

		tab.i = tab
			.tabs
			.iter()
			.position(|op| *op == Operation::Upgrade)
			.unwrap();
		tab.current_mut().home();
		let area = Rect::new(0, 0, 80, 24);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut tab, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(lines[0].contains('╭'));
		assert!(!lines[0].contains('┏'));
		assert!(lines[0].contains("dot Upgrade"));
		assert!(rendered.contains("⬆️ Upgrade"));
		assert!(rendered.contains("📦 Install"));
		assert!(rendered.contains("📋 Held"));
		assert!(rendered.contains("中文包名称很长"));
		assert!(rendered.contains("Old Version"));
		assert!(rendered.contains("3 MB"));
		assert!(rendered.contains("4 MB"));
		assert!(rendered.contains("(q) quit | (y) start upgrade"));
		assert_snapshot("summary/tui_summary_full.txt", &rendered);
	}

	#[test]
	fn history_summary_tab_uses_dot_brand_and_history_help() {
		let config = Config::default();
		let mut pkg_set = HashMap::new();
		pkg_set.insert(
			Operation::Install,
			vec![
				install_transition("中文包名称很长", "1.0"),
				install_transition("dot", "1.0"),
			],
		);
		let mut tab = test_summary_tab(
			&config,
			&pkg_set,
			&t!("tui-history-title"),
			summary_help(false),
			false,
			None,
			None,
		);
		assert_eq!(tab.title, "dot History");
		assert_eq!(tab.handle_key(KeyCode::Char('y')), None);
		assert_eq!(tab.handle_key(KeyCode::Char('q')), Some(false));

		let area = Rect::new(0, 0, 80, 24);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut tab, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(lines[0].contains('╭'));
		assert!(lines[0].contains("dot History"));
		assert!(rendered.contains("中文包名称很长"));
		assert!(rendered.contains("(q) quit"));
		assert!(!rendered.contains("start upgrade"));
		assert!(!rendered.contains("Total download size"));
		assert_snapshot("summary/tui_history_full.txt", &rendered);
	}

	#[test]
	fn summary_app_column_widths_ignore_ansi_and_keep_colored_cells() {
		let _guard = GlobalColorGuard::always();
		let config = Config::default();
		let transitions = vec![
			upgrade_transition("中文包名称很长", "0.9", "1.0", 2048),
			upgrade_transition("libssl3t64", "3.2.1-3", "3.2.1-4", 4096),
		];
		let mut app = App::new(&config, transitions.iter());
		assert_eq!(
			app.column_widths()[0],
			display_width("中文包名称很长") as u16
		);
		let first_items = app.items[0].items(&config);
		assert!(first_items[0].string.contains('\x1b'));
		assert_eq!(display_width(&first_items[0].string), 14);
		let second_items = app.items[1].items(&config);
		assert!(second_items[2].string.contains('\x1b'));

		let area = Rect::new(0, 0, 70, 8);
		let mut buf = Buffer::empty(area);
		StatefulWidget::render(&mut app, area, &mut buf, &mut 0);
		let lines = buffer_lines(&buf);
		let rendered = lines.join("\n");
		assert!(rendered.contains("中文包名称很长"));
		assert!(rendered.contains("3.2.1-4"));
		assert!(!rendered.contains('\x1b'));
		let has_colored_cell = (0..area.height).any(|y| {
			(0..area.width).any(|x| {
				let cell = buf.cell((x, y)).unwrap();
				cell.fg != ratatui::style::Color::Reset
					|| cell.modifier != ratatui::style::Modifier::empty()
			})
		});
		assert!(has_colored_cell);
	}
}
