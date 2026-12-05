//! Worktree data and background actions: parsing `git worktree list
//! --porcelain` output into display rows, resolving a selected worktree's
//! context (is it the primary checkout? is it locked?), and running a
//! worktree action entirely off the key-handler path. None of this touches
//! `App` directly — see `App::spawn_worktree_op` for the caller.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{
    Result,
    git::{GitRunner, RepositorySnapshot},
};

/// A worktree action, executed entirely off the synchronous key-handler
/// path (see `App::spawn_worktree_op`). `Remove` and `ToggleLock` first
/// resolve the selected worktree's context (is it the primary checkout? is
/// it locked?) — a step `worktree_context` used to run inline in the key
/// handler, blocking the UI for the round-trip and, on error, unwinding out
/// of `handle_key` and killing the whole session.
#[derive(Clone)]
pub(super) enum WorktreeOp {
    Remove,
    ToggleLock,
    Prune,
    Add { dest: PathBuf, branch: String },
}

impl WorktreeOp {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Remove => "worktree removed",
            Self::ToggleLock => "worktree lock toggled",
            Self::Prune => "worktree pruned",
            Self::Add { .. } => "new worktree done",
        }
    }
}

/// Run `op` against the worktree at `selected`. `Remove`/`ToggleLock`
/// resolve `worktree_context` first and refuse on the primary checkout,
/// matching the guard the old synchronous handlers enforced inline.
pub(super) async fn run_worktree_op(
    runner: &GitRunner,
    selected: &Path,
    op: WorktreeOp,
) -> Result<String> {
    match op {
        WorktreeOp::Prune => runner.worktree_prune(selected).await,
        WorktreeOp::Add { dest, branch } => runner.worktree_add(selected, &dest, &branch).await,
        WorktreeOp::Remove => {
            let ctx = worktree_context(runner, selected).await?;
            if ctx.selected_is_primary {
                return Err(crate::error::AppError::Message(
                    "cannot remove primary worktree".into(),
                ));
            }
            runner.worktree_remove(&ctx.primary_path, selected).await
        }
        WorktreeOp::ToggleLock => {
            let ctx = worktree_context(runner, selected).await?;
            if ctx.selected_is_primary {
                return Err(crate::error::AppError::Message(
                    "cannot lock primary worktree".into(),
                ));
            }
            if ctx.selected_is_locked {
                runner.worktree_unlock(&ctx.primary_path, selected).await
            } else {
                runner.worktree_lock(&ctx.primary_path, selected).await
            }
        }
    }
}

// ── Worktree display rows ─────────────────────────────────────────────────────

pub(super) struct WtDisplayRow {
    pub(super) path: PathBuf,
    pub(super) display_name: String,
    pub(super) wt_label: String,
    /// The owning repo's *own* path (i.e. `RepoView::snapshot.path`), not an
    /// index into `App::repos` — an index captured when worktrees were
    /// loaded silently goes stale the next time `repos` is re-sorted (e.g.
    /// the periodic refresh), pairing this row with the wrong repo. A path
    /// stays a valid, stable key across any reordering.
    pub(super) repo_path: PathBuf,
    /// The repository's own checkout (as opposed to a linked worktree):
    /// it can't be removed, so no confirmation is needed to refuse.
    pub(super) is_primary: bool,
    /// Status of *this* checkout when it is not the repository's own
    /// directory (a linked worktree, or a primary that wasn't scanned).
    /// `None` means the owning repo's snapshot describes it.
    pub(super) snapshot: Option<RepositorySnapshot>,
}

impl WtDisplayRow {
    /// Whether the owning repository's own snapshot already describes this
    /// row, so no separate `git status` is needed for it.
    pub(super) fn is_owner_checkout(&self) -> bool {
        normalize_path(&self.path) == normalize_path(&self.repo_path)
    }
}

