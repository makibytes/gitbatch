//! Key handling: `App::handle_key` and everything it dispatches to —
//! prompt/panel/confirm/auth submission and the popup-specific key
//! handlers. A second `impl App` block, split out from the state/spawn
//! methods in `tui/mod.rs` purely for file size; as a child module it
//! sees `App`'s private fields exactly as a method defined in `mod.rs` would.

use std::{collections::HashSet, io, path::PathBuf, process::Command};

use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};

use super::{
    App,
    bindings::{
        Action, ConfirmReply, HelpAction, Nav, PanelAction, action_for, confirm_reply_for,
        help_action_for, is_text_input, panel_action_for,
    },
    state::{
        AuthPromptState, BgEvent, ConfirmAction, ConfirmPromptState, CredentialField, FailKind,
        FollowUp, ListView, LocalAction, PanelKind, PromptField, PromptKind, PromptState,
        RepoOpState,
    },
    tasks::{guarded, internal_error, load_panel_content},
    text::{
        next_char_boundary, parse_branch_name, prev_char_boundary, remote_short_ref,
        validate_ref_name, word_back_start,
    },
    theme::PAGE_JUMP,
    worktree::{WorktreeOp, default_worktree_path, run_worktree_op},
};
use crate::{
    Result,
    git::{Credentials, RemoteAction},
    mode::Mode,
};

impl App {
    // ── Panel handling ────────────────────────────────────────────────────────

