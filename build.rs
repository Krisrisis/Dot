use clap::CommandFactory;
use clap_mangen as man;

mod flags {
	include!("src/cli/flags.rs");
}
mod completion {
	use std::ffi::OsStr;

	use clap_complete::engine::CompletionCandidate;

	pub fn package_completion(_: &OsStr) -> Vec<CompletionCandidate> { Vec::new() }

	pub fn package_file_completion(_: &OsStr) -> Vec<CompletionCandidate> { Vec::new() }

	pub fn installed_package_completion(_: &OsStr) -> Vec<CompletionCandidate> { Vec::new() }

	pub fn history_id_completion(_: &OsStr) -> Vec<CompletionCandidate> { Vec::new() }
}
mod commands {
	include!("src/cli/commands.rs");
}
mod parser {
	include!("src/cli/parser.rs");
}

use parser::DotParser;

fn generate_manpages(cmd: clap::Command, out_dir: &std::path::Path) -> Result<(), std::io::Error> {
	fn generate(cmd: clap::Command, out_dir: &std::path::Path) -> Result<(), std::io::Error> {
		for cmd in cmd
			.get_subcommands()
			.filter(|cmd| !cmd.is_hide_set())
			.cloned()
		{
			generate(cmd, out_dir)?;
		}

		man::Man::new(cmd).section("8").generate_to(out_dir)?;
		Ok(())
	}

	let mut cmd = cmd.disable_help_subcommand(true);
	cmd.build();
	generate(cmd, out_dir)
}

macro_rules! generate_files {
	($label:literal, $out_dir:expr, $code:block) => {{
		let path = $out_dir.join($label);
		let result = { $code };
		println!("cargo:warning={} files are generated: {path:?}", $label,);
		result
	}};
}

fn main() -> Result<(), std::io::Error> {
	// Regenerate manpages when the version or the included CLI definitions
	// change; otherwise a cached build script can leave an old version/about
	// string in the packaged manpages.
	println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
	println!("cargo:rerun-if-changed=src/cli/parser.rs");
	println!("cargo:rerun-if-changed=src/cli/commands.rs");
	println!("cargo:rerun-if-changed=src/cli/flags.rs");

	let out_dir =
		std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or(std::io::ErrorKind::NotFound)?);

	let parser = DotParser::command();

	generate_files!("Manpage", out_dir, {
		generate_manpages(parser, &out_dir)?;
	});

	Ok(())
}
