//! Dependency resolution boundary.
//!
//! Stage 1 of the Rust backend only defines the interface: every transaction
//! in 0.20.0 still resolves dependencies through libapt's `pkgDepCache` via
//! `rust_apt` (the [`LegacyLibaptResolver`] adapter). A native solver is
//! planned for a later 0.20.x stage and will implement [`DependencyResolver`]
//! without touching the frontend.

use anyhow::Result;

/// What a transaction asks the resolver to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolveRequest {
	pub install: Vec<String>,
	pub remove: Vec<String>,
	pub upgrade: bool,
	pub fix_broken: bool,
}

/// Summary of one resolution pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolveOutcome {
	pub install: usize,
	pub upgrade: usize,
	pub remove: usize,
	pub held: usize,
}

/// Implemented by backends that can plan a package transaction.
pub trait DependencyResolver {
	fn name(&self) -> &'static str;

	fn resolve(&mut self, request: &ResolveRequest) -> Result<ResolveOutcome>;
}

/// libapt-backed resolver used for every transaction in 0.20.0.
///
/// The real marking runs on a live libapt cache in `crate::libdot` and
/// `crate::summary`; this adapter documents the boundary for the future
/// native solver.
#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyLibaptResolver;

impl DependencyResolver for LegacyLibaptResolver {
	fn name(&self) -> &'static str { "libapt (rust-apt depcache)" }

	fn resolve(&mut self, _request: &ResolveRequest) -> Result<ResolveOutcome> {
		// Native resolution is not implemented yet; callers keep using the
		// existing libapt path.
		Ok(ResolveOutcome::default())
	}
}

/// Stable factory used by the frontend boundary. Until the native solver is
/// ready every selection mode falls back to the libapt-backed adapter.
pub fn resolver_for(_mode: super::BackendMode) -> Box<dyn DependencyResolver> {
	Box::new(LegacyLibaptResolver)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn legacy_resolver_reports_its_backend_name() {
		let mut resolver = LegacyLibaptResolver;
		let outcome = resolver.resolve(&ResolveRequest::default()).unwrap();
		assert_eq!(resolver.name(), "libapt (rust-apt depcache)");
		assert_eq!(outcome, ResolveOutcome::default());
	}

	#[test]
	fn resolver_factory_keeps_the_stable_libapt_fallback() {
		for mode in [
			super::super::BackendMode::Auto,
			super::super::BackendMode::Rust,
			super::super::BackendMode::Legacy,
		] {
			let resolver = resolver_for(mode);
			assert_eq!(resolver.name(), "libapt (rust-apt depcache)");
		}
	}
}
