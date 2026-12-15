//! Background work: everything that leaves the UI thread. Each `spawn_*`
//! starts a task that reports back through `BgEvent` on the app's channel.

use std::{
    collections::HashSet,
    future::Future,
    path::{Path, PathBuf},
    time::Instant,
};

use futures::{StreamExt, future, stream};

use super::{
    App,
    state::{BgEvent, LocalAction, PanelKind, PanelState, RepoOpState},
    text::{branch_lines, branch_names},
    worktree::worktree_rows,
};
use crate::{
    Result,
    git::{Credentials, GitRunner, RemoteAction, RepositorySnapshot, worker_limit},
};

/// Fetch the content for a `b`/`s`/`v` panel. With more than one path in
/// `targets` and `kind == Branches`, shows only the branches common to every
/// target (queried concurrently — a serial loop would stall the UI for the
/// sum of the git round-trips); otherwise shows `current`'s own content.
pub(super) async fn load_panel_content(
    runner: &GitRunner,
    kind: PanelKind,
    current: &Path,
    targets: &[PathBuf],
) -> Result<PanelState> {
    if kind == PanelKind::Branches && targets.len() > 1 {
        let n = targets.len();
        let runner = runner.clone();
        let outputs = future::try_join_all(targets.iter().map(|p| {
            let runner = runner.clone();
            async move { runner.branches(p).await }
        }))
        .await?;
        let name_sets: Vec<HashSet<String>> = outputs
            .iter()
            .map(|branches| branch_names(branches))
            .collect();

        // Intersect all sets.
        let common = if let Some(first) = name_sets.first() {
            let mut acc = first.clone();
            for s in &name_sets[1..] {
                acc.retain(|name| s.contains(name));
            }
            acc
        } else {
            HashSet::new()
        };

        let mut names: Vec<&str> = common.iter().map(String::as_str).collect();
        names.sort_unstable();

        let title = format!("Branches ({n} repos)");
        let content = names.join("\n");
        return Ok(PanelState::new_navigable(kind, title, &content));
    }

    let (title, content) = match kind {
        PanelKind::Branches => (
            "Branches".into(),
            branch_lines(&runner.branches(current).await?),
        ),
        PanelKind::Commits => ("Commits".into(), runner.commit_log(current).await?),
        PanelKind::Info => ("Info".into(), runner.status_text(current).await?),
    };
    Ok(match kind {
        PanelKind::Branches => PanelState::new_navigable(kind, title, &content),
        _ => PanelState::new_text(kind, title, &content),
    })
}

/// Run `work` on its own task so that a panic inside it comes back through
/// `on_panic` instead of silently killing the task.
///
/// A dead task never sends its result event, which would leave a repo on
/// "Working" (or the loading screen / fetch spinner) forever.
pub(super) async fn guarded<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
    on_panic: impl FnOnce(String) -> T,
) -> T {
    match tokio::spawn(work).await {
        Ok(value) => value,
        Err(join_error) => on_panic(join_error.to_string()),
    }
}

pub(super) fn internal_error(detail: impl std::fmt::Display) -> crate::error::AppError {
    crate::error::AppError::Message(format!("internal error: {detail}"))
}

/// Re-read a repo after an operation, reusing what's still valid from its
/// previous snapshot (see [`RepositorySnapshot::refresh`]).
pub(super) async fn snapshot_after(
    runner: &GitRunner,
    path: &Path,
    previous: Option<&RepositorySnapshot>,
) -> Option<RepositorySnapshot> {
    match previous {
        Some(previous) => previous.refresh(runner).await.ok(),
        None => runner.status_snapshot(path).await.ok(),
    }
}

/// Startup fetch for one repo: `fetch --prune`, a fresh snapshot, and — if
/// that shows incoming commits — whether pulling them would fast-forward
/// cleanly (which decides if the repo is pre-selected).
pub(super) async fn fetch_and_check(runner: GitRunner, previous: RepositorySnapshot) -> BgEvent {
    let path = previous.path.clone();
    let fetch_error = runner
        .run(&path, ["fetch", "--prune"])
        .await
        .err()
        .map(|e| e.to_string().replace('\n', " | "));
    let Ok(snapshot) = previous.refresh(&runner).await else {
        return BgEvent::RepoFetchDone {
            path,
            snapshot: None,
            queue: false,
            fetch_error,
        };
    };
    let b = &snapshot.branch;
    let queue = match &b.upstream {
        Some(up) if b.behind > 0 && !b.no_upstream && !snapshot.has_conflicts => {
            runner.fast_forward_safe(&path, up, !snapshot.dirty).await
        }
        _ => false,
    };
    BgEvent::RepoFetchDone {
        path,
        snapshot: Some(snapshot),
        queue,
        fetch_error,
    }
}

