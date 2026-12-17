//! Plain state types of the TUI: per-repo operation state, panels, prompts,
//! background events. No terminal I/O and no `App` — those live in `mod.rs`.

use std::{collections::HashSet, fmt::Write as _, path::PathBuf};

use ratatui::prelude::*;

#[allow(clippy::wildcard_imports)]
use super::theme::*;
use super::{bindings::Nav, worktree::WtDisplayRow};
use crate::{
    Result,
    error::ErrorClass,
    git::{BranchStatus, RemoteAction, RepositorySnapshot},
    mode::Mode,
};

// ── Local (non-remote) action types ──────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LocalAction {
    Commit(String),
    CreateBranch(String),
    /// Tag HEAD. `message: Some` makes an annotated tag (the kind that
    /// `push --follow-tags` shares), `None` a lightweight, local-only one.
    CreateTag {
        name: String,
        message: Option<String>,
    },
    Checkout(String),
    CheckoutRemote(String),
    DeleteBranch(String),
    ForceDeleteBranch(String),
    DeleteRemoteBranch(String),
    StashPush(Option<String>),
    StashPop,
    StashDrop,
    ResetUpstream {
        hard: bool,
    },
    SetUpstream {
        remote: String,
        branch: String,
    },
}

impl LocalAction {
    /// The action a submitted tag prompt runs: annotated unless
    /// "lightweight" is checked (which ignores the description, whatever it
    /// holds), with the name standing in for an empty description — an
    /// annotated tag needs a message, and the name is the honest default.
    pub(super) fn new_tag(name: &str, description: &str, lightweight: bool) -> Self {
        let message = (!lightweight).then(|| {
            let description = description.trim();
            if description.is_empty() {
                name.to_string()
            } else {
                description.to_string()
            }
        });
        Self::CreateTag {
            name: name.to_string(),
            message,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Commit(_) => "commit",
            Self::CreateBranch(_) => "new branch",
            Self::CreateTag { .. } => "tag",
            Self::Checkout(_) => "checkout",
            Self::CheckoutRemote(_) => "checkout remote",
            Self::DeleteBranch(_) => "delete branch",
            Self::ForceDeleteBranch(_) => "force delete branch",
            Self::DeleteRemoteBranch(_) => "delete remote branch",
            Self::StashPush(_) => "stash push",
            Self::StashPop => "stash pop",
            Self::StashDrop => "stash drop",
            Self::ResetUpstream { hard: true } => "hard reset",
            Self::ResetUpstream { hard: false } => "reset to upstream",
            Self::SetUpstream { .. } => "set upstream",
        }
    }

    /// The mode that usually comes next once this action has succeeded in a
    /// batch — `None` when there is no obvious next step. This is the one
    /// place that knows the workflow: publish what was just created
    /// (commit, branch, annotated tag), update after switching branches. A
    /// lightweight tag is local by convention and is never pushed.
    pub(super) fn follow_up_mode(&self) -> Option<Mode> {
        match self {
            Self::Commit(_)
            | Self::CreateBranch(_)
            | Self::CreateTag {
                message: Some(_), ..
            } => Some(Mode::Push),
            Self::Checkout(_) | Self::CheckoutRemote(_) => Some(Mode::Pull),
            _ => None,
        }
    }

    /// What the follow-up notice calls this action ("Tagged v1.2").
    pub(super) fn follow_up_summary(&self) -> String {
        match self {
            Self::Commit(_) => "Committed".into(),
            Self::CreateBranch(name) => format!("Created branch {name}"),
            Self::CreateTag { name, .. } => format!("Tagged {name}"),
            Self::Checkout(name) | Self::CheckoutRemote(name) => format!("Switched to {name}"),
            other => other.label().to_string(),
        }
    }
}

// ── Background event types ────────────────────────────────────────────────────

