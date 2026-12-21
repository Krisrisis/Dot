//! Package installation boundary.
//!
//! dpkg remains the only installer and status database owner in the 0.20.x
//! line. This module only names that boundary so the frontend and the new
//! backend can converge on one interface later.

/// The component that actually unpacks packages and runs maintainer scripts.
pub trait PackageInstaller {
	fn name(&self) -> &'static str;

	/// Path of the executable that performs the installation.
	fn program(&self) -> &'static str;
}

/// dpkg-backed installer (the only implementation in 0.20.0).
#[derive(Clone, Copy, Debug, Default)]
pub struct DpkgInstaller;

impl PackageInstaller for DpkgInstaller {
	fn name(&self) -> &'static str { "dpkg" }

	fn program(&self) -> &'static str { "/usr/bin/dpkg" }
}

/// Stable installer factory: dpkg remains the actual installer for every
/// selection mode in the 0.20.x line.
pub fn installer_for(_mode: super::BackendMode) -> Box<dyn PackageInstaller> {
	Box::new(DpkgInstaller)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn dpkg_remains_the_installer() {
		let installer = DpkgInstaller;
		assert_eq!(installer.name(), "dpkg");
		assert_eq!(installer.program(), "/usr/bin/dpkg");
		for mode in [
			super::super::BackendMode::Auto,
			super::super::BackendMode::Rust,
			super::super::BackendMode::Legacy,
		] {
			let selected = installer_for(mode);
			assert_eq!(selected.name(), "dpkg");
			assert_eq!(selected.program(), "/usr/bin/dpkg");
		}
	}
}
