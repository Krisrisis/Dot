//! Shared helper utilities and small constants.

pub mod units;

mod package;
mod patterns;
mod privilege;
mod prompt;
mod version;

#[macro_export]
/// Print Debug information using DotProgress.
macro_rules! dprog {
	($config:expr, $progress:expr, $context:expr, $(,)? $($arg:tt)*) => {
		if $config.debug() {
			let output = std::fmt::format(std::format_args!($($arg)*));
			if $progress.hidden() {
				let line = format!("DEBUG({}): {output}", $context);
				let width = crate::render::capability::stderr_columns();
				for line in crate::render::text::fit_lines(&line, width) {
					eprintln!("{line}");
				}
			} else {
				$progress.print(&format!("DEBUG({}): {output}", $context))?;
			}
		}
	};
}

pub use package::get_pkg_name;
pub use patterns::{DOMAIN, PACSTALL, URL};
pub use privilege::sudo_check;
pub(crate) use privilege::{AptLockGuard, get_user};
pub use prompt::{confirm, confirm_with_default};
pub(crate) use prompt::{confirmation_choice, confirmation_keys, response_answer};
pub use units::{NumSys, UnitStr};
pub use version::version_diff;
