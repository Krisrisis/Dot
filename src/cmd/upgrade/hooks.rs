use std::collections::VecDeque;
use std::io::{BufWriter, Write};
use std::os::fd::{FromRawFd, IntoRawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, close, dup2_raw, fork, pipe};
use rust_apt::raw::quote_string;
use rust_apt::{Marked, Package, Version};

use crate::config::{Config, Paths};
use crate::libdot::needs_configure;
use crate::util::get_pkg_name;
use crate::{debug, t, warn};

/// The subset of APT pre-install hook actions that dot currently models.
enum HookActionKind {
	/// A package will be unpacked from the given `.deb` path.
	Install { filename: String },
	/// A package is only being configured, not unpacked or removed.
	Configure,
	/// A package will be removed or purged.
	Remove,
}

/// A single hook-facing package action derived from the current depcache
/// marks.
struct HookAction<'a> {
	package: Package<'a>,
	kind: HookActionKind,
}

/// Shell builtins and keywords that can legitimately start a hook command even
/// though they are not files on `PATH`.
fn is_shell_builtin(program: &str) -> bool {
	matches!(
		program,
		":" | "."
			| "[" | "break" | "case" | "cd" | "command" | "continue" | "echo" | "eval" | "exec"
			| "exit" | "export" | "false" | "for" | "hash" | "if" | "printf" | "pwd" | "read"
			| "return" | "set" | "shift" | "test" | "trap" | "true" | "type" | "umask" | "unset"
			| "until" | "wait" | "while" | "{" | "!" | "source"
	)
}

/// Returns the missing program of an APT hook command, if any.
///
/// APT loads hooks from `/etc/apt/apt.conf.d`; stale entries (for example
/// `/usr/bin/apt_hook_ubuntu_virt` left behind after removing a vendor
/// package) would otherwise be passed to `/bin/sh -c`, fail with an opaque
/// "not found" message and exit 127, aborting the whole transaction.
pub(crate) fn missing_hook_program(hook: &str) -> Option<String> {
	let program = hook.split_whitespace().next()?.trim_matches(|ch| ch == '"' || ch == '\'');
	if program.is_empty() {
		return None;
	}
	if program.contains('/') {
		return (!Path::new(program).exists()).then(|| program.to_string());
	}
	if is_shell_builtin(program) {
		return None;
	}
	let on_path = std::env::var_os("PATH")
		.map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
		.unwrap_or(false);
	(!on_path).then(|| program.to_string())
}

fn warn_missing_hook(hook: &str, program: &str) {
	warn!(
		"{}",
		t!(
			"hook-missing",
			"hook" => hook,
			"program" => program
		)
	);
}

/// Runs each configured shell hook under `key` and aborts on the first
/// non-zero exit status. Hooks whose program does not exist are skipped with a
/// warning instead of failing the transaction.
pub fn run_scripts(config: &Config, key: &str) -> Result<()> {
	for hook in config.apt.find_vector(key) {
		if let Some(program) = missing_hook_program(&hook) {
			warn_missing_hook(&hook, &program);
			continue;
		}
		debug!("Running {hook}");
		let status = Command::new("sh").arg("-c").arg(&hook).status()?;
		if !status.success() {
			bail!("Hook '{hook}' failed with {status}");
		}
	}
	config.apt.clear(key);
	Ok(())
}

/// Returns the APT hook comparison marker between the currently installed
/// version and the target install version.
fn set_comp<'a>(current: &Option<Version<'a>>, cand: &Version<'a>) -> &'static str {
	let Some(current) = current else {
		return "<";
	};

	match current.cmp(cand) {
		std::cmp::Ordering::Less => "<",
		std::cmp::Ordering::Equal => "=",
		std::cmp::Ordering::Greater => ">",
	}
}

/// Formats the architecture and Multi-Arch fields used by protocol version 3
/// hook payloads.
fn set_multi_arch(version: &Version, hook_ver: i32) -> String {
	if hook_ver < 3 {
		return String::new();
	}

	format!("{} {} ", version.arch(), version.multi_arch_type())
}

/// Looks up the special `now` version used by APT when a package is being
/// removed without an installed candidate entry.
fn get_now_version<'a>(pkg: &Package<'a>) -> Option<Version<'a>> {
	for ver in pkg.versions() {
		for pkg_file in ver.package_files() {
			if pkg_file.archive().is_some_and(|archive| archive == "now") {
				return Some(ver);
			}
		}
	}
	None
}