impl App {
    // ── Background task management ────────────────────────────────────────────

    pub(super) fn spawn_op(&mut self, path: PathBuf, action: RemoteAction) {
        self.spawn_op_inner(path, action, None);
    }

    pub(super) fn spawn_op_with_credentials(
        &mut self,
        path: PathBuf,
        action: RemoteAction,
        creds: Credentials,
    ) {
        self.spawn_op_inner(path, action, Some(creds));
    }

    pub(super) fn spawn_op_inner(
        &mut self,
        path: PathBuf,
        action: RemoteAction,
        creds: Option<Credentials>,
    ) {
        let auto_stash = self.auto_stash;
        if let Some(repo) = self.repo_mut(&path) {
            repo.state = RepoOpState::Working;
        }
        let previous = self.snapshot_of(&path);
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        tokio::spawn(async move {
            let (result, snapshot) = guarded(
                {
                    let (runner, path) = (runner.clone(), path.clone());
                    async move {
                        let result = runner
                            .run_remote_action_auto_stash(&path, action, creds.as_ref(), auto_stash)
                            .await;
                        (
                            result,
                            snapshot_after(&runner, &path, previous.as_ref()).await,
                        )
                    }
                },
                |detail| (Err(internal_error(detail)), None),
            )
            .await;
            let _ = tx.send(BgEvent::OpResult {
                path,
                action,
                result,
                snapshot,
            });
        });
    }

    /// Runs `fast_forward_safe` for repos whose `behind` count just increased.
    /// `candidates` is `(path, upstream, is_clean)`.
    pub(super) fn spawn_pull_safety_check(&self, candidates: Vec<(PathBuf, String, bool)>) {
        if candidates.is_empty() {
            return;
        }
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        tokio::spawn(async move {
            let cap = worker_limit();
            let results: Vec<(PathBuf, bool)> = stream::iter(candidates)
                .map(|(path, upstream, clean)| {
                    let runner = runner.clone();
                    async move {
                        let safe = runner.fast_forward_safe(&path, &upstream, clean).await;
                        (path, safe)
                    }
                })
                .buffer_unordered(cap)
                .collect()
                .await;
            let _ = tx.send(BgEvent::PullSafetyChecked(results));
        });
    }

    /// Spawn a local (non-remote) git operation in the background.
    pub(super) fn spawn_local_op(&mut self, path: PathBuf, action: LocalAction) {
        // The result event carries the action back, so the handler knows what
        // just finished (and whether it belongs to a follow-up batch).
        let finished = action.clone();
        if let Some(repo) = self.repo_mut(&path) {
            repo.state = RepoOpState::Working;
        }
        let previous = self.snapshot_of(&path);
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        tokio::spawn(async move {
            let (result, snapshot) = guarded(
                {
                    let (runner, path) = (runner.clone(), path.clone());
                    async move {
                        let result = match action {
                            LocalAction::Commit(ref msg) => runner.commit_all(&path, msg).await,
                            LocalAction::CreateBranch(ref name) => {
                                runner.create_branch(&path, name).await
                            }
                            LocalAction::CreateTag {
                                ref name,
                                ref message,
                            } => runner.create_tag(&path, name, message.as_deref()).await,
                            LocalAction::Checkout(ref name) => {
                                runner.checkout_reference(&path, name).await
                            }
                            LocalAction::CheckoutRemote(ref name) => {
                                runner.checkout_remote_branch(&path, name).await
                            }
                            LocalAction::DeleteBranch(ref name) => {
                                runner.delete_local_branch(&path, name).await
                            }
                            LocalAction::ForceDeleteBranch(ref name) => {
                                runner.force_delete_local_branch(&path, name).await
                            }
                            LocalAction::DeleteRemoteBranch(ref name) => {
                                runner.delete_remote_branch(&path, name).await
                            }
                            LocalAction::StashPush(ref msg) => {
                                runner.stash_push(&path, msg.as_deref(), false).await
                            }
                            LocalAction::StashPop => runner.stash_pop(&path).await,
                            LocalAction::StashDrop => runner.stash_drop(&path).await,
                            LocalAction::ResetUpstream { hard: true } => {
                                runner.hard_reset_to_upstream(&path).await
                            }
                            LocalAction::ResetUpstream { hard: false } => {
                                runner.reset_to_upstream(&path).await
                            }
                            LocalAction::SetUpstream {
                                ref remote,
                                ref branch,
                            } => runner.set_upstream(&path, remote, branch).await,
                        };
                        (
                            result,
                            snapshot_after(&runner, &path, previous.as_ref()).await,
                        )
                    }
                },
                |detail| (Err(internal_error(detail)), None),
            )
            .await;
            let _ = tx.send(BgEvent::LocalResult {
                path,
                action: finished,
                result,
                snapshot,
            });
        });
    }

