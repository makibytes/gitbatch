use std::{
    cmp::Ordering,
    collections::VecDeque,
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossterm::{
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind},
    execute,
};
use futures::{StreamExt, stream};
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;

use crate::{
    AppError, Result,
    config::AppConfig,
    git::{GitRunner, RemoteAction, RepositorySnapshot, worker_limit},
    mode::Mode,
};

mod bindings;
mod draw;
mod keys;
mod state;
mod tasks;
mod text;
mod theme;
mod worktree;

use bindings::Nav;
use draw::{display_action, draw};
use state::{
    AuthPromptState, BgEvent, ConfirmAction, ConfirmPromptState, FailKind, FollowUp, ListView,
    LocalAction, PanelKind, PanelState, PromptState, QueueOrigin, RangeSelect, RepoOpState,
    RepoView, SelectionOutcome, SortMode, fail_kind, op_state_from_result, result_message,
};
use tasks::guarded;
// Icons, layout constants and the palettes: ~40 names, used all over.
#[allow(clippy::wildcard_imports)]
use theme::*;
use worktree::WtDisplayRow;

/// Whether `mode` has something to do in `repo`: commits ahead of the
/// upstream or an annotated tag not yet pushed for Push, incoming commits for
/// every pull-like mode. Used both to decide what `queue_all` may select and,
/// on a mode change, which existing `User`-origin selections have become moot
/// for the new mode.
///
/// A branch without an upstream counts for Push (the push itself publishes it,
/// with `-u`) but not for the pull-like modes, which have nothing to pull
/// from. `queue_all` still skips such repos on its own: `a` never selects one.
///
/// Deliberately ignores dirty/conflict state — callers that care (currently
/// only `queue_all`) check that themselves, since how conservative to be
/// about it differs by call site.
fn mode_has_relevant_commits(repo: &RepoView, mode: Mode) -> bool {
    let b = &repo.snapshot.branch;
    if b.detached {
        return false;
    }
    match mode {
        Mode::Push => b.no_upstream || b.ahead > 0 || !repo.unpushed_tags.is_empty(),
        Mode::Pull | Mode::Merge | Mode::Rebase | Mode::Fetch => !b.no_upstream && b.behind > 0,
    }
}

// ── App ───────────────────────────────────────────────────────────────────────

struct App {
    repos: Vec<RepoView>,
    /// Cursor and scroll position of the repo table.
    repo_list: ListView,
    loading: bool,
    load_done: usize,
    load_total: usize,
    mode: Mode,
    auto_stash: bool,
    show_help: bool,
    help_scroll: usize,
    sort_mode: SortMode,
    panel: Option<PanelState>,
    /// Kind of panel content currently being fetched in the background, if
    /// any. Guards `PanelReady` against clobbering a newer view: if the user
    /// closed the panel or switched to a different kind before an in-flight
    /// fetch completes, the stale result is dropped instead of applied.
    pending_panel: Option<PanelKind>,
    /// Measured visible body height of the active panel. Updated during draw
    /// so keyboard navigation tracks the actual terminal size.
    panel_viewport: usize,
    prompt: Option<PromptState>,
    worktree_mode: bool,
    wt_rows: Vec<WtDisplayRow>,
    /// Cursor and scroll position of the worktree table.
    wt_list: ListView,
    msg_scroll: usize,
    /// The `/` filter text (empty: no filter). Matches repo names,
    /// case-insensitively; see `set_filter`.
    filter: String,
    /// True while the user is typing the filter (the bottom bar is its input).
    filter_editing: bool,
    /// Shift+↑/↓ selection in progress, if any.
    range: Option<RangeSelect>,
    auth_prompt: Option<AuthPromptState>,
    auth_prompt_queue: VecDeque<AuthPromptState>,
    confirm_prompt: Option<ConfirmPromptState>,
    confirm_prompt_queue: VecDeque<ConfirmPromptState>,
    /// What to do once the running tag/commit/branch/checkout batch has
    /// finished everywhere (see `advance_follow_up`).
    follow_up: Option<FollowUp>,
    tick: u64,
    runner: GitRunner,
    event_tx: mpsc::UnboundedSender<BgEvent>,
    event_rx: mpsc::UnboundedReceiver<BgEvent>,
    last_refresh: Instant,
    /// Re-read every repo's status this often; `None` = only on demand (`R`).
    refresh_every: Option<Duration>,
    last_fetch: Instant,
    /// Fetch every repo's remotes again this often; `None` = only at startup.
    fetch_every: Option<Duration>,
    needs_full_redraw: bool,
    /// Fetch every repo's remotes once loading finishes (`--no-fetch` and
    /// the `fetch_on_start` setting turn this off).
    fetch_on_start: bool,
    /// Brief non-blocking feedback for selection and mode changes.
    notice: Option<(String, u64)>,
    /// Configuration warnings (e.g. a missing scan directory) to show once
    /// loading has finished — the loading screen would hide them earlier.
    startup_notice: Option<String>,
    /// Cached repo-table column widths, keyed by the area width and
    /// repo/worktree mode they were computed for. `None` forces a recompute.
    /// Set to `None` whenever repo or worktree data changes.
    col_widths: Option<ColWidths>,
    /// Colours of the light or dark theme (chosen once, in `run`).
    palette: &'static Palette,
}

/// Repo-table column widths, cached across frames (see `App::col_widths`).
#[derive(Clone, Copy)]
struct ColWidths {
    area_width: u16,
    in_wt: bool,
    repo_col_w: u16,
    branch_col_w: u16,
    age_col_w: u16,
    show_age: bool,
}