/// Resolves the filename that should be reported to pre-install hooks for an
/// install-like action.
fn install_filename(pkg: &Package, archive: &Path) -> Option<String> {
	let version = pkg
		.candidate()
		.or_else(|| pkg.installed())
		.or_else(|| get_now_version(pkg))?;
	let filename_record = version.get_record(rust_apt::records::RecordField::Filename)?;

	if filename_record.starts_with('/') {
		return Some(filename_record);
	}

	Some(archive.join(get_pkg_name(&version)).display().to_string())
}

/// Converts the current depcache mark for `pkg` into a hook action when that
/// package should be visible to `DPkg::Pre-Install-Pkgs`.
fn hook_action<'a>(pkg: &Package<'a>, archive: &Path) -> Option<HookAction<'a>> {
	match pkg.marked() {
		Marked::NewInstall
		| Marked::Install
		| Marked::Upgrade
		| Marked::Downgrade
		| Marked::ReInstall => Some(HookAction {
			package: pkg.clone(),
			kind: HookActionKind::Install {
				filename: install_filename(pkg, archive)?,
			},
		}),
		Marked::Remove | Marked::Purge => Some(HookAction {
			package: pkg.clone(),
			kind: HookActionKind::Remove,
		}),
		Marked::Keep if needs_configure(pkg) => Some(HookAction {
			package: pkg.clone(),
			kind: HookActionKind::Configure,
		}),
		_ => None,
	}
}

/// Serializes a single hook action into the versioned `Pre-Install-Pkgs`
/// protocol line consumed by tools like `apt-listchanges`.
fn pkg_info(action: &HookAction<'_>, hook_ver: i32) -> String {
	let mut string = String::new();
	let pkg = &action.package;

	let current_version = pkg.installed().or_else(|| get_now_version(pkg));

	string.push_str(pkg.name());
	string.push(' ');

	if let Some(ver) = current_version.as_ref() {
		string += &format!("{} {}", ver.version(), set_multi_arch(ver, hook_ver));
	} else {
		string += if hook_ver < 3 { "- " } else { "- - none " }
	}

	if let Some(cand) = pkg.candidate() {
		string += &format!(
			"{} {} {}",
			set_comp(&current_version, &cand),
			cand.version(),
			set_multi_arch(&cand, hook_ver),
		);
	} else {
		string += if hook_ver < 3 { "> - " } else { "> - - none " }
	}

	match &action.kind {
		HookActionKind::Install { filename } => {
			string += filename;
			string.push('\n');
		},
		HookActionKind::Configure => string += "**CONFIGURE**\n",
		HookActionKind::Remove => string += "**REMOVE**\n",
	}

	string
}

/// Writes the protocol header and escaped APT configuration tree for versioned
/// pre-install hooks.
fn write_config_info<W: Write>(w: &mut W, config: &Config, hook_ver: i32) -> Result<()> {
	let Some(tree) = config.apt.root_tree() else {
		bail!("{}", t!("upgrade-config-missing"));
	};

	if hook_ver <= 3 {
		writeln!(w, "VERSION {hook_ver}")?;
	} else {
		writeln!(w, "VERSION 3")?;
	}

	let mut stack = VecDeque::new();
	stack.push_back(tree);

	while let Some(node) = stack.pop_back() {
		if let Some(item) = node.sibling() {
			stack.push_back(item);
		}

		if let Some(item) = node.child() {
			stack.push_back(item);
		}

		if let (Some(tag), Some(value)) = (node.full_tag(), node.value())
			&& !value.is_empty()
		{
			let tag_value = format!(
				"{}={}",
				quote_string(&tag, "=\"\n".to_string()),
				quote_string(&value, "\n".to_string())
			);
			debug!("{tag_value}");
			writeln!(w, "{tag_value}",)?;
		}
	}
	writeln!(w)?;
	Ok(())
}

