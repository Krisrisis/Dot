use std::collections::HashMap;
use std::io::{IsTerminal, stderr, stdout};

use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{OffsetDateTime, UtcOffset};

use super::model::HistoryEntry;
use super::store::HistorySummary;
use crate::cmd::Operation;
use crate::config::Config;
use crate::libdot::PackageTransition;
use crate::render::capability::{CapabilityInput, RenderContext};
use crate::render::frame::BoxFrame;
use crate::render::steps::{StepIcon, big_heading, operation_icon};
use crate::render::text::{Align, display_width, pad_to_width, truncate_with_ellipsis};
use crate::tui::summary::SummaryRow;
use crate::{t, table};

fn history_locale() -> Option<String> {
	["LC_ALL", "LC_CTYPE", "LANG"]
		.iter()
		.find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
}

/// Render context for line-oriented history output. TUI history details are
/// rendered by `tui::summary::SummaryTab::for_history` instead.
pub(super) fn plain_render_context(config: &Config) -> RenderContext {
	let stdout_is_tty = stdout().is_terminal();
	let stderr_is_tty = stderr().is_terminal();
	let width = stdout_is_tty.then(rust_apt::util::terminal_width);
	CapabilityInput {
		stdout_is_tty,
		stderr_is_tty,
		term: std::env::var("TERM").ok(),
		locale: history_locale(),
		enhanced_ui: false,
		color: config.color_mode(),
		no_color: false,
		width,
	}
	.resolve()
}

fn format_user(requested_by: &str) -> String {
	let value = requested_by.trim();
	if value.is_empty() { t!("unknown") } else { value.to_string() }
}

fn format_alias(alias: Option<&str>) -> String {
	alias
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.unwrap_or("-")
		.to_string()
}

impl HistoryEntry {
	/// Formats a stored timestamp as local `YYYY-MM-DD HH:MM`, falling back to
	/// the original string when parsing fails.
	pub(super) fn format_timestamp(timestamp: &str) -> String {
		OffsetDateTime::parse(timestamp, &Rfc3339)
			.ok()
			.and_then(|date| UtcOffset::local_offset_at(date).ok())
			.map_or_else(
				|| timestamp.to_string(),
				|offset| Self::format_timestamp_at(timestamp, offset),
			)
	}

	pub(super) fn format_timestamp_at(timestamp: &str, offset: UtcOffset) -> String {
		let format = format_description!("[year]-[month]-[day] [hour]:[minute]");
		OffsetDateTime::parse(timestamp, &Rfc3339)
			.ok()
			.and_then(|date| date.checked_to_offset(offset))
			.and_then(|date| date.format(format).ok())
			.unwrap_or_else(|| timestamp.to_string())
	}

	fn render_list_with_offset(
		entries: &[HistorySummary],
		ctx: &RenderContext,
		offset: Option<UtcOffset>,
	) -> Vec<String> {
		let mut lines = big_heading(
			Some(StepIcon::History),
			&t!("history-title"),
			ctx.width,
			ctx.glyphs,
		);
		lines.push(String::new());

		let headers = [
			t!("history-id"),
			t!("history-command"),
			t!("history-date"),
			t!("history-alias"),
			t!("history-user"),
		];
		let mut table = table::get_table_with(
			&headers,
			&[
				Align::Left,
				Align::Left,
				Align::Left,
				Align::Left,
				Align::Left,
			],
			ctx.glyphs,
			ctx.width,
		);
		for entry in entries {
			let date = offset.map_or_else(
				|| Self::format_timestamp(&entry.started_at),
				|offset| Self::format_timestamp_at(&entry.started_at, offset),
			);
			table.add_row([
				entry.id.to_string(),
				entry.command.clone(),
				date,
				format_alias(entry.alias.as_deref()),
				format_user(&entry.requested_by),
			]);
		}
		lines.extend(table.render());
		let footer = format!(" {}", t!("history-footer", "count" => entries.len()));
		lines.push(truncate_with_ellipsis(&footer, ctx.width));
		lines
	}

	/// Renders the plain history list with a title, fixed five-column table and
	/// footer hint. Entries without a recorded alias display `-`.
	pub(super) fn render_list(entries: &[HistorySummary], ctx: &RenderContext) -> Vec<String> {
		Self::render_list_with_offset(entries, ctx, None)
	}