pub(super) enum BgEvent {
    RepoLoaded(RepositorySnapshot),
    RepoSkipped,
    OpResult {
        path: PathBuf,
        action: RemoteAction,
        result: crate::Result<String>,
        snapshot: Option<RepositorySnapshot>,
    },
    RefreshComplete {
        /// `(repo, version of the repo when the refresh began, new snapshot)`.
        snapshots: Vec<(PathBuf, u32, RepositorySnapshot)>,
    },
    WorktreesReady(Vec<WtDisplayRow>),
    /// Result of a spawned local (non-remote) git operation.
    LocalResult {
        path: PathBuf,
        action: LocalAction,
        result: crate::Result<String>,
        snapshot: Option<RepositorySnapshot>,
    },
    /// Per-repo result of startup background fetch + FF-safety check.
    RepoFetchDone {
        path: PathBuf,
        snapshot: Option<RepositorySnapshot>,
        queue: bool,
        fetch_error: Option<String>,
    },
    /// Results of a background fast-forward dry-run check triggered after a
    /// fetch (manual or periodic) increased a repo's `behind` count.
    PullSafetyChecked(Vec<(PathBuf, bool)>),
    /// Result of a background worktree action (see `run_worktree_op`).
    WorktreeOpResult {
        /// The primary repo whose `RepoView` should receive the result —
        /// not necessarily the worktree acted on: a linked (non-primary)
        /// worktree has no `RepoView` of its own.
        repo_path: PathBuf,
        label: &'static str,
        result: crate::Result<String>,
    },
    /// Content fetched for a panel (`b`/`s`/`v`), or its refresh.
    PanelReady {
        kind: PanelKind,
        result: crate::Result<PanelState>,
    },
}

// ── Per-repo operation state ──────────────────────────────────────────────────

/// Where a `Queued` selection came from.
///
/// Distinguishing the two is what lets a mode change (`m`) clear the
/// startup auto-selection — which was computed for the *previous* mode and
/// must not silently carry over — without discarding a selection the user
/// built deliberately with `Space`/`a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QueueOrigin {
    /// Pre-selected by the startup fast-forward safety check.
    Auto,
    /// Selected by the user, via `Space` or `a` (queue-all).
    User,
}

#[derive(Default)]
pub(super) enum RepoOpState {
    #[default]
    Idle,
    Queued(QueueOrigin),
    Working,
    Success(String),
    Fail {
        message: String,
        kind: FailKind,
    },
}

/// Why an operation failed — drives per-row icon and color.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum FailKind {
    Generic,
    Credentials,
    ForcePush,
    Conflict,
    Network,
}

/// Categorize a git error (force-push suggestion is push-specific and
/// overlaid separately by the remote-op result handler).
pub(super) fn fail_kind(e: &crate::error::AppError) -> FailKind {
    match e.classify() {
        ErrorClass::Credentials => FailKind::Credentials,
        ErrorClass::Conflict => FailKind::Conflict,
        ErrorClass::Network => FailKind::Network,
        ErrorClass::Other => FailKind::Generic,
    }
}

impl RepoOpState {
    pub(super) fn icon(&self, tick: u64) -> &str {
        match self {
            Self::Idle => " ",
            Self::Queued(_) => ICON_QUEUED,
            Self::Working => SPINNER[(tick / 2) as usize % SPINNER.len()],
            Self::Success(_) => ICON_SUCCESS,
            Self::Fail {
                kind: FailKind::Credentials,
                ..
            } => "?",
            Self::Fail {
                kind: FailKind::ForcePush,
                ..
            } => "!",
            Self::Fail {
                kind: FailKind::Conflict,
                ..
            } => ICON_CONFLICT,
            Self::Fail { .. } => ICON_FAIL,
        }
    }

    pub(super) fn has_result(&self) -> bool {
        matches!(self, Self::Success(_) | Self::Fail { .. })
    }

    /// The colour that says what state this row is in. The one place that
    /// decides it: the table rows, the status bar and the help legend all
    /// read it, so they can't drift apart.
    ///
    /// `Color::Reset` is "nothing to report": an idle, clean, tracking repo
    /// keeps the terminal's own text colour.
    pub(super) fn colour(
        &self,
        p: &Palette,
        conflict: bool,
        has_local: bool,
        no_upstream: bool,
    ) -> Color {
        match self {
            Self::Success(_) => p.ok,
            // Credentials, a rejected push and everything else that went
            // wrong are errors; the icon (`?`, `!`, `✗`) says which.
            Self::Fail {
                kind: FailKind::Conflict,
                ..
            } => p.conflict,
            Self::Fail {
                kind: FailKind::Network,
                ..
            } => p.muted,
            Self::Fail { .. } => p.error,
            Self::Queued(_) => p.accent,
            Self::Working => p.working,
            Self::Idle if no_upstream => p.muted,
            Self::Idle if has_local => p.local,
            Self::Idle if conflict => p.conflict,
            Self::Idle => Color::Reset,
        }
    }

