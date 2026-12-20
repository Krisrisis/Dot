//! Runtime compatibility checks that need the compiled binary.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(label: &str) -> PathBuf {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_nanos();
	let dir =
		std::env::temp_dir().join(format!("dot-compat-{label}-{}-{nanos}", std::process::id()));
	fs::create_dir_all(&dir).unwrap();
	dir
}

#[test]
fn legacy_history_env_falls_back_silently() {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	let legacy_history = temp_dir("legacy-history-env");
	let output = Command::new(env!("CARGO_BIN_EXE_dot"))
		.current_dir(&root)
		.args([
			"--config",
			root.join("dot.conf").to_str().unwrap(),
			"--color",
			"never",
			"history",
		])
		.env_remove("DOT_HISTORY_DIR")
		.env("NALA_HISTORY_DIR", &legacy_history)
		.env("LC_ALL", "C.UTF-8")
		.env("LANG", "C.UTF-8")
		.env("TERM", "dumb")
		.env("NO_COLOR", "1")
		.output()
		.expect("run dot history with legacy env");
	assert!(
		output.status.success(),
		"stderr: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
	assert!(stderr.is_empty(), "legacy env must not warn: {stderr}");
	let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
	assert!(!stdout.contains('\x1b'));
	fs::remove_dir_all(legacy_history).unwrap();
}

#[test]
fn broken_config_error_is_plain_and_not_colored_with_control_sequences() {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	let dir = temp_dir("broken-config");
	let broken = dir.join("broken.conf");
	fs::write(&broken, "[dot]\nunknown_field = true\n").unwrap();
	let output = Command::new(env!("CARGO_BIN_EXE_dot"))
		.current_dir(&root)
		.args([
			"--config",
			broken.to_str().unwrap(),
			"--color",
			"never",
			"list",
		])
		.env("LC_ALL", "C.UTF-8")
		.env("LANG", "C.UTF-8")
		.env("TERM", "dumb")
		.env("NO_COLOR", "1")
		.output()
		.expect("run dot with broken config");
	assert!(!output.status.success());
	let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
	assert!(!stderr.contains('\x1b'));
	assert!(stderr.contains("unknown_field"));
	assert!(stderr.contains("Error"));
	fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dot_without_arguments_prints_banner_without_history_migration_noise() {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	let legacy_history = temp_dir("no-args-history");
	let output = Command::new(env!("CARGO_BIN_EXE_dot"))
		.current_dir(&root)
		.args(["--config", root.join("dot.conf").to_str().unwrap()])
		.env_remove("DOT_HISTORY_DIR")
		.env("NALA_HISTORY_DIR", &legacy_history)
		.env("LC_ALL", "C.UTF-8")
		.env("LANG", "C.UTF-8")
		.env("TERM", "dumb")
		.env("NO_COLOR", "1")
		.output()
		.expect("run dot without arguments");
	assert!(output.status.success(), "bare dot must exit successfully");
	let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
	assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
	let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
	assert!(
		stdout.contains(env!("CARGO_PKG_VERSION")),
		"missing version: {stdout}"
	);
	assert!(stdout.contains("___"), "missing 3D wordmark: {stdout}");
	assert!(
		!stdout.contains("Usage: dot"),
		"banner must not print help: {stdout}"
	);
	assert!(!stdout.contains('\x1b'), "NO_COLOR output must be plain");
	fs::remove_dir_all(legacy_history).unwrap();
}

#[test]
fn help_starts_with_a_title_and_hides_the_upstream_about_line() {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	for args in [vec!["--help"], vec!["help"], vec!["-h"]] {
		let output = Command::new(env!("CARGO_BIN_EXE_dot"))
			.current_dir(&root)
			.args(["--config", root.join("dot.conf").to_str().unwrap()])
			.args(&args)
			.env("LC_ALL", "C.UTF-8")
			.env("LANG", "C.UTF-8")
			.env("TERM", "dumb")
			.env("NO_COLOR", "1")
			.output()
			.expect("run dot help");
		assert!(
			output.status.success(),
			"stderr: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
		assert!(
			stdout.starts_with('\n'),
			"help must start with a separating blank line: {stdout:?}"
		);
		assert!(stdout.contains("dot Help"), "missing help title: {stdout}");
		assert!(
			!stdout.contains("Commandline front-end for libapt-pkg"),
			"upstream about line leaked into help: {stdout}"
		);
		assert!(stdout.contains("Usage: dot"));
		assert!(!stdout.contains('\x1b'), "NO_COLOR help must be plain");
	}
}

#[test]
fn version_and_help_outputs_do_not_contain_legacy_nala_strings() {
	let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
	for flag in ["--version", "--help"] {
		let output = Command::new(env!("CARGO_BIN_EXE_dot"))
			.current_dir(&root)
			.args(["--config", root.join("dot.conf").to_str().unwrap(), flag])
			.env("LC_ALL", "C.UTF-8")
			.env("LANG", "C.UTF-8")
			.env("TERM", "dumb")
			.env("NO_COLOR", "1")
			.output()
			.expect("run dot");
		let text = format!(
			"{}{}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		)
		.to_lowercase();
		assert!(
			!text.contains("nala"),
			"{flag} contains legacy nala: {text}"
		);
	}
}
