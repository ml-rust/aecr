//! Headless CLI entrypoint for `aecr`.

#![forbid(unsafe_code)]

use std::io::Write as _;

use aecr_cli::cli;
use aecr_cli::commands::ExitCode;

fn main() -> std::process::ExitCode {
    let result = cli::parse_invocation(std::env::args().skip(1)).and_then(cli::run_invocation);

    match result {
        Ok(output) => {
            if !output.stdout.is_empty() {
                let mut stdout = std::io::stdout().lock();
                let _ = stdout.write_all(output.stdout.as_bytes());
                if !output.stdout.ends_with('\n') {
                    let _ = stdout.write_all(b"\n");
                }
            }
            std::process::ExitCode::from(output.exit_code)
        }
        Err(err) => {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "error: {err}");
            std::process::ExitCode::from(ExitCode::Error.as_u8())
        }
    }
}
