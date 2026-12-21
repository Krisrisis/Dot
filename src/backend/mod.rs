//! Rust APT backend — stage 1 (introduced in 0.20.0).
//!
//! 0.20.0 is the start of replacing the libapt/rust-apt capability layer with
//! native Rust. The module map is documented in the module sources; the README
//! describes the 0.20.0 boundary and the upgrade path.
//!
//! Stage 1 implements, verifies and uses:
//! * source list parsing (`sources.rs`)
//! * `Packages` index parsing (`packages.rs`)
//! * Debian version parsing/comparison (`version.rs`)
//! * Release metadata parsing and SHA-256 verification (`release.rs`)
//! * dpkg status database reader (`state.rs`)
//!
//! Everything else (dependency solving, downloading/index fetching with
//! signature verification, installation) still delegates to libapt/rust-apt
//! and dpkg. `resolver.rs` and `installer.rs` define the switchable boundary.
//!
//! The frontend can select the backend with `DOT_BACKEND=auto|rust|legacy`
//! or `[dot] backend = "rust"` in `dot.conf`; `auto` (the default) uses the
//! new implementation where it exists and falls back to the legacy path when
//! parsing fails.

// Stage-1 backend skeleton: parts of the documented API are only exercised by
// unit tests or reserved for the next 0.20.x stages (native resolver, index
// fetching, signature verification).
#![allow(dead_code)]

pub mod cache;
pub mod deb822;
pub mod installer;
pub mod packages;
pub mod release;
pub mod resolver;
pub mod sources;
pub mod state;
pub mod version;

use crate::config::Config;
use crate::config::file::BackendChoice;

/// Selected backend implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendMode {
	/// Use the Rust backend where implemented and fall back to legacy on error.
	Auto,
	/// Force the Rust backend.
	Rust,
	/// Force the legacy libapt implementation everywhere.
	Legacy,
}

impl BackendMode {
	pub fn label(self) -> &'static str {
		match self {
			Self::Auto => "auto (Rust + libapt fallback)",
			Self::Rust => "rust",
			Self::Legacy => "legacy (libapt)",
		}
	}

	/// Whether the Rust implementation of the stage-1 modules may be used.
	pub fn uses_rust(self) -> bool { !matches!(self, Self::Legacy) }
}

impl From<BackendChoice> for BackendMode {
	fn from(choice: BackendChoice) -> Self {
		match choice {
			BackendChoice::Auto => Self::Auto,
			BackendChoice::Rust => Self::Rust,
			BackendChoice::Legacy => Self::Legacy,
		}
	}
}

/// Resolves the backend selection: `DOT_BACKEND` overrides the configuration
/// file. Unknown values are ignored and keep the configured/default mode.
pub fn mode(config: &Config) -> BackendMode {
	if let Ok(raw) = std::env::var("DOT_BACKEND") {
		match raw.trim().to_ascii_lowercase().as_str() {
			"legacy" | "libapt" | "old" => return BackendMode::Legacy,
			"rust" | "native" | "new" => return BackendMode::Rust,
			"auto" | "" => {},
			_ => {},
		}
	}
	config.file().dot.backend.into()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::file::BackendChoice;

	#[test]
	fn backend_mode_labels_and_rust_usage() {
		assert!(BackendMode::Auto.uses_rust());
		assert!(BackendMode::Rust.uses_rust());
		assert!(!BackendMode::Legacy.uses_rust());
		assert_eq!(
			BackendMode::from(BackendChoice::Legacy),
			BackendMode::Legacy
		);
	}

	#[test]
	fn config_backend_choice_is_honoured_without_env_override() {
		let config = Config::default();
		// The test process may not have DOT_BACKEND set; use the file default.
		if std::env::var_os("DOT_BACKEND").is_none() {
			assert_eq!(mode(&config), BackendMode::Auto);
		}
	}
}