    /// Fetch `kind`'s content in the background and apply it via
    /// `BgEvent::PanelReady` once it arrives — a git round-trip (or several,
    /// for a multi-repo Branches intersection) must never block the render
    /// loop, and a failure (e.g. a corrupt index) must surface as a notice
    /// rather than unwind out of the key handler and end the session.
    pub(super) fn open_panel(&mut self, kind: PanelKind) {
        let Some(current) = self.current_path() else {
            return;
        };
        let targets = if self.has_multi_target() {
            self.target_paths()
        } else {
            Vec::new()
        };
        self.pending_panel = Some(kind);
        let runner = self.runner.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = load_panel_content(&runner, kind, &current, &targets).await;
            let _ = tx.send(BgEvent::PanelReady { kind, result });
        });
    }

    // ── Prompt submission ─────────────────────────────────────────────────────

    /// Everything a submitted prompt can do is now a background spawn (see
    /// `spawn_local_op`/`spawn_worktree_op`), so unlike its predecessor this
    /// can never fail or block the render loop.
    pub(super) fn submit_prompt(&mut self, prompt: &PromptState) {
        let input = prompt.input.trim().to_string();
        if input.is_empty() && prompt.kind != PromptKind::Stash {
            return;
        }

        // Determine the local action and the set of target repos.
        // Batchable actions fan out over all targets; worktree ops stay single.
        let (action, paths): (LocalAction, Vec<PathBuf>) = match prompt.kind {
            PromptKind::Commit => {
                let desc = prompt.description.trim().to_string();
                let full_msg = if desc.is_empty() {
                    input
                } else {
                    format!("{input}\n\n{desc}")
                };
                (LocalAction::Commit(full_msg), self.target_paths_dirty())
            }
            PromptKind::Branch => (LocalAction::CreateBranch(input), self.target_paths()),
            PromptKind::Tag => (
                LocalAction::new_tag(&input, &prompt.description, prompt.lightweight),
                self.target_paths(),
            ),
            PromptKind::Stash => {
                let msg = if input.is_empty() { None } else { Some(input) };
                (LocalAction::StashPush(msg), self.target_paths_dirty())
            }
            PromptKind::CheckoutBranch => (LocalAction::Checkout(input), self.target_paths()),
            PromptKind::DeleteBranch => (LocalAction::DeleteBranch(input), self.target_paths()),
            PromptKind::ForceDeleteBranch => {
                (LocalAction::ForceDeleteBranch(input), self.target_paths())
            }
            PromptKind::CheckoutRemoteBranch => {
                (LocalAction::CheckoutRemote(input), self.target_paths())
            }
            PromptKind::DeleteRemoteBranch => {
                (LocalAction::DeleteRemoteBranch(input), self.target_paths())
            }
            PromptKind::SetUpstream => {
                // "origin" pairs each repo with its own current branch;
                // "origin/main" sets the same fixed target everywhere.
                let (remote, fixed_branch) = match input.split_once('/') {
                    Some((r, b)) => (r.to_string(), Some(b.to_string())),
                    None => (input, None),
                };
                for path in self.target_paths() {
                    let branch = fixed_branch.clone().or_else(|| {
                        self.repos
                            .iter()
                            .find(|r| r.snapshot.path == path)
                            .map(|r| r.snapshot.branch.name.clone())
                    });
                    if let Some(branch) = branch {
                        self.spawn_local_op(
                            path,
                            LocalAction::SetUpstream {
                                remote: remote.clone(),
                                branch,
                            },
                        );
                    }
                }
                return;
            }
            PromptKind::WorktreeBranch => {
                // Worktree operations stay single-repo (not meaningful to batch).
                let Some(path) = self.current_path() else {
                    return;
                };
                let branch = prompt.input.trim().to_string();
                let dest = default_worktree_path(&path, &branch);
                self.spawn_worktree_op(WorktreeOp::Add { dest, branch });
                return;
            }
        };

        if paths.is_empty() {
            // Say why nothing happened rather than closing the prompt silently.
            match prompt.kind {
                PromptKind::Commit => self.set_notice("Nothing to commit"),
                PromptKind::Stash => self.set_notice("Nothing to stash"),
                _ => {}
            }
            return;
        }

        // Fan out as background tasks.
        self.spawn_local_ops(paths, &action);
        self.panel = None;
    }

    // ── Auth prompt ───────────────────────────────────────────────────────────

    pub(super) fn enqueue_auth_prompt(&mut self, path: PathBuf, action: RemoteAction) {
        if self
            .auth_prompt
            .as_ref()
            .is_some_and(|p| p.repo_path == path)
            || self.auth_prompt_queue.iter().any(|p| p.repo_path == path)
        {
            return;
        }
        let prompt = AuthPromptState {
            repo_name: self.repo_name_for_path(&path),
            repo_path: path,
            action,
            username: String::new(),
            password: String::new(),
            input: String::new(),
            field: CredentialField::Username,
        };
        if self.auth_prompt.is_none() {
            self.auth_prompt = Some(prompt);
        } else {
            self.auth_prompt_queue.push_back(prompt);
        }
    }

    pub(super) fn advance_auth_prompt(&mut self) {
        self.auth_prompt = self.auth_prompt_queue.pop_front();
    }

    pub(super) fn submit_auth_prompt(&mut self, mut prompt: AuthPromptState) {
        match prompt.field {
            CredentialField::Username => {
                prompt.username = prompt.input.trim().to_string();
                prompt.field = CredentialField::Password;
                prompt.input = String::new();
                self.auth_prompt = Some(prompt);
                return;
            }
            CredentialField::Password => {
                prompt.password = prompt.input.clone();
            }
        }
        let creds = Credentials {
            username: prompt.username.trim().to_string(),
            password: prompt.password.clone(),
        };
        self.spawn_op_with_credentials(prompt.repo_path, prompt.action, creds);
        self.advance_auth_prompt();
    }

    pub(super) fn cancel_auth_prompt(&mut self) {
        if let Some(prompt) = self.auth_prompt.take()
            && let Some(repo) = self
                .repos
                .iter_mut()
                .find(|r| r.snapshot.path == prompt.repo_path)
        {
            repo.state = RepoOpState::Fail {
                message: "credentials cancelled".into(),
                kind: FailKind::Generic,
            };
        }
        self.advance_auth_prompt();
    }

    // ── Confirm prompt ────────────────────────────────────────────────────────

    pub(super) fn enqueue_confirm(&mut self, prompt: ConfirmPromptState) {
        // Repeated push failures must not stack duplicate force-push dialogs.
        if let ConfirmAction::ForcePush { path } = &prompt.action {
            let same = |p: &ConfirmPromptState| matches!(&p.action, ConfirmAction::ForcePush { path: other } if other == path);
            if self.confirm_prompt.as_ref().is_some_and(same)
                || self.confirm_prompt_queue.iter().any(same)
            {
                return;
            }
        }
        if self.confirm_prompt.is_none() {
            self.confirm_prompt = Some(prompt);
        } else {
            self.confirm_prompt_queue.push_back(prompt);
        }
    }

    pub(super) fn dismiss_confirm(&mut self) {
        self.confirm_prompt = self.confirm_prompt_queue.pop_front();
    }

    pub(super) fn execute_confirm(&mut self, hard: bool) {
        let Some(prompt) = self.confirm_prompt.take() else {
            return;
        };
        self.confirm_prompt = self.confirm_prompt_queue.pop_front();
        match prompt.action {
            ConfirmAction::ForcePush { path } => {
                self.spawn_op(path, RemoteAction::Push { force: true });
            }
            ConfirmAction::PushBatch { paths } => {
                for path in paths {
                    self.spawn_op(path, RemoteAction::Push { force: false });
                }
            }
            ConfirmAction::StashDrop { paths } => {
                self.spawn_local_ops(paths, &LocalAction::StashDrop);
            }
            ConfirmAction::DeleteBranch { name, paths } => {
                self.spawn_local_ops(paths, &LocalAction::DeleteBranch(name));
            }
            ConfirmAction::ForceDeleteBranch { name, paths } => {
                self.spawn_local_ops(paths, &LocalAction::ForceDeleteBranch(name));
            }
            ConfirmAction::DeleteRemoteBranch { name, paths } => {
                self.spawn_local_ops(paths, &LocalAction::DeleteRemoteBranch(name));
            }
            ConfirmAction::ResetToUpstream { paths } => {
                self.spawn_local_ops(paths, &LocalAction::ResetUpstream { hard });
            }
            ConfirmAction::RemoveWorktree {
                worktree,
                repo_path,
            } => self.spawn_worktree_op_at(worktree, repo_path, WorktreeOp::Remove),
        }
    }

    /// Run the same local action in every repo of `paths`.
    ///
    /// For an action with a usual next step (see `LocalAction::follow_up_mode`)
    /// this also arms the follow-up that `advance_follow_up` carries out once
    /// every repo has reported back. A newer batch replaces an unfinished one;
    /// an action without a follow-up leaves a pending one alone.
    pub(super) fn spawn_local_ops(&mut self, paths: Vec<PathBuf>, action: &LocalAction) {
        if let Some(mode) = action.follow_up_mode() {
            self.follow_up = Some(FollowUp {
                action: action.clone(),
                mode,
                mode_at_start: self.mode,
                pending: paths.iter().cloned().collect(),
                succeeded: HashSet::new(),
                failed: 0,
                // Measured now: the repos turn `Working` below.
                reselect: self.queued_count() > 0,
            });
        }
        for path in paths {
            self.spawn_local_op(path, action.clone());
        }
    }

    /// `d` in worktree mode: ask before deleting a linked worktree's
    /// directory. The primary checkout is refused right away instead.
    fn confirm_remove_worktree(&mut self) {
        let Some(row) = self.wt_rows.get(self.wt_list.cursor) else {
            return;
        };
        if row.is_primary {
            self.set_notice("The primary worktree can't be removed");
            return;
        }
        let worktree = row.path.clone();
        let repo_path = row.repo_path.clone();
        let subject = worktree.file_name().map_or_else(
            || worktree.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        self.enqueue_confirm(ConfirmPromptState {
            title: "Remove Worktree?",
            subject,
            warning: "Deletes the directory (refused if it has changes).".into(),
            action: ConfirmAction::RemoveWorktree {
                worktree,
                repo_path,
            },
        });
    }

    /// Subject line for a confirm dialog: the repo name, or the batch size.
    pub(super) fn confirm_subject(&self, paths: &[PathBuf]) -> String {
        if paths.len() == 1 {
            self.repo_name_for_path(&paths[0])
                .unwrap_or_else(|| "1 repo".into())
        } else {
            format!("{} repos", paths.len())
        }
    }

    // ── Worktree helpers ──────────────────────────────────────────────────────

    /// Run `op` against the currently selected worktree, entirely in the
    /// background (see `run_worktree_op`). The result lands on the primary
    /// repo's `RepoView` (`current_repo_path`, not necessarily the same path
    /// as the worktree acted on) via `BgEvent::WorktreeOpResult`.
    pub(super) fn spawn_worktree_op(&mut self, op: WorktreeOp) {
        let Some(selected_path) = self.current_path() else {
            return;
        };
        let Some(repo_path) = self.current_repo_path() else {
            return;
        };
        self.spawn_worktree_op_at(selected_path, repo_path, op);
    }

    /// Run `op` against the worktree at `selected_path`, owned by the repo at
    /// `repo_path` (given explicitly, because a confirmed removal runs after
    /// the dialog, not at the cursor the key was pressed on).
    fn spawn_worktree_op_at(&mut self, selected_path: PathBuf, repo_path: PathBuf, op: WorktreeOp) {
        let label = op.label();
        if let Some(repo) = self.repo_mut(&repo_path) {
            repo.state = RepoOpState::Working;
        }
        let runner = self.runner.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = guarded(
                async move { run_worktree_op(&runner, &selected_path, op).await },
                |detail| Err(internal_error(detail)),
            )
            .await;
            let _ = tx.send(BgEvent::WorktreeOpResult {
                repo_path,
                label,
                result,
            });
        });
    }

    // ── Key handling ──────────────────────────────────────────────────────────

    pub(super) fn handle_key(&mut self, code: KeyCode, mods: KeyModifiers) -> Result<bool> {
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            return Ok(true);
        }

        // Allow quit during loading
        if self.loading {
            return Ok(code == KeyCode::Char('q') || code == KeyCode::Char('Q'));
        }

        // Only the text prompt interprets Ctrl chords itself (Ctrl+W/Ctrl+H
        // delete a word); every other context ignores them outright.
        let in_text_prompt =
            self.auth_prompt.is_none() && self.confirm_prompt.is_none() && self.prompt.is_some();
        if matches!(code, KeyCode::Char(_)) && !is_text_input(mods) && !in_text_prompt {
            return Ok(false);
        }

        if self.auth_prompt.is_some() {
            self.handle_auth_key(code);
            return Ok(false);
        }
        if self.confirm_prompt.is_some() {
            self.handle_confirm_key(code);
            return Ok(false);
        }
        if self.prompt.is_some() {
            self.handle_prompt_key(code, mods);
            return Ok(false);
        }
        if self.filter_editing {
            self.handle_filter_key(code);
            return Ok(false);
        }
        if self.show_help {
            self.handle_help_key(code);
            return Ok(false);
        }
        if self.panel.is_some() {
            self.handle_panel_key(code);
            return Ok(false);
        }

        let action = action_for(code, mods, self.worktree_mode);
        // A range ends with the first key that isn't extending it.
        if !matches!(action, Some(Action::RangeUp | Action::RangeDown)) {
            self.range = None;
        }
        match action {
            Some(action) => self.apply(action),
            None => Ok(false),
        }
    }

    /// Carry out a repo-list command. Returns `true` to quit.
    fn apply(&mut self, action: Action) -> Result<bool> {
        match action {
            Action::Quit => return Ok(true),
            Action::Nav(nav) => self.navigate(nav),
            Action::Help => {
                self.show_help = true;
                self.help_scroll = 0;
            }
            Action::Escape => {
                if !self.filter.is_empty() {
                    // The first Esc leaves the filter; a result marker (if
                    // any) is cleared by the next one.
                    self.set_filter(String::new());
                } else if let Some(repo) = self.current_mut()
                    && repo.state.has_result()
                {
                    repo.state = RepoOpState::Idle;
                }
            }
            Action::Filter => {
                if self.worktree_mode {
                    self.set_notice("The filter applies to the repo list, not worktrees");
                } else {
                    self.filter_editing = true;
                }
            }
            Action::RangeUp => self.extend_range(-1),
            Action::RangeDown => self.extend_range(1),
            Action::MessageLeft => self.msg_scroll = self.msg_scroll.saturating_sub(4),
            Action::MessageRight => self.msg_scroll = self.msg_scroll.saturating_add(4),
            Action::Refresh => {
                self.spawn_refresh();
                self.set_notice("Refreshing…");
            }
            Action::ToggleSelect => self.toggle_queue(),
            Action::Run => self.run_current_mode(),
            Action::SelectAll => {
                let outcome = self.queue_all();
                self.set_notice(outcome.notice());
            }
            Action::ClearSelection => self.clear_queue(),
            Action::CycleMode => self.set_mode(self.mode.cycle()),
            Action::ToggleSort => self.toggle_sort(),
            Action::OpenBranches => self.open_panel(PanelKind::Branches),
            Action::OpenInfo => self.open_panel(PanelKind::Info),
            Action::OpenCommits => self.open_panel(PanelKind::Commits),
            Action::Fetch => self.run_action_on_targets(Mode::Fetch),
            Action::Pull => self.run_action_on_targets(Mode::Pull),
            Action::Push => self.run_action_on_targets(Mode::Push),
            Action::Commit => self.show_prompt(PromptKind::Commit),
            Action::NewBranch => {
                let kind = if self.worktree_mode {
                    PromptKind::WorktreeBranch
                } else {
                    PromptKind::Branch
                };
                self.show_prompt(kind);
            }
            Action::NewTag => {
                // Tags are made in the repos of the list; with the worktree
                // table on screen the target would be a row you can't see.
                if self.worktree_mode {
                    self.set_notice("Tags apply to the repo list, not worktrees");
                } else {
                    self.show_prompt(PromptKind::Tag);
                }
            }
            Action::SetUpstream => {
                self.show_prompt_prefilled(PromptKind::SetUpstream, "origin".into());
            }
            Action::ResetToUpstream => {
                let paths = self.target_paths_where(|r| !r.snapshot.branch.no_upstream);
                if paths.is_empty() {
                    self.set_notice("No upstream to reset to");
                } else {
                    let subject = self.confirm_subject(&paths);
                    self.enqueue_confirm(ConfirmPromptState {
                        title: "Reset to Upstream?",
                        subject,
                        warning: "Mixed keeps your changes; hard DISCARDS all local \
                                  changes and commits."
                            .into(),
                        action: ConfirmAction::ResetToUpstream { paths },
                    });
                }
            }
            Action::StashPush => self.show_prompt(PromptKind::Stash),
            Action::StashPop => {
                let paths = self.target_paths_with_stash();
                if paths.is_empty() {
                    self.set_notice("No stash to pop");
                }
                self.spawn_local_ops(paths, &LocalAction::StashPop);
            }
            Action::StashDrop => {
                let paths = self.target_paths_with_stash();
                if paths.is_empty() {
                    self.set_notice("No stash to drop");
                } else {
                    let subject = self.confirm_subject(&paths);
                    self.enqueue_confirm(ConfirmPromptState {
                        title: "Drop Stash?",
                        subject,
                        warning: "Discards the newest stash entry — cannot be undone.".into(),
                        action: ConfirmAction::StashDrop { paths },
                    });
                }
            }
            Action::ToggleWorktrees => {
                self.worktree_mode = !self.worktree_mode;
                if self.worktree_mode {
                    self.wt_rows.clear();
                    self.wt_list = ListView::default();
                    self.spawn_load_worktrees();
                }
            }
            Action::RemoveWorktree => self.confirm_remove_worktree(),
            Action::LockWorktree => self.spawn_worktree_op(WorktreeOp::ToggleLock),
            Action::PruneWorktrees => self.spawn_worktree_op(WorktreeOp::Prune),
            Action::OpenLazygit => self.open_lazygit()?,
        }
        Ok(false)
    }

    /// Keys while the filter is being typed. The list narrows live as the
    /// text changes; `Enter` keeps the filter, `Esc` drops it.
    fn handle_filter_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.filter_editing = false;
                self.set_filter(String::new());
            }
            KeyCode::Enter => self.filter_editing = false,
            KeyCode::Backspace => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(filter);
            }
            KeyCode::Char(ch) => {
                let mut filter = self.filter.clone();
                filter.push(ch);
                self.set_filter(filter);
            }
            // Arrow keys still move through the narrowed list.
            KeyCode::Up => self.navigate(Nav::Up),
            KeyCode::Down => self.navigate(Nav::Down),
            _ => {}
        }
    }

    fn handle_help_key(&mut self, code: KeyCode) {
        let Some(action) = help_action_for(code) else {
            return; // Swallow everything else while help is open.
        };
        match action {
            HelpAction::Close => self.show_help = false,
            HelpAction::Nav(Nav::Up) => self.help_scroll = self.help_scroll.saturating_sub(1),
            HelpAction::Nav(Nav::Down) => self.help_scroll += 1,
            HelpAction::Nav(Nav::PageUp) => {
                self.help_scroll = self.help_scroll.saturating_sub(PAGE_JUMP as usize);
            }
            HelpAction::Nav(Nav::PageDown) => self.help_scroll += PAGE_JUMP as usize,
            HelpAction::Nav(Nav::Top) => self.help_scroll = 0,
            // usize::MAX would overflow the += arms; the draw clamps this.
            HelpAction::Nav(Nav::Bottom) => self.help_scroll = usize::MAX / 2,
        }
    }

    pub(super) fn show_prompt(&mut self, kind: PromptKind) {
        self.prompt = Some(PromptState {
            kind,
            input: String::new(),
            cursor: 0,
            error: None,
            description: String::new(),
            field: PromptField::Subject,
            lightweight: false,
        });
    }

    pub(super) fn show_prompt_prefilled(&mut self, kind: PromptKind, value: String) {
        self.show_prompt(kind);
        if let Some(ref mut p) = self.prompt {
            p.cursor = value.len();
            p.input = value;
        }
    }

    pub(super) fn handle_prompt_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(ref mut prompt) = self.prompt else {
            return;
        };
        // The multi-line description stays append-only; cursor editing
        // applies to the single-line input field. `field` is only ever
        // something other than `Subject` in prompts that have a description.
        let in_desc = prompt.field == PromptField::Description;
        let on_checkbox = prompt.field == PromptField::Lightweight;
        let editing_input = !in_desc && !on_checkbox;

        match code {
            KeyCode::Esc => {
                self.prompt = None;
            }
            KeyCode::Tab if prompt.kind.has_description() => {
                prompt.field = prompt.next_field();
            }
            KeyCode::Left if editing_input => {
                prompt.cursor = prev_char_boundary(&prompt.input, prompt.cursor);
            }
            KeyCode::Right if editing_input => {
                prompt.cursor = next_char_boundary(&prompt.input, prompt.cursor);
            }
            KeyCode::Home if editing_input => prompt.cursor = 0,
            KeyCode::End if editing_input => prompt.cursor = prompt.input.len(),
            KeyCode::Delete if editing_input => {
                let next = next_char_boundary(&prompt.input, prompt.cursor);
                if next > prompt.cursor {
                    prompt.input.replace_range(prompt.cursor..next, "");
                    prompt.error = None;
                }
            }
            KeyCode::Backspace => {
                if in_desc {
                    prompt.description.pop();
                } else if on_checkbox {
                    // Nothing to erase in a checkbox.
                } else if mods.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) {
                    let start = word_back_start(&prompt.input, prompt.cursor);
                    prompt.input.replace_range(start..prompt.cursor, "");
                    prompt.cursor = start;
                    prompt.error = None;
                } else {
                    let prev = prev_char_boundary(&prompt.input, prompt.cursor);
                    if prev < prompt.cursor {
                        prompt.input.replace_range(prev..prompt.cursor, "");
                        prompt.cursor = prev;
                        prompt.error = None;
                    }
                }
            }
            // Many terminals send Ctrl+Backspace as Ctrl+W or Ctrl+H.
            KeyCode::Char('w' | 'h') if mods.contains(KeyModifiers::CONTROL) && editing_input => {
                let start = word_back_start(&prompt.input, prompt.cursor);
                prompt.input.replace_range(start..prompt.cursor, "");
                prompt.cursor = start;
                prompt.error = None;
            }
            KeyCode::Enter => {
                if in_desc {
                    prompt.description.push('\n');
                } else {
                    if matches!(
                        prompt.kind,
                        PromptKind::Branch | PromptKind::WorktreeBranch | PromptKind::Tag
                    ) && let Err(msg) = validate_ref_name(prompt.input.trim())
                    {
                        prompt.error = Some(msg);
                        // The name is what needs fixing, wherever Enter came from.
                        prompt.field = PromptField::Subject;
                        return;
                    }
                    if let Some(prompt) = self.prompt.take() {
                        self.submit_prompt(&prompt);
                    }
                }
            }
            KeyCode::Char(' ') if on_checkbox && is_text_input(mods) => {
                prompt.lightweight = !prompt.lightweight;
            }
            KeyCode::Char(ch) if is_text_input(mods) => {
                if in_desc {
                    prompt.description.push(ch);
                } else if editing_input {
                    prompt.input.insert(prompt.cursor, ch);
                    prompt.cursor += ch.len_utf8();
                    prompt.error = None;
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_paste(&mut self, text: &str) {
        if let Some(ref mut p) = self.prompt {
            match p.field {
                PromptField::Description => p.description.push_str(&text.replace('\r', "")),
                // Nothing to paste into a checkbox.
                PromptField::Lightweight => {}
                PromptField::Subject => {
                    // Single-line field: take the first line so an embedded
                    // newline can't submit the prompt prematurely.
                    let line = text.lines().next().unwrap_or("").replace('\r', "");
                    p.input.insert_str(p.cursor, &line);
                    p.cursor += line.len();
                    p.error = None;
                }
            }
        } else if let Some(ref mut a) = self.auth_prompt {
            let line = text.lines().next().unwrap_or("").replace('\r', "");
            a.input.push_str(&line);
        }
    }

    pub(super) fn handle_auth_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => self.cancel_auth_prompt(),
            KeyCode::Tab => {
                if let Some(ref mut p) = self.auth_prompt {
                    match p.field {
                        CredentialField::Username => {
                            p.username = p.input.trim().to_string();
                            p.field = CredentialField::Password;
                            p.input = String::new();
                        }
                        CredentialField::Password => {
                            p.password = p.input.clone();
                            p.field = CredentialField::Username;
                            p.input = p.username.clone();
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(ref mut p) = self.auth_prompt {
                    p.input.pop();
                }
            }
            KeyCode::Enter => {
                if let Some(prompt) = self.auth_prompt.take() {
                    self.submit_auth_prompt(prompt);
                }
            }
            KeyCode::Char(ch) => {
                if let Some(ref mut p) = self.auth_prompt {
                    p.input.push(ch);
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_confirm_key(&mut self, code: KeyCode) {
        match confirm_reply_for(code) {
            Some(ConfirmReply::No) => self.dismiss_confirm(),
            Some(ConfirmReply::Yes) => self.execute_confirm(false),
            Some(ConfirmReply::Hard) => {
                let is_reset = matches!(
                    self.confirm_prompt.as_ref().map(|p| &p.action),
                    Some(ConfirmAction::ResetToUpstream { .. })
                );
                if is_reset {
                    self.execute_confirm(true);
                }
            }
            None => {}
        }
    }

    /// Branch name under the panel cursor, stripped of `* + ` markers.
    pub(super) fn selected_branch_name(&self) -> Option<String> {
        self.panel
            .as_ref()
            .and_then(|p| p.selected_text())
            .and_then(parse_branch_name)
            .map(ToString::to_string)
    }

    /// Delete a remote branch (`origin/x` form): confirm dialog when fanning
    /// out over selected repos, editable prompt for a single repo.
    pub(super) fn remote_delete_flow(&mut self, name: String) {
        if self.has_multi_target() {
            let paths = self.target_paths();
            self.enqueue_confirm(ConfirmPromptState {
                title: "Delete Remote Branch?",
                subject: format!("'{name}' in {} repos", paths.len()),
                warning: "Deletes the branch on the remote — affects everyone.".into(),
                action: ConfirmAction::DeleteRemoteBranch { name, paths },
            });
        } else {
            self.show_prompt_prefilled(PromptKind::DeleteRemoteBranch, name);
        }
    }

    /// Keys while a panel is open. Every key is consumed here (unlisted ones
    /// do nothing), so repo-list hotkeys can't fire behind the popup.
    fn handle_panel_key(&mut self, code: KeyCode) {
        let Some(kind) = self.panel.as_ref().map(|panel| panel.kind) else {
            return;
        };
        let Some(action) = panel_action_for(code, kind) else {
            return;
        };
        match action {
            PanelAction::Nav(nav) => {
                // Measured during the last draw (see `draw_panel_popup`);
                // falls back to 1 before the first frame so a scroll before
                // that can't panic.
                let viewport = self.panel_viewport.max(1);
                if let Some(panel) = &mut self.panel {
                    panel.navigate(nav, viewport);
                }
            }
            PanelAction::Close => self.panel = None,
            PanelAction::NewBranch => {
                self.panel = None;
                self.show_prompt(PromptKind::Branch);
            }
            PanelAction::Checkout => self.panel_checkout(),
            PanelAction::Delete => self.panel_delete(false),
            PanelAction::ForceDelete => self.panel_delete(true),
        }
    }

    /// Check out the branch under the panel cursor, in every selected repo.
    fn panel_checkout(&mut self) {
        let Some(name) = self.selected_branch_name() else {
            return;
        };
        self.panel = None;
        // A `remotes/origin/x` row must go through the tracking checkout
        // (short name + --track), not a literal checkout that would detach
        // HEAD.
        let (action, prompt, name): (fn(String) -> LocalAction, PromptKind, String) =
            match remote_short_ref(&name).map(String::from) {
                Some(short) => (
                    LocalAction::CheckoutRemote,
                    PromptKind::CheckoutRemoteBranch,
                    short,
                ),
                None => (LocalAction::Checkout, PromptKind::CheckoutBranch, name),
            };
        if self.has_multi_target() {
            let paths = self.target_paths();
            self.spawn_local_ops(paths, &action(name));
        } else {
            self.show_prompt_prefilled(prompt, name);
        }
    }

    /// Delete the branch under the panel cursor (`force`: even if unmerged).
    fn panel_delete(&mut self, force: bool) {
        let Some(name) = self.selected_branch_name() else {
            return;
        };
        self.panel = None;
        // Remote branches have no force-delete variant: both keys delete.
        if let Some(short) = remote_short_ref(&name).map(String::from) {
            self.remote_delete_flow(short);
        } else if self.has_multi_target() {
            let paths = self.target_paths();
            let subject = format!("'{name}' in {} repos", paths.len());
            self.enqueue_confirm(if force {
                ConfirmPromptState {
                    title: "Force Delete Branch?",
                    subject,
                    warning: "Unmerged commits on this branch will be lost.".into(),
                    action: ConfirmAction::ForceDeleteBranch { name, paths },
                }
            } else {
                ConfirmPromptState {
                    title: "Delete Branch?",
                    subject,
                    warning: "Unmerged commits may be kept only in reflogs.".into(),
                    action: ConfirmAction::DeleteBranch { name, paths },
                }
            });
        } else {
            let kind = if force {
                PromptKind::ForceDeleteBranch
            } else {
                PromptKind::DeleteBranch
            };
            self.show_prompt_prefilled(kind, name);
        }
    }

    pub(super) fn open_lazygit(&mut self) -> Result<()> {
        let Some(path) = self.current_path() else {
            return Ok(());
        };
        disable_raw_mode()?;
        execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen)?;
        let status = Command::new("lazygit").arg("-p").arg(&path).status();
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
        enable_raw_mode()?;
        if status.is_err()
            && let Some(repo) = self.current_mut()
        {
            repo.state = RepoOpState::Fail {
                message: "lazygit failed to launch (is it installed and on PATH?)".into(),
                kind: FailKind::Generic,
            };
        }
        self.spawn_refresh();
        self.needs_full_redraw = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyModifiers};

    use super::super::{
        App,
        state::{
            ConfirmAction, LocalAction, PanelKind, PanelState, PromptField, PromptKind,
            RepoOpState, RepoView,
        },
    };
    use crate::{
        git::{BranchStatus, GitRunner, RepositorySnapshot},
        mode::Mode,
    };

    fn repo(name: &str) -> RepoView {
        RepoView::new(RepositorySnapshot {
            path: PathBuf::from(name),
            name: name.to_string(),
            branch: BranchStatus::default(),
            dirty: false,
            has_conflicts: false,
            last_modified: None,
            commit_subject: String::new(),
            stash_count: 0,
            head_oid: None,
        })
    }

    fn app_with_repos(count: usize) -> App {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.repos = (0..count).map(|i| repo(&format!("repo-{i:02}"))).collect();
        app
    }

    fn press(app: &mut App, code: KeyCode) -> bool {
        app.handle_key(code, KeyModifiers::NONE).unwrap()
    }

    fn branch_panel(app: &mut App, lines: &[&str]) {
        app.panel = Some(PanelState::new_navigable(
            PanelKind::Branches,
            "Branches".into(),
            &lines.join("\n"),
        ));
    }

    #[test]
    fn list_navigation_moves_jumps_and_pages() {
        let mut app = app_with_repos(30);

        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.repo_list.cursor, 1);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.repo_list.cursor, 11);
        press(&mut app, KeyCode::Char(','));
        assert_eq!(app.repo_list.cursor, 1, "`,` pages up like PgUp");
        press(&mut app, KeyCode::Char('.'));
        assert_eq!(app.repo_list.cursor, 11, "`.` pages down like PgDn");
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(app.repo_list.cursor, 29);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.repo_list.cursor, 29, "clamped at the bottom");
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.repo_list.cursor, 19);
        press(&mut app, KeyCode::Char('<'));
        assert_eq!(app.repo_list.cursor, 0);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.repo_list.cursor, 0, "clamped at the top");
        press(&mut app, KeyCode::End);
        assert_eq!(app.repo_list.cursor, 29);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.repo_list.cursor, 0);
    }

    #[test]
    fn navigating_an_empty_list_does_not_panic() {
        let mut app = app_with_repos(0);
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('G'),
            KeyCode::PageDown,
            KeyCode::Char('g'),
            KeyCode::Char('k'),
        ] {
            press(&mut app, code);
        }
        assert_eq!(app.repo_list.cursor, 0);
    }

    #[test]
    fn jumping_resets_the_message_scroll_of_the_previous_row() {
        let mut app = app_with_repos(5);
        app.msg_scroll = 12;
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(app.msg_scroll, 0);
    }

    #[test]
    fn panel_navigation_moves_the_cursor_in_branches_and_scrolls_text() {
        let mut app = app_with_repos(1);
        app.panel_viewport = 5;
        let lines: Vec<String> = (0..40).map(|i| format!("branch-{i}")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        branch_panel(&mut app, &refs);

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.panel.as_ref().unwrap().cursor, Some(11));
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(app.panel.as_ref().unwrap().cursor, Some(39));
        press(&mut app, KeyCode::Char('<'));
        assert_eq!(app.panel.as_ref().unwrap().cursor, Some(0));

        app.panel = Some(PanelState::new_text(
            PanelKind::Commits,
            "Commits".into(),
            &lines.join("\n"),
        ));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.panel.as_ref().unwrap().scroll, 1);
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(
            app.panel.as_ref().unwrap().scroll,
            35,
            "40 lines - 5 visible"
        );
        press(&mut app, KeyCode::Char('<'));
        assert_eq!(app.panel.as_ref().unwrap().scroll, 0);
        assert_eq!(
            app.repo_list.cursor, 0,
            "the repo list behind the panel did not move"
        );
    }

    #[test]
    fn panel_swallows_repo_list_hotkeys_and_closes_on_esc_and_q() {
        let mut app = app_with_repos(1);
        branch_panel(&mut app, &["main"]);

        // `P` would push; `a` would select everything — neither may leak.
        for code in [KeyCode::Char('P'), KeyCode::Char('a'), KeyCode::Char('p')] {
            assert!(!press(&mut app, code));
            assert!(app.panel.is_some(), "{code:?} must not close the panel");
            assert!(app.confirm_prompt.is_none() && app.prompt.is_none());
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.panel.is_none());

        branch_panel(&mut app, &["main"]);
        assert!(
            !press(&mut app, KeyCode::Char('q')),
            "q closes the panel, not the app"
        );
        assert!(app.panel.is_none());
    }

    #[test]
    fn branch_panel_checkout_prefills_local_and_remote_prompts() {
        let mut app = app_with_repos(1);
        branch_panel(&mut app, &["* main abc msg", "  feature abc msg"]);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        let prompt = app.prompt.as_ref().expect("a checkout prompt opens");
        assert_eq!(prompt.kind, PromptKind::CheckoutBranch);
        assert_eq!(prompt.input, "feature");
        assert!(app.panel.is_none());

        app.prompt = None;
        branch_panel(&mut app, &["  remotes/origin/topic abc msg"]);
        press(&mut app, KeyCode::Char(' '));
        let prompt = app.prompt.as_ref().expect("a remote checkout prompt opens");
        assert_eq!(prompt.kind, PromptKind::CheckoutRemoteBranch);
        assert_eq!(
            prompt.input, "origin/topic",
            "tracking checkout, not a literal ref"
        );
    }

    #[test]
    fn branch_panel_delete_keys_pick_the_right_prompt_and_confirm() {
        let mut app = app_with_repos(1);
        for (key, kind) in [
            ('d', PromptKind::DeleteBranch),
            ('D', PromptKind::ForceDeleteBranch),
        ] {
            branch_panel(&mut app, &["  topic abc msg"]);
            press(&mut app, KeyCode::Char(key));
            let prompt = app.prompt.take().expect("a delete prompt opens");
            assert_eq!(prompt.kind, kind, "{key}");
            assert_eq!(prompt.input, "topic");
        }

        // Remote branches have no force variant: both keys use the remote flow.
        for key in ['d', 'D'] {
            branch_panel(&mut app, &["  remotes/origin/topic abc msg"]);
            press(&mut app, KeyCode::Char(key));
            let prompt = app.prompt.take().expect("remote delete prompt");
            assert_eq!(prompt.kind, PromptKind::DeleteRemoteBranch, "{key}");
            assert_eq!(prompt.input, "origin/topic");
        }

        // With several repos selected, deleting asks for confirmation instead.
        let mut app = app_with_repos(2);
        app.toggle_queue();
        app.repo_list.cursor = 1;
        app.toggle_queue();
        for (key, force) in [('d', false), ('D', true)] {
            branch_panel(&mut app, &["  topic abc msg"]);
            press(&mut app, KeyCode::Char(key));
            let confirm = app.confirm_prompt.take().expect("a confirm dialog opens");
            match confirm.action {
                ConfirmAction::DeleteBranch { paths, .. } if !force => assert_eq!(paths.len(), 2),
                ConfirmAction::ForceDeleteBranch { paths, .. } if force => {
                    assert_eq!(paths.len(), 2);
                }
                _ => panic!("wrong confirm action for {key}"),
            }
        }
    }

    #[test]
    fn panel_keys_for_branches_do_nothing_in_a_text_panel() {
        let mut app = app_with_repos(1);
        app.panel = Some(PanelState::new_text(
            PanelKind::Info,
            "Status".into(),
            "M file",
        ));
        for key in ['n', 'c', 'd', 'D', ' '] {
            press(&mut app, KeyCode::Char(key));
            assert!(
                app.prompt.is_none() && app.confirm_prompt.is_none(),
                "{key}"
            );
            assert!(app.panel.is_some(), "{key}");
        }
    }

    #[test]
    fn help_popup_scrolls_and_closes() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('?'));
        assert!(app.show_help);

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.help_scroll, 11);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.help_scroll, 10);
        press(&mut app, KeyCode::Char('<'));
        assert_eq!(app.help_scroll, 0);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.help_scroll, 0, "no underflow");
        press(&mut app, KeyCode::Char('>'));
        assert!(app.help_scroll > 1_000_000, "the draw clamps this");

        press(&mut app, KeyCode::Char('p'));
        assert!(
            app.show_help,
            "unrelated keys are swallowed while help is open"
        );
        assert!(
            !press(&mut app, KeyCode::Char('q')),
            "q closes help, not the app"
        );
        assert!(!app.show_help);
    }

    #[test]
    fn confirm_dialog_replies() {
        let mut app = app_with_repos(2);
        let enqueue = |app: &mut App| {
            app.enqueue_confirm(super::super::state::ConfirmPromptState {
                title: "Push?",
                subject: "2 repos".into(),
                warning: String::new(),
                action: ConfirmAction::PushBatch { paths: Vec::new() },
            });
        };

        enqueue(&mut app);
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_prompt.is_some(), "unbound keys leave it open");
        press(&mut app, KeyCode::Char('H'));
        assert!(
            app.confirm_prompt.is_some(),
            "H is only meaningful for resets"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.confirm_prompt.is_none());

        enqueue(&mut app);
        press(&mut app, KeyCode::Char('n'));
        assert!(app.confirm_prompt.is_none());
    }

    #[test]
    fn q_quits_from_the_repo_list() {
        let mut app = app_with_repos(1);
        assert!(press(&mut app, KeyCode::Char('q')));
        assert!(press(&mut app, KeyCode::Char('Q')));
    }

    fn repo_with_stash(app: &mut App) {
        app.repos[0].snapshot.stash_count = 1;
    }

    #[test]
    fn stash_pop_and_drop_explain_themselves_on_a_repo_without_stashes() {
        let mut app = app_with_repos(1);
        for (key, notice) in [('g', "No stash to pop"), ('d', "No stash to drop")] {
            press(&mut app, KeyCode::Char(key));
            assert!(app.confirm_prompt.is_none(), "{key}");
            assert!(matches!(app.repos[0].state, RepoOpState::Idle), "{key}");
            assert_eq!(app.active_notice(), Some(notice), "{key}");
        }
    }

    #[test]
    fn committing_or_stashing_a_clean_repo_says_there_is_nothing_to_do() {
        let mut app = app_with_repos(1);

        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "message");
        press(&mut app, KeyCode::Enter);
        assert!(app.prompt.is_none());
        assert_eq!(app.active_notice(), Some("Nothing to commit"));

        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.active_notice(), Some("Nothing to stash"));
    }

    fn worktree_app(is_primary: bool) -> App {
        let mut app = app_with_repos(1);
        app.worktree_mode = true;
        app.wt_rows = vec![crate::tui::worktree::WtDisplayRow {
            path: PathBuf::from("/src/app.feature"),
            display_name: "app".into(),
            wt_label: "[feature]".into(),
            repo_path: app.repos[0].snapshot.path.clone(),
            is_primary,
            snapshot: None,
        }];
        app
    }

    #[test]
    fn removing_a_linked_worktree_asks_first() {
        let mut app = worktree_app(false);

        press(&mut app, KeyCode::Char('d'));

        let confirm = app.confirm_prompt.as_ref().expect("a confirmation");
        assert_eq!(confirm.title, "Remove Worktree?");
        assert_eq!(confirm.subject, "app.feature");
        assert!(matches!(
            &confirm.action,
            ConfirmAction::RemoveWorktree { worktree, .. } if worktree.ends_with("app.feature")
        ));
        assert!(
            matches!(app.repos[0].state, RepoOpState::Idle),
            "nothing runs before the answer"
        );
    }

    #[tokio::test]
    async fn confirming_starts_the_removal_and_declining_does_not() {
        let mut app = worktree_app(false);
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Esc);
        assert!(app.confirm_prompt.is_none());
        assert!(matches!(app.repos[0].state, RepoOpState::Idle));

        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('y'));
        assert!(app.confirm_prompt.is_none());
        assert!(matches!(app.repos[0].state, RepoOpState::Working));
    }

    #[test]
    fn the_primary_worktree_is_refused_without_a_dialog() {
        let mut app = worktree_app(true);

        press(&mut app, KeyCode::Char('d'));

        assert!(app.confirm_prompt.is_none());
        assert_eq!(
            app.active_notice(),
            Some("The primary worktree can't be removed")
        );
    }

    #[test]
    fn reset_without_an_upstream_says_so() {
        let mut app = app_with_repos(1);
        app.repos[0].snapshot.branch.no_upstream = true;
        press(&mut app, KeyCode::Char('U'));
        assert!(app.confirm_prompt.is_none());
        assert_eq!(app.active_notice(), Some("No upstream to reset to"));
    }

    #[test]
    fn s_opens_the_stash_prompt() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.prompt.as_ref().map(|p| p.kind), Some(PromptKind::Stash));
    }

    #[test]
    fn d_asks_before_dropping_a_stash() {
        let mut app = app_with_repos(1);
        repo_with_stash(&mut app);

        press(&mut app, KeyCode::Char('d'));

        let confirm = app.confirm_prompt.as_ref().expect("a confirm dialog opens");
        assert!(matches!(confirm.action, ConfirmAction::StashDrop { .. }));
        assert!(
            matches!(app.repos[0].state, RepoOpState::Idle),
            "nothing is dropped until the user confirms"
        );
    }

    #[tokio::test]
    async fn g_pops_the_stash_without_asking() {
        let mut app = app_with_repos(1);
        repo_with_stash(&mut app);

        press(&mut app, KeyCode::Char('g'));

        assert!(matches!(app.repos[0].state, RepoOpState::Working));
        assert!(app.confirm_prompt.is_none());
    }

    #[test]
    fn the_retired_stash_keys_do_nothing() {
        let mut app = app_with_repos(1);
        repo_with_stash(&mut app);
        for key in ['S', 'O', 'D', 'G'] {
            press(&mut app, KeyCode::Char(key));
            assert!(
                app.prompt.is_none() && app.confirm_prompt.is_none(),
                "{key}"
            );
            assert!(matches!(app.repos[0].state, RepoOpState::Idle), "{key}");
            assert_eq!(app.repo_list.cursor, 0, "{key}");
        }
    }

    #[test]
    fn h_and_l_scroll_the_message_like_the_arrow_keys() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.msg_scroll, 4);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.msg_scroll, 8);
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Left);
        assert_eq!(app.msg_scroll, 0);
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.msg_scroll, 0, "no underflow");
    }

    #[tokio::test]
    async fn capital_r_refreshes_and_says_so() {
        let mut app = app_with_repos(1);
        let before = app.last_refresh;

        press(&mut app, KeyCode::Char('R'));

        assert!(app.last_refresh >= before);
        assert_eq!(app.active_notice(), Some("Refreshing…"));
    }

    #[tokio::test]
    async fn i_opens_the_info_panel() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.pending_panel, Some(PanelKind::Info));
    }

    /// `c` always opens the commit prompt — even over a result marker — and
    /// `Esc` is what clears the marker.
    #[test]
    fn c_opens_the_commit_prompt_and_esc_clears_a_result_marker() {
        let mut app = app_with_repos(1);
        app.repos[0].state = RepoOpState::Success("ok".into());

        press(&mut app, KeyCode::Char('c'));
        assert_eq!(
            app.prompt.as_ref().map(|p| p.kind),
            Some(PromptKind::Commit)
        );
        assert!(matches!(app.repos[0].state, RepoOpState::Success(_)));

        press(&mut app, KeyCode::Esc); // closes the prompt
        assert!(app.prompt.is_none());
        press(&mut app, KeyCode::Esc); // clears the marker
        assert!(matches!(app.repos[0].state, RepoOpState::Idle));
    }

    // ── `T` new tag ───────────────────────────────────────────────────────────

    fn tag_prompt(app: &App) -> &super::super::state::PromptState {
        app.prompt.as_ref().expect("the tag prompt is open")
    }

    #[test]
    fn capital_t_opens_the_tag_prompt() {
        let mut app = app_with_repos(2);
        press(&mut app, KeyCode::Char('T'));
        assert_eq!(tag_prompt(&app).kind, PromptKind::Tag);
        assert_eq!(tag_prompt(&app).field, PromptField::Subject);
        assert!(!tag_prompt(&app).lightweight, "annotated by default");
    }

    #[test]
    fn tags_are_not_made_from_the_worktree_table() {
        let mut app = worktree_app(true);
        press(&mut app, KeyCode::Char('T'));
        assert!(app.prompt.is_none());
        assert_eq!(
            app.active_notice(),
            Some("Tags apply to the repo list, not worktrees")
        );
    }

    #[test]
    fn tab_walks_name_description_and_checkbox() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));

        for expected in [
            PromptField::Description,
            PromptField::Lightweight,
            PromptField::Subject,
        ] {
            press(&mut app, KeyCode::Tab);
            assert_eq!(tag_prompt(&app).field, expected);
        }
    }

    #[test]
    fn a_ticked_checkbox_makes_tab_skip_the_description_which_keeps_its_text() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Tab); // description
        type_text(&mut app, "notes");
        press(&mut app, KeyCode::Tab); // checkbox
        press(&mut app, KeyCode::Char(' '));
        assert!(tag_prompt(&app).lightweight);

        press(&mut app, KeyCode::Tab); // name
        press(&mut app, KeyCode::Tab); // checkbox again — description skipped
        assert_eq!(tag_prompt(&app).field, PromptField::Lightweight);
        assert_eq!(tag_prompt(&app).description, "notes");

        press(&mut app, KeyCode::Char(' '));
        assert!(!tag_prompt(&app).lightweight, "space unticks it again");
    }

    #[test]
    fn space_is_text_in_the_fields_and_a_toggle_only_on_the_checkbox() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "a b");
        assert_eq!(tag_prompt(&app).input, "a b");
        assert!(!tag_prompt(&app).lightweight);

        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "x y");
        assert_eq!(tag_prompt(&app).description, "x y");
        assert!(!tag_prompt(&app).lightweight);

        // On the checkbox, typing and editing keys change nothing.
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "zq");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(tag_prompt(&app).input, "a b");
        assert_eq!(tag_prompt(&app).description, "x y");
    }

    #[test]
    fn pasting_into_the_checkbox_does_nothing() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        app.handle_paste("v1.0");
        assert!(tag_prompt(&app).input.is_empty());
        assert!(tag_prompt(&app).description.is_empty());
    }

    #[test]
    fn an_invalid_tag_name_is_refused_and_the_cursor_goes_back_to_it() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "v 1");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab); // on the checkbox, where Enter submits

        press(&mut app, KeyCode::Enter);

        let prompt = tag_prompt(&app);
        assert_eq!(prompt.error, Some("name contains invalid characters"));
        assert_eq!(prompt.field, PromptField::Subject);
        assert!(matches!(app.repos[0].state, RepoOpState::Idle));

        // An empty name is refused too, instead of silently closing.
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(tag_prompt(&app).error, Some("name is empty"));
    }

    fn select_all_repos(app: &mut App) {
        for index in 0..app.repos.len() {
            app.repo_list.cursor = index;
            app.toggle_queue();
        }
        app.repo_list.cursor = 0;
    }

    #[tokio::test]
    async fn an_annotated_tag_is_made_in_every_selected_repo_and_arms_a_push_follow_up() {
        let mut app = app_with_repos(3);
        select_all_repos(&mut app);

        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "v1.0");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "First release");
        // Enter in the description is a newline: submit from the checkbox.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);

        assert!(app.prompt.is_none());
        assert!(
            app.repos
                .iter()
                .all(|r| matches!(r.state, RepoOpState::Working))
        );
        let follow_up = app.follow_up.as_ref().expect("a follow-up is armed");
        assert_eq!(follow_up.mode, Mode::Push);
        assert_eq!(follow_up.pending.len(), 3);
        assert!(follow_up.reselect);
        assert_eq!(
            follow_up.action,
            LocalAction::CreateTag {
                name: "v1.0".into(),
                message: Some("First release".into())
            }
        );
    }

    #[tokio::test]
    async fn an_empty_description_uses_the_tag_name_as_its_message() {
        let mut app = app_with_repos(1);
        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "v1.0");
        press(&mut app, KeyCode::Enter);

        assert_eq!(
            app.follow_up.as_ref().map(|f| &f.action),
            Some(&LocalAction::CreateTag {
                name: "v1.0".into(),
                message: Some("v1.0".into())
            })
        );
    }

    #[tokio::test]
    async fn a_lightweight_tag_is_made_without_a_message_and_arms_no_follow_up() {
        let mut app = app_with_repos(2);
        select_all_repos(&mut app);

        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "scratch");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "ignored text");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);

        assert!(app.prompt.is_none());
        assert!(
            app.repos
                .iter()
                .all(|r| matches!(r.state, RepoOpState::Working)),
            "the tag is still made in every selected repo"
        );
        assert!(app.follow_up.is_none());
    }

    #[tokio::test]
    async fn without_a_selection_only_the_repo_under_the_cursor_is_tagged() {
        let mut app = app_with_repos(3);
        app.repo_list.cursor = 1;

        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "v1.0");
        press(&mut app, KeyCode::Enter);

        let working: Vec<usize> = (0..3)
            .filter(|&i| matches!(app.repos[i].state, RepoOpState::Working))
            .collect();
        assert_eq!(working, [1]);
        assert!(!app.follow_up.as_ref().unwrap().reselect);
    }

    #[tokio::test]
    async fn committing_arms_a_push_follow_up() {
        let mut app = app_with_repos(2);
        for repo in &mut app.repos {
            repo.snapshot.dirty = true;
        }
        select_all_repos(&mut app);

        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "message");
        press(&mut app, KeyCode::Enter);

        let follow_up = app.follow_up.as_ref().expect("a follow-up is armed");
        assert_eq!(follow_up.mode, Mode::Push);
        assert_eq!(follow_up.pending.len(), 2);
    }

    #[tokio::test]
    async fn a_new_branch_arms_a_push_follow_up() {
        let mut app = app_with_repos(2);
        select_all_repos(&mut app);

        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "feature/x");
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.follow_up.as_ref().map(|f| f.mode), Some(Mode::Push));
    }

    #[tokio::test]
    async fn switching_branches_in_several_repos_arms_a_pull_follow_up() {
        let mut app = app_with_repos(2);
        select_all_repos(&mut app);
        branch_panel(&mut app, &["  topic abc msg"]);

        press(&mut app, KeyCode::Char('c'));

        let follow_up = app.follow_up.as_ref().expect("a follow-up is armed");
        assert_eq!(follow_up.mode, Mode::Pull);
        assert_eq!(follow_up.action, LocalAction::Checkout("topic".into()));
    }

    #[tokio::test]
    async fn actions_without_a_next_step_leave_a_running_follow_up_alone() {
        let mut app = app_with_repos(2);
        select_all_repos(&mut app);
        press(&mut app, KeyCode::Char('T'));
        type_text(&mut app, "v1.0");
        press(&mut app, KeyCode::Enter);
        assert!(app.follow_up.is_some());

        app.spawn_local_ops(vec![PathBuf::from("repo-00")], &LocalAction::StashPop);

        assert!(app.follow_up.is_some(), "a stash pop is not a batch end");
    }

    // ── `/` filter ────────────────────────────────────────────────────────────

    fn app_named(names: &[&str]) -> App {
        let mut app = App::new(GitRunner::default(), Mode::Pull, false, 0);
        app.loading = false;
        app.repos = names.iter().map(|name| repo(name)).collect();
        app.sort();
        app
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            press(app, KeyCode::Char(ch));
        }
    }

    fn visible_names(app: &App) -> Vec<String> {
        app.repos[..app.visible_len()]
            .iter()
            .map(|r| r.snapshot.name.clone())
            .collect()
    }

    #[test]
    fn typing_after_slash_narrows_the_list_live() {
        let mut app = app_named(&["alpha", "alpine", "beta", "gamma"]);

        press(&mut app, KeyCode::Char('/'));
        assert!(app.filter_editing);
        type_text(&mut app, "alp");

        assert_eq!(visible_names(&app), ["alpha", "alpine"]);
        assert_eq!(app.repos.len(), 4, "hidden repos are kept, not dropped");

        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.filter, "a");
        assert_eq!(visible_names(&app), ["alpha", "alpine", "beta", "gamma"]);
    }

    #[test]
    fn the_filter_ignores_case() {
        let mut app = app_named(&["Alpha", "beta"]);
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "ALP");
        assert_eq!(visible_names(&app), ["Alpha"]);
    }

    #[test]
    fn while_typing_a_filter_hotkeys_are_just_text() {
        let mut app = app_named(&["alpha", "beta"]);
        press(&mut app, KeyCode::Char('/'));

        // `q` must not quit, `p` must not pull, `?` must not open help.
        let quit = app
            .handle_key(KeyCode::Char('q'), KeyModifiers::NONE)
            .unwrap();
        type_text(&mut app, "p?");

        assert!(!quit);
        assert_eq!(app.filter, "qp?");
        assert!(!app.show_help);
        assert!(matches!(app.repos[0].state, RepoOpState::Idle));
    }

    #[test]
    fn enter_keeps_the_filter_and_returns_to_normal_keys() {
        let mut app = app_named(&["alpha", "alpine", "beta"]);
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alp");
        press(&mut app, KeyCode::Enter);

        assert!(!app.filter_editing);
        assert_eq!(app.filter, "alp");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.repo_list.cursor, 1, "`j` navigates again");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(
            app.repo_list.cursor, 1,
            "and stops at the last *visible* row"
        );
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(
            app.repo_list.cursor, 1,
            "bottom is the last visible repo, not the last repo"
        );
    }

    #[test]
    fn esc_while_typing_clears_the_filter() {
        let mut app = app_named(&["alpha", "beta"]);
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alp");

        press(&mut app, KeyCode::Esc);

        assert!(!app.filter_editing);
        assert!(app.filter.is_empty());
        assert_eq!(visible_names(&app), ["alpha", "beta"]);
    }

    #[test]
    fn esc_leaves_the_filter_before_it_clears_a_result_marker() {
        let mut app = app_named(&["alpha", "beta"]);
        app.repos[0].state = RepoOpState::Success("ok".into());
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alp");
        press(&mut app, KeyCode::Enter);

        press(&mut app, KeyCode::Esc);
        assert!(app.filter.is_empty(), "first Esc drops the filter");
        assert!(matches!(app.repos[0].state, RepoOpState::Success(_)));

        press(&mut app, KeyCode::Esc);
        assert!(
            matches!(app.repos[0].state, RepoOpState::Idle),
            "second Esc clears the marker"
        );
    }

    #[test]
    fn the_cursor_stays_on_the_same_repo_when_it_survives_the_filter() {
        let mut app = app_named(&["alpha", "beta", "gamma"]);
        app.repo_list.cursor = 2; // gamma
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "am");

        assert_eq!(visible_names(&app), ["gamma"]);
        assert_eq!(app.current().unwrap().snapshot.name, "gamma");

        // Clearing the filter keeps following gamma.
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.current().unwrap().snapshot.name, "gamma");
        assert_eq!(app.repo_list.cursor, 2);
    }

    #[test]
    fn the_cursor_moves_to_the_first_match_when_its_repo_is_filtered_out() {
        let mut app = app_named(&["alpha", "alpine", "beta", "gamma"]);
        app.repo_list.cursor = 3; // gamma
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alp");

        assert_eq!(app.current().unwrap().snapshot.name, "alpha");
        assert_eq!(app.repo_list.cursor, 0);
    }

    #[test]
    fn a_filter_with_no_match_is_safe_to_navigate_and_act_in() {
        let mut app = app_named(&["alpha", "beta"]);
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "zzz");

        assert_eq!(app.visible_len(), 0);
        assert!(app.current().is_none());
        press(&mut app, KeyCode::Enter);
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('>'),
            KeyCode::Char(' '),
            KeyCode::Char('c'),
            KeyCode::Char('d'),
            KeyCode::Enter,
        ] {
            press(&mut app, code);
        }
        assert!(
            app.repos
                .iter()
                .all(|r| matches!(r.state, RepoOpState::Idle))
        );
        assert!(app.confirm_prompt.is_none());
    }

    /// The safety property of the filter: what is acted on is what is shown.
    #[test]
    fn hidden_repos_are_never_batch_targets() {
        let mut app = app_named(&["alpha", "beta", "gamma"]);
        // Select alpha and beta, then filter alpha away.
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "bet");
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.target_paths(), vec![PathBuf::from("beta")]);
        assert_eq!(app.queued_count(), 1);
        assert_eq!(
            app.hidden_selected_count(),
            1,
            "alpha is selected but hidden"
        );

        // The selection survives and comes back when the filter is cleared.
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.queued_count(), 2);
        assert_eq!(app.hidden_selected_count(), 0);
    }

    #[test]
    fn select_all_only_selects_what_is_visible() {
        let mut app = app_named(&["alpha", "beta", "gamma"]);
        for repo in &mut app.repos {
            repo.snapshot.branch.upstream = Some("origin/main".into());
            repo.snapshot.branch.behind = 1;
        }
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "a");
        press(&mut app, KeyCode::Enter);
        // `a` matches alpha, beta and gamma; narrow it for a real test.
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "l");
        press(&mut app, KeyCode::Enter);
        assert_eq!(visible_names(&app), ["alpha"]);

        press(&mut app, KeyCode::Char('a'));

        assert!(app.repos[0].is_queued());
        assert!(
            app.repos[1..].iter().all(|r| !r.is_queued()),
            "hidden repos stay unselected"
        );
    }

    #[test]
    fn the_filter_is_not_available_in_worktree_mode() {
        let mut app = app_named(&["alpha"]);
        app.worktree_mode = true;
        press(&mut app, KeyCode::Char('/'));
        assert!(!app.filter_editing);
        assert!(app.active_notice().is_some());
    }

    #[test]
    fn ctrl_chords_do_not_edit_the_filter() {
        let mut app = app_named(&["alpha"]);
        press(&mut app, KeyCode::Char('/'));
        app.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL)
            .unwrap();
        app.handle_key(KeyCode::Char('x'), KeyModifiers::ALT)
            .unwrap();
        assert!(app.filter.is_empty());
    }

    // ── Shift+↑/↓ range selection ─────────────────────────────────────────────

    fn shift(app: &mut App, code: KeyCode) {
        app.handle_key(code, KeyModifiers::SHIFT).unwrap();
    }

    fn selected(app: &App) -> Vec<&str> {
        app.repos
            .iter()
            .filter(|r| r.is_queued())
            .map(|r| r.snapshot.name.as_str())
            .collect()
    }

    #[test]
    fn shift_down_selects_a_growing_range_and_shift_up_shrinks_it() {
        let mut app = app_named(&["a", "b", "c", "d", "e"]);
        app.repo_list.cursor = 1;

        shift(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), ["b", "c"]);
        shift(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), ["b", "c", "d"]);
        shift(&mut app, KeyCode::Up);
        assert_eq!(selected(&app), ["b", "c"], "moving back deselects");
        shift(&mut app, KeyCode::Up);
        shift(&mut app, KeyCode::Up);
        assert_eq!(selected(&app), ["a", "b"], "the range can cross its anchor");
        assert_eq!(app.repo_list.cursor, 0);
    }

    #[test]
    fn a_range_keeps_rows_that_were_selected_before_it_started() {
        let mut app = app_named(&["a", "b", "c", "d", "e"]);
        app.repo_list.cursor = 3;
        press(&mut app, KeyCode::Char(' ')); // select d
        app.repo_list.cursor = 0;

        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), ["a", "b", "c", "d"]);
        shift(&mut app, KeyCode::Up);
        shift(&mut app, KeyCode::Up);
        shift(&mut app, KeyCode::Up);
        assert_eq!(
            selected(&app),
            ["a", "d"],
            "d was selected before the range"
        );
    }

    #[test]
    fn any_other_key_ends_the_range() {
        let mut app = app_named(&["a", "b", "c", "d", "e"]);
        shift(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), ["a", "b"]);

        press(&mut app, KeyCode::Char('j')); // ends the range, cursor on c
        shift(&mut app, KeyCode::Down); // a new range starts at c
        assert_eq!(selected(&app), ["a", "b", "c", "d"]);
        shift(&mut app, KeyCode::Up);
        shift(&mut app, KeyCode::Up);
        assert_eq!(
            selected(&app),
            ["a", "b", "c"],
            "the first range's rows stay selected"
        );
    }

    #[test]
    fn a_range_at_the_edge_does_not_panic_and_skips_busy_repos() {
        let mut app = app_named(&["a", "b", "c"]);
        app.repos[1].state = RepoOpState::Working;
        shift(&mut app, KeyCode::Up); // already at the top
        assert_eq!(selected(&app), ["a"]);
        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down); // past the bottom
        assert_eq!(selected(&app), ["a", "c"], "the working repo is skipped");
        assert!(matches!(app.repos[1].state, RepoOpState::Working));
    }

    #[test]
    fn a_range_only_selects_visible_repos() {
        let mut app = app_named(&["alpha", "alpine", "beta"]);
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alp");
        press(&mut app, KeyCode::Enter);

        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);

        assert_eq!(selected(&app), ["alpha", "alpine"]);
    }
}
