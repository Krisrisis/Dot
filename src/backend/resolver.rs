//! Dependency resolution boundary and first native solver slice (0.20.3).
//!
//! The native solver handles small, unambiguous dependency graphs from the
//! merged [`StateCache`]: install/remove requests with plain or alternative
//! `Depends`, version constraints, a single `Provides` provider and no
//! conflicts. Anything more complex (upgrades, fix-broken, ambiguous providers,
//! unsupported syntax, conflicts with installed packages) returns an error so
//! the hybrid resolver falls back to libapt's `pkgDepCache`.

use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};

use super::cache::{PackageEntry, StateCache};
use super::version::DebianVersion;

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

/// Concrete package names selected by the native planning pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvePlan {
	pub install: Vec<String>,
	pub upgrade: Vec<String>,
	pub remove: Vec<String>,
}

impl ResolvePlan {
	pub fn outcome(&self) -> ResolveOutcome {
		ResolveOutcome {
			install: self.install.len(),
			upgrade: self.upgrade.len(),
			remove: self.remove.len(),
			held: 0,
		}
	}
}

/// Implemented by backends that can plan a package transaction.
pub trait DependencyResolver {
	fn name(&self) -> &'static str;

	fn resolve(&mut self, request: &ResolveRequest) -> Result<ResolveOutcome>;

	/// Resolve against an explicit merged cache. Legacy-only resolvers ignore
	/// the cache and keep their existing boundary behaviour.
	fn resolve_with_cache(
		&mut self,
		request: &ResolveRequest,
		_cache: &StateCache,
	) -> Result<ResolveOutcome> {
		self.resolve(request)
	}
}

/// libapt-backed resolver used for complex transactions and fallback.
#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyLibaptResolver;

impl DependencyResolver for LegacyLibaptResolver {
	fn name(&self) -> &'static str { "libapt (rust-apt depcache)" }