impl App {
    fn new(runner: GitRunner, mode: Mode, auto_stash: bool, load_total: usize) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            repos: Vec::with_capacity(load_total),
            repo_list: ListView::default(),
            loading: true,
            load_done: 0,
            load_total,
            mode,
            auto_stash,
            show_help: false,
            help_scroll: 0,
            sort_mode: SortMode::Modified,
            panel: None,
            pending_panel: None,
            panel_viewport: 1,
            prompt: None,
            worktree_mode: false,
            wt_rows: Vec::new(),
            wt_list: ListView::default(),
            msg_scroll: 0,
            filter: String::new(),
            filter_editing: false,
            range: None,
            auth_prompt: None,
            auth_prompt_queue: VecDeque::new(),
            confirm_prompt: None,
            confirm_prompt_queue: VecDeque::new(),
            follow_up: None,
            tick: 0,
            runner,
            event_tx: tx,
            event_rx: rx,
            last_refresh: Instant::now(),
            refresh_every: Some(Duration::from_secs(crate::config::DEFAULT_REFRESH_SECS)),
            last_fetch: Instant::now(),
            fetch_every: None,
            needs_full_redraw: false,
            fetch_on_start: true,
            notice: None,
            startup_notice: None,
            col_widths: None,
            palette: &DARK,
        }
    }

    fn start_loading(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.loading = false;
            return;
        }
        let tx = self.event_tx.clone();
        let runner = self.runner.clone();
        let cap = worker_limit();
        tokio::spawn(async move {
            let mut stream = stream::iter(paths)
                .map(|path| {
                    let runner = runner.clone();
                    async move {
                        // A panic must still count as one loaded-or-skipped
                        // repo, or the loading screen never finishes.
                        let loaded = guarded(
                            async move { runner.status_snapshot(&path).await.ok() },
                            |_| None,
                        )
                        .await;
                        loaded.map_or(BgEvent::RepoSkipped, BgEvent::RepoLoaded)
                    }
                })
                .buffer_unordered(cap);
            while let Some(ev) = stream.next().await {
                if tx.send(ev).is_err() {
                    break;
                }
            }
        });
    }

    fn check_load_complete(&mut self) {
        if self.loading && self.load_done >= self.load_total {
            self.post_load();
        }
    }

    /// Nothing is loading, running or waiting for an answer, so background
    /// work may start without fighting the user's own operations.
    fn is_idle(&self) -> bool {
        !self.loading
            && !self.any_working()
            && self.auth_prompt.is_none()
            && self.confirm_prompt.is_none()
    }

    fn refresh_due(&self) -> bool {
        self.refresh_every
            .is_some_and(|every| self.last_refresh.elapsed() >= every)
    }

    fn fetch_due(&self) -> bool {
        self.fetch_every
            .is_some_and(|every| self.last_fetch.elapsed() >= every)
    }

    fn post_load(&mut self) {
        self.loading = false;
        self.sort();
        self.auto_select();
        self.last_refresh = Instant::now();
        if self.fetch_on_start {
            self.spawn_background_fetch();
        }
        if let Some(notice) = self.startup_notice.take() {
            self.set_notice(notice);
        }
    }

    fn auto_select(&mut self) {
        // Prefer repos that need attention: incoming commits first, then dirty
        for (i, repo) in self.repos.iter().enumerate() {
            if repo.snapshot.branch.behind > 0 {
                self.repo_list.cursor = i;
                return;
            }
        }
        for (i, repo) in self.repos.iter().enumerate() {
            if repo.snapshot.dirty {
                self.repo_list.cursor = i;
                return;
            }
        }
        self.repo_list.cursor = 0;
    }

    /// The repo under the cursor, if the filter lets it through.
    fn current(&self) -> Option<&RepoView> {
        self.repos
            .get(self.repo_list.cursor)
            .filter(|repo| !repo.hidden)
    }

    /// How many repos the filter lets through. They are exactly the first
    /// `visible_len()` entries of `repos`: `sort` keeps hidden ones last.
    fn visible_len(&self) -> usize {
        self.repos.partition_point(|repo| !repo.hidden)
    }

    /// Replace the `/` filter and re-partition the list. Matching is a
    /// case-insensitive substring test on the repo name.
    fn set_filter(&mut self, filter: String) {
        let needle = filter.to_lowercase();
        let followed = self
            .repos
            .get(self.repo_list.cursor)
            .map(|r| r.snapshot.path.clone());
        for repo in &mut self.repos {
            repo.hidden =
                !needle.is_empty() && !repo.snapshot.name.to_lowercase().contains(&needle);
        }
        self.filter = filter;
        self.range = None;
        self.msg_scroll = 0;
        self.repo_list.offset = 0;
        self.sort_keeping(followed);
        // If the repo the cursor was on got filtered out, start at the first
        // match, as any fuzzy finder does.
        if self.repo_list.cursor >= self.visible_len() {
            self.repo_list.cursor = 0;
        }
        self.col_widths = None;
    }

    /// Selected repos that the current filter hides (and that batch actions
    /// therefore ignore).
    fn hidden_selected_count(&self) -> usize {
        self.repos
            .iter()
            .filter(|r| r.hidden && r.is_queued())
            .count()
    }

    /// Shift+↑/↓: move the cursor and select every row between where the
    /// range started and the cursor. Moving back over rows deselects them
    /// again, except those that were selected before the range began.
    fn extend_range(&mut self, delta: isize) {
        if self.range.is_none() {
            let Some(anchor) = self.current_path() else {
                return;
            };
            let already_selected = self
                .repos
                .iter()
                .filter(|r| r.is_queued())
                .map(|r| r.snapshot.path.clone())
                .collect();
            self.range = Some(RangeSelect {
                anchor,
                already_selected,
            });
        }
        self.move_cursor(delta);
        let Some(range) = self.range.take() else {
            return;
        };
        let visible = self.visible_len();
        if let Some(anchor) = self.repos[..visible]
            .iter()
            .position(|r| r.snapshot.path == range.anchor)
        {
            let (low, high) = (
                anchor.min(self.repo_list.cursor),
                anchor.max(self.repo_list.cursor),
            );
            for (i, repo) in self.repos[..visible].iter_mut().enumerate() {
                let wanted = (low..=high).contains(&i)
                    || range.already_selected.contains(&repo.snapshot.path);
                match (&repo.state, wanted) {
                    (
                        RepoOpState::Idle | RepoOpState::Success(_) | RepoOpState::Fail { .. },
                        true,
                    ) => repo.state = RepoOpState::Queued(QueueOrigin::User),
                    (RepoOpState::Queued(QueueOrigin::User), false) => {
                        repo.state = RepoOpState::Idle;
                    }
                    _ => {}
                }
            }
        }
        self.range = Some(range);
    }

    fn current_path(&self) -> Option<PathBuf> {
        if self.worktree_mode {
            self.wt_rows
                .get(self.wt_list.cursor)
                .map(|r| r.path.clone())
        } else {
            self.current().map(|r| r.snapshot.path.clone())
        }
    }

    fn current_mut(&mut self) -> Option<&mut RepoView> {
        let repo_path = self.current_repo_path()?;
        self.repo_mut(&repo_path)
    }

    /// The primary repo that owns the current selection: itself outside
    /// worktree mode, or the repo a selected worktree row belongs to. A
    /// linked (non-primary) worktree has no `RepoView` of its own, so this
    /// is not always the same as `current_path()`.
    fn current_repo_path(&self) -> Option<PathBuf> {
        if self.worktree_mode {
            self.wt_rows
                .get(self.wt_list.cursor)
                .map(|r| r.repo_path.clone())
        } else {
            self.current().map(|r| r.snapshot.path.clone())
        }
    }

    /// A copy of the snapshot currently held for `path`, if it's listed.
    fn snapshot_of(&self, path: &Path) -> Option<RepositorySnapshot> {
        self.repos
            .iter()
            .find(|r| r.snapshot.path == path)
            .map(|r| r.snapshot.clone())
    }

    fn repo_name_for_path(&self, path: &Path) -> Option<String> {
        self.repos
            .iter()
            .find(|r| r.snapshot.path == path)
            .map(|r| r.snapshot.name.clone())
    }

    /// Apply a navigation key to the repo (or worktree) list.
    fn navigate(&mut self, nav: Nav) {
        let len = if self.worktree_mode {
            self.wt_rows.len()
        } else {
            self.visible_len()
        } as isize;
        // Jumps are just moves far enough to hit the clamp.
        self.move_cursor(match nav {
            Nav::Up => -1,
            Nav::Down => 1,
            Nav::PageUp => -PAGE_JUMP,
            Nav::PageDown => PAGE_JUMP,
            Nav::Top => -len,
            Nav::Bottom => len,
        });
    }

    fn move_cursor(&mut self, delta: isize) {
        self.msg_scroll = 0;
        if self.worktree_mode {
            self.wt_list.move_by(delta, self.wt_rows.len());
        } else {
            let visible = self.visible_len();
            self.repo_list.move_by(delta, visible);
        }
    }

    fn toggle_queue(&mut self) {
        if let Some(repo) = self.current_mut() {
            repo.toggle_queue();
        }
    }

    fn set_notice(&mut self, message: impl Into<String>) {
        // At an 80ms tick, 38 ticks is just over three seconds.
        self.notice = Some((message.into(), self.tick.saturating_add(38)));
    }

    fn active_notice(&self) -> Option<&str> {
        self.notice
            .as_ref()
            .filter(|(_, until)| self.tick <= *until)
            .map(|(message, _)| message.as_str())
    }

    /// Clear an expired notice and report whether it did.
    ///
    /// `self.notice` otherwise stays `Some` (just past its `until`) forever
    /// once set — `active_notice()` alone would keep `is_animating()` seeing
    /// a *stale* one as gone but never actually own the redraw that erases
    /// it from the screen, since nothing else changed that tick. Clearing it
    /// here and reporting `true` for that one tick is what earns it that
    /// last frame.
    fn expire_notice(&mut self) -> bool {
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, until)| self.tick > *until)
        {
            self.notice = None;
            true
        } else {
            false
        }
    }

    fn selection_scope_label(&self) -> String {
        match self.queued_count() {
            0 => "current repo".into(),
            1 => "1 selected".into(),
            count => format!("{count} selected"),
        }
    }

    /// Switch operation mode.
    ///
    /// Clears only the startup auto-selection (computed for the *previous*
    /// mode — carrying it into a new mode is exactly the defect this fixes:
    /// a pull preselection must never silently become a push batch). A
    /// selection the user built deliberately with `Space`/`a` survives; the
    /// notice instead reports how many of those no longer have anything
    /// relevant to do in the new mode, so the user can review before `Enter`.
    fn set_mode(&mut self, mode: Mode) {
        if let Some(notice) = self.switch_mode(mode) {
            self.set_notice(notice);
        }
    }

    /// The work of `set_mode`, returning the notice for it (`None` when the
    /// mode was already `mode`) so a caller can fold it into a notice of its own.
    fn switch_mode(&mut self, mode: Mode) -> Option<String> {
        if self.mode == mode {
            return None;
        }
        self.mode = mode;

        let mut cleared_auto = 0;
        for repo in &mut self.repos {
            if matches!(repo.state, RepoOpState::Queued(QueueOrigin::Auto)) {
                repo.state = RepoOpState::Idle;
                cleared_auto += 1;
            }
        }

        let user_selected: Vec<&RepoView> = self
            .repos
            .iter()
            .filter(|r| matches!(r.state, RepoOpState::Queued(QueueOrigin::User)))
            .collect();
        let ineligible = user_selected
            .iter()
            .filter(|r| !mode_has_relevant_commits(r, mode))
            .count();

        let mut notice = format!("Mode: {}", mode.as_str());
        if cleared_auto > 0 {
            let _ = write!(notice, " · cleared {cleared_auto} auto-selected");
        }
        if ineligible > 0 {
            let _ = write!(
                notice,
                " · {ineligible} of {} selected have nothing to {}",
                user_selected.len(),
                mode.as_str()
            );
        }
        Some(notice)
    }

    fn queue_all(&mut self) -> SelectionOutcome {
        let mode = self.mode;
        let mut outcome = SelectionOutcome::default();
        let visible = self.visible_len();
        // Repos hidden by the filter are never selected: `a` means "all I can see".
        for repo in &mut self.repos[..visible] {
            let b = &repo.snapshot.branch;
            // No upstream or detached HEAD: remote ops are impossible.
            if b.no_upstream || b.detached {
                outcome.no_upstream += 1;
                continue;
            }
            // A live merge/rebase conflict blocks any remote op outright. A
            // merely dirty (but conflict-free) tree is *not* skipped here —
            // `pull_safe` below is Phase 1.1's authoritative answer to
            // whether a dirty tree can still fast-forward.
            if repo.snapshot.has_conflicts {
                outcome.conflicted += 1;
                continue;
            }
            if !mode_has_relevant_commits(repo, mode) {
                outcome.no_updates += 1;
                continue;
            }
            // Fast-forward safety is a Pull-only requirement. Merge and Rebase
            // are the intentional ways to resolve diverged branches.
            if mode == Mode::Pull && !repo.pull_safe {
                outcome.unsafe_pull += 1;
                continue;
            }
            if matches!(
                repo.state,
                RepoOpState::Idle | RepoOpState::Success(_) | RepoOpState::Fail { .. }
            ) {
                repo.state = RepoOpState::Queued(QueueOrigin::User);
                outcome.selected += 1;
            }
        }
        outcome
    }

    /// `A`: clear the queue AND all finished results/markers in one stroke —
    /// the bulk counterpart to per-repo Esc.
    fn clear_queue(&mut self) {
        for repo in &mut self.repos {
            if matches!(repo.state, RepoOpState::Queued(_)) || repo.state.has_result() {
                repo.state = RepoOpState::Idle;
            }
            repo.fetch_error = None;
        }
    }

    // ── Multi-repo target resolution ─────────────────────────────────────────

    /// Mutable view of the repo at `path`, if it's still listed.
    fn repo_mut(&mut self, path: &Path) -> Option<&mut RepoView> {
        self.repos.iter_mut().find(|r| r.snapshot.path == path)
    }

    /// Paths of selected (Queued) repos, or just the cursor repo when none
    /// are selected, filtered by an additional per-repo predicate.
    fn target_paths_where(&self, keep: impl Fn(&RepoView) -> bool) -> Vec<PathBuf> {
        // Single O(n) pass: the previous version collected every selected
        // path first and then, per path, rescanned all of `repos` to apply
        // `keep` — O(n²) when most repos are selected.
        let mut selected = Vec::new();
        let mut any_queued = false;
        // Repos hidden by the filter never count as selected targets: what
        // is acted on is exactly what the user can see.
        for repo in &self.repos[..self.visible_len()] {
            if repo.is_queued() {
                any_queued = true;
                if keep(repo) {
                    selected.push(repo.snapshot.path.clone());
                }
            }
        }
        if any_queued {
            // Some repos are selected but none pass `keep`: that's a real
            // empty result, not "nothing selected" — falling back to the
            // cursor here would silently target a repo the user never chose.
            return selected;
        }
        match self.current() {
            Some(repo) if keep(repo) => vec![repo.snapshot.path.clone()],
            _ => Vec::new(),
        }
    }

    /// Paths of selected (Queued) repos, or just the cursor repo when none are selected.
    fn target_paths(&self) -> Vec<PathBuf> {
        self.target_paths_where(|_| true)
    }

    /// Like `target_paths`, but only repos with local (dirty) changes.
    fn target_paths_dirty(&self) -> Vec<PathBuf> {
        self.target_paths_where(|r| r.snapshot.dirty)
    }

    /// Like `target_paths`, but only repos that have stash entries.
    fn target_paths_with_stash(&self) -> Vec<PathBuf> {
        self.target_paths_where(|r| r.snapshot.stash_count > 0)
    }

    /// True when more than one repo is targeted (selected).
    fn has_multi_target(&self) -> bool {
        self.repos.iter().filter(|r| r.is_queued()).count() > 1
    }

    /// Number of repos that would be targeted (for prompt title display).
    fn target_count(&self) -> usize {
        let q = self.repos.iter().filter(|r| r.is_queued()).count();
        if q > 0 { q } else { 1 }
    }

    fn sort(&mut self) {
        let followed = self
            .repos
            .get(self.repo_list.cursor)
            .map(|r| r.snapshot.path.clone());
        self.sort_keeping(followed);
    }

    /// Order the repos (visible ones first, then by the sort mode) and move
    /// the cursor to `followed`'s new position.
    fn sort_keeping(&mut self, followed: Option<PathBuf>) {
        let by_mode = |a: &RepoView, b: &RepoView| match self.sort_mode {
            SortMode::Name => a.snapshot.name.cmp(&b.snapshot.name),
            SortMode::Modified => match (a.snapshot.last_modified, b.snapshot.last_modified) {
                (Some(l), Some(r)) => r.cmp(&l),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => a.snapshot.name.cmp(&b.snapshot.name),
            },
        };
        self.repos
            .sort_by(|a, b| a.hidden.cmp(&b.hidden).then_with(|| by_mode(a, b)));
        if let Some(path) = followed
            && let Some(idx) = self.repos.iter().position(|r| r.snapshot.path == path)
        {
            self.repo_list.cursor = idx;
        }
    }

    fn toggle_sort(&mut self) {
        self.sort_mode = match self.sort_mode {
            SortMode::Name => SortMode::Modified,
            SortMode::Modified => SortMode::Name,
        };
        self.sort();
    }

    /// Returns whether any event was actually applied — the event-loop redraw
    /// gate's signal for "state changed since the last frame".
    fn drain_events(&mut self) -> bool {
        let mut any = false;
        while let Ok(event) = self.event_rx.try_recv() {
            self.apply_bg_event(event);
            any = true;
        }
        any
    }

    /// True while something on screen is mid-animation — a spinner or a
    /// counting-down notice — and therefore needs a redraw every tick even
    /// with no new event to react to.
    fn is_animating(&self) -> bool {
        self.loading
            || self.any_working()
            || self.repos.iter().any(|r| r.fetching)
            || self.active_notice().is_some()
    }

    fn apply_bg_event(&mut self, event: BgEvent) {
        // Every branch below mutates a repo's snapshot, its worktree rows, or
        // both — any of which can change the longest name/branch/age string
        // the repo table sizes its columns to. Invalidate unconditionally
        // rather than tracking each branch's effect individually; recompute
        // is cheap and only actually runs on the next draw.
        self.col_widths = None;
        match event {
            BgEvent::RepoLoaded(snapshot) => {
                self.repos.push(RepoView::new(snapshot));
                self.load_done += 1;
                self.check_load_complete();
            }
            BgEvent::RepoSkipped => {
                self.load_done += 1;
                self.check_load_complete();
            }
            BgEvent::OpResult {
                path,
                action,
                result,
                snapshot,
            } => {
                let requires_creds = result
                    .as_ref()
                    .err()
                    .is_some_and(AppError::requires_credentials);
                let suggest_force = result
                    .as_ref()
                    .err()
                    .is_some_and(|e| action.is_push() && e.suggests_force_push());

                let mut recheck: Vec<(PathBuf, String, bool)> = Vec::new();
                if let Some(repo) = self.repo_mut(&path) {
                    // The op result is authoritative state — never leave the
                    // startup-fetch spinner running past it.
                    repo.fetching = false;
                    let message =
                        result_message(&result, &format!("{} successful", display_action(&action)));
                    repo.state = if result.is_ok() {
                        // A successful remote op supersedes a stale startup-fetch failure.
                        repo.fetch_error = None;
                        // A push carries the annotated tags along.
                        if action.is_push() {
                            repo.unpushed_tags.clear();
                        }
                        RepoOpState::Success(message)
                    } else {
                        let kind = if suggest_force {
                            FailKind::ForcePush
                        } else {
                            result.as_ref().err().map_or(FailKind::Generic, fail_kind)
                        };
                        RepoOpState::Fail { message, kind }
                    };
                    if let Some(snap) = snapshot {
                        let old_behind = repo.snapshot.branch.behind;
                        repo.apply_op_snapshot(snap);
                        // After a successful fetch, recheck FF safety if new commits arrived.
                        let b = &repo.snapshot.branch;
                        if result.is_ok()
                            && action == RemoteAction::Fetch
                            && b.behind > old_behind
                            && !b.no_upstream
                            && !repo.snapshot.has_conflicts
                            && let Some(up) = b.upstream.clone()
                        {
                            recheck.push((path.clone(), up, !repo.snapshot.dirty));
                        }
                    }
                }
                self.spawn_pull_safety_check(recheck);

                if requires_creds {
                    self.enqueue_auth_prompt(path, action);
                } else if suggest_force {
                    let subject = self.repo_name_for_path(&path).unwrap_or_else(|| "?".into());
                    self.enqueue_confirm(ConfirmPromptState {
                        title: "Force Push?",
                        subject,
                        warning: "This will rewrite remote history.".into(),
                        action: ConfirmAction::ForcePush { path },
                    });
                }
            }
            BgEvent::LocalResult {
                path,
                action,
                result,
                snapshot,
            } => {
                if let Some(repo) = self.repo_mut(&path) {
                    repo.fetching = false;
                    repo.state = op_state_from_result(&result, &format!("{} done", action.label()));
                    if let Some(snap) = snapshot {
                        repo.apply_op_snapshot(snap);
                    }
                    // Remember what a push still has to carry. Lightweight
                    // tags are not tracked: nothing ever pushes them.
                    if result.is_ok()
                        && let LocalAction::CreateTag {
                            name,
                            message: Some(_),
                        } = &action
                    {
                        repo.unpushed_tags.push(name.clone());
                    }
                }
                self.advance_follow_up(&path, &action, result.is_ok());
            }
            BgEvent::RefreshComplete { snapshots } => {
                let mut recheck: Vec<(PathBuf, String, bool)> = Vec::new();
                for (path, version, snap) in snapshots {
                    if let Some(repo) = self.repo_mut(&path) {
                        // An operation finished since this refresh began: its
                        // result is newer than what the refresh read.
                        if repo.version != version {
                            continue;
                        }
                        // A refresh recalculated this repo's state; a stale
                        // fetch flag must not keep the spinner alive.
                        repo.fetching = false;
                        let old_behind = repo.snapshot.branch.behind;
                        repo.snapshot = snap;
                        let b = &repo.snapshot.branch;
                        if b.behind > old_behind
                            && !b.no_upstream
                            && !repo.snapshot.has_conflicts
                            && let Some(up) = b.upstream.clone()
                        {
                            recheck.push((path, up, !repo.snapshot.dirty));
                        }
                    }
                }
                self.sort();
                self.spawn_pull_safety_check(recheck);
                // The worktree table shows each checkout's own status, which
                // a refresh of the repos doesn't touch.
                if self.worktree_mode {
                    self.spawn_load_worktrees();
                }
            }
            BgEvent::WorktreesReady(rows) => {
                // Rows are in table order, which a refresh can change: follow
                // the selected worktree by path, not by position.
                let followed = self
                    .wt_rows
                    .get(self.wt_list.cursor)
                    .map(|row| row.path.clone());
                self.wt_rows = rows;
                if let Some(index) =
                    followed.and_then(|path| self.wt_rows.iter().position(|row| row.path == path))
                {
                    self.wt_list.cursor = index;
                }
                self.wt_list.cursor = self
                    .wt_list
                    .cursor
                    .min(self.wt_rows.len().saturating_sub(1));
            }
            BgEvent::RepoFetchDone {
                path,
                snapshot,
                queue,
                fetch_error,
            } => {
                if let Some(repo) = self.repo_mut(&path) {
                    repo.fetching = false;
                    repo.fetch_error = fetch_error;
                    if let Some(snap) = snapshot
                        && matches!(repo.state, RepoOpState::Idle)
                    {
                        repo.apply_op_snapshot(snap);
                        repo.pull_safe = queue;
                        if queue {
                            repo.state = RepoOpState::Queued(QueueOrigin::Auto);
                        }
                    }
                }
            }
            BgEvent::PullSafetyChecked(results) => {
                for (path, safe) in results {
                    if let Some(repo) = self.repo_mut(&path) {
                        repo.pull_safe = safe;
                    }
                }
            }
            BgEvent::WorktreeOpResult {
                repo_path,
                label,
                result,
            } => {
                if let Some(repo) = self.repo_mut(&repo_path) {
                    repo.state = op_state_from_result(&result, label);
                }
                // Keeps both the repo table (dirty/ahead/behind, stash
                // count, …) and the worktree table itself in sync — a
                // remove/lock/add changes what `git worktree list` reports.
                self.spawn_refresh();
                if self.worktree_mode {
                    self.spawn_load_worktrees();
                }
            }
            BgEvent::PanelReady { kind, result } => {
                // Drop a result for a fetch the user has since moved past
                // (closed the panel, or opened a different kind) instead of
                // popping a stale view back open.
                if self.pending_panel != Some(kind) {
                    return;
                }
                self.pending_panel = None;
                match result {
                    Ok(state) => self.panel = Some(state),
                    Err(e) => {
                        self.panel = None;
                        self.set_notice(format!("Could not load panel: {e}"));
                    }
                }
            }
        }
    }

    // ── Follow-up after a local batch ────────────────────────────────────────

    /// Account for one repo's result in the running batch. When it was the
    /// last one, carry out the follow-up: select the repos that succeeded
    /// again and move on to the mode that usually comes next, so `Enter`
    /// continues the workflow (tag → push, checkout → pull, …).
    fn advance_follow_up(&mut self, path: &Path, action: &LocalAction, ok: bool) {
        let Some(follow_up) = self.follow_up.as_mut() else {
            return;
        };
        if follow_up.action != *action || !follow_up.pending.remove(path) {
            return;
        }
        if ok {
            follow_up.succeeded.insert(path.to_path_buf());
        } else {
            follow_up.failed += 1;
        }
        if !follow_up.pending.is_empty() {
            return;
        }
        if let Some(follow_up) = self.follow_up.take() {
            self.finish_follow_up(&follow_up);
        }
    }

    fn finish_follow_up(&mut self, follow_up: &FollowUp) {
        // Nothing went through: the failed rows say why, and there is no
        // next step to suggest.
        if follow_up.succeeded.is_empty() {
            return;
        }
        if follow_up.reselect {
            for repo in &mut self.repos {
                // Still showing the result: one the user has cleared with
                // Esc meanwhile stays cleared.
                if follow_up.succeeded.contains(&repo.snapshot.path)
                    && matches!(repo.state, RepoOpState::Success(_))
                {
                    repo.state = RepoOpState::Queued(QueueOrigin::User);
                }
            }
        }

        let mut notice = follow_up.action.follow_up_summary();
        let total = follow_up.succeeded.len() + follow_up.failed;
        if total > 1 {
            let _ = write!(notice, " in {} repos", follow_up.succeeded.len());
        }
        if follow_up.failed > 0 {
            let _ = write!(notice, " · {} failed", follow_up.failed);
        }
        // A mode the user picked by hand while the batch ran stays.
        if self.mode == follow_up.mode_at_start
            && let Some(mode_notice) = self.switch_mode(follow_up.mode)
        {
            let _ = write!(notice, " · {mode_notice}");
        }
        self.set_notice(notice);
    }

    // ── Operations ────────────────────────────────────────────────────────────

    fn run_current_mode(&mut self) {
        self.run_action_on_targets(self.mode);
    }

    /// Run a remote action (fetch/pull/merge/rebase/push) on all target
    /// repos — directly for a single target or for any mode but push,
    /// otherwise (a push over more than one repo) behind a confirmation
    /// naming the repo count.
    ///
    /// This is the single chokepoint for every outward-facing batch trigger
    /// (`Enter`, `p`, `P`, `f`), so a multi-repo push can never fire without
    /// the user seeing its scope first. Fetch/pull/merge/rebase only read
    /// from the remote and write locally — reverting a bad local result is
    /// cheap, so they fan out without asking. Push is the one mode that
    /// changes what's on the remote itself.
    fn run_action_on_targets(&mut self, mode: Mode) {
        let paths = self.target_paths();
        if paths.is_empty() {
            return;
        }
        if paths.len() == 1 || mode != Mode::Push {
            let action = RemoteAction::from_mode(mode);
            for path in paths {
                self.spawn_op(path, action);
            }
            return;
        }
        self.enqueue_confirm(ConfirmPromptState {
            title: "Push?",
            subject: format!("Push to {} remotes", paths.len()),
            warning: "Pushes commits and annotated tags to each remote.".into(),
            action: ConfirmAction::PushBatch { paths },
        });
    }

    fn any_working(&self) -> bool {
        self.repos
            .iter()
            .any(|r| matches!(r.state, RepoOpState::Working))
    }

    fn queued_count(&self) -> usize {
        self.repos[..self.visible_len()]
            .iter()
            .filter(|r| r.is_queued())
            .count()
    }
}