    /// Style of a table row. The cursor row is one tinted bar with bold text;
    /// the text keeps its status colour, so a row doesn't change colour when
    /// the cursor moves onto it.
    pub(super) fn row_style(
        &self,
        p: &Palette,
        conflict: bool,
        has_local: bool,
        no_upstream: bool,
        selected: bool,
    ) -> Style {
        let mut style = Style::default();
        let fg = self.colour(p, conflict, has_local, no_upstream);
        if fg != Color::Reset {
            style = style.fg(fg);
        }
        if selected {
            style = style.bg(p.cursor_bg).add_modifier(Modifier::BOLD);
        }
        style
    }

    pub(super) fn status_icon(&self, conflict: bool, has_local: bool, tick: u64) -> &str {
        match self {
            Self::Idle if has_local => ICON_LOCAL,
            Self::Idle if conflict => ICON_CONFLICT,
            Self::Idle => " ",
            _ => self.icon(tick),
        }
    }
}

/// Flatten a git result into a one-line status message.
pub(super) fn result_message(result: &Result<String>, ok_fallback: &str) -> String {
    match result {
        Ok(m) if !m.trim().is_empty() => m.replace('\n', " | "),
        Ok(_) => ok_fallback.to_string(),
        Err(e) => e.summary(),
    }
}

/// Success/Fail state from a git result (without credential/force-push flags).
pub(super) fn op_state_from_result(result: &Result<String>, ok_fallback: &str) -> RepoOpState {
    let message = result_message(result, ok_fallback);
    if result.is_ok() {
        RepoOpState::Success(message)
    } else {
        let kind = result.as_ref().err().map_or(FailKind::Generic, fail_kind);
        RepoOpState::Fail { message, kind }
    }
}

// ── Repo view ─────────────────────────────────────────────────────────────────

pub(super) struct RepoView {
    pub(super) snapshot: RepositorySnapshot,
    pub(super) state: RepoOpState,
    /// True while a background `git fetch` is running for this repo at startup.
    pub(super) fetching: bool,
    /// Whether incoming commits (if any) can be pulled without conflicts, per the
    /// startup fast-forward dry-run. Irrelevant when `branch.behind == 0`.
    pub(super) pull_safe: bool,
    /// Error message from the startup background fetch, if it failed. Shown as
    /// a muted marker so the repo isn't painted as a hard failure.
    pub(super) fetch_error: Option<String>,
    /// Filtered out by the `/` filter. Hidden repos are kept sorted after
    /// every visible one (see `App::sort`), so the visible repos are always
    /// a prefix of `App::repos`.
    pub(super) hidden: bool,
    /// Bumped whenever an operation's result replaces `snapshot`. A periodic
    /// refresh remembers the version it started from and is dropped for this
    /// repo if it changed meanwhile: that refresh read the repo *before* the
    /// operation finished, so applying it would put stale ahead/behind and
    /// dirty state back over the fresh result.
    pub(super) version: u32,
    /// Annotated tags created here this session that no push has carried to
    /// the remote yet. Not read from git: tags made before gitbatch started
    /// (or elsewhere) are not tracked, which keeps `push` free of surprises.
    pub(super) unpushed_tags: Vec<String>,
}

/// The selected row and the first visible row of a scrolling table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ListView {
    pub(super) cursor: usize,
    pub(super) offset: usize,
}

