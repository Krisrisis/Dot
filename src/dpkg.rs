use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, IsTerminal, Read, Write, stdin, stdout};
use std::os::fd::{AsFd, AsRawFd, IntoRawFd, OwnedFd, RawFd};

use anyhow::{Context, Result, anyhow, bail};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::libc::{TIOCGWINSZ, TIOCSWINSZ, winsize};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::forkpty;
use nix::sys::signal::{self, SigHandler};
use nix::sys::termios::{SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{close, dup, dup2_stdin, pipe};
use nix::{ioctl_read_bad, ioctl_write_ptr_bad};
use regex::RegexBuilder;
use rust_apt::Cache;
use rust_apt::progress::{AcquireProgress, InstallProgress};

use crate::config::{Config, Theme, color};
use crate::progress::{Progress, ProgressMessage, ProgressStep};
use crate::render::capability::GlyphSet;
use crate::render::steps::status_line;
use crate::terminal::use_enhanced_ui;
use crate::{debug, dprog, t};

// const CURSER_UP: &'static str = "\x1b[1A";
// const CURSER_DOWN: &'static str = "\x1b[1B";
// const CURSER_FORWARD: &'static str = "\x1b[1C";
// const CURSER_BACK: &'static str = "\x1b[1D";
// const CLEAR_LINE: &'static str = "\x1b[2k";
// const CLEAR: &'static str = "\x1b[2J";
// const CLEAR_FROM_CURRENT_TO_END: &'static str = "\x1b[K";
// const BACKSPACE: &'static str = "\x08";
// const HOME: &'static str = "\x1b[H";
const ENABLE_BRACKETED_PASTE: &str = "\x1b[?2004h";
// const DISABLE_BRACKETED_PASTE: &'static str = "\x1b[?2004l";
const ENABLE_ALT_SCREEN: &str = "\x1b[?1049h";
const DISABLE_ALT_SCREEN: &str = "\x1b[?1049l";
// const SHOW_CURSOR: &'static str = "\x1b[?25h";
// const HIDE_CURSOR: &'static str = "\x1b[?25l";
// const SET_CURSER: &'static str = "\x1b[?1l";
const SAVE_TERM: &str = "\x1b[22;0;0t";
const RESTORE_TERM: &str = "\x1b[23;0;0t";
// const APPLICATION_KEYPAD: &'static str = "\x1b=";
// const NORMAL_KEYPAD: &'static str = "\x1b>";
// const CR: &'static str = "\r";
// const LF: &'static str = "\n";
// const CRLF: &'static str = "\r\n";

static mut CHILD_FD: i32 = 0;
const STDIN_FD: i32 = 0;

// Define the ioctl read call for TIOCGWINSZ
ioctl_read_bad!(tiocgwinsz, TIOCGWINSZ, winsize);
// Define the ioctl write call for TIOCSWINSZ
ioctl_write_ptr_bad!(tiocswinsz, TIOCSWINSZ, winsize);

/// Get Terminal Size from stdin
unsafe fn get_winsize() -> winsize {
	let mut ws = winsize {
		ws_row: 24,
		ws_col: 80,
		ws_xpixel: 0,
		ws_ypixel: 0,
	};
	let _ = unsafe { tiocgwinsz(STDIN_FD, &mut ws) };
	ws
}

extern "C" fn sigwinch_passthrough(_: i32) {
	unsafe {
		// Get Terminal Size from stdin.
		let ws = get_winsize();
		// Set Terminal Size for pty.
		let _ = tiocswinsz(CHILD_FD, &ws);
	}
}

struct SigwinchGuard(SigHandler);

impl SigwinchGuard {
	fn install(master: RawFd) -> Result<Self> {
		unsafe {
			CHILD_FD = master;
			Ok(Self(signal::signal(
				signal::SIGWINCH,
				SigHandler::Handler(sigwinch_passthrough),
			)?))
		}
	}
}

impl Drop for SigwinchGuard {
	fn drop(&mut self) { let _ = unsafe { signal::signal(signal::SIGWINCH, self.0) }; }
}

struct PtyInputGuard(Termios);

impl PtyInputGuard {
	fn new() -> Result<Self> {
		let original = tcgetattr(stdin())?;
		let output_flags = original.output_flags;
		let mut raw_input = original.clone();
		cfmakeraw(&mut raw_input);
		raw_input.output_flags = output_flags;
		tcsetattr(stdin(), SetArg::TCSANOW, &raw_input)?;
		Ok(Self(original))
	}
}

impl Drop for PtyInputGuard {
	fn drop(&mut self) { let _ = tcsetattr(stdin(), SetArg::TCSANOW, &self.0); }
}

pub fn run_install(
	cache: Cache,
	config: &Config,
	versions: &HashMap<String, String>,
	step: Option<ProgressStep>,
) -> Result<()> {
	debug!("run_install");
	// Keep the frontend lock in the parent, but let dpkg acquire its own lock.
	if rust_apt::util::apt_is_locked() {
		rust_apt::util::apt_unlock_inner();
	}

	let (statusfd, writefd) = pipe()?;
	fcntl(&statusfd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
	let input = if stdin().is_terminal() { None } else { Some(dup(stdin())?) };

	debug!("forking");
	let window_size = unsafe { get_winsize() };
	match unsafe { forkpty(&window_size, None)? } {
		nix::pty::ForkptyResult::Child => {
			drop(statusfd);
			// Do not run any apt scripts here; dot runs them in the parent.
			config.apt.clear("DPkg::Pre-Invoke");
			config.apt.clear("DPkg::Post-Invoke");
			config.apt.clear("DPkg::Pre-Install-Pkgs");

			let child_result = (|| -> Result<()> {
				// Keep the original non-terminal stdin, including EOF.
				if let Some(input) = input {
					dup2_stdin(input)?;
				}
				let mut progress = AcquireProgress::apt();

				let mut inst_progress = InstallProgress::fd(writefd.as_raw_fd());

				cache.commit(&mut progress, &mut inst_progress)?;
				close(writefd.into_raw_fd())?;

				stdout().flush()?;
				std::io::stderr().flush()?;
				Ok(())
			})();

			if let Err(err) = child_result {
				crate::error!("{}", t!("dpkg-child-failed", "error" => format!("{err:?}")));
				std::process::exit(1);
			}

			std::process::exit(0);
		},
		nix::pty::ForkptyResult::Parent { child, master } => {
			drop(input);
			let _input_mode = if stdin().is_terminal() && !use_enhanced_ui(config) {
				Some(PtyInputGuard::new()?)
			} else {
				None
			};
			let mut pty = Pty::new(writefd, statusfd, master, versions.clone())?;

			let mut progress = Progress::install(config)?;
			if let Some(step) = step {
				progress.set_step(step);
			}
			progress.set_position(0);
			progress.set_length(100);
			let glyphs = progress.glyphs();
			progress.print(&status_line("Ready", &t!("progress-install-title"), glyphs))?;

			while pty.listen_to_child(config, &mut progress)? {}
			check_wait_status(waitpid(child, None)?)?;

			progress.finish();
			progress.render()?;
			progress.clean_up()?;
		},
	}

	Ok(())
}

fn check_wait_status(status: WaitStatus) -> Result<()> {
	match status {
		WaitStatus::Exited(_, 0) => Ok(()),
		WaitStatus::Exited(_, code) => bail!("{}", t!("dpkg-exit", "code" => code)),
		WaitStatus::Signaled(_, signal, _) => {
			bail!("{}", t!("dpkg-exit", "code" => 128 + signal as i32))
		},
		status => bail!("Unexpected dpkg wait status: {status:?}"),
	}
}

enum PtyStr<'a> {
	Str(&'a str),
	Bytes(&'a [u8]),
	None,
	Eof,
}

pub struct Pty {
	status: File,
	_sigwinch: SigwinchGuard,
	pty: File,
	stdin: File,
	versions: HashMap<String, String>,
	emitted_status: HashSet<String>,
	status_buf: [u8; 4096],
	status_pending: Vec<u8>,
	pty_buf: [u8; 4096],
	status_open: bool,
	stdin_open: bool,
}

impl Pty {
	fn new(
		writefd: OwnedFd,
		statusfd: OwnedFd,
		master: OwnedFd,
		versions: HashMap<String, String>,
	) -> Result<Pty> {
		// This is for the Parent, close the write end of the pipe.
		drop(writefd);

		let stdin = File::from(dup(std::io::stdin())?);
		let master_fd = master.as_raw_fd();

		Ok(Pty {
			status: File::from(statusfd),
			_sigwinch: SigwinchGuard::install(master_fd)?,
			pty: File::from(master),
			stdin,
			versions,
			emitted_status: HashSet::new(),
			status_buf: [0u8; 4096],
			status_pending: Vec::new(),
			pty_buf: [0u8; 4096],
			status_open: true,
			stdin_open: std::io::stdin().is_terminal(),
		})
	}

	fn read_master(&mut self, config: &Config, progress: &mut Progress) -> Result<bool> {
		match read_fd(&mut self.pty, &mut self.pty_buf)? {
			PtyStr::Bytes(bytes) => {
				if !progress.hidden() {
					progress.hide()?;
				}

				dprog!(config, progress, "pty", "{bytes:?}");
				stdout().write_all(bytes)?;
				stdout().flush()?;
				Ok(true)
			},
			PtyStr::Str(string) => {
				if !progress.hidden()
				// Determine if it's proper to hide the progress.
				&& [SAVE_TERM, ENABLE_BRACKETED_PASTE, ENABLE_ALT_SCREEN]
					.iter()
					.any(|code| string.contains(code))
				{
					progress.hide()?;
				}

				if progress.hidden() {
					dprog!(config, progress, "pty", "{string:?}");
					write!(stdout(), "{string}")?;
					stdout().flush()?;

					if [RESTORE_TERM, DISABLE_ALT_SCREEN]
						.iter()
						.any(|code| string.contains(code))
						&& !string.contains(ENABLE_ALT_SCREEN)
					{
						progress.unhide()?;
					}

					// Don't attempt to write anything if we already wrote
					// rawline
					return Ok(true);
				}

				for line in string.lines() {
					dprog!(config, progress, "pty", "{line:?}");

					if line.trim().is_empty() || check_spam(line) {
						continue;
					}

					// Occasionally there is a line which comes through
					if line.ends_with('\r') {
						continue;
					}

					// Sometimes just a percentage comes through "35%"
					if line.chars().nth(2).is_some_and(|c| c == '%') {
						continue;
					}

					// Plain output replaces dpkg's default progress lines with
					// structured status lines from the status fd. Unmapped
					// packages and real errors keep the safe original/formatted
					// text.
					if progress.is_plain() && suppress_plain_progress_line(line, &self.versions) {
						dprog!(config, progress, "pty", "filtered {line:?}");
						continue;
					}

					progress.print(&msg_formatter(line))?;
				}
				Ok(true)
			},
			PtyStr::None => Ok(true),
			PtyStr::Eof => Ok(false),
		}
	}

	fn read_status(&mut self, config: &Config, progress: &mut Progress) -> Result<bool> {
		let read = match self.status.read(&mut self.status_buf) {
			Ok(0) => {
				if !self.status_pending.is_empty() {
					let line = std::mem::take(&mut self.status_pending);
					self.process_status_line(config, progress, &line)?;
				}
				return Ok(false);
			},
			Ok(read) => read,
			Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
				return Ok(true);
			},
			Err(err) => return Err(err.into()),
		};

		self.status_pending
			.extend_from_slice(&self.status_buf[..read]);

		while let Some(newline) = self.status_pending.iter().position(|byte| *byte == b'\n') {
			let line = self.status_pending.drain(..=newline).collect::<Vec<_>>();
			self.process_status_line(config, progress, &line)?;
		}

		Ok(true)
	}

	fn process_status_line(
		&mut self,
		config: &Config,
		progress: &mut Progress,
		line: &[u8],
	) -> Result<()> {
		let Ok(line) = std::str::from_utf8(line) else {
			bail!("{}", t!("dpkg-status-utf8"));
		};
		let line = line.trim_end();
		if line.is_empty() {
			return Ok(());
		}

		let status = DpkgStatus::try_from(line)?;
		dprog!(config, progress, "statusfd", "{status:?}");

		// For ConfFile specifically, set raw
		if status.status_type == DpkgStatusType::ConfFile {
			progress.hide()?;
		// For all other status unset raw
		} else if progress.hidden() {
			progress.unhide()?;
		}
		progress.set_position(status.percent);
		// libapt emits dpkg-exec bookkeeping between package events. Keep the
		// last real package visible instead of replacing it with that marker.
		if status.pkg_name != "dpkg-exec" {
			progress.set_item(status.pkg_name.clone());
			let theme = if status.status_type == DpkgStatusType::Error {
				Theme::Error
			} else {
				Theme::Primary
			};
			progress.set_message(
				ProgressMessage::new(
					format!("{}: ", t!("progress-status")),
					vec![status.status.clone()],
				)
				.theme(theme),
			);
		}
		progress.render()?;

		if progress.is_plain()
			&& !progress.hidden()
			&& status.status_type == DpkgStatusType::Status
			&& status.pkg_name != "dpkg-exec"
		{
			let glyphs = progress.glyphs();
			if let Some(formatted) =
				format_status_event(&status.pkg_name, &status.status, &self.versions, glyphs)
				&& self.emitted_status.insert(formatted.clone())
			{
				progress.print(&formatted)?;
				progress.render()?;
			}
		}
		Ok(())
	}

	fn poll(&self) -> Result<Vec<RawFd>> {
		// Level-triggered poll keeps unread data and EOF ready until consumed.
		let mut fds = vec![PollFd::new(self.pty.as_fd(), PollFlags::POLLIN)];
		if self.status_open {
			fds.push(PollFd::new(self.status.as_fd(), PollFlags::POLLIN));
		}
		if self.stdin_open {
			fds.push(PollFd::new(self.stdin.as_fd(), PollFlags::POLLIN));
		}

		loop {
			match poll(&mut fds, PollTimeout::NONE) {
				Ok(_) => break,
				Err(Errno::EINTR) => continue,
				Err(err) => return Err(err.into()),
			}
		}

		Ok(fds
			.iter()
			.filter(|fd| fd.any() == Some(true))
			.map(|fd| fd.as_fd().as_raw_fd())
			.collect())
	}

	fn stdin_to_pty(&mut self) -> Result<bool> {
		let mut buffer = [0u8; 4096];
		match read_fd(&mut self.stdin, &mut buffer)? {
			PtyStr::Str(input) => {
				write!(self.pty, "{input}")?;
				Ok(true)
			},
			PtyStr::Bytes(input) => {
				self.pty.write_all(input)?;
				Ok(true)
			},
			PtyStr::None => Ok(true),
			PtyStr::Eof => {
				self.stdin_open = false;
				Ok(true)
			},
		}
	}

	fn listen_to_child(&mut self, config: &Config, progress: &mut Progress) -> Result<bool> {
		let ready = self.poll().context(t!("dpkg-poll"))?;

		dprog!(config, progress, "pty", "ready fds: {ready:?}");

		let context = t!("dpkg-read-status");
		if ready.contains(&self.status.as_raw_fd()) {
			self.status_open = self.read_status(config, progress).context(context)?;
		}

		if ready.contains(&self.pty.as_raw_fd()) {
			return self
				.read_master(config, progress)
				.context(t!("dpkg-read-pty"));
		}

		if ready.contains(&self.stdin.as_raw_fd()) {
			return self.stdin_to_pty().context(t!("dpkg-write-pty"));
		}

		Ok(true)
	}
}

fn msg_formatter(line: &str) -> String {
	let mut ret = String::new();

	let replace = [
		("Removing", t!("dpkg-removing"), Theme::Error),
		("Unpacking", t!("dpkg-unpacking"), Theme::Primary),
		("Setting up", t!("dpkg-setting-up"), Theme::Primary),
		("Processing", t!("dpkg-processing"), Theme::Primary),
	];

	for (header, change, theme) in replace {
		if !line.starts_with(header) {
			continue;
		}

		ret = line.replace(header, &color::color!(theme, &change))
	}

	if ret.ends_with("...") {
		ret = ret.replace("...", "")
	}

	if ret.is_empty() {
		return line.trim().to_string();
	}

	let regex = RegexBuilder::new(r"\(([^)]+)\)")
		.case_insensitive(true)
		.build()
		.unwrap();

	regex
		.replace_all(&ret, |caps: &regex::Captures| color::ver!(&caps[1]))
		.trim()
		.to_string()
}

fn check_spam(line: &str) -> bool {
	[
		"Nothing to fetch",
		"(Reading database",
		"Selecting previously unselected package",
		"Preparing to unpack",
	]
	.iter()
	.any(|spam| line.contains(spam))
}

fn read_fd<'a>(file: &mut File, buffer: &'a mut [u8]) -> Result<PtyStr<'a>> {
	let sized_buf = loop {
		match file.read(buffer) {
			Ok(0) => return Ok(PtyStr::Eof),
			Ok(num) => break &buffer[..num],
			Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
			Err(ref e) if e.kind() == ErrorKind::WouldBlock => return Ok(PtyStr::None),
			Err(ref e) if e.raw_os_error() == Some(nix::libc::EIO) => return Ok(PtyStr::Eof),
			Err(e) => return Err(anyhow!(e)),
		}
	};

	match std::str::from_utf8(sized_buf) {
		Ok(string) => Ok(PtyStr::Str(string)),
		Err(_) => Ok(PtyStr::Bytes(sized_buf)),
	}
}

