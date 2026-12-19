//! Display-width aware text helpers shared by Plain and TUI renderers.

use std::borrow::Cow;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
	Left,
	Center,
	Right,
}

/// Removes ANSI CSI/OSC escape sequences. Inputs without ESC are borrowed.
pub fn strip_ansi(input: &str) -> Cow<'_, str> {
	if !input.contains('\x1b') {
		return Cow::Borrowed(input);
	}

	let bytes = input.as_bytes();
	let mut output = String::with_capacity(input.len());
	let mut index = 0;
	while index < bytes.len() {
		if bytes[index] != 0x1b {
			let ch = input[index..]
				.chars()
				.next()
				.expect("index is a char boundary");
			output.push(ch);
			index += ch.len_utf8();
			continue;
		}

		index += 1;
		if index >= bytes.len() {
			break;
		}
		match bytes[index] {
			b'[' => {
				// CSI: parameters/intermediates followed by a final byte @..~.
				index += 1;
				while index < bytes.len() {
					let byte = bytes[index];
					index += 1;
					if (0x40..=0x7e).contains(&byte) {
						break;
					}
				}
			},
			b']' => {
				// OSC: terminated by BEL or ST (ESC \).
				index += 1;
				while index < bytes.len() {
					if bytes[index] == 0x07 {
						index += 1;
						break;
					}
					if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
						index += 2;
						break;
					}
					index += 1;
				}
			},
			_ => {
				let ch = input[index..]
					.chars()
					.next()
					.expect("index is a char boundary");
				index += ch.len_utf8();
			},
		}
	}
	Cow::Owned(output)
}

/// Terminal column width of plain or ANSI-styled text. CJK and wide Emoji
/// count as two columns, combining marks as zero, and ANSI escapes as zero.
pub fn display_width(input: &str) -> usize { UnicodeWidthStr::width(strip_ansi(input).as_ref()) }

fn is_zero_width(ch: char) -> bool { UnicodeWidthChar::width(ch).unwrap_or(0) == 0 }

/// Returns the end byte index of the character cluster starting at `start`.
/// Combining marks, variation selectors and ZWJ sequences stay with their base
/// so their terminal width is measured consistently with `UnicodeWidthStr`.
fn next_cluster_end(input: &str, start: usize) -> usize {
	let mut chars = input[start..].char_indices();
	let (_, first) = chars.next().expect("cluster start is a char boundary");
	let mut end = start + first.len_utf8();
	let mut previous = first;
	for (offset, ch) in chars {
		let attach = previous == '\u{200d}'
			|| ch == '\u{200d}'
			|| matches!(ch, '\u{fe0e}' | '\u{fe0f}')
			|| is_zero_width(ch);
		if !attach {
			break;
		}
		end = start + offset + ch.len_utf8();
		previous = ch;
	}
	end
}

fn take_width(plain: &str, max_width: usize) -> String {
	let mut end = 0;
	let mut used = 0;
	while end < plain.len() {
		let next = next_cluster_end(plain, end);
		let width = UnicodeWidthStr::width(&plain[end..next]);
		if used + width > max_width {
			break;
		}
		used += width;
		end = next;
	}
	plain[..end].to_string()
}

/// Truncates plain text to `max_width` display columns, appending ASCII `...`
/// when it fits. ANSI styling is stripped rather than preserved; callers that
/// need color should style plain cells after fitting.
pub fn truncate_with_ellipsis(input: &str, max_width: usize) -> String {
	if max_width == 0 {
		return String::new();
	}
	let plain = strip_ansi(input);
	let plain = plain.as_ref();
	if display_width(plain) <= max_width {
		return plain.to_string();
	}
	if max_width <= 3 {
		return take_width(plain, max_width);
	}
	format!("{}...", take_width(plain, max_width - 3))
}

/// Pads a single line to `width` display columns. ANSI styling on the input is
/// preserved; the padding is inserted outside the existing styled text.
pub fn pad_to_width(input: &str, width: usize, align: Align) -> String {
	let current = display_width(input);
	if current >= width {
		return input.to_string();
	}
	let padding = width - current;
	match align {
		Align::Left => format!("{input}{}", " ".repeat(padding)),
		Align::Right => format!("{}{input}", " ".repeat(padding)),
		Align::Center => {
			let left = padding / 2;
			let right = padding - left;
			format!("{}{input}{}", " ".repeat(left), " ".repeat(right))
		},
	}
}

/// Fits every line to `width` columns using `align`. ANSI-styled cells that
/// already fit keep their styling; only over-wide cells are truncated (with
/// styling stripped) and receive an ellipsis before padding.
pub fn fit_to_width(input: &str, width: usize, align: Align) -> String {
	let fitted = if display_width(input) <= width {
		input.to_string()
	} else {
		truncate_with_ellipsis(input, width)
	};
	pad_to_width(&fitted, width, align)
}

fn flush_line(lines: &mut Vec<String>, current: &mut String, current_width: &mut usize) {
	if !current.is_empty() {
		lines.push(std::mem::take(current));
		*current_width = 0;
	}
}

fn append_word_to_current(current: &mut String, current_width: &mut usize, word: &str) {
	if !current.is_empty() {
		current.push(' ');
		*current_width += 1;
	}
	current.push_str(word);
	*current_width += display_width(word);
}