impl ListView {
    /// Move the cursor by `delta` rows, staying inside `0..len`.
    pub(super) fn move_by(&mut self, delta: isize, len: usize) {
        if len == 0 {
            return;
        }
        let max = len as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, max) as usize;
    }

    /// Scroll just far enough for the cursor to sit inside a `viewport`-row
    /// window over `len` rows, without leaving blank space after the last.
    pub(super) fn scroll_into_view(&mut self, len: usize, viewport: usize) {
        if len == 0 {
            return;
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if viewport > 0 && self.cursor >= self.offset + viewport {
            self.offset = self.cursor + 1 - viewport;
        }
        self.offset = self.offset.min(len.saturating_sub(viewport));
    }
}

/// A Shift+↑/↓ range selection in progress (see `App::extend_range`).
pub(super) struct RangeSelect {
    /// The row the range started on.
    pub(super) anchor: PathBuf,
    /// Repos that were already selected when the range started; they stay
    /// selected when the range shrinks back over them.
    pub(super) already_selected: HashSet<PathBuf>,
}

impl RepoView {
    pub(super) fn new(snapshot: RepositorySnapshot) -> Self {
        Self {
            snapshot,
            state: RepoOpState::default(),
            fetching: false,
            pull_safe: true,
            fetch_error: None,
            hidden: false,
            version: 0,
            unpushed_tags: Vec::new(),
        }
    }

    /// Install the snapshot an operation (or a fetch) just produced.
    pub(super) fn apply_op_snapshot(&mut self, snapshot: RepositorySnapshot) {
        self.snapshot = snapshot;
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn is_queued(&self) -> bool {
        matches!(self.state, RepoOpState::Queued(_))
    }

    pub(super) fn toggle_queue(&mut self) {
        self.state = match self.state {
            RepoOpState::Idle | RepoOpState::Success(_) | RepoOpState::Fail { .. } => {
                RepoOpState::Queued(QueueOrigin::User)
            }
            RepoOpState::Queued(_) => RepoOpState::Idle,
            RepoOpState::Working => return,
        };
    }

    pub(super) fn branch_display(&self) -> String {
        branch_text(&self.snapshot.branch)
    }
}

/// `main`, `main ↖2`, `main ↘1` or `main ↖2 ↘1`: the branch and how far it
/// is ahead of / behind its upstream.
pub(super) fn branch_text(b: &BranchStatus) -> String {
    let mut s = b.name.clone();
    if b.ahead > 0 || b.behind > 0 {
        s.push(' ');
        if b.ahead > 0 {
            let _ = write!(s, "{}{}", ICON_AHEAD, b.ahead);
        }
        if b.behind > 0 {
            if b.ahead > 0 {
                s.push(' ');
            }
            let _ = write!(s, "{}{}", ICON_BEHIND, b.behind);
        }
    }
    s
}

/// [`branch_text`] with the counts in their meaning's colour: `↖` commits to
/// push are the gold of local work, `↘` commits to pull the blue of incoming
/// ones. The name takes `base`, the row's own style. Same characters as
/// `branch_text`, so truncation to the column width is unaffected.
pub(super) fn branch_spans(b: &BranchStatus, base: Style, p: &Palette) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(b.name.clone(), base)];
    if b.ahead > 0 || b.behind > 0 {
        spans.push(Span::styled(" ", base));
        if b.ahead > 0 {
            spans.push(Span::styled(
                format!("{ICON_AHEAD}{}", b.ahead),
                base.fg(p.local),
            ));
        }
        if b.behind > 0 {
            if b.ahead > 0 {
                spans.push(Span::styled(" ", base));
            }
            spans.push(Span::styled(
                format!("{ICON_BEHIND}{}", b.behind),
                base.fg(p.incoming),
            ));
        }
    }
    spans
}

// ── Panel ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PanelKind {
    Branches,
    Commits,
    /// Short `git status` of the current repo (key `i`).
    Info,
}

pub(super) struct PanelState {
    pub(super) kind: PanelKind,
    pub(super) title: String,
    pub(super) lines: Vec<String>,
    /// Selected line; `None` for plain text panels, which only scroll.
    pub(super) cursor: Option<usize>,
    pub(super) scroll: usize,
}

impl PanelState {
    /// A list with a cursor (the branch list).
    pub(super) fn new_navigable(kind: PanelKind, title: String, content: &str) -> Self {
        Self::new(kind, title, content, Some(0))
    }