/// True when a raw dpkg PTY progress line is replaced by structured status
/// events in Plain mode. Unmapped packages fall back to the raw safe text.
fn suppress_plain_progress_line(line: &str, versions: &HashMap<String, String>) -> bool {
	let trimmed = line.trim_start();
	for prefix in ["Unpacking ", "Setting up "] {
		if let Some(rest) = trimmed.strip_prefix(prefix) {
			let token = rest.split_whitespace().next().unwrap_or("");
			let base = token.split(':').next().unwrap_or(token).trim();
			return versions.contains_key(base);
		}
	}
	if let Some(rest) = trimmed.strip_prefix("Processing ") {
		if trimmed.starts_with("Processing triggers for") {
			return true;
		}
		let token = rest.split_whitespace().next().unwrap_or("");
		let base = token.split(':').next().unwrap_or(token).trim();
		return versions.contains_key(base);
	}
	false
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstallPhase {
	Unpacked,
	Configured,
}

impl InstallPhase {
	fn label(self) -> String {
		match self {
			Self::Unpacked => t!("dpkg-status-unpacked"),
			Self::Configured => t!("dpkg-status-configured"),
		}
	}
}

fn status_phase(status_text: &str) -> Option<InstallPhase> {
	let text = status_text.trim_start().to_ascii_lowercase();
	if text.starts_with("unpacking") || text.starts_with("unpacked") {
		Some(InstallPhase::Unpacked)
	} else if text.starts_with("setting up")
		|| text.starts_with("configuring")
		|| text.starts_with("configured")
		|| text.starts_with("installed")
	{
		Some(InstallPhase::Configured)
	} else {
		None
	}
}

/// Converts a dpkg status event into a structured `[ OK ]` line using versions
/// supplied by the summary. Returns `None` for unmapped packages or phases
/// that do not map to unpacked/configured.
pub(crate) fn format_status_event(
	package: &str,
	status_text: &str,
	versions: &HashMap<String, String>,
	glyphs: GlyphSet,
) -> Option<String> {
	let base = package.split(':').next().unwrap_or(package).trim();
	if base.is_empty() {
		return None;
	}
	let version = versions.get(package).or_else(|| versions.get(base))?;
	let phase = status_phase(status_text)?;
	Some(status_line(
		"OK",
		&format!("{base} {version} ({})", phase.label()),
		glyphs,
	))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DpkgStatusType {
	Status,
	Error,
	ConfFile,
}

#[derive(Debug)]
struct DpkgStatus {
	status_type: DpkgStatusType,
	pkg_name: String,
	percent: u64,
	status: String,
}

impl TryFrom<&str> for DpkgStatus {
	type Error = anyhow::Error;

	fn try_from(value: &str) -> std::result::Result<Self, Self::Error> {
		let mut fields = value.splitn(4, ':');
		let status_type = match fields.next() {
			Some("pmstatus") => DpkgStatusType::Status,
			Some("pmerror") => DpkgStatusType::Error,
			Some("pmconffile") => DpkgStatusType::ConfFile,
			_ => bail!("Invalid dpkg status: {value:?}"),
		};
		let Some(pkg_name) = fields.next() else {
			bail!("Invalid dpkg status: {value:?}");
		};
		let Some(percent) = fields.next() else {
			bail!("Invalid dpkg status: {value:?}");
		};
		let Some(status) = fields.next() else {
			bail!("Invalid dpkg status: {value:?}");
		};

		Ok(DpkgStatus {
			status_type,
			pkg_name: pkg_name.into(),
			percent: percent
				.parse::<f64>()
				.with_context(|| format!("Invalid dpkg status: {value:?}"))?
				as u64,
			status: status.into(),
		})
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;

	use nix::sys::signal::Signal;
	use nix::unistd::Pid;

	use super::{DpkgStatus, check_wait_status, format_status_event, suppress_plain_progress_line};
	use crate::render::capability::GlyphSet;
	use crate::render::steps::status_line;
	use crate::render::test_support::assert_snapshot;
	use crate::steps::{StepKind, StepPlan, StepTracker};
	use crate::t;

	fn demo_versions() -> HashMap<String, String> {
		HashMap::from([
			("demo".to_string(), "1.0".to_string()),
			("libc6".to_string(), "2.39-0ubuntu8.3".to_string()),
		])
	}

	#[test]
	fn invalid_dpkg_status_is_an_error() {
		assert!(DpkgStatus::try_from("pmstatus:demo").is_err());
		assert!(DpkgStatus::try_from("unexpected:demo:50:working").is_err());
	}

	#[test]
	fn signaled_dpkg_is_an_error() {
		let status = nix::sys::wait::WaitStatus::Signaled(Pid::from_raw(1), Signal::SIGTERM, false);

		assert!(check_wait_status(status).is_err());
	}

	#[test]
	fn format_status_event_snapshots_unicode_and_ascii() {
		let versions = demo_versions();
		let events = [
			("demo", "Unpacking demo (1.0) ..."),
			("demo", "Setting up demo (1.0) ..."),
			(
				"libc6:amd64",
				"Configuring libc6:amd64 (2.39-0ubuntu8.3) ...",
			),
			("libc6:amd64", "Installed libc6:amd64 (2.39-0ubuntu8.3)"),
		];
		let unicode = events
			.iter()
			.filter_map(|(package, text)| {
				format_status_event(package, text, &versions, GlyphSet::Unicode)
			})
			.collect::<Vec<_>>();
		assert_eq!(
			unicode,
			vec![
				"[ OK ] demo 1.0 (unpacked) ,",
				"[ OK ] demo 1.0 (configured) ,",
				"[ OK ] libc6 2.39-0ubuntu8.3 (configured) ,",
				"[ OK ] libc6 2.39-0ubuntu8.3 (configured) ,",
			]
		);
		assert_snapshot(
			"dpkg/status_events_unicode.txt",
			&format!("{}\n", unicode.join("\n")),
		);

		let ascii = events
			.iter()
			.filter_map(|(package, text)| {
				format_status_event(package, text, &versions, GlyphSet::Ascii)
			})
			.collect::<Vec<_>>();
		assert_eq!(
			ascii,
			vec![
				"[OK] demo 1.0 (unpacked) ,",
				"[OK] demo 1.0 (configured) ,",
				"[OK] libc6 2.39-0ubuntu8.3 (configured) ,",
				"[OK] libc6 2.39-0ubuntu8.3 (configured) ,",
			]
		);
		assert_snapshot(
			"dpkg/status_events_ascii.txt",
			&format!("{}\n", ascii.join("\n")),
		);

		// Unknown packages and non-final phases fall back to raw output.
		assert_eq!(
			format_status_event(
				"unknown",
				"Unpacking unknown (1.0) ...",
				&versions,
				GlyphSet::Unicode
			),
			None
		);
		assert_eq!(
			format_status_event(
				"demo",
				"Removing demo (1.0) ...",
				&versions,
				GlyphSet::Unicode
			),
			None
		);
		assert_eq!(
			format_status_event(
				"demo",
				"Preparing to unpack demo (1.0) ...",
				&versions,
				GlyphSet::Unicode
			),
			None
		);
	}

	#[test]
	fn plain_mode_filters_only_mapped_default_progress_lines() {
		let versions = demo_versions();
		assert!(suppress_plain_progress_line(
			"Unpacking demo (1.0) ...",
			&versions
		));
		assert!(suppress_plain_progress_line(
			"Setting up demo:amd64 (1.0) ...",
			&versions
		));
		assert!(suppress_plain_progress_line(
			"Processing triggers for man-db (2.12) ...",
			&versions
		));
		assert!(suppress_plain_progress_line(
			"Processing demo (1.0) ...",
			&versions
		));

		assert!(!suppress_plain_progress_line(
			"Unpacking unknown-pkg (1.0) ...",
			&versions
		));
		assert!(!suppress_plain_progress_line(
			"Setting up unknown-pkg (1.0) ...",
			&versions
		));
		assert!(!suppress_plain_progress_line(
			"dpkg: error processing archive demo.deb (--install):",
			&versions
		));
		assert!(!suppress_plain_progress_line(
			"E: Sub-process /usr/bin/dpkg returned an error code (1)",
			&versions
		));
		assert!(!suppress_plain_progress_line(
			"Configuration file '/etc/demo.conf'",
			&versions
		));
	}

	#[test]
	fn install_phase_snapshot_uses_plan_ready_and_status_lines() {
		let versions = demo_versions();
		for (glyphs, name) in [
			(GlyphSet::Unicode, "dpkg/install_phase_unicode.txt"),
			(GlyphSet::Ascii, "dpkg/install_phase_ascii.txt"),
		] {
			let mut tracker = StepTracker::new(StepPlan::transaction(false, false, false));
			tracker.advance(StepKind::Dependency).unwrap();
			tracker.advance(StepKind::Review).unwrap();
			tracker.advance(StepKind::Download).unwrap();
			let install = tracker.advance(StepKind::Install).unwrap();
			let done = tracker.advance(StepKind::Done).unwrap();
			let mut lines = vec![install.header(glyphs), String::new()];
			lines.push(status_line("Ready", &t!("progress-install-title"), glyphs));
			lines.push(
				format_status_event("demo", "Unpacking demo (1.0) ...", &versions, glyphs).unwrap(),
			);
			lines.push(
				format_status_event("demo", "Setting up demo (1.0) ...", &versions, glyphs)
					.unwrap(),
			);
			lines.push(String::new());
			lines.push(done.header(glyphs));
			assert_snapshot(name, &format!("{}\n", lines.join("\n")));
		}
	}
}