fn split_long_word(word: &str, width: usize) -> Vec<String> {
	let width = width.max(1);
	let mut parts = Vec::new();
	let mut start = 0;
	while start < word.len() {
		let mut end = start;
		let mut used = 0;
		while end < word.len() {
			let next = next_cluster_end(word, end);
			let cluster_width = UnicodeWidthStr::width(&word[end..next]);
			if used + cluster_width > width && end > start {
				break;
			}
			used += cluster_width;
			end = next;
			if used >= width {
				break;
			}
		}
		parts.push(word[start..end].to_string());
		start = end;
	}
	parts
}

/// Word-wraps plain text to `width` display columns. Explicit newlines are kept
/// as line breaks; words wider than the width are hard-split by character.
/// Whitespace between words is normalized to a single space.
pub fn wrap_to_width(input: &str, width: usize) -> Vec<String> {
	let width = width.max(1);
	let mut lines = Vec::new();
	for logical in input.split('\n') {
		let mut current = String::new();
		let mut current_width = 0;
		for word in logical.split_whitespace() {
			let word_width = display_width(word);
			let separator = usize::from(!current.is_empty());
			if current_width + separator + word_width <= width {
				append_word_to_current(&mut current, &mut current_width, word);
				continue;
			}

			flush_line(&mut lines, &mut current, &mut current_width);
			if word_width <= width {
				current.push_str(word);
				current_width = word_width;
				continue;
			}

			let mut parts = split_long_word(word, width).into_iter();
			while let Some(part) = parts.next() {
				let part_width = display_width(&part);
				if parts.len() == 0 {
					current = part;
					current_width = part_width;
				} else {
					lines.push(part);
				}
			}
		}
		if !current.is_empty() {
			lines.push(current);
		} else if logical.trim().is_empty() {
			lines.push(String::new());
		}
	}
	if lines.is_empty() {
		lines.push(String::new());
	}
	lines
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn display_width_ignores_ansi_and_counts_wide_chars() {
		assert_eq!(display_width("hello"), 5);
		assert_eq!(display_width("\x1b[1;32mhello\x1b[0m"), 5);
		assert_eq!(display_width("\x1b]0;title\x07ok"), 2);
		assert_eq!(display_width("中文"), 4);
		assert_eq!(display_width("e\u{301}"), 1);
		assert_eq!(display_width("🔄"), 2);
		assert_eq!(display_width("⬆️"), 2);
		assert_eq!(strip_ansi("plain"), "plain");
		assert!(matches!(strip_ansi("plain"), Cow::Borrowed(_)));
		assert_eq!(strip_ansi("\r\x1b[2K\x1b[?25lready"), "\rready");
	}

	#[test]
	fn truncation_uses_display_columns_and_ascii_ellipsis() {
		assert_eq!(truncate_with_ellipsis("abcdef", 6), "abcdef");
		assert_eq!(truncate_with_ellipsis("abcdef", 5), "ab...");
		assert_eq!(truncate_with_ellipsis("abcdef", 3), "abc");
		assert_eq!(truncate_with_ellipsis("abcdef", 2), "ab");
		assert_eq!(truncate_with_ellipsis("abcdef", 0), "");
		assert_eq!(truncate_with_ellipsis("中文测试", 7), "中文...");
		assert_eq!(truncate_with_ellipsis("a\x1b[31mbcdef\x1b[0m", 5), "ab...");
	}

	#[test]
	fn padding_and_fitting_align_to_columns() {
		assert_eq!(pad_to_width("ab", 5, Align::Left), "ab   ");
		assert_eq!(pad_to_width("ab", 5, Align::Right), "   ab");
		assert_eq!(pad_to_width("ab", 5, Align::Center), " ab  ");
		assert_eq!(pad_to_width("abc", 2, Align::Left), "abc");
		assert_eq!(fit_to_width("abcdef", 5, Align::Right), "ab...");
		let emoji = truncate_with_ellipsis("⬆️ Upgradable Packages", 15);
		assert!(display_width(&emoji) <= 15);
		assert!(emoji.ends_with("..."));
		let wrapped = wrap_to_width(&"⬆️abc".repeat(10), 6);
		assert!(wrapped.iter().all(|line| display_width(line) <= 6));
		let colored = "\x1b[32mab\x1b[0m";
		assert_eq!(pad_to_width(colored, 4, Align::Left), "\x1b[32mab\x1b[0m  ");
		assert_eq!(fit_to_width(colored, 4, Align::Left), "\x1b[32mab\x1b[0m  ");
		assert_eq!(
			fit_to_width(colored, 4, Align::Right),
			"  \x1b[32mab\x1b[0m"
		);
		assert_eq!(
			fit_to_width("\x1b[32mabcdef\x1b[0m", 5, Align::Left),
			"ab..."
		);
	}

	#[test]
	fn wrapping_handles_words_newlines_wide_chars_and_long_tokens() {
		assert_eq!(wrap_to_width("one two three", 7), ["one two", "three"]);
		assert_eq!(wrap_to_width("one\n\ntwo", 8), ["one", "", "two"]);
		assert_eq!(wrap_to_width("abcdefgh", 3), ["abc", "def", "gh"]);
		assert_eq!(wrap_to_width("中文测试", 4), ["中文", "测试"]);
		assert_eq!(
			wrap_to_width("short supercalifragilistic", 8),
			["short", "supercal", "ifragili", "stic"]
		);
		assert_eq!(wrap_to_width("", 10), [""]);
		assert_eq!(
			wrap_to_width("anything", 0),
			["a", "n", "y", "t", "h", "i", "n", "g"]
		);
	}
}