	fn resolve(&mut self, _request: &ResolveRequest) -> Result<ResolveOutcome> {
		// Native resolution is not implemented here; callers keep using the
		// existing libapt path.
		Ok(ResolveOutcome::default())
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionOp {
	Lt,
	Le,
	Eq,
	Ge,
	Gt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionConstraint {
	pub op: VersionOp,
	pub version: DebianVersion,
}

impl VersionConstraint {
	fn matches(&self, version: &DebianVersion) -> bool {
		let ordering = version.cmp(&self.version);
		match self.op {
			VersionOp::Lt => ordering.is_lt(),
			VersionOp::Le => ordering.is_le(),
			VersionOp::Eq => ordering.is_eq(),
			VersionOp::Ge => ordering.is_ge(),
			VersionOp::Gt => ordering.is_gt(),
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencyAtom {
	pub name: String,
	pub architecture: Option<String>,
	pub constraint: Option<VersionConstraint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencyClause {
	pub alternatives: Vec<DependencyAtom>,
}

/// Parses simple `Depends` syntax: comma-separated clauses, `|` alternatives,
/// optional `:arch` and `(op version)` constraints. Returns `None` for
/// architecture/profile restrictions or otherwise unsupported syntax so the
/// caller can fall back to libapt instead of guessing.
pub fn parse_depends(text: &str) -> Option<Vec<DependencyClause>> {
	let mut clauses = Vec::new();
	for raw_clause in text.split(',') {
		let raw_clause = raw_clause.trim();
		if raw_clause.is_empty() {
			continue;
		}
		let mut alternatives = Vec::new();
		for raw_atom in raw_clause.split('|') {
			let atom = parse_atom(raw_atom.trim())?;
			alternatives.push(atom);
		}
		if alternatives.is_empty() {
			return None;
		}
		clauses.push(DependencyClause { alternatives });
	}
	Some(clauses)
}

fn parse_atom(text: &str) -> Option<DependencyAtom> {
	let text = text.trim();
	if text.is_empty() {
		return None;
	}
	let (name_part, constraint) = match text.find('(') {
		Some(open) => {
			let close = text[open..].find(')')? + open;
			let inner = text[open + 1..close].trim();
			let rest = text[close + 1..].trim();
			if !rest.is_empty() {
				return None;
			}
			let (op, version) = parse_constraint(inner)?;
			(text[..open].trim(), Some((op, version)))
		},
		None => (text, None),
	};
	if name_part.contains('[')
		|| name_part.contains(']')
		|| name_part.contains('<')
		|| name_part.contains('>')
		|| name_part.contains('(')
		|| name_part.contains(')')
	{
		// Architecture/profile restrictions and stray qualifiers are left to
		// libapt rather than guessed.
		return None;
	}
	let (name, architecture) = match name_part.split_once(':') {
		Some((name, arch)) if !name.is_empty() && !arch.is_empty() => {
			(name.trim().to_string(), Some(arch.trim().to_string()))
		},
		Some(_) => return None,
		None => (name_part.to_string(), None),
	};
	if name.is_empty()
		|| !name
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_'))
	{
		return None;
	}
	let constraint = match constraint {
		Some((op, version)) => Some(VersionConstraint {
			op,
			version: DebianVersion::parse(version).ok()?,
		}),
		None => None,
	};
	Some(DependencyAtom {
		name,
		architecture,
		constraint,
	})
}

fn parse_constraint(inner: &str) -> Option<(VersionOp, &str)> {
	let inner = inner.trim();
	for (prefix, op) in [
		("<<", VersionOp::Lt),
		("<=", VersionOp::Le),
		(">=", VersionOp::Ge),
		(">>", VersionOp::Gt),
		("=", VersionOp::Eq),
		("<", VersionOp::Lt),
		(">", VersionOp::Gt),
	] {
		if let Some(version) = inner.strip_prefix(prefix) {
			let version = version.trim();
			if !version.is_empty() {
				return Some((op, version));
			}
		}
	}
	None
}

/// Native first-version resolver (stateless; works on a supplied cache).
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeResolver;

impl NativeResolver {
	pub fn new() -> Self { Self }

	pub fn resolve_cached(
		&self,
		request: &ResolveRequest,
		cache: &StateCache,
	) -> Result<ResolveOutcome> {
		Ok(self.plan(request, cache)?.outcome())
	}

	pub fn plan(&self, request: &ResolveRequest, cache: &StateCache) -> Result<ResolvePlan> {
		if request.upgrade || request.fix_broken {
			bail!("fallback: upgrade/fix-broken requests use libapt");
		}
		let mut plan = ResolvePlan::default();
		let mut selected = HashSet::new();
		let mut visiting = HashSet::new();
		let mut removed_keys = HashSet::new();

		for name in &request.remove {
			let key = find_entry_key(cache, name, None)
				.ok_or_else(|| anyhow!("fallback: remove target {name} not found uniquely"))?;
			let entry = cache.entries.get(&key).expect("key from cache");
			if entry.installed.is_none() {
				continue;
			}
			removed_keys.insert(key);
			plan.remove.push(entry.package.clone());
		}

		if !removed_keys.is_empty() {
			for entry in cache.iter() {
				if entry.installed.is_none() || removed_keys.contains(&StateCache::key(&entry.package, &entry.architecture)) {
					continue;
				}
				let fields = installed_fields(entry);
				for field in ["Pre-Depends", "Depends"] {
					let Some(depends) = fields.and_then(|f| f.get(field)) else {
						continue;
					};
					let clauses = parse_depends(depends)
						.ok_or_else(|| anyhow!("fallback: unsupported {field} syntax on {}", entry.package))?;
					for clause in clauses {
						for atom in &clause.alternatives {
							if let Some(target_key) = find_entry_key(cache, &atom.name, atom.architecture.as_deref())
								&& removed_keys.contains(&target_key)
							{
								bail!(
									"fallback: {} is required by installed package {}",
									atom.name,
									entry.package
								);
							}
						}
					}
				}
			}
		}

		for name in &request.install {
			ensure_package(
				cache,
				name,
				None,
				&mut selected,
				&mut visiting,
				&mut plan,
				0,
			)?;
		}

		// Reject simple conflict/breaks situations; let libapt handle the rest.
		check_conflicts(cache, &selected, &removed_keys)?;

		Ok(plan)
	}
}

fn installed_fields(entry: &PackageEntry) -> Option<&indexmap::IndexMap<String, String>> {
	let installed = entry.installed.as_ref()?;
	entry
		.versions
		.iter()
		.find(|version| &version.version == installed)
		.map(|version| &version.fields)
}

fn candidate_fields(entry: &PackageEntry) -> Option<&indexmap::IndexMap<String, String>> {
	let candidate = entry.candidate.as_ref()?;
	entry
		.versions
		.iter()
		.find(|version| &version.version == candidate)
		.map(|version| &version.fields)
}

fn find_entry_key(cache: &StateCache, name: &str, architecture: Option<&str>) -> Option<String> {
	let mut matches = cache
		.iter()
		.filter(|entry| entry.package == name)
		.filter(|entry| match architecture {
			Some(arch) => entry.architecture == arch || entry.architecture == "all",
			None => true,
		})
		.collect::<Vec<_>>();
	if matches.len() > 1 && architecture.is_none() {
		// Prefer the installed architecture when unambiguous.
		let installed = matches
			.iter()
			.copied()
			.filter(|entry| entry.installed.is_some())
			.collect::<Vec<_>>();
		if installed.len() == 1 {
			matches = installed;
		}
	}
	if matches.len() != 1 {
		return None;
	}
	Some(StateCache::key(&matches[0].package, &matches[0].architecture))
}

fn provides_atom(entry: &PackageEntry, atom: &DependencyAtom) -> bool {
	let Some(fields) = candidate_fields(entry).or_else(|| installed_fields(entry)) else {
		return false;
	};
	let Some(provides) = fields.get("Provides") else {
		return false;
	};
	for part in provides.split(',') {
		let part = part.trim();
		if part.is_empty() || part.contains('|') || part.contains('[') {
			continue;
		}
		let (name, version) = match part.split_once('(') {
			Some((name, rest)) => {
				let Some(close) = rest.find(')') else { continue };
				let Some((_, version)) = parse_constraint(rest[..close].trim()) else {
					continue;
				};
				(name.trim(), DebianVersion::parse(version).ok())
			},
			None => (part.trim(), None),
		};
		let (name, _arch) = match name.split_once(':') {
			Some((name, arch)) => (name.trim(), Some(arch)),
			None => (name, None),
		};
		if name != atom.name {
			continue;
		}
		match (&atom.constraint, version) {
			(None, _) => return true,
			(Some(constraint), Some(version)) if constraint.matches(&version) => return true,
			_ => {},
		}
	}
	false
}

fn provider_keys(cache: &StateCache, atom: &DependencyAtom) -> Vec<String> {
	cache
		.iter()
		.filter(|entry| provides_atom(entry, atom))
		.map(|entry| StateCache::key(&entry.package, &entry.architecture))
		.collect()
}

fn version_satisfies(version: &DebianVersion, constraint: Option<&VersionConstraint>) -> bool {
	constraint.is_none_or(|constraint| constraint.matches(version))
}

fn ensure_package(
	cache: &StateCache,
	name: &str,
	atom: Option<&DependencyAtom>,
	selected: &mut HashSet<String>,
	visiting: &mut HashSet<String>,
	plan: &mut ResolvePlan,
	depth: usize,
) -> Result<()> {
	if depth > 64 {
		bail!("fallback: dependency graph too deep");
	}
	let key = find_entry_key(cache, name, atom.and_then(|a| a.architecture.as_deref()))
		.ok_or_else(|| anyhow!("fallback: package {name} not found uniquely"))?;
	let entry = cache.entries.get(&key).expect("key from cache");
	let constraint = atom.and_then(|a| a.constraint.as_ref());

	if let Some(installed) = &entry.installed
		&& version_satisfies(installed, constraint)
	{
		return Ok(());
	}
	let Some(candidate) = &entry.candidate else {
		bail!("fallback: no candidate version for {name}");
	};
	if !version_satisfies(candidate, constraint) {
		bail!("fallback: candidate for {name} does not satisfy constraint");
	}
	if selected.contains(&key) || visiting.contains(&key) {
		return Ok(());
	}
	visiting.insert(key.clone());
	let was_installed = entry.installed.is_some();
	if was_installed {
		plan.upgrade.push(entry.package.clone());
	} else {
		plan.install.push(entry.package.clone());
	}
	selected.insert(key.clone());

	if let Some(fields) = candidate_fields(entry) {
		for field in ["Pre-Depends", "Depends"] {
			let Some(depends) = fields.get(field).filter(|value| !value.trim().is_empty()) else {
				continue;
			};
			let clauses = parse_depends(depends)
				.ok_or_else(|| anyhow!("fallback: unsupported {field} syntax for {name}"))?;
			for clause in clauses {
			if clause_satisfied(cache, &clause, selected)? {
				continue;
			}
			let mut solved = false;
			let mut last_error = None;
			for alt in &clause.alternatives {
				let mut selected_try = selected.clone();
				let mut visiting_try = visiting.clone();
				let mut plan_try = plan.clone();
				match solve_atom(
					cache,
					alt,
					&mut selected_try,
					&mut visiting_try,
					&mut plan_try,
					depth + 1,
				) {
					Ok(()) => {
						*selected = selected_try;
						*visiting = visiting_try;
						*plan = plan_try;
						solved = true;
						break;
					},
					Err(error) => last_error = Some(error),
				}
			}
			if !solved {
				return Err(last_error.unwrap_or_else(|| anyhow!("fallback: unresolved dependency")));
			}
			}
		}
	}
	visiting.remove(&key);
	Ok(())
}

fn clause_satisfied(cache: &StateCache, clause: &DependencyClause, selected: &HashSet<String>) -> Result<bool> {
	for atom in &clause.alternatives {
		if let Some(key) = find_entry_key(cache, &atom.name, atom.architecture.as_deref()) {
			let entry = cache.entries.get(&key).expect("key from cache");
			if let Some(installed) = &entry.installed
				&& version_satisfies(installed, atom.constraint.as_ref())
			{
				return Ok(true);
			}
			if selected.contains(&key)
				&& entry
					.candidate
					.as_ref()
					.is_some_and(|v| version_satisfies(v, atom.constraint.as_ref()))
			{
				return Ok(true);
			}
			// A direct package exists but does not satisfy; alternatives or a
			// provider may still satisfy the clause.
		}
		let providers = provider_keys(cache, atom);
		if !providers.is_empty() {
			if providers.len() > 1 {
				bail!("fallback: ambiguous provider for {}", atom.name);
			}
			let key = &providers[0];
			let entry = cache.entries.get(key).expect("provider key from cache");
			if entry
				.installed
				.as_ref()
				.is_some_and(|v| version_satisfies(v, atom.constraint.as_ref()))
				|| (selected.contains(key)
					&& entry
						.candidate
						.as_ref()
						.is_some_and(|v| version_satisfies(v, atom.constraint.as_ref())))
			{
				return Ok(true);
			}
		}
	}
	Ok(false)
}

fn solve_atom(
	cache: &StateCache,
	atom: &DependencyAtom,
	selected: &mut HashSet<String>,
	visiting: &mut HashSet<String>,
	plan: &mut ResolvePlan,
	depth: usize,
) -> Result<()> {
	if find_entry_key(cache, &atom.name, atom.architecture.as_deref()).is_some() {
		return ensure_package(cache, &atom.name, Some(atom), selected, visiting, plan, depth);
	}
	let providers = provider_keys(cache, atom);
	match providers.len() {
		0 => bail!("fallback: dependency {} not found", atom.name),
		1 => {
			let key = &providers[0];
			let entry = cache.entries.get(key).expect("provider key from cache");
			// The provider's own package version is not the version of the
			// virtual provide; versioned Provides were already checked above.
			ensure_package(cache, &entry.package, None, selected, visiting, plan, depth)
		},
		_ => bail!("fallback: ambiguous provider for {}", atom.name),
	}
}

fn check_conflicts(
	cache: &StateCache,
	selected: &HashSet<String>,
	removed_keys: &HashSet<String>,
) -> Result<()> {
	let selected_names = selected
		.iter()
		.filter_map(|key| cache.entries.get(key))
		.map(|entry| (entry.package.as_str(), entry.architecture.as_str()))
		.collect::<Vec<_>>();
	let selected_package_names = selected_names
		.iter()
		.map(|(name, _)| *name)
		.collect::<HashSet<_>>();

	let check_fields = |owner: &str, fields: &indexmap::IndexMap<String, String>| -> Result<()> {
		for key in ["Conflicts", "Breaks"] {
			let Some(value) = fields.get(key) else {
				continue;
			};
			for raw in value.split(',') {
				let raw = raw.trim();
				if raw.is_empty() {
					continue;
				}
				if raw.contains('|') || raw.contains('[') {
					bail!("fallback: complex {key} for {owner}");
				}
				let name = raw
					.split(|c: char| c.is_whitespace() || c == '(' || c == ':')
					.next()
					.unwrap_or("")
					.trim();
				if name.is_empty() {
					bail!("fallback: unsupported {key} for {owner}");
				}
				for entry in cache.iter() {
					if entry.package != name {
						continue;
					}
					let key = StateCache::key(&entry.package, &entry.architecture);
					if removed_keys.contains(&key) || entry.package == owner {
						continue;
					}
					if entry.installed.is_some()
						|| selected.contains(&key)
					{
						bail!(
							"fallback: {owner} {key} conflicts/breaks with {}",
							entry.package
						);
					}
				}
				if selected_package_names.contains(name) && name != owner {
					bail!("fallback: selected packages conflict on {name}");
				}
			}
		}
		Ok(())
	};

	for key in selected {
		let entry = cache.entries.get(key).expect("selected key from cache");
		if let Some(fields) = candidate_fields(entry) {
			check_fields(&entry.package, fields)?;
		}
	}
	for entry in cache.iter() {
		if entry.installed.is_some()
			&& !selected.contains(&StateCache::key(&entry.package, &entry.architecture))
			&& let Some(fields) = installed_fields(entry)
		{
			check_fields(&entry.package, fields)?;
		}
	}
	Ok(())
}

/// Hybrid resolver: try the native simple-path solver first and fall back to
/// libapt for anything unsupported.
#[derive(Clone, Debug)]
pub struct FallbackResolver {
	label: &'static str,
	native: NativeResolver,
	legacy: LegacyLibaptResolver,
}

impl FallbackResolver {
	pub fn new(label: &'static str) -> Self {
		Self {
			label,
			native: NativeResolver::new(),
			legacy: LegacyLibaptResolver,
		}
	}

	/// Exposes the native attempt for diagnostics/tests without invoking the
	/// fallback.
	pub fn try_native(&self, request: &ResolveRequest, cache: &StateCache) -> Result<ResolveOutcome> {
		self.native.resolve_cached(request, cache)
	}
}

impl DependencyResolver for FallbackResolver {
	fn name(&self) -> &'static str { self.label }

	fn resolve(&mut self, request: &ResolveRequest) -> Result<ResolveOutcome> {
		self.legacy.resolve(request)
	}

	fn resolve_with_cache(
		&mut self,
		request: &ResolveRequest,
		cache: &StateCache,
	) -> Result<ResolveOutcome> {
		match self.native.resolve_cached(request, cache) {
			Ok(outcome) => Ok(outcome),
			Err(_fallback) => self.legacy.resolve(request),
		}
	}
}

/// Stable factory used by the frontend boundary. Native mode prefers the
/// native simple-path solver with libapt fallback; legacy forces libapt.
pub fn resolver_for(mode: super::BackendMode) -> Box<dyn DependencyResolver> {
	match mode {
		super::BackendMode::Legacy => Box::new(LegacyLibaptResolver),
		super::BackendMode::Auto => {
			Box::new(FallbackResolver::new("auto (native simple + libapt fallback)"))
		},
		super::BackendMode::Rust => {
			Box::new(FallbackResolver::new("native simple + libapt fallback"))
		},
	}
}

#[cfg(test)]
mod tests {
	use indexmap::IndexMap;

	use super::*;
	use crate::backend::BackendMode;
	use crate::backend::cache::merge_cache;
	use crate::backend::packages::{PackageRecord, ParsedIndex};
	use crate::backend::state::InstalledPackage;

	fn installed(name: &str, version: &str, depends: Option<&str>) -> InstalledPackage {
		let mut fields = IndexMap::new();
		fields.insert("Package".to_string(), name.to_string());
		if let Some(depends) = depends {
			fields.insert("Depends".to_string(), depends.to_string());
		}
		InstalledPackage {
			package: name.to_string(),
			version: DebianVersion::parse(version).unwrap(),
			architecture: "amd64".to_string(),
			status: "install ok installed".to_string(),
			fields,
		}
	}

	fn available(name: &str, version: &str, depends: Option<&str>, provides: Option<&str>) -> PackageRecord {
		let mut fields = IndexMap::new();
		fields.insert("Package".to_string(), name.to_string());
		if let Some(depends) = depends {
			fields.insert("Depends".to_string(), depends.to_string());
		}
		if let Some(provides) = provides {
			fields.insert("Provides".to_string(), provides.to_string());
		}
		PackageRecord {
			package: name.to_string(),
			version: DebianVersion::parse(version).unwrap(),
			architecture: "amd64".to_string(),
			filename: None,
			size: None,
			sha256: None,
			depends: depends.map(str::to_string),
			fields,
		}
	}

	fn cache_with(status: Vec<InstalledPackage>, available_records: Vec<PackageRecord>) -> StateCache {
		merge_cache(
			status,
			&[],
			vec![ParsedIndex {
				packages: available_records,
				skipped: 0,
			}],
		)
	}

	#[test]
	fn legacy_resolver_reports_its_backend_name() {
		let mut resolver = LegacyLibaptResolver;
		let outcome = resolver.resolve(&ResolveRequest::default()).unwrap();
		assert_eq!(resolver.name(), "libapt (rust-apt depcache)");
		assert_eq!(outcome, ResolveOutcome::default());
	}

	#[test]
	fn resolver_factory_routes_modes_and_keeps_fallback() {
		assert_eq!(
			resolver_for(BackendMode::Legacy).name(),
			"libapt (rust-apt depcache)"
		);
		assert_eq!(
			resolver_for(BackendMode::Auto).name(),
			"auto (native simple + libapt fallback)"
		);
		assert_eq!(
			resolver_for(BackendMode::Rust).name(),
			"native simple + libapt fallback"
		);
	}

	#[test]
	fn parses_simple_depends_with_alternatives_and_version_constraints() {
		let clauses = parse_depends("libc6 (>= 2.36), foo | bar (<< 2.0), baz:amd64").unwrap();
		assert_eq!(clauses.len(), 3);
		assert_eq!(clauses[0].alternatives[0].name, "libc6");
		assert_eq!(clauses[0].alternatives[0].constraint.as_ref().unwrap().op, VersionOp::Ge);
		assert_eq!(clauses[1].alternatives.len(), 2);
		assert_eq!(clauses[1].alternatives[1].constraint.as_ref().unwrap().op, VersionOp::Lt);
		assert_eq!(clauses[2].alternatives[0].architecture.as_deref(), Some("amd64"));
		assert!(parse_depends("foo [amd64]").is_none());
		assert!(parse_depends("foo <profile>").is_none());
	}

	#[test]
	fn native_solver_resolves_simple_dependency_chain() {
		let cache = cache_with(
			vec![installed("base", "1.0", None)],
			vec![
				available("app", "1.0", Some("libfoo (>= 2.0)"), None),
				available("libfoo", "2.1", Some("base"), None),
				available("libfoo", "1.0", None, None),
			],
		);
		let request = ResolveRequest {
			install: vec!["app".to_string()],
			..Default::default()
		};
		let plan = NativeResolver::new().plan(&request, &cache).unwrap();
		assert_eq!(plan.install, vec!["app", "libfoo"]);
		assert!(plan.upgrade.is_empty());
		assert_eq!(plan.outcome().install, 2);
	}

	#[test]
	fn native_solver_resolves_pre_depends_like_depends() {
		let mut app = available("app", "1.0", None, None);
		app.fields
			.insert("Pre-Depends".to_string(), "prepkg (>= 2.0)".to_string());
		let cache = cache_with(
			vec![],
			vec![app, available("prepkg", "2.1", None, None), available("prepkg", "1.0", None, None)],
		);
		let plan = NativeResolver::new()
			.plan(
				&ResolveRequest {
					install: vec!["app".to_string()],
					..Default::default()
				},
				&cache,
			)
			.unwrap();
		assert!(plan.install.contains(&"app".to_string()));
		assert!(plan.install.contains(&"prepkg".to_string()));
	}

	#[test]
	fn native_solver_honours_alternatives_providers_and_installed_packages() {
		let cache = cache_with(
			vec![installed("base", "1.0", None)],
			vec![
				available("app", "1.0", Some("missing | fallback (>= 1.0)"), None),
				available("fallback", "1.5", Some("base"), None),
				available("virt-user", "1.0", Some("virtual-mailer"), None),
				available("provider", "1.0", None, Some("virtual-mailer")),
			],
		);
		let request = ResolveRequest {
			install: vec!["app".to_string(), "virt-user".to_string()],
			..Default::default()
		};
		let plan = NativeResolver::new().plan(&request, &cache).unwrap();
		assert!(plan.install.contains(&"app".to_string()));
		assert!(plan.install.contains(&"fallback".to_string()));
		assert!(plan.install.contains(&"virt-user".to_string()));
		assert!(plan.install.contains(&"provider".to_string()));

		// Already installed and satisfied: nothing to install.
		let installed_app = cache_with(
			vec![installed("app", "1.0", Some("base"))],
			vec![available("base", "1.0", None, None)],
		);
		let outcome = NativeResolver::new()
			.resolve_cached(
				&ResolveRequest {
					install: vec!["app".to_string()],
					..Default::default()
				},
				&installed_app,
			)
			.unwrap();
		assert_eq!(outcome, ResolveOutcome::default());
	}

	#[test]
	fn native_solver_rejects_complex_scenarios_for_legacy_fallback() {
		let mut conflict = available("conflict", "1.0", None, None);
		conflict
			.fields
			.insert("Conflicts".to_string(), "base".to_string());
		let cache = cache_with(
			vec![
				installed("base", "1.0", None),
				installed("dependent", "1.0", Some("base")),
			],
			vec![
				conflict,
				available("broken-syntax", "1.0", Some("foo [amd64]"), None),
				available("ambiguous", "1.0", Some("virt"), None),
				available("provider-a", "1.0", None, Some("virt")),
				available("provider-b", "1.0", None, Some("virt")),
			],
		);
		let native = NativeResolver::new();
		for request in [
			ResolveRequest { install: vec!["conflict".into()], ..Default::default() },
			ResolveRequest { install: vec!["broken-syntax".into()], ..Default::default() },
			ResolveRequest { install: vec!["ambiguous".into()], ..Default::default() },
			ResolveRequest { upgrade: true, ..Default::default() },
			ResolveRequest { fix_broken: true, ..Default::default() },
			ResolveRequest { remove: vec!["base".into()], ..Default::default() },
		] {
			assert!(native.plan(&request, &cache).is_err(), "expected fallback for {request:?}");
		}
		let mut hybrid = FallbackResolver::new("auto");
		assert_eq!(
			hybrid
				.resolve_with_cache(&ResolveRequest { upgrade: true, ..Default::default() }, &cache)
				.unwrap(),
			ResolveOutcome::default()
		);
	}

	#[test]
	fn native_solver_handles_simple_remove_without_reverse_dependencies() {
		let cache = cache_with(
			vec![installed("leaf", "1.0", None), installed("other", "1.0", None)],
			vec![],
		);
		let plan = NativeResolver::new()
			.plan(
				&ResolveRequest {
					remove: vec!["leaf".to_string()],
					..Default::default()
				},
				&cache,
			)
			.unwrap();
		assert_eq!(plan.remove, vec!["leaf"]);
		assert_eq!(plan.outcome().remove, 1);
	}
}
