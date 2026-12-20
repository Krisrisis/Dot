//! Tree rendering with Unicode box-drawing or ASCII fallback.

use super::capability::GlyphSet;
use super::text::{display_width, truncate_with_ellipsis};
use crate::config::{Theme, color};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeNode {
	pub label: String,
	pub tag: Option<String>,
	pub tag_theme: Option<Theme>,
	pub children: Vec<TreeNode>,
}

impl TreeNode {
	pub fn new(label: impl Into<String>) -> Self {
		Self {
			label: label.into(),
			tag: None,
			tag_theme: None,
			children: Vec::new(),
		}
	}

	pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
		self.tag = Some(tag.into());
		self
	}

	pub fn with_tag_theme(mut self, theme: Theme) -> Self {
		self.tag_theme = Some(theme);
		self
	}

	pub fn with_children(mut self, children: Vec<TreeNode>) -> Self {
		self.children = children;
		self
	}

	pub fn push(&mut self, child: TreeNode) { self.children.push(child); }
}

fn node_line(node: &TreeNode) -> String {
	let label = color::color!(Theme::Primary, &node.label);
	match node.tag.as_deref().filter(|tag| !tag.is_empty()) {
		Some(tag) => {
			let theme = node.tag_theme.unwrap_or(Theme::Secondary);
			format!("{label} {}", color::color!(theme, tag))
		},
		None => label,
	}
}

fn render_children(node: &TreeNode, prefix: &str, glyphs: GlyphSet, output: &mut Vec<String>) {
	let count = node.children.len();
	for (index, child) in node.children.iter().enumerate() {
		let last = index + 1 == count;
		let (branch, continuation) = match (glyphs, last) {
			(GlyphSet::Unicode, false) => ("├── ", "│   "),
			(GlyphSet::Unicode, true) => ("└── ", "    "),
			(GlyphSet::Ascii, false) => ("|-- ", "|   "),
			(GlyphSet::Ascii, true) => ("`-- ", "    "),
		};
		let connector = color::color!(Theme::Secondary, format!("{prefix}{branch}"));
		output.push(format!("{connector}{}", node_line(child)));
		let next_prefix = format!("{prefix}{continuation}");
		render_children(child, &next_prefix, glyphs, output);
	}
}

pub fn render_tree(roots: &[TreeNode], glyphs: GlyphSet) -> Vec<String> {
	let mut output = Vec::new();
	for root in roots {
		output.push(node_line(root));
		render_children(root, "", glyphs, &mut output);
	}
	output
}

/// Renders a tree and truncates lines wider than `width` with `...`.
pub fn render_tree_width(roots: &[TreeNode], width: usize, glyphs: GlyphSet) -> Vec<String> {
	render_tree(roots, glyphs)
		.into_iter()
		.map(|line| {
			if display_width(&line) > width {
				truncate_with_ellipsis(&line, width)
			} else {
				line
			}
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::render::test_support::assert_snapshot;
	use crate::render::text::display_width;

	fn sample_tree() -> Vec<TreeNode> {
		vec![TreeNode::new("vlc 3.0.20-3build1").with_children(vec![
			TreeNode::new("libvlccore9 3.0.20-3build1").with_children(vec![
				TreeNode::new("libc6").with_tag("(already installed)"),
				TreeNode::new("libvlc5").with_tag("(already installed)"),
			]),
			TreeNode::new("vlc-data 3.0.20-3build1"),
			TreeNode::new("vlc-plugin-qt 3.0.20-3build1").with_tag("[suggested, not installed]"),
		])]
	}

	#[test]
	fn tree_unicode_snapshot() {
		let lines = render_tree(&sample_tree(), GlyphSet::Unicode);
		assert_snapshot(
			"render/tree_unicode.txt",
			&format!("{}\n", lines.join("\n")),
		);
	}

	#[test]
	fn tree_ascii_snapshot() {
		let lines = render_tree(&sample_tree(), GlyphSet::Ascii);
		assert!(lines.iter().all(|line| line.is_ascii()));
		assert_snapshot("render/tree_ascii.txt", &format!("{}\n", lines.join("\n")));
	}

	#[test]
	fn tree_handles_deep_nesting_multiple_roots_and_empty_tags() {
		let mut root = TreeNode::new("root");
		let mut branch = TreeNode::new("a");
		branch.push(TreeNode::new("b").with_tag(""));
		branch.push(TreeNode::new("c"));
		root.push(branch);
		root.push(TreeNode::new("d"));
		let lines = render_tree(&[root, TreeNode::new("second root")], GlyphSet::Unicode);
		assert_eq!(
			lines,
			[
				"root",
				"├── a",
				"│   ├── b",
				"│   └── c",
				"└── d",
				"second root",
			]
		);
		assert!(render_tree(&[], GlyphSet::Unicode).is_empty());
	}

	#[test]
	fn render_tree_width_truncates_long_lines_with_ellipsis() {
		let roots = vec![TreeNode::new("Dependencies").with_children(vec![
			TreeNode::new("a-very-long-dependency-name (>= 1234567890)"),
			TreeNode::new("short"),
		])];
		let lines = render_tree_width(&roots, 20, GlyphSet::Unicode);
		assert!(lines.iter().all(|line| display_width(line) <= 20));
		assert!(lines.iter().any(|line| line.contains("...")));
		let ascii = render_tree_width(&roots, 20, GlyphSet::Ascii);
		assert!(
			ascii
				.iter()
				.all(|line| line.is_ascii() && display_width(line) <= 20)
		);
	}
	#[test]
	fn tree_applies_theme_colors_to_branches_nodes_and_tags() {
		use crate::config::Switch;
		use crate::config::color::{Color, ThemePalette, setup_color};
		setup_color(Color::new(Switch::Always, ThemePalette::default()));
		let roots = vec![TreeNode::new("root").with_children(vec![
			TreeNode::new("child").with_tag("(already installed)").with_tag_theme(Theme::Secondary),
		])];
		let lines = render_tree(&roots, GlyphSet::Unicode);
		setup_color(Color::default());
		assert!(lines[0].contains('\x1b'));
		assert!(lines[1].contains('\x1b'));
		assert!(lines.iter().any(|line| line.contains('└')));
	}
}
