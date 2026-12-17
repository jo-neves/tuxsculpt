//! The `tuxsculpt` command.

use std::process::ExitCode;

fn main() -> ExitCode {
    tuxsculpt::cli::run(std::env::args_os().collect())
}