    /// Plain scrollable text with no cursor (status, commit log).
    pub(super) fn new_text(kind: PanelKind, title: String, content: &str) -> Self {
        Self::new(kind, title, content, None)
    }

    fn new(kind: PanelKind, title: String, content: &str, cursor: Option<usize>) -> Self {
        Self {
            kind,
            title,
            lines: content.lines().map(ToString::to_string).collect(),
            cursor,
            scroll: 0,
        }
    }

    pub(super) fn is_navigable(&self) -> bool {
        self.cursor.is_some()
    }

    pub(super) fn selected_text(&self) -> Option<&str> {
        self.lines.get(self.cursor?).map(|line| line.trim())
    }

    pub(super) fn move_cursor(&mut self, delta: isize, viewport: usize) {
        let Some(cursor) = self.cursor else {
            return;
        };
        if self.lines.is_empty() {
            return;
        }
        let max = self.lines.len() - 1;
        let moved = (cursor as isize + delta).clamp(0, max as isize) as usize;
        self.cursor = Some(moved);
        self.ensure_cursor_visible(viewport);
    }

    pub(super) fn cursor_to(&mut self, idx: usize, viewport: usize) {
        if !self.is_navigable() || self.lines.is_empty() {
            return;
        }
        self.cursor = Some(idx.min(self.lines.len() - 1));
        self.ensure_cursor_visible(viewport);
    }

    pub(super) fn ensure_cursor_visible(&mut self, viewport: usize) {
        let Some(cursor) = self.cursor else {
            return;
        };
        if viewport == 0 {
            return;
        }
        if cursor < self.scroll {
            self.scroll = cursor;
        } else if cursor >= self.scroll + viewport {
            self.scroll = cursor.saturating_sub(viewport.saturating_sub(1));
        }
    }

    /// Apply a navigation key: moves the cursor in a navigable panel (the
    /// branch list), scrolls the text otherwise.
    pub(super) fn navigate(&mut self, nav: Nav, viewport: usize) {
        let navigable = self.is_navigable();
        let last = self.lines.len().saturating_sub(1);
        let delta = match nav {
            Nav::Up => -1,
            Nav::Down => 1,
            Nav::PageUp => -PAGE_JUMP,
            Nav::PageDown => PAGE_JUMP,
            Nav::Top if navigable => return self.cursor_to(0, viewport),
            Nav::Bottom if navigable => return self.cursor_to(last, viewport),
            Nav::Top => return self.scroll = 0,
            Nav::Bottom => return self.scroll_text(self.lines.len() as isize, viewport),
        };
        if navigable {
            self.move_cursor(delta, viewport);
        } else {
            self.scroll_text(delta, viewport);
        }
    }

    pub(super) fn scroll_text(&mut self, delta: isize, viewport: usize) {
        let max = self.lines.len().saturating_sub(viewport);
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }
}

// ── Prompt ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptKind {
    Commit,
    Branch,
    Tag,
    Stash,
    WorktreeBranch,
    CheckoutBranch,
    DeleteBranch,
    ForceDeleteBranch,
    CheckoutRemoteBranch,
    DeleteRemoteBranch,
    SetUpstream,
}

impl PromptKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Commit => "Summary",
            Self::Branch => "New branch name",
            Self::Tag => "Tag name",
            Self::Stash => "Stash message (optional)",
            Self::WorktreeBranch => "Branch (new or existing)",
            Self::CheckoutBranch => "Checkout branch",
            Self::DeleteBranch => "Delete branch (safe)",
            Self::ForceDeleteBranch => "Force delete branch",
            Self::DeleteRemoteBranch => "Delete remote branch",
            Self::CheckoutRemoteBranch => "Checkout remote branch",
            Self::SetUpstream => "Upstream (remote or remote/branch)",
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            // `commit_all` runs `git add -A`: say so before it happens.
            Self::Commit => "Commit all (incl. untracked)",
            Self::Branch => "New Branch",
            Self::Tag => "New Tag",
            Self::WorktreeBranch => "New Worktree",
            Self::Stash => "Stash",
            Self::CheckoutBranch | Self::CheckoutRemoteBranch => "Checkout",
            Self::DeleteBranch => "Delete Branch",
            Self::ForceDeleteBranch => "Force Delete Branch",
            Self::DeleteRemoteBranch => "Delete Remote Branch",
            Self::SetUpstream => "Set Upstream",
        }
    }

    /// Whether the prompt has a multi-line description below the first line.
    pub(super) fn has_description(self) -> bool {
        matches!(self, Self::Commit | Self::Tag)
    }
}

