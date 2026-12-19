use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Style, Styled, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{
	Block, BorderType, List, ListItem, ListState, Padding, Paragraph, StatefulWidget, Widget,
};

use super::style as tui_style;
use super::summary::header_block;
use crate::config::{Config, Theme};
use crate::render::text::display_width;
use crate::t;

struct FetchItem {
	url: String,
	score: String,
	selected: bool,
	style: Style,
	alt_style: Style,
}

impl FetchItem {
	fn to_list_items(&self) -> (ListItem<'_>, ListItem<'_>) {
		let (char, style) =
			if self.selected { ('✓', self.style) } else { ('☐', self.alt_style) };
		(
			ListItem::new(Line::styled(format!("{char} {}", self.url), style)),
			ListItem::new(Line::styled(&self.score, style)),
		)
	}
}

struct StatefulList {
	state: ListState,
	items: Vec<FetchItem>,
	align: (usize, usize),
	last_selected: Option<usize>,
}

impl StatefulList {
	fn new(config: &Config, scored: Vec<(String, u128)>) -> StatefulList {
		let mut items = vec![];
		let mut align = 0;
		let mut score_align = 0;

		let style = tui_style::style(config, Theme::Primary);
		let alt_style = tui_style::style(config, Theme::Regular);

		for (url, u_score) in scored {
			// Calculate alignment using terminal display columns.
			let url_width = display_width(&url);
			if url_width > align {
				align = url_width;
			}
			let score = format!("{u_score} ms");
			let score_width = display_width(&score);
			if score_width > score_align {
				score_align = score_width;
			}

			items.push(FetchItem {
				url,
				score,
				selected: false,
				style,
				alt_style,
			});
		}

		StatefulList {
			state: ListState::default(),
			align: (align, score_align),
			items,
			last_selected: None,
		}
	}

	fn next(&mut self) {
		let i = match self.state.selected() {
			Some(i) => {
				if i >= self.items.len() - 1 {
					0
				} else {
					i + 1
				}
			},
			None => self.last_selected.unwrap_or(0),
		};
		self.state.select(Some(i));
	}

	fn previous(&mut self) {
		let i = match self.state.selected() {
			Some(i) => {
				if i == 0 {
					self.items.len() - 1
				} else {
					i - 1
				}
			},
			None => self.last_selected.unwrap_or(0),
		};
		self.state.select(Some(i));
	}
}

/// The Struct that drives the Fetch TUI
pub struct App<'a> {
	config: &'a Config,
	items: StatefulList,
}

impl<'a> App<'a> {
	pub fn new(config: &'a Config, scored: Vec<(String, u128)>) -> Self {
		App {
			config,
			items: StatefulList::new(config, scored),
		}
	}

	/// Changes the status of the selected list item
	fn change_status(&mut self) {
		if let Some(i) = self.items.state.selected() {
			self.items.items[i].selected = match self.items.items[i].selected {
				true => false,
				false => true,
			}
		}
	}

	fn go_top(&mut self) { self.items.state.select(Some(0)); }

	fn go_bottom(&mut self) { self.items.state.select(Some(self.items.items.len() - 1)); }

