//! Golden checks for machine-readable CLI output. These paths must never pass
//! through the human render layer (no ANSI, frames, Emoji, headers or footers).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn snapshot_path(name: &str) -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR"))
		.join("tests/snapshots/format")
		.join(name)
}

fn assert_machine_snapshot(name: &str, stdout: &str) {
	let actual = if stdout.ends_with('\n') { stdout.to_string() } else { format!("{stdout}\n") };
	let path = snapshot_path(name);
	if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
		if let Some(parent) = path.parent() {
			fs::create_dir_all(parent).expect("create snapshot directory");
		}
		fs::write(&path, &actual).expect("write machine snapshot");
		return;
	}
	let expected = fs::read_to_string(&path)
		.unwrap_or_else(|error| panic!("missing snapshot '{}': {error}", path.display()));
	assert_eq!(
		actual.replace("\r\n", "\n"),
		expected.replace("\r\n", "\n"),
		"machine snapshot mismatch: {}",
		path.display()
	);
}

fn run_machine(args: &[&str]) -> String {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	let output = Command::new(env!("CARGO_BIN_EXE_dot"))
		.current_dir(&root)
		.arg("--config")
		.arg(root.join("dot.conf"))
		.args(["--no-color"])
		.args(args)
		.env("APT_CONFIG", root.join("tests/empty-apt.conf"))
		.env("LC_ALL", "C.UTF-8")
		.env("LANG", "C.UTF-8")
		.env("NO_COLOR", "1")
		.env("TERM", "dumb")
		.output()
		.expect("run dot machine command");
	assert!(
		output.status.success(),
		"command failed: {args:?}\nstderr: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
	assert!(!stdout.contains('\x1b'), "ANSI leaked into machine output");
	for glyph in ['╭', '╮', '╰', '╯', '─', '│', '📦', '📋'] {
		assert!(
			!stdout.contains(glyph),
			"render glyph {glyph:?} leaked into machine output"
		);
	}
	stdout
}

#[test]
fn policy_machine_output_is_plain_json_golden() {
	let stdout = run_machine(&["policy", "--machine"]);
	let parsed: serde_json::Value =
		serde_json::from_str(&stdout).expect("policy --machine must be valid JSON");
	assert!(parsed.get("package_files").is_some());
	assert!(parsed.get("pinned_packages").is_some());
	assert_machine_snapshot("machine/policy_machine.json", &stdout);
}

#[test]
fn list_machine_with_empty_cache_emits_no_human_decoration() {
	let stdout = run_machine(&["list", "--machine"]);
	assert!(stdout.is_empty(), "unexpected output: {stdout:?}");
}
