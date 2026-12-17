use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::ValueEnum;
use directories::BaseDirs;
use serde::Deserialize;

use crate::{Result, cli::Cli, error::AppError, mode::Mode};

const APP_NAME: &str = "gitbatch";
const CONFIG_FILE_NAME: &str = "config.yml";

/// How often the TUI re-reads every repository's status, in seconds.
pub const DEFAULT_REFRESH_SECS: u64 = 30;
/// Smallest accepted non-zero `refresh_interval` (seconds).
const MIN_REFRESH_SECS: u64 = 5;
/// Smallest accepted non-zero `fetch_interval` (seconds): below this a
/// periodic fetch of many repositories would hammer the remotes.
const MIN_FETCH_SECS: u64 = 60;

/// Which colour palette the TUI draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
#[clap(rename_all = "lowercase")]
pub enum ThemeChoice {
    /// Ask the terminal for its background colour; dark if it doesn't answer.
    #[default]
    Auto,
    /// For terminals with a dark background.
    Dark,
    /// For terminals with a light background.
    Light,
}

/// Written on first run. Every setting is commented out, which means "use the
/// defaults" — so a future change of a default reaches users who never
/// touched the file, and the file documents what can be set.
const CONFIG_TEMPLATE: &str = "\
# gitbatch configuration. Every setting is optional; the values shown are the
# defaults. Command-line flags override this file.

# Directories to scan when no -d/--directory flag is given. `~` is expanded.
# paths:
#   - ~/projects
#   - ~/work/repos

# Operation mode that Enter runs: pull | merge | rebase | push
# mode: pull

# How many directory levels to scan below each path (0 and 1: immediate children).
# recursion: 1

# Run without the TUI by default (like -q).
# quick: false

# Append every git invocation to gitbatch.log in the current directory.
# trace: false

# Stash a dirty tree before pull/merge/rebase and restore it afterwards.
# auto_stash: false

# Fetch every repository's remotes when the TUI starts, so ahead/behind counts
# are current (like running without --no-fetch). Set to false on slow networks.
# fetch_on_start: true

# How often (seconds) the TUI re-reads every repository's status. 0 turns it
# off (press R to refresh by hand); otherwise at least 5.
# refresh_interval: 30

# Fetch all remotes again every N seconds while the TUI is open, queueing
# repositories that fell behind like the startup fetch does. 0 = never
# repeat; otherwise at least 60.
# fetch_interval: 0

# Colour palette: auto (ask the terminal for its background) | dark | light.
# Set it if auto-detection guesses wrong, e.g. over some SSH or multiplexer
# setups. Command-line: --theme.
# theme: auto
";

// Unknown keys are an error, not ignored: a typo like `auto-stash:` would
// otherwise silently do nothing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    pub mode: Option<Mode>,
    pub paths: Option<Vec<PathBuf>>,
    pub quick: Option<bool>,
    pub recursion: Option<usize>,
    pub trace: Option<bool>,
    pub auto_stash: Option<bool>,
    pub fetch_on_start: Option<bool>,
    pub refresh_interval: Option<u64>,
    pub fetch_interval: Option<u64>,
    pub theme: Option<ThemeChoice>,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub directories: Vec<PathBuf>,
    pub depth: usize,
    pub quick: bool,
    pub mode: Mode,
    pub trace: bool,
    /// Stash a dirty tree before pull/merge/rebase and restore it afterwards.
    pub auto_stash: bool,
    /// Fetch every repository's remotes once at startup (TUI only).
    pub fetch_on_start: bool,
    /// Re-read every repository's status this often (TUI only); `None` = never.
    pub refresh_interval: Option<Duration>,
    /// Fetch every repository's remotes again this often (TUI only); `None` = never.
    pub fetch_interval: Option<Duration>,
    /// Which palette the TUI uses (`auto` asks the terminal).
    pub theme: ThemeChoice,
    /// Non-fatal problems found while resolving the configuration (for
    /// example a configured directory that doesn't exist) that the front-end
    /// should surface instead of silently ignoring.
    pub warnings: Vec<String>,
}