/// The field of a two-part prompt that has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptField {
    /// The single-line input: commit summary, tag name.
    Subject,
    Description,
    /// The "lightweight tag" checkbox (tag prompt only).
    Lightweight,
}

pub(super) struct PromptState {
    pub(super) kind: PromptKind,
    pub(super) input: String,
    /// Byte offset of the edit cursor within `input` (always on a char boundary).
    pub(super) cursor: usize,
    /// Validation error shown under the input; cleared on the next edit.
    pub(super) error: Option<&'static str>,
    /// Commit message body / tag message. Only used by prompts with a
    /// description (`PromptKind::has_description`). Append-only — cursor
    /// editing applies to the single-line `input` field only.
    pub(super) description: String,
    /// Which field is active in a prompt with a description.
    pub(super) field: PromptField,
    /// "Lightweight tag" checkbox (tag prompt). While set, the description is
    /// ignored — it keeps its text, so unchecking brings it back.
    pub(super) lightweight: bool,
}

impl PromptState {
    /// The field `Tab` moves to. A commit has summary and description; a tag
    /// adds the "lightweight" checkbox, and a lightweight tag has no
    /// description to fill in, so `Tab` skips it.
    pub(super) fn next_field(&self) -> PromptField {
        match (self.field, self.kind) {
            (PromptField::Subject, _) if self.lightweight => PromptField::Lightweight,
            (PromptField::Subject, _) => PromptField::Description,
            (PromptField::Description, PromptKind::Tag) => PromptField::Lightweight,
            (PromptField::Description | PromptField::Lightweight, _) => PromptField::Subject,
        }
    }
}

// ── Auth / force prompts ──────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CredentialField {
    Username,
    Password,
}

pub(super) struct AuthPromptState {
    pub(super) repo_path: PathBuf,
    pub(super) repo_name: Option<String>,
    pub(super) action: RemoteAction,
    pub(super) username: String,
    pub(super) password: String,
    pub(super) input: String,
    pub(super) field: CredentialField,
}

/// What a confirm dialog executes when the user accepts it.
pub(super) enum ConfirmAction {
    ForcePush {
        path: PathBuf,
    },
    StashDrop {
        paths: Vec<PathBuf>,
    },
    DeleteBranch {
        name: String,
        paths: Vec<PathBuf>,
    },
    ForceDeleteBranch {
        name: String,
        paths: Vec<PathBuf>,
    },
    DeleteRemoteBranch {
        name: String,
        paths: Vec<PathBuf>,
    },
    /// y/Enter = mixed reset (keeps working tree); H = hard reset.
    ResetToUpstream {
        paths: Vec<PathBuf>,
    },
    /// A push (`Enter` in push mode, or `P`) over more than one repo — gated
    /// behind a confirmation so a batch scope is never applied to the one
    /// action that changes what's on the remote without the user seeing the
    /// count first.
    PushBatch {
        paths: Vec<PathBuf>,
    },
    /// `git worktree remove` of one linked worktree (refuses when it has
    /// uncommitted changes, but deletes the directory otherwise).
    RemoveWorktree {
        worktree: PathBuf,
        repo_path: PathBuf,
    },
}

pub(super) struct ConfirmPromptState {
    pub(super) title: &'static str,
    /// Bold first line: repo name, or "'branch' in N repos".
    pub(super) subject: String,
    /// Red warning line describing the irreversible consequence.
    pub(super) warning: String,
    pub(super) action: ConfirmAction,
}

// ── Follow-up after a batch ───────────────────────────────────────────────────

