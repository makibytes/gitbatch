use std::path::PathBuf;

use clap::Parser;

use crate::mode::Mode;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "gitbatch",
    version = crate::version::VERSION,
    about = "Manage many Git repositories at once"
)]
pub struct Cli {
    /// Directory(s) to scan for Git repositories.
    #[arg(short = 'd', long = "directory", value_name = "PATH")]
    pub directories: Vec<PathBuf>,

    /// Operation mode: fetch, pull, merge, rebase, push.
    #[arg(short = 'm', long = "mode")]
    pub mode: Option<Mode>,

    /// How many directory levels to scan below each path (0 and 1 both mean
    /// only the immediate children). Hidden and dependency directories
    /// (`.cache`, `node_modules`, `target`, …) are not descended into.
    #[arg(short = 'r', long = "recursive-depth")]
    pub recursive_depth: Option<usize>,

    /// Run without the TUI and execute the selected operation in batch.
    #[arg(short = 'q', long = "quick")]
    pub quick: bool,

    /// Don't fetch the repositories' remotes at startup (the TUI normally does,
    /// to show up-to-date ahead/behind counts).
    #[arg(long = "no-fetch")]
    pub no_fetch: bool,

    /// Trace application events.
    #[arg(short = 't', long = "trace")]
    pub trace: bool,
}

impl Cli {
    pub fn parse() -> Self {
        <Self as Parser>::parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fetch_flag_parses_and_defaults_to_off() {
        assert!(!Cli::try_parse_from(["gitbatch"]).unwrap().no_fetch);
        assert!(
            Cli::try_parse_from(["gitbatch", "--no-fetch"])
                .unwrap()
                .no_fetch
        );
    }
}
