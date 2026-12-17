use std::path::PathBuf;

use clap::Parser;

use crate::{config::ThemeChoice, mode::Mode};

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

    /// Colour palette: auto (ask the terminal), dark or light.
    #[arg(long = "theme", value_name = "THEME")]
    pub theme: Option<ThemeChoice>,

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

    #[test]
    fn theme_flag_takes_auto_dark_or_light_and_rejects_the_rest() {
        let theme = |value| Cli::try_parse_from(["gitbatch", "--theme", value]);
        assert_eq!(theme("auto").unwrap().theme, Some(ThemeChoice::Auto));
        assert_eq!(theme("dark").unwrap().theme, Some(ThemeChoice::Dark));
        assert_eq!(theme("light").unwrap().theme, Some(ThemeChoice::Light));
        assert!(theme("solarized").is_err());
        assert_eq!(Cli::try_parse_from(["gitbatch"]).unwrap().theme, None);
    }
}