impl AppConfig {
    pub fn load(cli: &Cli) -> Result<Self> {
        let config_path = config_file_path()?;
        let file_config = load_or_create_config(&config_path)?;

        let requested = if cli.directories.is_empty() {
            match file_config.paths.filter(|paths| !paths.is_empty()) {
                Some(paths) => paths,
                None => vec![std::env::current_dir()?],
            }
        } else {
            cli.directories.clone()
        };

        let depth = cli.recursive_depth.or(file_config.recursion).unwrap_or(1);
        let quick = cli.quick || file_config.quick.unwrap_or(false);
        let mode = cli.mode.or(file_config.mode).unwrap_or_default();
        let trace = cli.trace || file_config.trace.unwrap_or(false);
        let auto_stash = file_config.auto_stash.unwrap_or(false);
        let fetch_on_start = !cli.no_fetch && file_config.fetch_on_start.unwrap_or(true);
        let refresh_interval = interval(
            "refresh_interval",
            file_config.refresh_interval,
            DEFAULT_REFRESH_SECS,
            MIN_REFRESH_SECS,
        )?;
        let fetch_interval = interval(
            "fetch_interval",
            file_config.fetch_interval,
            0,
            MIN_FETCH_SECS,
        )?;

        let theme = cli.theme.or(file_config.theme).unwrap_or_default();

        let home = BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
        let (directories, warnings) = resolve_directories(requested, home.as_deref());

        if directories.is_empty() {
            return Err(AppError::Config(format!(
                "no valid directories remain after configuration merge ({})",
                warnings.join("; ")
            )));
        }

        Ok(Self {
            directories,
            depth,
            quick,
            mode,
            trace,
            auto_stash,
            fetch_on_start,
            refresh_interval,
            fetch_interval,
            theme,
            warnings,
        })
    }
}

/// A configured interval in seconds: `0` means "off", anything else must be
/// at least `min`. Rejected rather than clamped, so the file never silently
/// says one thing and does another.
fn interval(
    name: &str,
    configured: Option<u64>,
    default: u64,
    min: u64,
) -> Result<Option<Duration>> {
    match configured.unwrap_or(default) {
        0 => Ok(None),
        secs if secs < min => Err(AppError::Config(format!(
            "{name} must be 0 (off) or at least {min} seconds, not {secs}"
        ))),
        secs => Ok(Some(Duration::from_secs(secs))),
    }
}

/// Expand a leading `~` component (`~` or `~/…`) against `home`. `~user/…`
/// and a `~` anywhere but the first component are left untouched.
///
/// A config file is not run through a shell, so without this the documented
/// `paths: [~/projects]` would be looked up as a directory literally named
/// `~` under the current directory.
fn expand_tilde_in(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => home.to_path_buf(),
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// Expand `~`, canonicalise directories that exist and report (rather than
/// silently drop) the ones that don't.
fn resolve_directories(
    requested: Vec<PathBuf>,
    home: Option<&Path>,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut directories = Vec::with_capacity(requested.len());
    let mut warnings = Vec::new();
    for directory in requested {
        let directory = match home {
            Some(home) => expand_tilde_in(&directory, home),
            None => directory,
        };
        if directory.exists() {
            directories.push(normalize_path(&directory));
        } else {
            warnings.push(format!(
                "ignoring missing directory {}",
                directory.display()
            ));
        }
    }
    (directories, warnings)
}

pub fn config_dir_path() -> Result<PathBuf> {
    let base = BaseDirs::new()
        .map(|dirs| dirs.config_dir().to_path_buf())
        .ok_or_else(|| AppError::Config("could not determine user config directory".into()))?;
    Ok(base.join(APP_NAME))
}

pub fn config_file_path() -> Result<PathBuf> {
    Ok(config_dir_path()?.join(CONFIG_FILE_NAME))
}

fn load_or_create_config(path: &Path) -> Result<FileConfig> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, CONFIG_TEMPLATE)?;
        return Ok(FileConfig::default());
    }

    let mut raw = fs::read_to_string(path)?;
    // An empty file, or one with every key commented out, means "all defaults".
    if raw.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    }) {
        return Ok(FileConfig::default());
    }

    // Fetch is no longer a batch mode (startup auto-fetch covers it) —
    // migrate old config files to the new default. Edited in place, line by
    // line: re-serialising the file would throw away the user's comments.
    if let Some(migrated) = migrate_fetch_mode(&raw) {
        fs::write(path, &migrated)?;
        raw = migrated;
    }

    serde_saphyr::from_str(&raw)
        .map_err(|error| AppError::Config(format!("{}: {error}", path.display())))
}