/// Runs `DPkg::Pre-Install-Pkgs`-style hooks and feeds them package action
/// metadata using the APT hook protocol version they requested.
pub fn apt_hook_with_pkgs(config: &Config, pkgs: &Vec<Package>, key: &str) -> Result<()> {
	let archive = config.get_path(&Paths::Archive);
	let actions: Vec<_> = pkgs
		.iter()
		.filter_map(|pkg| hook_action(pkg, &archive))
		.collect();

	for hook in config.apt.find_vector(key) {
		let Some(prog) = hook.split_whitespace().next() else {
			continue;
		};
		if let Some(program) = missing_hook_program(&hook) {
			warn_missing_hook(&hook, &program);
			continue;
		}

		let hook_ver = config
			.apt
			.int(&format!("DPkg::Tools::Options::{prog}::VERSION"), 1);

		let info_fd = config
			.apt
			.int(&format!("DPkg::Tools::Options::{prog}::InfoFD"), 0);

		debug!("{prog} is version {hook_ver} on fd {info_fd}");

		debug!("Forking Child for '{hook}'");
		let (statusfd, writefd) = pipe()?;

		match unsafe { fork()? } {
			ForkResult::Child => {
				close(writefd.into_raw_fd())?;
				// Keep the duplicated fd alive until exec so the hook can read
				// APT_HOOK_INFO_FD.
				let _info_fd = unsafe { dup2_raw(&statusfd, info_fd)? };

				debug!("From Child");
				let mut command = Command::new("/bin/sh");
				command
					.arg("-c")
					.arg(&hook)
					.env("APT_HOOK_INFO_FD", info_fd.to_string());
				if key == "DPkg::Pre-Install-Pkgs" && rust_apt::util::apt_is_locked() {
					command.env("DPKG_FRONTEND_LOCKED", "true");
				}

				debug!("Exec {command:?}");
				return Err(command.exec().into());
			},
			ForkResult::Parent { child } => {
				let file = unsafe { std::fs::File::from_raw_fd(writefd.into_raw_fd()) };
				let mut w = BufWriter::new(file);

				if hook_ver >= 2 {
					write_config_info(&mut w, config, hook_ver)?;
					debug!("Writing action data into child");
					for action in &actions {
						let line = pkg_info(action, hook_ver);
						debug!("{line}");
						write!(w, "{line}")?;
					}
				} else {
					debug!("Writing install filenames into child");
					for action in &actions {
						let HookActionKind::Install { filename } = &action.kind else {
							continue;
						};
						debug!("{filename}");
						writeln!(w, "{filename}")?;
					}
				}
				w.flush()?;
				// Must drop the pipe or the child may hang
				drop(w);
				debug!("Waiting for Child");

				// Wait for the child process to finish and get its exit code
				match waitpid(child, None)? {
					WaitStatus::Exited(_, 0) => {},
					WaitStatus::Exited(_, exit_code) => {
						bail!("Hook '{hook}' exited with status {exit_code}");
					},
					WaitStatus::Signaled(_, signal, _) => {
						bail!("Hook '{hook}' was terminated by {signal}");
					},
					status => bail!("Hook '{hook}' ended unexpectedly: {status:?}"),
				}
			},
		}
	}

	config.apt.clear(key);
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn missing_hook_programs_are_detected_before_running() {
		assert!(missing_hook_program("/usr/bin/apt_hook_ubuntu_virt_missing").is_some());
		assert!(missing_hook_program("/usr/bin/apt_hook_ubuntu_virt_missing --apt").is_some());
		assert!(missing_hook_program("definitely-not-a-real-hook-command --flag").is_some());
	}

	#[test]
	fn existing_and_builtin_hooks_are_not_skipped() {
		assert!(missing_hook_program("/bin/sh -c true").is_none());
		assert!(missing_hook_program("sh -c 'echo hi'").is_none());
		assert!(missing_hook_program("exit 0").is_none());
		assert!(missing_hook_program("true").is_none());
		assert!(missing_hook_program("  ").is_none());
	}

	#[test]
	fn configured_missing_hooks_are_skipped_without_failing() {
		let config = Config::default();
		config.apt.set(
			"DPkg::Pre-Install-Pkgs::",
			"/usr/bin/apt_hook_ubuntu_virt_missing",
		);
		let pkgs: Vec<Package<'_>> = Vec::new();
		assert!(apt_hook_with_pkgs(&config, &pkgs, "DPkg::Pre-Install-Pkgs").is_ok());

		config
			.apt
			.set("DPkg::Pre-Invoke::", "/nonexistent/dot-missing-hook --flag");
		assert!(run_scripts(&config, "DPkg::Pre-Invoke").is_ok());
	}
}