// ── Public entry point ────────────────────────────────────────────────────────

/// Run the TUI until the user quits. Blocks the calling thread (the UI loop
/// polls the terminal); background git work keeps running on the tokio
/// runtime's worker threads, so this must be called inside a multi-thread
/// runtime — as `#[tokio::main]` provides.
pub fn run(runner: GitRunner, config: &AppConfig, repositories: Vec<PathBuf>) -> Result<()> {
    // Before the terminal goes raw: `Auto` asks it for its background colour
    // and reads the answer from the terminal itself.
    let colors = ColorSupport::detect();
    let palette = palette_for(config.theme, colors);
    let mut terminal = setup_terminal()?;
    // Fetch is not a TUI batch mode (startup auto-fetch covers it).
    let mode = if config.mode == Mode::Fetch {
        Mode::Pull
    } else {
        config.mode
    };
    let mut app = App::new(runner, mode, config.auto_stash, repositories.len());
    app.fetch_on_start = config.fetch_on_start;
    app.refresh_every = config.refresh_interval;
    app.fetch_every = config.fetch_interval;
    app.palette = palette;
    app.startup_notice = (!config.warnings.is_empty()).then(|| config.warnings.join("; "));
    app.start_loading(repositories);

    // Every routine error source (a failed git command, a bad panel fetch,
    // …) is now caught well before it reaches here — see `handle_key` and
    // its callees. What can still surface is a genuine terminal-control
    // failure (crossterm/ratatui I/O). Even then, restore the terminal
    // before propagating: an early `?` here used to skip `restore_terminal`
    // entirely, leaving raw mode and the alternate screen engaged and the
    // user's shell looking broken until they blindly typed `reset`.
    let outcome = run_event_loop(&mut terminal, &mut app, colors);
    restore_terminal(terminal)?;
    outcome
}