/// `mode: fetch` → `mode: pull`, keeping everything else (comments included)
/// byte for byte. `None` when there is nothing to migrate.
fn migrate_fetch_mode(raw: &str) -> Option<String> {
    let is_fetch_mode = |line: &str| {
        line.strip_prefix("mode:").is_some_and(|value| {
            value
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\''])
                == "fetch"
        })
    };
    if !raw.lines().any(is_fetch_mode) {
        return None;
    }
    let mut migrated: String = raw
        .lines()
        .map(|line| {
            if is_fetch_mode(line) {
                "mode: pull".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if raw.ends_with('\n') {
        migrated.push('\n');
    }
    Some(migrated)
}

fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::Mode;

    #[test]
    fn tilde_expands_to_home_for_the_first_component_only() {
        let home = Path::new("/home/someone");
        assert_eq!(
            expand_tilde_in(Path::new("~/projects"), home),
            Path::new("/home/someone/projects")
        );
        assert_eq!(expand_tilde_in(Path::new("~"), home), home);
        // Not expanded: another user's home, a mid-path `~`, plain paths.
        for untouched in ["~other/projects", "/srv/~/x", "rel/path", "/abs"] {
            assert_eq!(
                expand_tilde_in(Path::new(untouched), home),
                Path::new(untouched),
                "{untouched}"
            );
        }
    }

    #[test]
    fn resolve_directories_expands_home_and_reports_missing() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("projects")).unwrap();

        let (directories, warnings) = resolve_directories(
            vec![
                PathBuf::from("~/projects"),
                PathBuf::from("~/does-not-exist"),
            ],
            Some(home.path()),
        );

        assert_eq!(
            directories,
            vec![home.path().join("projects").canonicalize().unwrap()]
        );
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("does-not-exist"), "{warnings:?}");
    }

    #[test]
    fn default_config_path_ends_with_gitbatch_config() {
        let path = config_file_path().unwrap();
        assert!(path.ends_with("gitbatch/config.yml"));
    }

    #[test]
    fn load_migrates_fetch_mode_to_pull() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        fs::write(&path, "mode: fetch\nrecursion: 2\nauto_stash: true\n").unwrap();

        let config = load_or_create_config(&path).unwrap();
        assert_eq!(config.mode, Some(Mode::Pull));
        assert_eq!(config.recursion, Some(2));
        assert_eq!(config.auto_stash, Some(true));

        let rewritten = fs::read_to_string(&path).unwrap();
        assert_eq!(rewritten, "mode: pull\nrecursion: 2\nauto_stash: true\n");
    }

    #[test]
    fn empty_or_fully_commented_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        for content in ["", "  \n", "# paths:\n#   - ~/projects\n\n# mode: push\n"] {
            fs::write(&path, content).unwrap();
            let config = load_or_create_config(&path).unwrap();
            assert_eq!(config.mode, None, "{content:?}");
            assert_eq!(config.paths, None, "{content:?}");
        }
    }

    #[test]
    fn config_written_by_the_old_serde_yaml_build_still_loads() {
        // Exactly what serde_yaml 0.9 emitted for the default config.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        fs::write(
            &path,
            "mode: pull\nquick: false\nrecursion: 1\ntrace: false\nauto_stash: false\n",
        )
        .unwrap();

        let config = load_or_create_config(&path).unwrap();

        assert_eq!(config.mode, Some(Mode::Pull));
        assert_eq!(config.quick, Some(false));
        assert_eq!(config.recursion, Some(1));
        assert_eq!(config.trace, Some(false));
        assert_eq!(config.auto_stash, Some(false));
    }

    #[test]
    fn a_new_config_file_is_a_commented_template_that_means_all_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("config.yml");

        let config = load_or_create_config(&path).unwrap();

        assert!(config.mode.is_none() && config.paths.is_none() && config.auto_stash.is_none());
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written, CONFIG_TEMPLATE);
        for key in [
            "paths",
            "mode",
            "recursion",
            "quick",
            "trace",
            "auto_stash",
            "fetch_on_start",
            "refresh_interval",
            "fetch_interval",
            "theme",
        ] {
            assert!(written.contains(&format!("# {key}:")), "{key} undocumented");
        }
        // And loading it again is stable.
        assert!(load_or_create_config(&path).unwrap().mode.is_none());
    }

    #[test]
    fn every_setting_in_the_template_is_valid_once_uncommented() {
        // Guards the template against drifting from the real settings: the
        // commented-out examples must deserialize as written.
        let uncommented: String = CONFIG_TEMPLATE
            .lines()
            .map(|line| line.strip_prefix("# ").unwrap_or(line))
            .filter(|line| {
                let line = line.trim_start();
                line.starts_with("paths:")
                    || line.starts_with("- ")
                    || [
                        "mode:",
                        "recursion:",
                        "quick:",
                        "trace:",
                        "auto_stash:",
                        "fetch_on_start:",
                        "refresh_interval:",
                        "fetch_interval:",
                        "theme:",
                    ]
                    .iter()
                    .any(|key| line.starts_with(key))
            })
            .collect::<Vec<_>>()
            .join("\n");

        let config: FileConfig = serde_saphyr::from_str(&uncommented).unwrap();

        assert_eq!(config.mode, Some(Mode::Pull));
        assert_eq!(config.recursion, Some(1));
        assert_eq!(config.quick, Some(false));
        assert_eq!(config.trace, Some(false));
        assert_eq!(config.auto_stash, Some(false));
        assert_eq!(config.fetch_on_start, Some(true));
        assert_eq!(config.refresh_interval, Some(30));
        assert_eq!(config.fetch_interval, Some(0));
        assert_eq!(config.theme, Some(ThemeChoice::Auto));
        assert_eq!(config.paths.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn the_theme_setting_takes_auto_dark_or_light() {
        for (text, expected) in [
            ("auto", ThemeChoice::Auto),
            ("dark", ThemeChoice::Dark),
            ("light", ThemeChoice::Light),
        ] {
            let config: FileConfig = serde_saphyr::from_str(&format!("theme: {text}\n")).unwrap();
            assert_eq!(config.theme, Some(expected), "{text}");
        }
        assert!(serde_saphyr::from_str::<FileConfig>("theme: solarized\n").is_err());
        assert_eq!(ThemeChoice::default(), ThemeChoice::Auto);
    }

    #[test]
    fn a_misspelled_setting_is_an_error_naming_the_file_and_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        fs::write(&path, "mode: pull\nauto-stash: true\n").unwrap();

        let error = load_or_create_config(&path).unwrap_err().to_string();

        assert!(error.contains("config.yml"), "{error}");
        assert!(error.contains("auto-stash"), "{error}");
    }

    #[test]
    fn migrating_fetch_mode_keeps_the_users_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        let original = "# my notes\nmode: fetch   # was fetch\n\n# scan\nrecursion: 2\n";
        fs::write(&path, original).unwrap();

        let config = load_or_create_config(&path).unwrap();

        assert_eq!(config.mode, Some(Mode::Pull));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# my notes\nmode: pull\n\n# scan\nrecursion: 2\n"
        );
    }

    #[test]
    fn only_a_mode_line_is_migrated() {
        assert_eq!(migrate_fetch_mode("mode: pull\n"), None);
        assert_eq!(migrate_fetch_mode("# mode: fetch\n"), None);
        assert_eq!(migrate_fetch_mode("paths:\n  - mode: fetch\n"), None);
        assert_eq!(
            migrate_fetch_mode("mode: \"fetch\"\nquick: true").as_deref(),
            Some("mode: pull\nquick: true")
        );
    }

    #[test]
    fn paths_and_mode_parse_from_yaml() {
        let config: FileConfig =
            serde_saphyr::from_str("mode: push\npaths:\n  - ~/projects\n  - /srv/repos\n").unwrap();

        assert_eq!(config.mode, Some(Mode::Push));
        assert_eq!(
            config.paths,
            Some(vec![
                PathBuf::from("~/projects"),
                PathBuf::from("/srv/repos")
            ])
        );
    }

    #[test]
    fn intervals_default_to_a_30s_refresh_and_no_repeated_fetch() {
        assert_eq!(
            interval("refresh_interval", None, DEFAULT_REFRESH_SECS, 5).unwrap(),
            Some(Duration::from_secs(30))
        );
        assert_eq!(interval("fetch_interval", None, 0, 60).unwrap(), None);
    }

    #[test]
    fn zero_turns_an_interval_off_and_other_values_are_taken_as_seconds() {
        assert_eq!(interval("refresh_interval", Some(0), 30, 5).unwrap(), None);
        assert_eq!(
            interval("fetch_interval", Some(300), 0, 60).unwrap(),
            Some(Duration::from_secs(300))
        );
    }

    #[test]
    fn an_interval_below_its_minimum_is_an_error_naming_the_setting() {
        let error = interval("fetch_interval", Some(10), 0, 60)
            .unwrap_err()
            .to_string();
        assert!(error.contains("fetch_interval"), "{error}");
        assert!(error.contains("at least 60"), "{error}");
        assert!(interval("refresh_interval", Some(4), 30, 5).is_err());
        assert!(interval("refresh_interval", Some(5), 30, 5).is_ok());
    }
}