/// What happens once every repo of a local batch (tag, commit, new branch,
/// checkout) has reported back: the repos that succeeded are selected again
/// and the mode moves to the usual next step, so `Enter` carries on.
pub(super) struct FollowUp {
    /// The batch's action. A result only counts toward the batch when it is
    /// for this same action — an unrelated operation finishing on one of the
    /// repos meanwhile (a stash pop, say) must not be mistaken for it.
    pub(super) action: LocalAction,
    pub(super) mode: Mode,
    /// The mode when the batch started; a different one by the time it ends
    /// means the user chose their own, which is left alone.
    pub(super) mode_at_start: Mode,
    /// Repos that haven't reported back yet.
    pub(super) pending: HashSet<PathBuf>,
    pub(super) succeeded: HashSet<PathBuf>,
    pub(super) failed: usize,
    /// Whether the batch came from a selection (as opposed to the one repo
    /// under the cursor): only then is a selection restored.
    pub(super) reselect: bool,
}

// ── Sort ──────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub(super) enum SortMode {
    Name,
    Modified,
}

/// Why `a` left one or more repositories out of the batch selection.
///
/// The fields deliberately describe user-visible eligibility rather than
/// implementation state, so the status bar can explain a partial selection.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SelectionOutcome {
    pub(super) selected: usize,
    pub(super) no_upstream: usize,
    pub(super) no_updates: usize,
    /// Skipped due to an active, unresolved merge/rebase conflict. A merely
    /// *dirty* tree is not skipped for this reason — see `unsafe_pull`.
    pub(super) conflicted: usize,
    /// Skipped because `git pull --ff-only` would fail: either the branches
    /// diverged, or (on a dirty tree) an incoming path collides with a local
    /// change. Pull-mode only; Merge/Rebase have no such restriction.
    pub(super) unsafe_pull: usize,
}

impl SelectionOutcome {
    pub(super) fn notice(&self) -> String {
        let mut skipped = Vec::new();
        if self.no_upstream > 0 {
            skipped.push(format!("{} no upstream", self.no_upstream));
        }
        if self.no_updates > 0 {
            skipped.push(format!("{} no updates", self.no_updates));
        }
        if self.conflicted > 0 {
            skipped.push(format!("{} conflicted", self.conflicted));
        }
        if self.unsafe_pull > 0 {
            skipped.push(format!("{} not FF-safe", self.unsafe_pull));
        }
        if skipped.is_empty() {
            format!("Selected {}", self.selected)
        } else {
            format!("Selected {}; skipped {}", self.selected, skipped.join(", "))
        }
    }
}

#[cfg(test)]
mod list_view_tests {
    use super::ListView;

    fn at(cursor: usize, offset: usize) -> ListView {
        ListView { cursor, offset }
    }

    #[test]
    fn the_cursor_stays_inside_the_list() {
        let mut list = at(1, 0);
        list.move_by(-5, 4);
        assert_eq!(list.cursor, 0);
        list.move_by(99, 4);
        assert_eq!(list.cursor, 3);
        list.move_by(-1, 4);
        assert_eq!(list.cursor, 2);
    }

    #[test]
    fn an_empty_list_leaves_the_cursor_alone() {
        let mut list = at(0, 0);
        list.move_by(3, 0);
        list.scroll_into_view(0, 5);
        assert_eq!(list, at(0, 0));
    }

    #[test]
    fn scrolling_follows_the_cursor_in_both_directions() {
        // 20 rows, a 5-row window.
        let mut list = at(7, 0);
        list.scroll_into_view(20, 5);
        assert_eq!(list.offset, 3, "cursor becomes the last visible row");

        list.cursor = 4;
        list.scroll_into_view(20, 5);
        assert_eq!(list.offset, 3, "row 4 is inside the window: no scroll");

        list.cursor = 2;
        list.scroll_into_view(20, 5);
        assert_eq!(
            list.offset, 2,
            "cursor above the window becomes the first row"
        );
    }

    #[test]
    fn the_window_never_runs_past_the_end() {
        let mut list = at(0, 15);
        list.scroll_into_view(20, 5);
        assert_eq!(list.offset, 0, "cursor above wins");

        let mut list = at(19, 99);
        list.scroll_into_view(20, 5);
        assert_eq!(list.offset, 15);

        // Fewer rows than the window: no offset at all.
        let mut list = at(2, 4);
        list.scroll_into_view(3, 10);
        assert_eq!(list.offset, 0);
    }