	pub fn run<B: Backend<Error: Send + Sync + 'static>>(
		mut self,
		terminal: &mut Terminal<B>,
	) -> Result<Vec<String>> {
		loop {
			self.draw(terminal)?;

			if let Event::Key(key) = event::read()?
				&& key.kind == KeyEventKind::Press
			{
				use KeyCode::*;
				match key.code {
					Char('q') | Enter => {
						// Return only the selected Urls.
						return Ok(self
							.items
							.items
							.into_iter()
							.filter(|f| f.selected)
							.map(|f| f.url)
							.collect());
					},
					// CTRL+C will return an empty vec to exit cleanly without
					// progressing.
					Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
						return Ok(vec![]);
					},
					Char('j') | Down => self.items.next(),
					Char('k') | Up => self.items.previous(),
					Char(' ') => self.change_status(),
					Char('g') | Home => self.go_top(),
					Char('G') | End => self.go_bottom(),
					_ => {},
				}
			}
		}
	}

	fn draw<B: Backend<Error: Send + Sync + 'static>>(
		&mut self,
		terminal: &mut Terminal<B>,
	) -> Result<()> {
		terminal.draw(|f| f.render_widget(self, f.area()))?;
		Ok(())
	}

	fn render_lists(&mut self, area: Rect, buf: &mut Buffer) {
		let fetch_title = format!(
			"{} {}",
			crate::render::steps::StepIcon::Mirror.unicode(),
			t!("fetch-title")
		);
		let outer_block = header_block(self.config, &fetch_title);

		let width_u16 = |width: usize| u16::try_from(width).unwrap_or(u16::MAX);
		let [mirror_area, score_area] = Layout::horizontal([
			Constraint::Length(width_u16(self.items.align.0.saturating_add(6))),
			Constraint::Length(width_u16(self.items.align.1.saturating_add(5))),
		])
		.flex(Flex::Center)
		.areas(outer_block.inner(area));

		outer_block.render(area, buf);

		let mut mirror_items: Vec<ListItem> = vec![];
		let mut score_items: Vec<ListItem> = vec![];

		for fetch_item in &self.items.items {
			let item = fetch_item.to_list_items();

			mirror_items.push(item.0);

			score_items.push(item.1);
		}

		let highlight = tui_style::style(self.config, Theme::Secondary).reversed();
		let mirror_title = t!("mirrors").trim_end_matches(':').to_string();
		let score_title = t!("fetch-score").trim_end_matches(':').to_string();

		StatefulWidget::render(
			List::new(mirror_items)
				.block(fetch_block(self.config, &mirror_title))
				.highlight_style(highlight),
			mirror_area,
			buf,
			&mut self.items.state,
		);
		StatefulWidget::render(
			List::new(score_items)
				.block(fetch_block(self.config, &score_title))
				.highlight_style(highlight),
			score_area,
			buf,
			&mut self.items.state,
		);
	}
}

impl Widget for &mut App<'_> {
	fn render(self, area: Rect, buf: &mut Buffer) {
		// Create a space for header, todo list and the footer.
		let [list_area, info_area, footer_area] = Layout::vertical([
			Constraint::Min(0),
			Constraint::Length(2),
			Constraint::Length(2),
		])
		.areas(area);

		self.render_lists(list_area, buf);

		Paragraph::new(format!("\n{}", t!("fetch-score-help")))
			.centered()
			.italic()
			.render(info_area, buf);

		Paragraph::new(format!("\n{}", t!("fetch-help")))
			.centered()
			.render(footer_area, buf);
	}
}

fn fetch_block<'a>(config: &Config, title: &str) -> Block<'a> {
	Block::bordered()
		.border_type(BorderType::Rounded)
		.border_style(tui_style::style(config, Theme::Secondary))
		.title(format!(" {title} ").set_style(tui_style::style(config, Theme::Highlight)))
		.title_alignment(Alignment::Center)
		.padding(Padding::new(1, 1, 1, 1))
}

#[cfg(test)]
mod tests {
	use ratatui::widgets::Widget;
	use unicode_width::UnicodeWidthStr;

	use super::*;
	use crate::render::test_support::assert_snapshot;

	fn buffer_lines(buf: &Buffer) -> Vec<String> {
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

	#[test]
	fn fetch_tui_snapshot_uses_display_width_rounded_blocks_and_selection() {
		let config = Config::default();
		let scored = vec![
			(
				"https://mirror.example/ubuntu/very/long/path".to_string(),
				12,
			),
			("https://中文.example/镜像源".to_string(), 7),
			("https://fast.example/".to_string(), 3),
		];
		let longest = scored
			.iter()
			.map(|(url, _)| display_width(url))
			.max()
			.unwrap();
		let mut app = App::new(&config, scored);
		assert_eq!(app.items.align.0, longest);
		assert_eq!(app.items.align.1, display_width("12 ms"));
		app.items.state.select(Some(0));
		app.change_status();
		assert!(app.items.items[0].selected);

		let area = Rect::new(0, 0, 86, 16);
		let mut buf = Buffer::empty(area);
		(&mut app).render(area, &mut buf);
		let lines = buffer_lines(&buf);
		let rendered = format!("{}\n", lines.join("\n"));
		assert!(lines[0].contains('╭'));
		assert!(!lines[0].contains('┏'));
		assert!(rendered.contains("dot Fetch"));
		assert!(rendered.contains("Mirrors"));
		assert!(rendered.contains("Score"));
		assert!(rendered.contains("✓ https://mirror.example/ubuntu/very/long/path"));
		assert!(rendered.contains("https://中文.example/镜像源"));
		assert!(rendered.contains("12 ms"));
		assert_snapshot("fetch/tui_fetch.txt", &rendered);
	}
}