	#[cfg(test)]
	pub(super) fn render_list_at(
		entries: &[HistorySummary],
		ctx: &RenderContext,
		offset: UtcOffset,
	) -> Vec<String> {
		Self::render_list_with_offset(entries, ctx, Some(offset))
	}

	/// Regroups the stored package rows by operation for display.
	pub(super) fn grouped_packages(&self) -> HashMap<Operation, Vec<&PackageTransition>> {
		let mut pkg_set: HashMap<Operation, Vec<&PackageTransition>> = HashMap::new();

		for pkg in &self.packages {
			pkg_set.entry(pkg.operation).or_default().push(pkg);
		}

		pkg_set
	}

	fn detail_fields_with_offset(&self, offset: Option<UtcOffset>) -> Vec<(String, String)> {
		let requested_targets = if self.requested_targets.is_empty() {
			t!("none")
		} else {
			self.requested_targets.join(", ")
		};
		let format_time = |timestamp: &str| {
			offset.map_or_else(
				|| Self::format_timestamp(timestamp),
				|offset| Self::format_timestamp_at(timestamp, offset),
			)
		};

		vec![
			(t!("history-id"), self.id.to_string()),
			(t!("history-status"), self.status.label()),
			(t!("history-command"), self.command.clone()),
			(t!("history-alias"), format_alias(self.alias.as_deref())),
			(t!("history-user"), format_user(&self.requested_by)),
			(t!("history-started"), format_time(&self.started_at)),
			(t!("history-finished"), format_time(&self.finished_at)),
			(t!("history-targets"), requested_targets),
			(t!("history-altered"), self.altered().count().to_string()),
		]
	}

	fn render_detail_with_offset(
		&self,
		config: &Config,
		ctx: &RenderContext,
		offset: Option<UtcOffset>,
	) -> Vec<String> {
		let title = big_heading(
			Some(StepIcon::History),
			&format!("{} #{}", t!("history-title"), self.id),
			ctx.width,
			ctx.glyphs,
		);
		let mut lines = title;
		lines.push(String::new());

		let fields = self.detail_fields_with_offset(offset);
		let label_width = fields
			.iter()
			.map(|(label, _)| display_width(label) + 1)
			.max()
			.unwrap_or_default();
		let info_lines = fields
			.iter()
			.map(|(label, value)| {
				let label = format!("{label}:");
				format!("{} {value}", pad_to_width(&label, label_width, Align::Left))
			})
			.collect();
		lines
			.extend(BoxFrame::new(t!("history-title"), info_lines, ctx.width, ctx.glyphs).render());

		let pkg_set = self.grouped_packages();
		for operation in Operation::to_vec() {
			let Some(packages) = pkg_set.get(&operation) else {
				continue;
			};
			if packages.is_empty() {
				continue;
			}
			let rows = packages
				.iter()
				.map(|package| SummaryRow::new(package))
				.collect::<Vec<_>>();
			let heading = format!("{} ({})", operation.label(), packages.len());
			lines.push(String::new());
			lines.extend(big_heading(
				Some(operation_icon(operation)),
				&heading,
				ctx.width,
				ctx.glyphs,
			));
			lines.push(String::new());

			let headers = rows[0].headers();
			let alignments = rows[0].alignments(config);
			let mut table = table::get_table_with(&headers, &alignments, ctx.glyphs, ctx.width);
			for row in &rows {
				table.add_row(row.items(config).iter().map(|item| item.string.clone()));
			}
			lines.extend(table.render());
		}
		lines
	}

	/// Renders the plain history detail view. Package rows keep using the same
	/// headers/cells as summaries so data stays consistent with the TUI.
	pub(super) fn render_detail(&self, config: &Config, ctx: &RenderContext) -> Vec<String> {
		self.render_detail_with_offset(config, ctx, None)
	}

	#[cfg(test)]
	pub(super) fn render_detail_at(
		&self,
		config: &Config,
		ctx: &RenderContext,
		offset: UtcOffset,
	) -> Vec<String> {
		self.render_detail_with_offset(config, ctx, Some(offset))
	}

	pub(super) fn print_detail(&self, config: &Config, ctx: &RenderContext) {
		for line in self.render_detail(config, ctx) {
			println!("{line}");
		}
	}
}