fn run_event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    colors: ColorSupport,
) -> Result<()> {
    // An idle gitbatch sitting on a couple hundred repos has no reason to
    // repaint 12.5 times a second: redraw only when a background event
    // landed, a key/paste/resize was handled, or something is mid-animation
    // (a spinner, a counting-down notice) and needs the next tick's frame.
    // Background events still drain and mutate state every loop iteration
    // either way — only the terminal repaint itself is what's gated.
    let mut needs_redraw = true;
    loop {
        let events_applied = app.drain_events();
        app.tick = app.tick.wrapping_add(1);

        if app.is_idle() {
            if app.refresh_due() {
                app.spawn_refresh();
            }
            if app.fetch_due() {
                app.spawn_background_fetch();
            }
        }

        let notice_expired = app.expire_notice();
        needs_redraw = needs_redraw || events_applied || notice_expired || app.is_animating();

        if needs_redraw {
            if app.needs_full_redraw {
                app.needs_full_redraw = false;
                terminal.clear()?;
            }
            terminal.draw(|frame| {
                draw(frame, app);
                colors.apply(frame.buffer_mut());
            })?;
            needs_redraw = false;
        }

        if !event::poll(Duration::from_millis(TICK_MS))? {
            continue;
        }

        match event::read()? {
            Event::Key(key)
                if key.kind == KeyEventKind::Press
                    && app.handle_key(key.code, key.modifiers)? =>
            {
                return Ok(());
            }
            Event::Key(_) => needs_redraw = true,
            Event::Paste(text) => {
                app.handle_paste(&text);
                needs_redraw = true;
            }
            Event::Resize(_, _) => needs_redraw = true,
            _ => {}
        }
    }
}

