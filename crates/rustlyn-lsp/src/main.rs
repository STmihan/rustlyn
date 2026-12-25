//! CLI binary entrypoint for `rustlyn-lsp`.

use std::io::Write as _;

use rustlyn_lsp::cli::{CliAction, CliArgs, USAGE};

fn main() {
    match CliArgs::parse(std::env::args().skip(1)) {
        Ok(CliAction::Help) => {
            let _ = std::io::stderr().write_all(USAGE.as_bytes());
        }
        Ok(CliAction::Version) => {
            let _ = writeln!(
                std::io::stderr(),
                "rustlyn-lsp {}",
                env!("CARGO_PKG_VERSION")
            );
        }
        Ok(CliAction::Run(args)) => {
            if let Err(err) = rustlyn_lsp::run_stdio(args) {
                let _ = writeln!(std::io::stderr(), "rustlyn-lsp error: {err}");
                std::process::exit(1);
            }
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "error: {err}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}
