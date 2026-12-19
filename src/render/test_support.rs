//! Golden snapshot helper for render tests. No runtime dependency is added.

use std::fs;
use std::path::PathBuf;

pub fn assert_snapshot(name: &str, actual: &str) {
	let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
		.join("tests/snapshots/format")
		.join(name);
	let actual = normalize(actual);

	if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
		if let Some(parent) = path.parent() {
			fs::create_dir_all(parent).expect("create snapshot directory");
		}
		fs::write(&path, &actual).expect("write snapshot");
		return;
	}

	let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
		panic!(
			"missing snapshot '{}': {error}. Run `UPDATE_SNAPSHOTS=1 cargo test render::` to \
			 generate it.",
			path.display()
		)
	});
	assert_eq!(
		normalize(&expected),
		actual,
		"snapshot mismatch: {}",
		path.display()
	);
}

fn normalize(text: &str) -> String {
	let mut normalized = text.replace("\r\n", "\n");
	if !normalized.ends_with('\n') {
		normalized.push('\n');
	}
	normalized
}