// ── Terminal setup ────────────────────────────────────────────────────────────

fn setup_terminal() -> io::Result<DefaultTerminal> {
    // Enables raw mode and the alternate screen, and installs a panic hook
    // that restores both before the panic message is printed.
    let terminal = ratatui::try_init()?;
    execute!(io::stdout(), EnableBracketedPaste)?;
    // ratatui's hook restores the terminal on *any* panic. A panic on a
    // background worker is caught by `guarded` and reported as a failed
    // result, so the UI keeps running — tearing the terminal down (and
    // printing over the screen) for it would wreck the display. Only a panic
    // on the UI thread gets the full teardown, plus bracketed-paste cleanup
    // that ratatui's hook doesn't know about.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() == Some("main") {
            let _ = execute!(io::stdout(), DisableBracketedPaste);
            previous_hook(info);
        }
    }));
    Ok(terminal)
}

fn restore_terminal(terminal: DefaultTerminal) -> io::Result<()> {
    execute!(io::stdout(), DisableBracketedPaste)?;
    let restored = ratatui::try_restore();
    // Dropped only now, so the cursor it hid is shown again on the normal
    // screen rather than the alternate one.
    drop(terminal);
    restored
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyModifiers};

    use super::{
        state::{PromptField, PromptKind},
        tasks::internal_error,
        *,
    };

    fn git_err(output: &str) -> crate::error::AppError {
        crate::error::AppError::GitCommandFailed {
            command: "git test".into(),
            code: Some(1),
            output: output.into(),
        }
    }

    #[test]
    fn fail_kind_categorizes_git_errors() {
        assert_eq!(
            fail_kind(&git_err("fatal: Authentication failed for 'https://x'")),
            FailKind::Credentials
        );
        assert_eq!(
            fail_kind(&git_err("CONFLICT (content): Merge conflict in f.txt")),
            FailKind::Conflict
        );
        assert_eq!(
            fail_kind(&git_err(
                "fatal: unable to access: Failed to connect to host"
            )),
            FailKind::Network
        );
        assert_eq!(fail_kind(&git_err("some other failure")), FailKind::Generic);
    }

    #[test]
    fn op_state_from_result_builds_success_and_fail() {
        let ok: Result<String> = Ok("line one\nline two".into());
        match op_state_from_result(&ok, "done") {
            RepoOpState::Success(m) => assert_eq!(m, "line one | line two"),
            _ => panic!("expected success"),
        }
        let ok_empty: Result<String> = Ok("  ".into());
        match op_state_from_result(&ok_empty, "fallback msg") {
            RepoOpState::Success(m) => assert_eq!(m, "fallback msg"),
            _ => panic!("expected success"),
        }
        let err: Result<String> = Err(git_err("Could not resolve host: example.com"));
        match op_state_from_result(&err, "unused") {
            RepoOpState::Fail { kind, .. } => assert_eq!(kind, FailKind::Network),
            _ => panic!("expected fail"),
        }
    }

    fn test_repo_view(name: &str, dirty: bool) -> RepoView {
        RepoView::new(RepositorySnapshot {
            path: PathBuf::from(name),
            name: name.to_string(),
            branch: crate::git::BranchStatus::default(),
            dirty,
            has_conflicts: false,
            last_modified: None,
            commit_subject: String::new(),
            stash_count: 0,
            head_oid: None,
        })
    }

    #[test]
    fn target_paths_where_is_empty_when_selected_repos_fail_keep() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;

        let mut a = test_repo_view("a-clean-selected", false);
        a.state = RepoOpState::Queued(QueueOrigin::User);
        let mut b = test_repo_view("b-clean-selected", false);
        b.state = RepoOpState::Queued(QueueOrigin::User);
        // Not selected, but dirty and under the cursor — a fallback-to-cursor
        // bug would incorrectly pick this one up.
        let c = test_repo_view("c-dirty-unselected", true);
        app.repos = vec![a, b, c];
        app.repo_list.cursor = 2;

        let dirty_targets = app.target_paths_where(|r| r.snapshot.dirty);

        assert!(
            dirty_targets.is_empty(),
            "two repos are selected (both clean); the dirty, unselected \
             cursor repo must not be silently substituted in: {dirty_targets:?}"
        );
    }

    #[test]
    fn target_paths_where_falls_back_to_cursor_when_nothing_selected() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.repos = vec![test_repo_view("only-repo", true)];
        app.repo_list.cursor = 0;

        assert_eq!(
            app.target_paths_where(|r| r.snapshot.dirty),
            vec![PathBuf::from("only-repo")]
        );
    }

    #[tokio::test]
    async fn multi_repo_pull_runs_without_confirmation() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        let mut a = test_repo_view("a", false);
        a.state = RepoOpState::Queued(QueueOrigin::User);
        let mut b = test_repo_view("b", false);
        b.state = RepoOpState::Queued(QueueOrigin::User);
        app.repos = vec![a, b];

        app.run_action_on_targets(Mode::Pull);

        assert!(
            app.confirm_prompt.is_none(),
            "pull/fetch/merge/rebase only read from the remote and write \
             locally, so a multi-repo run must not require confirmation"
        );
    }

    #[tokio::test]
    async fn multi_repo_push_requires_confirmation() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        let mut a = test_repo_view("a", false);
        a.state = RepoOpState::Queued(QueueOrigin::User);
        let mut b = test_repo_view("b", false);
        b.state = RepoOpState::Queued(QueueOrigin::User);
        app.repos = vec![a, b];

        app.run_action_on_targets(Mode::Push);

        assert!(
            app.confirm_prompt.is_some(),
            "push changes what's on the remote, so a multi-repo push must \
             still require confirmation"
        );
    }

    /// The confirm dialog is 60 columns wide with a 2-column margin on each
    /// side and does not wrap: a longer warning is silently cut off.
    #[tokio::test]
    async fn the_push_confirmation_warning_fits_the_dialog() {
        let mut app = app_with_selected(&["a", "b"]);

        app.run_action_on_targets(Mode::Push);

        let prompt = app.confirm_prompt.as_ref().expect("a confirmation");
        assert!(prompt.warning.contains("annotated tags"));
        assert!(
            prompt.warning.chars().count() <= 56,
            "clipped: {:?}",
            prompt.warning
        );
    }

    /// Ctrl/Alt chords used to fall through to the plain letter they share a
    /// key with: Ctrl+P pulled, Ctrl+F fetched, Ctrl+B opened branches and,
    /// in worktree mode, Ctrl+D removed the worktree.
    #[tokio::test]
    async fn ctrl_and_alt_chords_do_not_trigger_plain_letter_commands() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.repos = vec![test_repo_view("repo", true)];
        app.worktree_mode = true;
        app.wt_rows = vec![WtDisplayRow {
            path: PathBuf::from("repo.feature"),
            display_name: "repo".into(),
            wt_label: "[feature]".into(),
            repo_path: PathBuf::from("repo"),
            is_primary: false,
            snapshot: None,
        }];

        let letters = "abcdfgilmnopqstuvwxyz";
        let uppercase = "ADGLOPSTUWXQ";
        for key in letters.chars().chain(uppercase.chars()).chain(['?', ' ']) {
            // Ctrl+C is the one deliberate chord: it quits.
            for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
                if key == 'c' && mods == KeyModifiers::CONTROL {
                    continue;
                }
                let quit = app.handle_key(KeyCode::Char(key), mods).unwrap();
                assert!(!quit, "{mods:?}+{key} must not quit");
            }
        }

        assert!(matches!(app.repos[0].state, RepoOpState::Idle));
        assert!(app.pending_panel.is_none());
        assert!(app.prompt.is_none());
        assert!(app.confirm_prompt.is_none());
        assert!(!app.show_help);
        assert!(
            app.worktree_mode,
            "Ctrl/Alt+W must not toggle worktree mode"
        );
        assert_eq!(app.mode, Mode::Pull);
        assert!(matches!(app.sort_mode, SortMode::Modified));
    }

    #[tokio::test]
    async fn refresh_and_fetch_are_due_only_when_their_interval_has_passed() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;

        app.refresh_every = Some(Duration::ZERO);
        app.fetch_every = Some(Duration::ZERO);
        assert!(app.refresh_due() && app.fetch_due());

        app.refresh_every = Some(Duration::from_secs(3600));
        app.fetch_every = Some(Duration::from_secs(3600));
        assert!(!app.refresh_due() && !app.fetch_due());

        // `None` is "never", however long ago the last run was.
        app.refresh_every = None;
        app.fetch_every = None;
        assert!(!app.refresh_due() && !app.fetch_due());
    }

    #[tokio::test]
    async fn by_default_status_refreshes_but_remotes_are_fetched_only_at_startup() {
        let app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        assert_eq!(app.refresh_every, Some(Duration::from_secs(30)));
        assert_eq!(app.fetch_every, None);
    }

    #[tokio::test]
    async fn background_work_waits_for_user_operations_and_dialogs() {
        let mut app = app_with_upstream_repo();
        app.loading = false;
        assert!(app.is_idle());

        app.repos[0].state = RepoOpState::Working;
        assert!(!app.is_idle(), "an operation is running");

        app.repos[0].state = RepoOpState::Idle;
        app.loading = true;
        assert!(!app.is_idle(), "still loading");
    }

    #[tokio::test]
    async fn a_background_fetch_restarts_the_fetch_timer() {
        let mut app = app_with_upstream_repo();
        app.fetch_every = Some(Duration::from_secs(3600));
        app.last_fetch = Instant::now() - Duration::from_secs(1);
        let before = app.last_fetch;

        app.spawn_background_fetch();

        assert!(app.last_fetch > before);
    }

    fn snapshot_ahead(path: &str, ahead: u32) -> RepositorySnapshot {
        let mut snapshot = test_repo_view(path, false).snapshot;
        snapshot.branch.ahead = ahead;
        snapshot
    }

    /// A refresh that began before an operation finished must not put its
    /// older reading back over the operation's result.
    #[tokio::test]
    async fn a_refresh_started_before_an_operation_finished_does_not_overwrite_its_result() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.repos = vec![test_repo_view("repo", false)];
        let path = app.repos[0].snapshot.path.clone();
        let version_at_refresh_start = app.repos[0].version;

        // The push finishes: ahead drops to 0.
        app.apply_bg_event(BgEvent::LocalResult {
            path: path.clone(),
            action: LocalAction::StashPop,
            result: Ok(String::new()),
            snapshot: Some(snapshot_ahead("repo", 0)),
        });
        // Then the older refresh lands, still reporting 3 commits ahead.
        app.apply_bg_event(BgEvent::RefreshComplete {
            snapshots: vec![(path, version_at_refresh_start, snapshot_ahead("repo", 3))],
        });

        assert_eq!(app.repos[0].snapshot.branch.ahead, 0);
    }

    #[tokio::test]
    async fn a_refresh_started_after_the_operation_is_applied() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.repos = vec![test_repo_view("repo", false)];
        let path = app.repos[0].snapshot.path.clone();
        app.apply_bg_event(BgEvent::LocalResult {
            path: path.clone(),
            action: LocalAction::StashPop,
            result: Ok(String::new()),
            snapshot: Some(snapshot_ahead("repo", 1)),
        });
        let version = app.repos[0].version;

        app.apply_bg_event(BgEvent::RefreshComplete {
            snapshots: vec![(path, version, snapshot_ahead("repo", 2))],
        });

        assert_eq!(app.repos[0].snapshot.branch.ahead, 2);
    }

    /// Two refreshes in flight at once don't invalidate each other.
    #[tokio::test]
    async fn refresh_results_do_not_bump_the_version() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.repos = vec![test_repo_view("repo", false)];
        let path = app.repos[0].snapshot.path.clone();
        let version = app.repos[0].version;

        app.apply_bg_event(BgEvent::RefreshComplete {
            snapshots: vec![(path.clone(), version, snapshot_ahead("repo", 1))],
        });
        app.apply_bg_event(BgEvent::RefreshComplete {
            snapshots: vec![(path, version, snapshot_ahead("repo", 2))],
        });

        assert_eq!(app.repos[0].version, version);
        assert_eq!(app.repos[0].snapshot.branch.ahead, 2);
    }

    fn worktree_row_at(path: &str) -> WtDisplayRow {
        WtDisplayRow {
            path: PathBuf::from(path),
            display_name: "repo".into(),
            wt_label: String::new(),
            repo_path: PathBuf::from("repo"),
            is_primary: false,
            snapshot: None,
        }
    }

    #[tokio::test]
    async fn a_worktree_reload_keeps_the_cursor_on_the_same_worktree_even_if_rows_move() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.wt_rows = vec![
            worktree_row_at("/a"),
            worktree_row_at("/b"),
            worktree_row_at("/c"),
        ];
        app.wt_list.cursor = 1; // "/b"

        // A refresh re-sorted the repos, so the reload lists them differently.
        app.apply_bg_event(BgEvent::WorktreesReady(vec![
            worktree_row_at("/c"),
            worktree_row_at("/a"),
            worktree_row_at("/b"),
        ]));

        assert_eq!(app.wt_rows[app.wt_list.cursor].path, PathBuf::from("/b"));
    }

    #[tokio::test]
    async fn a_worktree_reload_clamps_the_cursor_when_its_row_is_gone() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.wt_rows = vec![
            worktree_row_at("/a"),
            worktree_row_at("/b"),
            worktree_row_at("/c"),
        ];
        app.wt_list.cursor = 2; // "/c", which disappears

        app.apply_bg_event(BgEvent::WorktreesReady(vec![worktree_row_at("/a")]));

        assert_eq!(app.wt_list.cursor, 0);
    }

    fn app_with_upstream_repo() -> App {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 1);
        let mut repo = test_repo_view("repo", false);
        repo.snapshot.branch.upstream = Some("origin/main".into());
        app.repos = vec![repo];
        app
    }

    #[tokio::test]
    async fn startup_fetches_every_repo_with_an_upstream_by_default() {
        let mut app = app_with_upstream_repo();
        app.post_load();
        assert!(app.repos[0].fetching);
    }

    #[tokio::test]
    async fn no_fetch_skips_the_startup_fetch() {
        let mut app = app_with_upstream_repo();
        app.fetch_on_start = false;
        app.post_load();
        assert!(!app.repos[0].fetching);
        assert!(!app.loading, "loading still finishes");
    }

    // ── Follow-up after a local batch ────────────────────────────────────────

    fn app_with_selected(names: &[&str]) -> App {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.repos = names
            .iter()
            .map(|name| {
                let mut repo = test_repo_view(name, false);
                repo.state = RepoOpState::Queued(QueueOrigin::User);
                repo
            })
            .collect();
        app
    }

    /// Start a tag batch over the current targets, as submitting the prompt does.
    fn start_tag_batch(app: &mut App, name: &str, lightweight: bool) -> LocalAction {
        let action = LocalAction::new_tag(name, "", lightweight);
        let paths = app.target_paths();
        app.spawn_local_ops(paths, &action);
        action
    }

    /// Deliver `repo`'s result for `action`, as the background task would.
    fn finish_local(app: &mut App, repo: &str, action: &LocalAction, ok: bool) {
        let result = if ok {
            Ok(String::new())
        } else {
            Err(git_err("fatal: tag 'v1.0' already exists"))
        };
        app.apply_bg_event(BgEvent::LocalResult {
            path: PathBuf::from(repo),
            action: action.clone(),
            result,
            snapshot: None,
        });
    }

    fn is_selected(app: &App, index: usize) -> bool {
        matches!(
            app.repos[index].state,
            RepoOpState::Queued(QueueOrigin::User)
        )
    }

    #[tokio::test]
    async fn after_tagging_the_repos_stay_selected_and_the_mode_becomes_push() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "v1.0", false);

        finish_local(&mut app, "a", &action, true);
        assert_eq!(app.mode, Mode::Pull, "the batch is not over yet");
        assert!(matches!(app.repos[0].state, RepoOpState::Success(_)));

        finish_local(&mut app, "b", &action, true);
        assert_eq!(app.mode, Mode::Push);
        assert!(is_selected(&app, 0) && is_selected(&app, 1));
        assert_eq!(app.repos[0].unpushed_tags, ["v1.0"]);
        assert_eq!(app.repos[1].unpushed_tags, ["v1.0"]);
        assert!(app.follow_up.is_none());
        let notice = app.active_notice().unwrap();
        assert!(notice.starts_with("Tagged v1.0 in 2 repos"), "{notice}");
        assert!(notice.contains("Mode: push"), "{notice}");
        // Nothing was lost to the mode change: the selection is a deliberate one.
        assert_eq!(app.queued_count(), 2);
    }

    #[tokio::test]
    async fn a_failed_repo_keeps_its_marker_and_drops_out_of_the_selection() {
        let mut app = app_with_selected(&["a", "b", "c"]);
        let action = start_tag_batch(&mut app, "v1.0", false);

        finish_local(&mut app, "a", &action, true);
        finish_local(&mut app, "b", &action, false);
        finish_local(&mut app, "c", &action, true);

        assert!(is_selected(&app, 0) && is_selected(&app, 2));
        assert!(matches!(app.repos[1].state, RepoOpState::Fail { .. }));
        assert!(app.repos[1].unpushed_tags.is_empty());
        assert_eq!(app.mode, Mode::Push);
        let notice = app.active_notice().unwrap();
        assert!(notice.contains("in 2 repos · 1 failed"), "{notice}");
    }

    #[tokio::test]
    async fn if_every_repo_fails_nothing_changes() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "v1.0", false);

        finish_local(&mut app, "a", &action, false);
        finish_local(&mut app, "b", &action, false);

        assert_eq!(app.mode, Mode::Pull);
        assert_eq!(app.queued_count(), 0);
        assert!(app.repos.iter().all(|r| r.state.has_result()));
        assert!(app.active_notice().is_none());
        assert!(app.follow_up.is_none());
    }

    #[tokio::test]
    async fn a_lightweight_tag_changes_neither_selection_nor_mode() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "scratch", true);

        finish_local(&mut app, "a", &action, true);
        finish_local(&mut app, "b", &action, true);

        assert_eq!(app.mode, Mode::Pull);
        assert_eq!(app.queued_count(), 0);
        assert!(matches!(app.repos[0].state, RepoOpState::Success(_)));
        assert!(
            app.repos.iter().all(|r| r.unpushed_tags.is_empty()),
            "a lightweight tag is never pushed, so nothing is waiting to be"
        );
    }

    #[tokio::test]
    async fn tagging_the_repo_under_the_cursor_switches_the_mode_without_selecting_it() {
        let mut app = app_with_selected(&["a", "b"]);
        for repo in &mut app.repos {
            repo.state = RepoOpState::Idle;
        }
        let action = start_tag_batch(&mut app, "v1.0", false);

        finish_local(&mut app, "a", &action, true);

        assert_eq!(app.mode, Mode::Push);
        assert!(
            matches!(app.repos[0].state, RepoOpState::Success(_)),
            "it keeps its result marker; there was no selection to restore"
        );
        assert_eq!(app.queued_count(), 0);
        let notice = app.active_notice().unwrap();
        assert!(notice.starts_with("Tagged v1.0 · Mode: push"), "{notice}");
    }

    #[tokio::test]
    async fn a_mode_chosen_while_the_batch_runs_is_kept() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "v1.0", false);
        app.set_mode(Mode::Rebase);

        finish_local(&mut app, "a", &action, true);
        finish_local(&mut app, "b", &action, true);

        assert_eq!(app.mode, Mode::Rebase);
        assert_eq!(app.queued_count(), 2, "the selection still comes back");
    }

    #[tokio::test]
    async fn an_unrelated_result_does_not_count_toward_the_batch() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "v1.0", false);

        finish_local(&mut app, "a", &LocalAction::StashPop, true);
        finish_local(&mut app, "a", &action, true);
        assert!(
            app.follow_up.is_some(),
            "b has not reported; the stash pop on a did not stand in for it"
        );

        finish_local(&mut app, "b", &action, true);
        assert!(app.follow_up.is_none());
        assert_eq!(app.mode, Mode::Push);
    }

    #[tokio::test]
    async fn a_row_cleared_with_esc_before_the_batch_ends_stays_cleared() {
        let mut app = app_with_selected(&["a", "b"]);
        let action = start_tag_batch(&mut app, "v1.0", false);
        finish_local(&mut app, "a", &action, true);
        app.repos[0].state = RepoOpState::Idle; // the user pressed Esc on it

        finish_local(&mut app, "b", &action, true);

        assert_eq!(app.repos[0].state.icon(0), " ");
        assert!(is_selected(&app, 1));
    }

    #[tokio::test]
    async fn after_a_checkout_the_mode_becomes_pull() {
        let mut app = app_with_selected(&["a", "b"]);
        app.mode = Mode::Push;
        let action = LocalAction::Checkout("main".into());
        let paths = app.target_paths();
        app.spawn_local_ops(paths, &action);

        finish_local(&mut app, "a", &action, true);
        finish_local(&mut app, "b", &action, true);

        assert_eq!(app.mode, Mode::Pull);
        assert_eq!(app.queued_count(), 2);
        let notice = app.active_notice().unwrap();
        assert!(
            notice.starts_with("Switched to main in 2 repos"),
            "{notice}"
        );
    }

    #[tokio::test]
    async fn after_a_commit_the_mode_becomes_push() {
        let mut app = app_with_selected(&["a"]);
        let action = LocalAction::Commit("message".into());
        let paths = app.target_paths();
        app.spawn_local_ops(paths, &action);

        finish_local(&mut app, "a", &action, true);

        assert_eq!(app.mode, Mode::Push);
    }

    fn push_result(app: &mut App, repo: &str, ok: bool) {
        let result = if ok {
            Ok(String::new())
        } else {
            Err(git_err(
                "fatal: unable to access: Failed to connect to host",
            ))
        };
        app.apply_bg_event(BgEvent::OpResult {
            path: PathBuf::from(repo),
            action: RemoteAction::Push { force: false },
            result,
            snapshot: None,
        });
    }

    #[tokio::test]
    async fn a_successful_push_clears_the_unpushed_tags_and_a_failed_one_keeps_them() {
        let mut app = app_with_selected(&["a", "b"]);
        app.repos[0].unpushed_tags = vec!["v1.0".into()];
        app.repos[1].unpushed_tags = vec!["v1.0".into()];

        push_result(&mut app, "a", true);
        push_result(&mut app, "b", false);

        assert!(app.repos[0].unpushed_tags.is_empty());
        assert_eq!(app.repos[1].unpushed_tags, ["v1.0"]);
    }

    fn repo_with_upstream(name: &str, ahead: u32) -> RepoView {
        let mut repo = test_repo_view(name, false);
        repo.snapshot.branch.upstream = Some("origin/main".into());
        repo.snapshot.branch.ahead = ahead;
        repo.state = RepoOpState::Queued(QueueOrigin::User);
        repo
    }

    #[test]
    fn push_has_something_to_do_for_unpushed_tags_and_unpublished_branches() {
        let up_to_date = repo_with_upstream("up-to-date", 0);
        let ahead = repo_with_upstream("ahead", 2);
        let mut tagged = repo_with_upstream("tagged", 0);
        tagged.unpushed_tags = vec!["v1.0".into()];
        let mut unpublished = repo_with_upstream("unpublished", 0);
        unpublished.snapshot.branch.upstream = None;
        unpublished.snapshot.branch.no_upstream = true;
        let mut detached = repo_with_upstream("detached", 3);
        detached.snapshot.branch.detached = true;

        assert!(!mode_has_relevant_commits(&up_to_date, Mode::Push));
        assert!(mode_has_relevant_commits(&ahead, Mode::Push));
        assert!(mode_has_relevant_commits(&tagged, Mode::Push));
        assert!(
            mode_has_relevant_commits(&unpublished, Mode::Push),
            "pushing publishes the branch"
        );
        assert!(!mode_has_relevant_commits(&detached, Mode::Push));
        // Nothing to pull from without an upstream.
        assert!(!mode_has_relevant_commits(&unpublished, Mode::Pull));
    }

    #[tokio::test]
    async fn switching_to_push_does_not_call_tagged_or_unpublished_repos_idle() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        let mut tagged = repo_with_upstream("tagged", 0);
        tagged.unpushed_tags = vec!["v1.0".into()];
        let mut unpublished = repo_with_upstream("unpublished", 0);
        unpublished.snapshot.branch.upstream = None;
        unpublished.snapshot.branch.no_upstream = true;
        app.repos = vec![tagged, unpublished, repo_with_upstream("idle", 0)];

        app.set_mode(Mode::Push);

        assert_eq!(
            app.active_notice(),
            Some("Mode: push · 1 of 3 selected have nothing to push")
        );
    }

    #[allow(clippy::unused_async)] // must be a future for `guarded`
    async fn explode() -> Result<String> {
        panic!("boom");
    }

    /// A panicking task never sends its result event, which used to leave
    /// the repo on "Working" forever. `guarded` turns it into an `Err`.
    #[tokio::test]
    async fn guarded_turns_a_task_panic_into_an_error_result() {
        let result = guarded(explode(), |detail| Err(internal_error(detail))).await;

        let message = result.unwrap_err().to_string();
        assert!(message.starts_with("internal error:"), "{message}");
    }

    /// Windows reports AltGr as Ctrl+Alt; the characters it produces are text.
    #[tokio::test]
    async fn altgr_characters_are_not_swallowed() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;

        app.handle_key(
            KeyCode::Char('?'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        )
        .unwrap();

        assert!(app.show_help);
    }

    #[tokio::test]
    async fn ctrl_c_quits_even_when_prompt_is_open() {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.prompt = Some(PromptState {
            kind: PromptKind::Branch,
            input: "feature/test".into(),
            cursor: "feature/test".len(),
            error: None,
            description: String::new(),
            field: PromptField::Subject,
            lightweight: false,
        });

        let quit = app
            .handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(quit);
    }
}