    #[test]
    fn a_zero_height_viewport_does_not_panic() {
        let mut list = at(5, 0);
        list.scroll_into_view(10, 0);
        assert!(list.offset <= 10);
    }
}

#[cfg(test)]
mod tag_tests {
    use super::{LocalAction, PromptField, PromptKind, PromptState};
    use crate::mode::Mode;

    fn tag(name: &str, description: &str, lightweight: bool) -> LocalAction {
        LocalAction::new_tag(name, description, lightweight)
    }

    #[test]
    fn a_tag_is_annotated_and_an_empty_description_falls_back_to_its_name() {
        assert_eq!(
            tag("v1.0", "", false),
            LocalAction::CreateTag {
                name: "v1.0".into(),
                message: Some("v1.0".into())
            }
        );
        assert_eq!(
            tag("v1.0", "  \n ", false),
            tag("v1.0", "", false),
            "a blank description is an empty one"
        );
    }

    #[test]
    fn a_description_becomes_the_tag_message() {
        assert_eq!(
            tag("v1.0", " First release\n\nwith notes \n", false),
            LocalAction::CreateTag {
                name: "v1.0".into(),
                message: Some("First release\n\nwith notes".into())
            }
        );
    }

    #[test]
    fn a_lightweight_tag_has_no_message_even_when_a_description_was_typed() {
        assert_eq!(
            tag("scratch", "typed before the box was ticked", true),
            LocalAction::CreateTag {
                name: "scratch".into(),
                message: None
            }
        );
    }

    #[test]
    fn only_work_worth_publishing_or_updating_has_a_follow_up_mode() {
        let commit = LocalAction::Commit("m".into());
        let branch = LocalAction::CreateBranch("topic".into());
        let checkout = LocalAction::Checkout("main".into());
        let remote_checkout = LocalAction::CheckoutRemote("origin/topic".into());
        assert_eq!(commit.follow_up_mode(), Some(Mode::Push));
        assert_eq!(branch.follow_up_mode(), Some(Mode::Push));
        assert_eq!(tag("v1", "", false).follow_up_mode(), Some(Mode::Push));
        assert_eq!(checkout.follow_up_mode(), Some(Mode::Pull));
        assert_eq!(remote_checkout.follow_up_mode(), Some(Mode::Pull));

        // Lightweight tags are never pushed, so nothing follows them.
        assert_eq!(tag("v1", "", true).follow_up_mode(), None);
        for action in [
            LocalAction::StashPush(None),
            LocalAction::StashPop,
            LocalAction::StashDrop,
            LocalAction::DeleteBranch("x".into()),
            LocalAction::ResetUpstream { hard: false },
            LocalAction::SetUpstream {
                remote: "origin".into(),
                branch: "main".into(),
            },
        ] {
            assert_eq!(action.follow_up_mode(), None, "{action:?}");
        }
    }

    fn prompt(kind: PromptKind, field: PromptField, lightweight: bool) -> PromptState {
        PromptState {
            kind,
            input: String::new(),
            cursor: 0,
            error: None,
            description: String::new(),
            field,
            lightweight,
        }
    }

    #[test]
    fn tab_cycles_commit_fields_and_skips_the_description_of_a_lightweight_tag() {
        use PromptField::{Description, Lightweight, Subject};
        let next = |kind, field, lightweight| prompt(kind, field, lightweight).next_field();

        assert_eq!(next(PromptKind::Commit, Subject, false), Description);
        assert_eq!(next(PromptKind::Commit, Description, false), Subject);

        assert_eq!(next(PromptKind::Tag, Subject, false), Description);
        assert_eq!(next(PromptKind::Tag, Description, false), Lightweight);
        assert_eq!(next(PromptKind::Tag, Lightweight, false), Subject);

        assert_eq!(next(PromptKind::Tag, Subject, true), Lightweight);
        assert_eq!(next(PromptKind::Tag, Lightweight, true), Subject);
    }
}