    pub(super) fn spawn_background_fetch(&mut self) {
        self.last_fetch = Instant::now();
        // Repos with an upstream — including ones whose upstream is
        // configured but gone (e.g. the remote branch was renamed): fetching
        // is how they recover.
        let mut candidates: Vec<RepositorySnapshot> = Vec::new();
        for repo in &mut self.repos {
            let b = &repo.snapshot.branch;
            if !b.no_upstream || b.upstream.is_some() {
                repo.fetching = true;
                candidates.push(repo.snapshot.clone());
            }
        }
        if candidates.is_empty() {
            return;
        }

        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        tokio::spawn(async move {
            stream::iter(candidates)
                .for_each_concurrent(Some(worker_limit()), |previous| {
                    let runner = runner.clone();
                    let tx = tx.clone();
                    async move {
                        let fallback_path = previous.path.clone();
                        let event = guarded(fetch_and_check(runner, previous), |detail| {
                            BgEvent::RepoFetchDone {
                                path: fallback_path,
                                snapshot: None,
                                queue: false,
                                fetch_error: Some(internal_error(detail).to_string()),
                            }
                        })
                        .await;
                        let _ = tx.send(event);
                    }
                })
                .await;
        });
    }

    pub(super) fn spawn_refresh(&mut self) {
        // The version rides along so a result that an operation has since
        // superseded can be recognised (see `RepoView::version`).
        let previous: Vec<(u32, RepositorySnapshot)> = self
            .repos
            .iter()
            .map(|r| (r.version, r.snapshot.clone()))
            .collect();
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        let cap = worker_limit();
        self.last_refresh = Instant::now();
        tokio::spawn(async move {
            let snapshots: Vec<(PathBuf, u32, RepositorySnapshot)> = stream::iter(previous)
                .map(|(version, previous)| {
                    let runner = runner.clone();
                    async move {
                        previous
                            .refresh(&runner)
                            .await
                            .ok()
                            .map(|snap| (previous.path, version, snap))
                    }
                })
                .buffer_unordered(cap)
                .filter_map(future::ready)
                .collect()
                .await;
            let _ = tx.send(BgEvent::RefreshComplete { snapshots });
        });
    }

    pub(super) fn spawn_load_worktrees(&self) {
        // `order` preserves the repo table's current sort in the worktree
        // view (buffer_unordered below completes out of order); `repo_path`
        // is the stable identity each row is paired back to a repo with.
        let repos: Vec<_> = self
            .repos
            .iter()
            .enumerate()
            .map(|(order, r)| (order, r.snapshot.path.clone(), r.snapshot.name.clone()))
            .collect();
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        let cap = worker_limit();
        tokio::spawn(async move {
            let mut results: Vec<(usize, PathBuf, String, String)> = stream::iter(repos)
                .map(|(order, repo_path, repo_name)| {
                    let runner = runner.clone();
                    async move {
                        runner
                            .worktree_list(&repo_path)
                            .await
                            .ok()
                            .map(|listing| (order, repo_path, repo_name, listing))
                    }
                })
                .buffer_unordered(cap)
                .filter_map(future::ready)
                .collect()
                .await;
            results.sort_by_key(|(order, ..)| *order);

            let repos: Vec<_> = results
                .into_iter()
                .map(|(_, repo_path, repo_name, listing)| (repo_path, repo_name, listing))
                .collect();
            let mut wt_rows = worktree_rows(&repos);

            // A linked worktree has its own branch, changes and HEAD: load
            // that status instead of showing its owner's.
            // (Owned pairs, so the stream below borrows nothing from `wt_rows`.)
            let linked: Vec<(usize, PathBuf)> = wt_rows
                .iter()
                .enumerate()
                .filter(|(_, row)| !row.is_owner_checkout())
                .map(|(index, row)| (index, row.path.clone()))
                .collect();
            let own_status: Vec<(usize, Option<RepositorySnapshot>)> = stream::iter(linked)
                .map(|(index, path)| {
                    let runner = runner.clone();
                    async move { (index, runner.status_snapshot(&path).await.ok()) }
                })
                .buffer_unordered(cap)
                .collect()
                .await;
            for (index, snapshot) in own_status {
                wt_rows[index].snapshot = snapshot;
            }
            let _ = tx.send(BgEvent::WorktreesReady(wt_rows));
        });
    }
}