/// Build the rows of worktree mode from each repository's
/// `git worktree list --porcelain` output (`(repo path, repo name, listing)`,
/// in table order).
///
/// Every worktree of a family shows up in the listing of *each* of its
/// members, and discovery finds linked worktrees as repositories of their
/// own (gitbatch's own `n` creates them as sibling directories). Without
/// grouping, a family with two checkouts would be listed twice. A family is
/// therefore emitted once, under the repository that is its primary
/// checkout when that is among the scanned ones, else under the first member.
pub(super) fn worktree_rows(repos: &[(PathBuf, String, String)]) -> Vec<WtDisplayRow> {
    let families: Vec<(Vec<WtEntry>, String)> = repos
        .iter()
        .map(|(_, _, listing)| {
            let entries = parse_worktree_listing(listing);
            let key = entries
                .first()
                .map(|primary| normalize_path(&primary.path))
                .unwrap_or_default();
            (entries, key)
        })
        .collect();

    let mut owners: HashMap<String, usize> = HashMap::new();
    for (index, ((repo_path, _, _), (_, key))) in repos.iter().zip(&families).enumerate() {
        let owns_family = normalize_path(repo_path) == *key;
        if owns_family || !owners.contains_key(key) {
            owners.insert(key.clone(), index);
        }
    }

    let mut rows = Vec::new();
    for (index, ((repo_path, repo_name, _), (entries, key))) in
        repos.iter().zip(families).enumerate()
    {
        if owners.get(key.as_str()) != Some(&index) {
            continue;
        }
        if entries.len() <= 1 {
            rows.push(WtDisplayRow {
                path: entries
                    .into_iter()
                    .next()
                    .map(|e| e.path)
                    .unwrap_or_default(),
                display_name: repo_name.clone(),
                wt_label: String::new(),
                repo_path: repo_path.clone(),
                is_primary: true,
                snapshot: None,
            });
            continue;
        }
        for entry in entries {
            let wt_label = if entry.is_primary {
                "[main]".to_string()
            } else {
                let base = entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("[{base}]")
            };
            rows.push(WtDisplayRow {
                path: entry.path,
                display_name: repo_name.clone(),
                wt_label,
                repo_path: repo_path.clone(),
                is_primary: entry.is_primary,
                snapshot: None,
            });
        }
    }
    rows
}

pub(super) struct WtEntry {
    pub(super) path: PathBuf,
    pub(super) is_primary: bool,
    pub(super) locked: bool,
}

/// Parse `git worktree list --porcelain`: blank-line separated blocks that
/// start with `worktree <path>`; the first block is the primary checkout and
/// a `locked` line (optionally followed by a reason) marks a locked one.
pub(super) fn parse_worktree_listing(text: &str) -> Vec<WtEntry> {
    let mut entries: Vec<WtEntry> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            entries.push(WtEntry {
                path: PathBuf::from(path),
                is_primary: entries.is_empty(),
                locked: false,
            });
        } else if (line == "locked" || line.starts_with("locked "))
            && let Some(entry) = entries.last_mut()
        {
            entry.locked = true;
        }
    }
    entries
}

// ── Worktree context ──────────────────────────────────────────────────────────

struct WorktreeContext {
    primary_path: PathBuf,
    selected_is_primary: bool,
    selected_is_locked: bool,
}

async fn worktree_context(runner: &GitRunner, selected: &Path) -> Result<WorktreeContext> {
    let listing = runner.worktree_list(selected).await?;
    let entries = parse_worktree_listing(&listing);
    let selected_norm = normalize_path(selected);
    let selected_entry = entries
        .iter()
        .find(|entry| normalize_path(&entry.path) == selected_norm);
    let primary_path = entries
        .first()
        .map_or_else(|| selected.to_path_buf(), |entry| entry.path.clone());

    Ok(WorktreeContext {
        primary_path,
        selected_is_primary: selected_entry.is_some_and(|entry| entry.is_primary),
        selected_is_locked: selected_entry.is_some_and(|entry| entry.locked),
    })
}

