mod legacy;
mod model;
mod replay;
mod store;
mod view;

use anyhow::Result;
pub use model::HistoryEntry;
use rust_apt::new_cache;
pub use store::clear_history;
pub(crate) use store::prepare_history_store;
use store::{clear_history_entry, history_summaries, load_history_entry};
use view::plain_render_context;

use crate::cli::{History, HistoryCommand};
use crate::config::Config;
use crate::render::steps::{StepIcon, big_heading};
use crate::terminal::{TerminalGuard, use_fullscreen_ui};
use crate::{t, tui};

/// Renders the current history command output from the stored transaction
/// records.
pub async fn history(config: &mut Config, args: &History) -> Result<()> {
	if let Some(HistoryCommand::Clear(clear)) = &args.command
		&& clear.all
	{
		let removed = clear_history(config, &[], None, true)?;
		let ctx = plain_render_context(config);
		for line in big_heading(
			Some(StepIcon::History),
			&t!("history-title"),
			ctx.width,
			ctx.glyphs,
		) {
			println!("{line}");
		}
		println!("{}", t!("history-cleared", "count" => removed));
		return Ok(());
	}

	if let Some(HistoryCommand::Undo(undo)) = &args.command {
		let entry = load_history_entry(config, &undo.history_id)?;
		return entry.undo(config).await;
	}

	if let Some(HistoryCommand::Redo(redo)) = &args.command {
		let entry = load_history_entry(config, &redo.history_id)?;
		return entry.redo(config).await;
	}

	if let Some(HistoryCommand::Clear(clear)) = &args.command {
		let Some(history_id) = clear.history_id.as_ref() else {
			clear_history(config, &[], None, false)?;
			return Ok(());
		};
		let cleared_id = clear_history_entry(config, history_id)?;
		let ctx = plain_render_context(config);
		for line in big_heading(
			Some(StepIcon::History),
			&t!("history-title"),
			ctx.width,
			ctx.glyphs,
		) {
			println!("{line}");
		}
		println!("{}", t!("history-cleared-entry", "id" => cleared_id));
		return Ok(());
	}

	let history_id = match args.command.as_ref() {
		Some(HistoryCommand::Info(info)) => Some(&info.history_id),
		_ => args.history_id.as_ref(),
	};

	let Some(history_id) = history_id else {
		let summaries = history_summaries(config)?;
		if summaries.is_empty() {
			let ctx = plain_render_context(config);
			for line in big_heading(
				Some(StepIcon::History),
				&t!("history-title"),
				ctx.width,
				ctx.glyphs,
			) {
				println!("{line}");
			}
			println!("{}", t!("history-empty"));
			return Ok(());
		}

		let ctx = plain_render_context(config);
		println!("{}", HistoryEntry::render_list(&summaries, &ctx).join("\n"));
		return Ok(());
	};

	let entry = load_history_entry(config, history_id)?;
	let pkg_set = entry.grouped_packages();

	if pkg_set.is_empty() {
		entry.print_detail(config, &plain_render_context(config));
		return Ok(());
	}

	if !use_fullscreen_ui(config) {
		entry.print_detail(config, &plain_render_context(config));
		return Ok(());
	}

	let cache = new_cache!()?;
	let mut terminal = TerminalGuard::new()?;
	tui::summary::SummaryTab::for_history(&cache, config, &pkg_set)
		.run(&mut terminal)
		.await?;

	Ok(())
}

#[cfg(test)]
mod tests;