fn normalize_path(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Default sibling path for a new linked worktree: `<repo>.<branch-sanitized>`
/// next to the repo it's created from.
pub(super) fn default_worktree_path(repo_path: &Path, branch: &str) -> PathBuf {
    let repo_name = repo_path
        .file_name()
        .map_or_else(|| "worktree".into(), |n| n.to_string_lossy().into_owned());
    let sanitized: String = branch
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' => c,
            _ => '-',
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    repo_path
        .parent()
        .unwrap_or(repo_path)
        .join(format!("{repo_name}.{sanitized}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "worktree /src/app\nHEAD aaaa\nbranch refs/heads/main\n\n\
        worktree /src/app.feature\nHEAD bbbb\nbranch refs/heads/feature\nlocked\n\n\
        worktree /src/app.fix\nHEAD cccc\ndetached\nlocked being rebased\n\n\
        worktree /src/app.plain\nHEAD dddd\ndetached\n";

    #[test]
    fn the_first_worktree_is_primary_and_locks_attach_to_their_own_block() {
        let entries = parse_worktree_listing(LISTING);
        let flags: Vec<_> = entries
            .iter()
            .map(|e| (e.path.to_str().unwrap(), e.is_primary, e.locked))
            .collect();
        assert_eq!(
            flags,
            [
                ("/src/app", true, false),
                ("/src/app.feature", false, true),
                ("/src/app.fix", false, true),
                ("/src/app.plain", false, false),
            ]
        );
    }

    #[test]
    fn an_empty_listing_has_no_worktrees() {
        assert!(parse_worktree_listing("").is_empty());
    }

    fn listing(paths: &[&str]) -> String {
        paths
            .iter()
            .map(|path| format!("worktree {path}\nHEAD aaaa\ndetached\n"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn describe(rows: &[WtDisplayRow]) -> Vec<(String, String, bool)> {
        rows.iter()
            .map(|r| (r.display_name.clone(), r.wt_label.clone(), r.is_primary))
            .collect()
    }

    #[test]
    fn a_family_found_through_two_of_its_checkouts_is_listed_once_under_the_primary() {
        let both = listing(&["/src/app", "/src/app.feature"]);
        // Table order puts the linked worktree first on purpose.
        let rows = worktree_rows(&[
            (
                "/src/app.feature".into(),
                "app.feature".into(),
                both.clone(),
            ),
            ("/src/app".into(), "app".into(), both),
        ]);

        assert_eq!(
            describe(&rows),
            [
                ("app".into(), "[main]".into(), true),
                ("app".into(), "[app.feature]".into(), false),
            ]
        );
        assert!(rows.iter().all(|r| r.repo_path == Path::new("/src/app")));
    }

    #[test]
    fn a_family_without_its_primary_among_the_repos_is_owned_by_the_first_member() {
        let both = listing(&["/elsewhere/app", "/src/app.a"]);
        let rows = worktree_rows(&[("/src/app.a".into(), "app.a".into(), both)]);

        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.repo_path == Path::new("/src/app.a")));
    }

    #[test]
    fn unrelated_repositories_each_get_a_row_and_keep_table_order() {
        let rows = worktree_rows(&[
            ("/src/b".into(), "b".into(), listing(&["/src/b"])),
            ("/src/a".into(), "a".into(), listing(&["/src/a"])),
        ]);

        assert_eq!(
            describe(&rows),
            [
                ("b".into(), String::new(), true),
                ("a".into(), String::new(), true)
            ]
        );
    }

    #[test]
    fn only_checkouts_other_than_the_owners_own_directory_need_their_own_status() {
        let row = |path: &str, repo: &str| WtDisplayRow {
            path: path.into(),
            display_name: "app".into(),
            wt_label: String::new(),
            repo_path: repo.into(),
            is_primary: false,
            snapshot: None,
        };
        assert!(row("/src/app", "/src/app").is_owner_checkout());
        assert!(!row("/src/app.feature", "/src/app").is_owner_checkout());
    }
}
