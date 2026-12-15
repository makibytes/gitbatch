use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tokio::{process::Command, sync::Semaphore, time::timeout};

use super::{BranchInfo, parse_branches};
use crate::{AppError, Result, mode::Mode};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(90);

/// How many git processes that talk to a remote (`fetch`, `pull`, `push`, …)
/// may run at once. Deliberately far below the local limit: dozens of
/// simultaneous SSH/HTTPS connections to one host trip server-side
/// throttling (`MaxStartups`, GitHub's per-IP limits), which surfaces as
/// bogus "connection reset" failures on repos that are perfectly fine.
const REMOTE_CONCURRENCY: usize = 8;

/// Options appended to the user's SSH command so a remote operation fails
/// fast instead of prompting on the terminal gitbatch's TUI owns, or
/// hanging on an unreachable host.
const SSH_BATCH_OPTIONS: &str = "-o BatchMode=yes -o ConnectTimeout=5 -o ConnectionAttempts=1";

/// Process-count limits shared by every clone of a [`GitRunner`], so a batch
/// of any size (startup fetch, `Enter` over 200 selected repos, the periodic
/// refresh) is bounded in this one place rather than by each caller.
#[derive(Debug)]
struct Limits {
    local: Semaphore,
    remote: Semaphore,
}

#[derive(Debug, Clone)]
pub struct GitRunner {
    timeout: Duration,
    trace_log: Option<PathBuf>,
    limits: Arc<Limits>,
    /// Resolved `GIT_SSH_COMMAND` per repository (see `ssh_command`).
    ssh_commands: Arc<Mutex<HashMap<PathBuf, Option<String>>>>,
}

#[derive(Debug, Clone)]
pub struct GitOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl GitOutput {
    pub fn combined(&self) -> String {
        let stdout = self.stdout.trim();
        let stderr = self.stderr.trim();
        match (stdout.is_empty(), stderr.is_empty()) {
            (false, false) => format!("{stdout}\n{stderr}"),
            (false, true) => stdout.to_string(),
            (true, false) => stderr.to_string(),
            (true, true) => String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// Identifies the stash entry created for one automatic operation.
///
/// The object ID is intentionally private: callers can only give the guard
/// back to `restore_auto_stash`, which prevents an automatic restore from
/// popping a stash entry that was already present (or was created later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoStashGuard {
    oid: String,
}

impl Default for GitRunner {
    fn default() -> Self {
        Self::with_trace(DEFAULT_TIMEOUT, None)
    }
}

impl GitRunner {
    pub fn with_trace(timeout: Duration, trace_log: Option<PathBuf>) -> Self {
        Self {
            timeout,
            trace_log,
            limits: Arc::new(Limits {
                local: Semaphore::new(super::worker_limit()),
                remote: Semaphore::new(REMOTE_CONCURRENCY),
            }),
            ssh_commands: Arc::default(),
        }
    }

    pub async fn run<I, S>(&self, dir: &Path, args: I) -> Result<GitOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_internal(dir, args, None, true).await
    }

    /// Like `run`, but disables git's optional-lock taking
    /// (`GIT_OPTIONAL_LOCKS=0`) for a call that only reads repository state.
    /// Plain `git status`/`log`/`branch` otherwise take (and refresh) the
    /// index lock, which contends with a user's editor and with gitbatch's
    /// own concurrent read-only workers running across dozens of repos at
    /// once. Never use this for a command that writes.
    pub(crate) async fn run_readonly<I, S>(&self, dir: &Path, args: I) -> Result<GitOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_internal(dir, args, None, false).await
    }

    async fn run_internal<I, S>(
        &self,
        dir: &Path,
        args: I,
        credentials: Option<&Credentials>,
        take_optional_locks: bool,
    ) -> Result<GitOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args_vec: Vec<_> = args
            .into_iter()
            .map(|item| item.as_ref().to_owned())
            .collect();
        let command_display = format!(
            "git {}",
            args_vec
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        );
        let remote = args_vec
            .first()
            .and_then(|arg| arg.to_str())
            .is_some_and(is_remote_subcommand);

        // Wait for a slot *before* the timeout starts: time spent queued
        // behind a large batch must not count against this command's budget.
        let pool = if remote {
            &self.limits.remote
        } else {
            &self.limits.local
        };
        let _slot = pool
            .acquire()
            .await
            .map_err(|_| AppError::Message("git worker pool closed".into()))?;

        let askpass = match credentials {
            Some(creds) => Some(AskPassScript::create(creds).map_err(|error| {
                AppError::Message(format!("failed to create askpass helper: {error}"))
            })?),
            None => None,
        };
        let mut command = Command::new("git");
        command
            .args(&args_vec)
            // The timeout below drops the pending `output()` future. Without
            // this, tokio leaves the child running, so a hung fetch or hook
            // would outlive the timeout (and keep holding its locks).
            .kill_on_drop(true)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
            .env("GIT_HTTP_LOW_SPEED_TIME", "10")
            .env("LANG", "C")
            .env("LC_ALL", "C")
            // stdin is already null: any git subcommand that would open an
            // editor (merge, rebase -i, commit --amend, …) must fail cleanly
            // instead of hanging or reading garbage from a closed stdin.
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true");
        if !take_optional_locks {
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }
        if remote && let Some(ssh) = self.ssh_command(dir).await {
            command.env("GIT_SSH_COMMAND", ssh);
        }
        if let Some(askpass) = askpass.as_ref() {
            command
                .env("GIT_ASKPASS", &askpass.path)
                .env("SSH_ASKPASS", &askpass.path)
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("DISPLAY", "gitbatch:0")
                .env("GITBATCH_USERNAME", &askpass.username)
                .env("GITBATCH_PASSWORD", &askpass.password);
        }

        let output = timeout(self.timeout, command.output())
            .await
            .map_err(|_| AppError::CommandTimeout {
                command: command_display.clone(),
                timeout: self.timeout,
            })??;

        let result = GitOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        };

        let combined = result.combined();
        self.trace_command(dir, &command_display, result.code, &combined);
        if output.status.success() {
            return Ok(result);
        }

        if looks_like_credential_prompt(&combined) {
            return Err(AppError::CredentialPromptDetected { output: combined });
        }

        Err(AppError::GitCommandFailed {
            command: command_display,
            code: result.code,
            output: combined,
        })
    }

    /// The `GIT_SSH_COMMAND` to use for a remote operation in `dir`, built
    /// on top of whatever SSH setup the user already has (see
    /// `resolve_ssh_command`). Resolved once per repository: `core.sshCommand`
    /// is per-repo config, and looking it up costs a process.
    async fn ssh_command(&self, dir: &Path) -> Option<String> {
        let cached = self
            .ssh_commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(dir)
            .cloned();
        if let Some(resolved) = cached {
            return resolved;
        }

        let env_command = std::env::var("GIT_SSH_COMMAND")
            .ok()
            .filter(|command| !command.trim().is_empty());
        let git_ssh_set = std::env::var_os("GIT_SSH").is_some();
        let configured = if env_command.is_none() && !git_ssh_set {
            self.config_value(dir, "core.sshCommand").await
        } else {
            None
        };
        let resolved = resolve_ssh_command(env_command, git_ssh_set, configured);

        self.ssh_commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(dir.to_path_buf(), resolved.clone());
        resolved
    }

    /// `git config --get <key>` in `dir`; `None` when unset or on any error.
    /// Bypasses `run_internal` on purpose: it is called from inside it.
    async fn config_value(&self, dir: &Path, key: &str) -> Option<String> {
        let output = timeout(
            Duration::from_secs(10),
            Command::new("git")
                .args(["config", "--get", key])
                .current_dir(dir)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (output.status.success() && !value.is_empty()).then_some(value)
    }

    /// Whether the current branch of `dir` tracks an upstream.
    async fn upstream_configured(&self, dir: &Path) -> bool {
        self.run_readonly(dir, ["rev-parse", "--abbrev-ref", "@{upstream}"])
            .await
            .is_ok()
    }

    /// Whether the current branch of the repository at `dir` tracks an
    /// upstream. Errors when `dir` is not a repository at all, so callers
    /// can tell "nothing to pull from" (skip) from "not a repo" (fail).
    pub async fn has_upstream(&self, dir: &Path) -> Result<bool> {
        self.run_readonly(dir, ["rev-parse", "--git-dir"]).await?;
        Ok(self.upstream_configured(dir).await)
    }

    pub async fn status_snapshot(&self, dir: &Path) -> Result<crate::git::RepositorySnapshot> {
        crate::git::RepositorySnapshot::load(self, dir).await
    }

    /// Run a remote action. With `auto_stash`, a dirty tree is stashed first
    /// and restored afterwards for the actions that refuse to run on one
    /// (pull, merge, rebase) — see [`Self::run_remote_action_auto_stash`].
    pub async fn run_remote_action(
        &self,
        dir: &Path,
        action: RemoteAction,
        credentials: Option<&Credentials>,
    ) -> Result<String> {
        match action {
            RemoteAction::Fetch => self.run_args(dir, &["fetch", "--prune"], credentials).await,
            RemoteAction::PullFfOnly => {
                self.run_args(
                    dir,
                    // Override `pull.rebase` explicitly: this operation is
                    // advertised as fast-forward-only and must not silently
                    // become a rebase because of a repository or global config.
                    //
                    // No `--progress`: output is captured, not shown live, and
                    // that flag forces git to write `\r`-separated progress
                    // frames into the (captured) stderr, which then end up in
                    // the one-line result message.
                    &["pull", "--ff-only", "--no-rebase", "--stat"],
                    credentials,
                )
                .await
            }
            RemoteAction::Merge => {
                self.run_args(dir, &["fetch", "--prune"], credentials)
                    .await?;
                // GIT_EDITOR=true already prevents a hang if an editor would
                // open, but --no-edit also skips generating the merge
                // commit message in the first place.
                self.run_args(dir, &["merge", "--no-edit", "@{upstream}"], credentials)
                    .await
            }
            RemoteAction::Rebase => {
                self.run_args(dir, &["pull", "--rebase", "--stat"], credentials)
                    .await
            }
            RemoteAction::Push { force } => {
                // A branch without an upstream can't plain-push; push with -u
                // so the remote branch is created and tracking is set.
                if self.upstream_configured(dir).await {
                    // `--follow-tags` sends the annotated tags that point at
                    // commits this push transports — and only those:
                    // lightweight tags are local by convention and never
                    // leave the machine.
                    if force {
                        // `--force-with-lease` alone compares against the
                        // locally cached remote-tracking ref, which
                        // gitbatch's own startup and periodic background
                        // fetches keep advancing — so a lease alone can miss
                        // a remote change that arrived between the fetch and
                        // this push. `--force-if-includes` additionally
                        // requires the remote's current tip to be an
                        // ancestor of what our tracking ref last saw,
                        // closing that gap.
                        self.run_args(
                            dir,
                            &[
                                "push",
                                "--follow-tags",
                                "--force-with-lease",
                                "--force-if-includes",
                            ],
                            credentials,
                        )
                        .await
                    } else {
                        self.run_args(dir, &["push", "--follow-tags"], credentials)
                            .await
                    }
                } else {
                    let remotes = self.run_simple(dir, ["remote"]).await.unwrap_or_default();
                    let remote = if remotes.lines().any(|line| line.trim() == "origin") {
                        "origin"
                    } else {
                        remotes
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("origin")
                    };
                    let mut args = vec!["push", "--follow-tags", "-u", remote, "HEAD"];
                    if force {
                        args.push("--force-with-lease");
                        args.push("--force-if-includes");
                    }
                    self.run_args(dir, &args, credentials).await
                }
            }
        }
    }

    async fn run_args(
        &self,
        dir: &Path,
        args: &[&str],
        credentials: Option<&Credentials>,
    ) -> Result<String> {
        let output = self.run_internal(dir, args, credentials, true).await?;
        Ok(output.combined())
    }

    /// [`Self::run_remote_action`], wrapped in an auto-stash when `auto_stash`
    /// is set and the action needs a clean tree.
    ///
    /// Uses `create_auto_stash`/`restore_auto_stash` rather than raw
    /// `stash push`/`stash pop`: a clean tree produces no guard, so it can
    /// never pop an unrelated, pre-existing stash entry — and a changed
    /// stash stack at restore time (the user stashed something else while
    /// the op was running) is reported instead of silently popping the wrong
    /// entry. A failed restore keeps the stash and says so in the result.
    pub async fn run_remote_action_auto_stash(
        &self,
        dir: &Path,
        action: RemoteAction,
        credentials: Option<&Credentials>,
        auto_stash: bool,
    ) -> Result<String> {
        let guard = if auto_stash && action.needs_clean_tree() && self.is_dirty(dir).await? {
            self.create_auto_stash(dir).await?
        } else {
            None
        };
        let Some(guard) = guard else {
            return self.run_remote_action(dir, action, credentials).await;
        };

        let result = self.run_remote_action(dir, action, credentials).await;
        let restored = self.restore_auto_stash(dir, guard).await;
        match (result, restored) {
            (Ok(message), Ok(_)) => Ok(format!("{message}\nauto-stash restored")),
            (Ok(message), Err(error)) => Ok(format!(
                "{message}\nauto-stash kept ({error}) — resolve manually"
            )),
            (Err(error), Ok(_)) => Err(error),
            (Err(error), Err(restore_error)) => Err(AppError::Message(format!(
                "{error}\n(auto-stash also kept: {restore_error})"
            ))),
        }
    }

    /// Whether the working tree has anything `stash push --include-untracked`
    /// would take (modified, staged or untracked files).
    async fn is_dirty(&self, dir: &Path) -> Result<bool> {
        let output = self
            .run_readonly(dir, ["status", "--porcelain", "--untracked-files=normal"])
            .await?;
        Ok(!output.stdout.is_empty())
    }

    pub async fn run_simple<const N: usize>(&self, dir: &Path, args: [&str; N]) -> Result<String> {
        let output = self.run(dir, args).await?;
        Ok(output.combined())
    }

    /// Local and remote-tracking branches, most recently committed first
    /// (locals before remotes).
    pub async fn branches(&self, dir: &Path) -> Result<Vec<BranchInfo>> {
        let format = format!("--format={}", super::branch::FORMAT);
        let output = self
            .run_readonly(
                dir,
                [
                    "for-each-ref",
                    "--sort=-committerdate",
                    format.as_str(),
                    "refs/heads",
                    "refs/remotes",
                ],
            )
            .await?;
        // `stdout`, not `combined()`: that trims, which would eat the blank
        // `%(HEAD)` column of the first row.
        Ok(parse_branches(&output.stdout))
    }

    pub async fn commit_log(&self, dir: &Path) -> Result<String> {
        let output = self
            .run_readonly(
                dir,
                [
                    "log",
                    "--decorate",
                    "--graph",
                    "--oneline",
                    "--max-count",
                    "200",
                ],
            )
            .await?;
        Ok(output.combined())
    }

    pub async fn status_text(&self, dir: &Path) -> Result<String> {
        let output = self
            .run_readonly(dir, ["status", "--short", "--branch"])
            .await?;
        Ok(output.combined())
    }

    pub async fn create_branch(&self, dir: &Path, name: &str) -> Result<String> {
        self.run_simple(dir, ["checkout", "-b", name]).await
    }

    /// Tag HEAD: annotated (`-a`, with `message`) or, without one,
    /// lightweight. Annotated tags are the ones `push --follow-tags` shares.
    pub async fn create_tag(
        &self,
        dir: &Path,
        name: &str,
        message: Option<&str>,
    ) -> Result<String> {
        match message {
            Some(message) => {
                self.run_simple(dir, ["tag", "-a", name, "-m", message])
                    .await
            }
            None => self.run_simple(dir, ["tag", name]).await,
        }
    }

    pub async fn checkout_reference(&self, dir: &Path, name: &str) -> Result<String> {
        self.run_simple(dir, ["checkout", name]).await
    }

    pub async fn checkout_remote_branch(&self, dir: &Path, name: &str) -> Result<String> {
        let Some((_, local_branch)) = name.split_once('/') else {
            return Err(AppError::Message(format!(
                "remote branch must be in remote/branch form: {name}"
            )));
        };

        // Do not shorten nested refs (`origin/feature/foo` -> `foo`): that
        // could select an unrelated local branch. If the intended local
        // branch already exists, check it out by its complete ref name;
        // otherwise let Git create the matching tracking branch.
        if self
            .run(
                dir,
                [
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{local_branch}"),
                ],
            )
            .await
            .is_ok()
        {
            self.checkout_reference(dir, local_branch).await
        } else {
            self.run_simple(dir, ["checkout", "--track", name]).await
        }
    }

    pub async fn delete_local_branch(&self, dir: &Path, name: &str) -> Result<String> {
        self.run_simple(dir, ["branch", "-d", name]).await
    }

    pub async fn force_delete_local_branch(&self, dir: &Path, name: &str) -> Result<String> {
        self.run_simple(dir, ["branch", "-D", name]).await
    }

    pub async fn delete_remote_branch(&self, dir: &Path, name: &str) -> Result<String> {
        let mut parts = name.splitn(2, '/');
        let remote = parts.next().unwrap_or("origin");
        let branch = parts.next().unwrap_or(name);
        self.run_simple(dir, ["push", remote, "--delete", branch])
            .await
    }

    pub async fn commit_all(&self, dir: &Path, message: &str) -> Result<String> {
        self.run(dir, ["add", "-A"]).await?;
        self.run_simple(dir, ["commit", "-m", message]).await
    }

    pub async fn stash_push(
        &self,
        dir: &Path,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<String> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("--include-untracked");
        }
        if let Some(message) = message.filter(|message| !message.trim().is_empty()) {
            args.extend(["-m", message]);
        }
        self.run_args(dir, &args, None).await
    }

    /// Stash a tree for an automatic operation, returning a guard only when
    /// this invocation actually created a new top-of-stack stash entry.
    ///
    /// `git stash push` succeeds even if there is nothing to save. Comparing
    /// `refs/stash` before and after avoids later popping a user's existing
    /// stash in that no-op case.
    pub async fn create_auto_stash(&self, dir: &Path) -> Result<Option<AutoStashGuard>> {
        let before = self.stash_oid(dir).await?;
        self.stash_push(dir, Some("gitbatch auto-stash"), true)
            .await?;
        let after = self.stash_oid(dir).await?;

        Ok((after != before)
            .then_some(after)
            .flatten()
            .map(|oid| AutoStashGuard { oid }))
    }

    /// Restore precisely the entry produced by `create_auto_stash`.
    ///
    /// A changed top-of-stack means a user or another process intervened. In
    /// that case leave every stash untouched and return an error rather than
    /// risking restoration of the wrong entry.
    pub async fn restore_auto_stash(&self, dir: &Path, guard: AutoStashGuard) -> Result<String> {
        if self.stash_oid(dir).await?.as_deref() != Some(&guard.oid) {
            return Err(AppError::AutoStashNotRestored {
                reason: "the stash stack changed since the auto-stash was created".into(),
            });
        }
        self.stash_pop(dir).await
    }

    pub async fn stash_pop(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["stash", "pop"]).await
    }

    pub async fn stash_drop(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["stash", "drop"]).await
    }

    async fn stash_oid(&self, dir: &Path) -> Result<Option<String>> {
        match self
            .run(dir, ["rev-parse", "-q", "--verify", "refs/stash"])
            .await
        {
            Ok(output) => Ok(Some(output.stdout)),
            Err(AppError::GitCommandFailed { code: Some(1), .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn worktree_list(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["worktree", "list", "--porcelain"])
            .await
    }

    /// Add a linked worktree at `path` on `branch`: the existing local
    /// branch of that name if there is one, a new branch (from HEAD) if not.
    pub async fn worktree_add(&self, dir: &Path, path: &Path, branch: &str) -> Result<String> {
        let path_string = path_to_string(path);
        let exists = self
            .run_readonly(
                dir,
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .await
            .is_ok();
        if exists {
            self.run_simple(dir, ["worktree", "add", &path_string, branch])
                .await
        } else {
            self.run_simple(dir, ["worktree", "add", "-b", branch, &path_string])
                .await
        }
    }

    pub async fn worktree_remove(&self, dir: &Path, path: &Path) -> Result<String> {
        let path_string = path_to_string(path);
        self.run_simple(dir, ["worktree", "remove", &path_string])
            .await
    }

    pub async fn worktree_lock(&self, dir: &Path, path: &Path) -> Result<String> {
        let path_string = path_to_string(path);
        self.run_simple(dir, ["worktree", "lock", &path_string])
            .await
    }

    pub async fn worktree_unlock(&self, dir: &Path, path: &Path) -> Result<String> {
        let path_string = path_to_string(path);
        self.run_simple(dir, ["worktree", "unlock", &path_string])
            .await
    }

    pub async fn worktree_prune(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["worktree", "prune"]).await
    }

    /// Reset branch to upstream (safe: --mixed, doesn't discard changes)
    pub async fn reset_to_upstream(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["reset", "--mixed", "@{upstream}"])
            .await
    }

    /// Hard reset to upstream (discards all local changes and commits)
    pub async fn hard_reset_to_upstream(&self, dir: &Path) -> Result<String> {
        self.run_simple(dir, ["reset", "--hard", "@{upstream}"])
            .await
    }

    /// Set upstream branch for tracking
    pub async fn set_upstream(&self, dir: &Path, remote: &str, branch: &str) -> Result<String> {
        let tracking_ref = format!("{remote}/{branch}");
        self.run_simple(dir, ["branch", "-u", &tracking_ref]).await
    }

    /// Returns true when a fast-forward-only pull against `upstream` can run
    /// without conflicting with the current worktree.
    ///
    /// `HEAD` must be an ancestor of `upstream` — that's exactly the
    /// condition under which `git pull --ff-only` succeeds; a clean 3-way
    /// merge is still not a fast-forward and must not be auto-queued here.
    /// On a clean tree that ancestry check alone is sufficient. On a dirty
    /// tree, `--ff-only` still succeeds unless an incoming path collides
    /// with a path Git considers locally changed (modified, staged, or
    /// untracked) — Git refuses to overwrite any of those, fast-forward or
    /// not. Errors are treated as unsafe.
    pub async fn fast_forward_safe(&self, dir: &Path, upstream: &str, clean: bool) -> bool {
        if upstream.is_empty() {
            return false;
        }
        // Whether HEAD is an ancestor of upstream, i.e. no divergence.
        let is_ancestor = self.run_readonly(dir, ["merge-base", "--is-ancestor", "HEAD", upstream]);
        if clean {
            return is_ancestor.await.is_ok();
        }

        // Dirty tree: a fast-forward still fails if an incoming path
        // overlaps a locally modified, staged, or untracked path. Rather than
        // re-deriving that from four path lists, ask git's own two-tree
        // merge: `read-tree -m -u -n HEAD <upstream>` applies exactly the
        // checks the real fast-forward will (including "untracked file would
        // be overwritten") and, with `-n`, changes neither index nor files.
        let would_apply = self.run_readonly(dir, ["read-tree", "-m", "-u", "-n", "HEAD", upstream]);
        let (is_ancestor, would_apply) = tokio::join!(is_ancestor, would_apply);
        is_ancestor.is_ok() && would_apply.is_ok()
    }

    fn trace_command(&self, dir: &Path, command: &str, code: Option<i32>, output: &str) {
        let Some(path) = &self.trace_log else {
            return;
        };
        let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
            return;
        };
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or_default();
        let _ = writeln!(
            file,
            "[{timestamp}] cwd={} code={code:?} cmd={command} output={}",
            dir.display(),
            output.replace('\n', " | ")
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteAction {
    Fetch,
    /// Pull with fast-forward only (fails if branches diverge)
    PullFfOnly,
    Merge,
    /// Pull with rebase
    Rebase,
    Push {
        force: bool,
    },
}

impl RemoteAction {
    pub fn from_mode(mode: Mode) -> Self {
        match mode {
            Mode::Fetch => Self::Fetch,
            Mode::Pull => Self::PullFfOnly,
            Mode::Merge => Self::Merge,
            Mode::Rebase => Self::Rebase,
            Mode::Push => Self::Push { force: false },
        }
    }

    pub fn is_push(self) -> bool {
        matches!(self, Self::Push { .. })
    }

    /// Whether git refuses to run this action on a dirty working tree (and
    /// auto-stash therefore applies).
    pub fn needs_clean_tree(self) -> bool {
        matches!(self, Self::PullFfOnly | Self::Merge | Self::Rebase)
    }
}

struct AskPassScript {
    path: PathBuf,
    username: String,
    password: String,
}

impl AskPassScript {
    fn create(credentials: &Credentials) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "gitbatch-askpass-{}-{}.sh",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default()
        ));
        fs::write(
            &path,
            "#!/bin/sh\ncase \"$1\" in\n  *sername*|*USERNAME*) printf '%s' \"$GITBATCH_USERNAME\" ;;\n  *) printf '%s' \"$GITBATCH_PASSWORD\" ;;\nesac\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            path,
            username: credentials.username.clone(),
            password: credentials.password.clone(),
        })
    }
}

impl Drop for AskPassScript {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Subcommands that open a network connection and so draw from the (much
/// smaller) remote concurrency pool.
fn is_remote_subcommand(subcommand: &str) -> bool {
    matches!(
        subcommand,
        "fetch" | "pull" | "push" | "clone" | "ls-remote"
    )
}

/// Append [`SSH_BATCH_OPTIONS`] to `command`, but only when it really is
/// `ssh`: a wrapper script or another client (plink, …) may not understand
/// `-o`, and breaking the user's own SSH setup is worse than leaving a
/// prompt-capable command alone.
fn with_batch_options(command: &str) -> String {
    let program = command
        .split_whitespace()
        .next()
        .map(|word| word.trim_matches(['"', '\'']))
        .and_then(|word| Path::new(word).file_name())
        .map(|name| name.to_string_lossy().to_lowercase());
    match program.as_deref() {
        Some("ssh" | "ssh.exe") => format!("{command} {SSH_BATCH_OPTIONS}"),
        _ => command.to_string(),
    }
}

/// Decide what to export as `GIT_SSH_COMMAND` for a remote operation.
///
/// Exporting a fixed command unconditionally would override — git gives the
/// environment variable precedence — the user's own `GIT_SSH_COMMAND`,
/// `GIT_SSH` and per-repo `core.sshCommand`, breaking deploy-key and
/// multi-account setups. So build on what exists instead:
///
/// 1. the user's `GIT_SSH_COMMAND`, 2. their `GIT_SSH` (left alone: it is a
///    bare program path, so options can't be appended), 3. `core.sshCommand`,
///    4. plain `ssh`.
fn resolve_ssh_command(
    env_command: Option<String>,
    git_ssh_set: bool,
    configured: Option<String>,
) -> Option<String> {
    if let Some(command) = env_command {
        return Some(with_batch_options(&command));
    }
    if git_ssh_set {
        return None;
    }
    Some(match configured {
        Some(command) => with_batch_options(&command),
        None => format!("ssh {SSH_BATCH_OPTIONS}"),
    })
}

/// Whether git/ssh output is an interactive credential prompt we could not
/// answer (stdin is closed), as opposed to an ordinary failure.
fn looks_like_credential_prompt(output: &str) -> bool {
    output.contains("Password:")
        || output.contains("2FA Token")
        || output.lines().any(is_credential_prompt_line)
}

fn is_credential_prompt_line(line: &str) -> bool {
    // ssh: `user@host's password:` — something must precede the apostrophe.
    let ssh_password = ["'s password:", "\u{2019}s password:"]
        .iter()
        .any(|needle| line.find(needle).is_some_and(|at| at > 0));
    // git: `Username for 'https://host':`, `Password for 'https://u@host':`
    // ssh: `Enter passphrase for key '/path/to/key':` — a non-empty quoted
    // target, then the closing `':`.
    let quoted_target = [
        "Username for '",
        "Password for '",
        "Enter passphrase for key '",
    ]
    .iter()
    .any(|lead| {
        line.find(lead).is_some_and(|at| {
            line[at + lead.len()..]
                .find("':")
                .is_some_and(|end| end > 0)
        })
    });
    // PKCS#11/smartcard: `Enter PIN for <token> key <name>:`.
    let pin = line.find("Enter PIN for").is_some_and(|at| {
        let rest = &line[at + "Enter PIN for".len()..];
        rest.find("key")
            .is_some_and(|key| rest[key + 3..].rfind(':').is_some_and(|colon| colon > 0))
    });
    ssh_password || quoted_target || pin
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn create_branch_creates_new_local_branch() {
        let repo = init_repo();
        let runner = GitRunner::default();

        runner
            .create_branch(repo.path(), "feature/test")
            .await
            .unwrap();
        let branches = runner.branches(repo.path()).await.unwrap();

        assert!(
            branches
                .iter()
                .any(|b| b.name == "feature/test" && !b.is_remote)
        );
    }

    #[tokio::test]
    async fn branches_lists_locals_first_with_tracking_and_marks_the_current_one() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        git(&clone, ["branch", "side"]);
        git(&clone, ["push", "origin", "side"]);

        let branches = runner.branches(&clone).await.unwrap();

        let current: Vec<_> = branches.iter().filter(|b| b.is_current).collect();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].upstream.as_deref(), Some("origin/main"));
        let first_remote = branches.iter().position(|b| b.is_remote).unwrap();
        assert!(
            branches[..first_remote].iter().all(|b| !b.is_remote),
            "locals first"
        );
        assert!(branches[first_remote..].iter().all(|b| b.is_remote));
        assert!(
            !branches.iter().any(|b| b.name.ends_with("/HEAD")),
            "symbolic refs are dropped: {branches:?}"
        );
        assert!(
            branches
                .iter()
                .all(|b| b.subject == "initial" && !b.date.is_empty()),
            "{branches:?}"
        );
    }

    #[tokio::test]
    async fn branches_of_a_repository_without_commits_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), ["init", "-q", "-b", "main"]);

        assert!(
            GitRunner::default()
                .branches(dir.path())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn stash_commands_round_trip() {
        let repo = init_repo();
        let runner = GitRunner::default();
        fs::write(repo.path().join("tracked.txt"), "changed\n").unwrap();

        runner
            .stash_push(repo.path(), Some("savepoint"), false)
            .await
            .unwrap();
        let after_stash = runner.status_text(repo.path()).await.unwrap();
        assert!(!after_stash.contains("tracked.txt"));

        runner.stash_pop(repo.path()).await.unwrap();
        let after_pop = runner.status_text(repo.path()).await.unwrap();
        assert!(after_pop.contains("tracked.txt"));
    }

    #[tokio::test]
    async fn stash_include_untracked_round_trip() {
        let repo = init_repo();
        let runner = GitRunner::default();
        fs::write(repo.path().join("new.txt"), "new\n").unwrap();

        runner
            .stash_push(repo.path(), Some("savepoint"), true)
            .await
            .unwrap();
        let after_stash = runner.status_text(repo.path()).await.unwrap();
        assert!(!after_stash.contains("new.txt"));

        runner.stash_pop(repo.path()).await.unwrap();
        let after_pop = runner.status_text(repo.path()).await.unwrap();
        assert!(after_pop.contains("new.txt"));
    }

    #[tokio::test]
    async fn auto_stash_returns_no_guard_without_new_changes() {
        let repo = init_repo();
        let runner = GitRunner::default();
        fs::write(repo.path().join("tracked.txt"), "saved first\n").unwrap();
        runner
            .stash_push(repo.path(), Some("user savepoint"), false)
            .await
            .unwrap();
        let existing = runner.stash_oid(repo.path()).await.unwrap();

        let guard = runner.create_auto_stash(repo.path()).await.unwrap();

        assert_eq!(guard, None, "a clean tree must not produce an auto-stash");
        assert_eq!(runner.stash_oid(repo.path()).await.unwrap(), existing);
        assert!(
            !runner
                .status_text(repo.path())
                .await
                .unwrap()
                .contains("tracked.txt"),
            "a clean tree must have nothing left to report besides the branch header"
        );
    }

    #[tokio::test]
    async fn auto_stash_guard_restores_its_own_dirty_tree() {
        let repo = init_repo();
        let runner = GitRunner::default();
        fs::write(repo.path().join("tracked.txt"), "stash and restore\n").unwrap();

        let guard = runner
            .create_auto_stash(repo.path())
            .await
            .unwrap()
            .expect("dirty tree must create an auto-stash");
        assert!(
            !runner
                .status_text(repo.path())
                .await
                .unwrap()
                .contains("tracked.txt")
        );

        runner.restore_auto_stash(repo.path(), guard).await.unwrap();
        assert!(
            runner
                .status_text(repo.path())
                .await
                .unwrap()
                .contains("tracked.txt")
        );
    }

    #[tokio::test]
    async fn auto_stash_restore_refuses_when_stack_changed_underneath() {
        let repo = init_repo();
        let runner = GitRunner::default();
        fs::write(repo.path().join("tracked.txt"), "auto-stashed change\n").unwrap();

        let guard = runner
            .create_auto_stash(repo.path())
            .await
            .unwrap()
            .expect("dirty tree must create an auto-stash");

        // Something else pushes a new stash entry on top before the restore
        // runs (e.g. the user manually stashed while the op was in flight).
        fs::write(repo.path().join("other.txt"), "unrelated\n").unwrap();
        runner
            .stash_push(repo.path(), Some("someone else's stash"), true)
            .await
            .unwrap();

        let result = runner.restore_auto_stash(repo.path(), guard).await;

        assert!(
            result.is_err(),
            "a changed stash stack must not be popped automatically"
        );
        let listing = runner
            .run_simple(repo.path(), ["stash", "list"])
            .await
            .unwrap();
        assert!(
            listing.contains("someone else's stash"),
            "the intervening stash must remain untouched: {listing}"
        );
    }

    /// Whether `git worktree list --porcelain` lists a worktree directory called
    /// `name`. Compared by directory name: git prints `C:/Users/…` with forward
    /// slashes on Windows, which never matches a native `C:\Users\…` string.
    fn lists_worktree(listing: &str, name: &str) -> bool {
        listing
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|path| Path::new(path).file_name().is_some_and(|n| n == name))
    }

    #[tokio::test]
    async fn worktree_add_and_remove_round_trip() {
        let repo = init_repo();
        let runner = GitRunner::default();
        let worktree_path = repo.path().parent().unwrap().join("repo.feature-test");

        runner
            .worktree_add(repo.path(), &worktree_path, "feature/test")
            .await
            .unwrap();
        let listing = runner.worktree_list(repo.path()).await.unwrap();
        assert!(lists_worktree(&listing, "repo.feature-test"), "{listing}");
        assert!(listing.contains("refs/heads/feature/test"), "{listing}");

        runner
            .worktree_remove(repo.path(), &worktree_path)
            .await
            .unwrap();
        let listing = runner.worktree_list(repo.path()).await.unwrap();
        assert!(!lists_worktree(&listing, "repo.feature-test"), "{listing}");
    }

    #[tokio::test]
    async fn worktree_add_reuses_an_existing_branch_instead_of_failing() {
        let repo = init_repo();
        let runner = GitRunner::default();
        runner.run(repo.path(), ["branch", "topic"]).await.unwrap();
        let tip = runner
            .run_simple(repo.path(), ["rev-parse", "topic"])
            .await
            .unwrap();
        let worktree_path = repo.path().parent().unwrap().join("repo.topic-reuse");

        runner
            .worktree_add(repo.path(), &worktree_path, "topic")
            .await
            .unwrap();

        let head = runner
            .run_simple(&worktree_path, ["rev-parse", "HEAD"])
            .await
            .unwrap();
        assert_eq!(head.trim(), tip.trim(), "checked out the existing branch");
        let branch = runner
            .run_simple(&worktree_path, ["branch", "--show-current"])
            .await
            .unwrap();
        assert_eq!(branch.trim(), "topic");
        runner
            .worktree_remove(repo.path(), &worktree_path)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn worktree_add_on_a_branch_checked_out_elsewhere_reports_git_error() {
        let repo = init_repo();
        let runner = GitRunner::default();
        let current = runner
            .run_simple(repo.path(), ["branch", "--show-current"])
            .await
            .unwrap();
        let worktree_path = repo.path().parent().unwrap().join("repo.same-branch");

        let error = runner
            .worktree_add(repo.path(), &worktree_path, current.trim())
            .await
            .unwrap_err()
            .summary();

        assert!(error.contains("already"), "{error}");
        assert!(!worktree_path.exists());
    }

    #[test]
    fn credential_prompts_are_recognised() {
        for prompt in [
            "Password: ",
            "Username for 'https://github.com': ",
            "Password for 'https://user@example.com': ",
            "user@host's password: ",
            "user@host\u{2019}s password: ",
            "Enter passphrase for key '/home/u/.ssh/id_ed25519': ",
            "Enter PIN for 'smartcard' key /usr/lib/opensc-pkcs11.so:",
            "Verification code (2FA Token): ",
            "fatal: could not read Username\nUsername for 'https://host': ",
        ] {
            assert!(looks_like_credential_prompt(prompt), "{prompt:?}");
        }
    }

    #[test]
    fn ordinary_failures_are_not_credential_prompts() {
        for output in [
            "",
            "fatal: unable to access 'https://x/': Could not resolve host: x",
            "git@github.com: Permission denied (publickey).",
            "remote: Invalid username or password.\nfatal: Authentication failed for 'https://x/'",
            "error: Your local changes would be overwritten by merge.",
            "Username for '': ",
            "'s password:",
        ] {
            assert!(!looks_like_credential_prompt(output), "{output:?}");
        }
    }

    /// A repo cloned from a local bare origin, with `main` pushed and tracking.
    fn init_repo_with_origin() -> (TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        fs::create_dir(&origin).unwrap();
        git(&origin, ["init", "--bare", "-b", "main"]);
        let clone = root.path().join("clone");
        git(root.path(), ["clone", "origin.git", "clone"]);
        git(&clone, ["config", "user.name", "gitbatch"]);
        git(&clone, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(clone.join("tracked.txt"), "hello\n").unwrap();
        git(&clone, ["add", "."]);
        git(&clone, ["commit", "-m", "initial"]);
        git(&clone, ["branch", "-M", "main"]);
        git(&clone, ["push", "-u", "origin", "main"]);
        (root, clone)
    }

    #[tokio::test]
    async fn delete_remote_branch_accepts_remote_slash_name() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        git(&clone, ["branch", "zap"]);
        git(&clone, ["push", "origin", "zap"]);

        runner
            .delete_remote_branch(&clone, "origin/zap")
            .await
            .unwrap();
        git(&clone, ["fetch", "--prune"]);
        let branches = runner.branches(&clone).await.unwrap();
        assert!(!branches.iter().any(|b| b.name == "remotes/origin/zap"));
    }

    #[tokio::test]
    async fn push_without_upstream_creates_remote_branch_with_tracking() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        git(&clone, ["checkout", "-b", "feature"]);

        runner
            .run_remote_action(&clone, RemoteAction::Push { force: false }, None)
            .await
            .unwrap();

        let upstream = runner
            .run_simple(&clone, ["rev-parse", "--abbrev-ref", "@{upstream}"])
            .await
            .unwrap();
        assert!(upstream.contains("origin/feature"), "{upstream}");
        let branches = runner.branches(&clone).await.unwrap();
        assert!(branches.iter().any(|b| b.name == "remotes/origin/feature"));
        let local = branches.iter().find(|b| b.name == "feature").unwrap();
        assert_eq!(local.upstream.as_deref(), Some("origin/feature"));
    }

    #[tokio::test]
    async fn create_tag_makes_an_annotated_tag_with_a_message_or_a_lightweight_one() {
        let repo = init_repo();
        let runner = GitRunner::default();

        runner
            .create_tag(repo.path(), "v1.0", Some("first release"))
            .await
            .unwrap();
        runner
            .create_tag(repo.path(), "scratch", None)
            .await
            .unwrap();

        // An annotated tag is its own object; a lightweight one is just a
        // name for the commit.
        assert_eq!(git_output(repo.path(), ["cat-file", "-t", "v1.0"]), "tag");
        assert_eq!(
            git_output(repo.path(), ["cat-file", "-t", "scratch"]),
            "commit"
        );
        assert_eq!(
            git_output(repo.path(), ["tag", "-n1", "--list", "v1.0"]),
            "v1.0            first release"
        );
    }

    #[tokio::test]
    async fn tagging_an_existing_name_fails() {
        let repo = init_repo();
        let runner = GitRunner::default();
        runner
            .create_tag(repo.path(), "v1.0", Some("one"))
            .await
            .unwrap();

        assert!(
            runner
                .create_tag(repo.path(), "v1.0", Some("two"))
                .await
                .is_err()
        );
    }

    /// Push shares annotated tags (even when the branch itself is already up
    /// to date) and never a lightweight one.
    #[tokio::test]
    async fn push_sends_annotated_tags_but_not_lightweight_ones() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        runner
            .create_tag(&clone, "v1.0", Some("release"))
            .await
            .unwrap();
        runner.create_tag(&clone, "scratch", None).await.unwrap();

        runner
            .run_remote_action(&clone, RemoteAction::Push { force: false }, None)
            .await
            .unwrap();

        let remote_tags = git_output(&clone, ["ls-remote", "--tags", "origin"]);
        assert!(remote_tags.contains("refs/tags/v1.0"), "{remote_tags}");
        assert!(!remote_tags.contains("scratch"), "{remote_tags}");
    }

    #[tokio::test]
    async fn push_without_upstream_and_force_push_also_follow_tags() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();

        // No upstream: the `-u origin HEAD` form.
        git(&clone, ["checkout", "-b", "feature"]);
        runner
            .create_tag(&clone, "v2.0", Some("feature release"))
            .await
            .unwrap();
        runner
            .run_remote_action(&clone, RemoteAction::Push { force: false }, None)
            .await
            .unwrap();

        // Upstream set: the force-with-lease form.
        runner
            .create_tag(&clone, "v2.1", Some("next"))
            .await
            .unwrap();
        runner
            .run_remote_action(&clone, RemoteAction::Push { force: true }, None)
            .await
            .unwrap();

        let remote_tags = git_output(&clone, ["ls-remote", "--tags", "origin"]);
        assert!(remote_tags.contains("refs/tags/v2.0"), "{remote_tags}");
        assert!(remote_tags.contains("refs/tags/v2.1"), "{remote_tags}");
    }

    /// `git pull --progress` forces `\r`-separated progress frames into the
    /// captured stderr even when it isn't a terminal; those leaked into the
    /// one-line result message shown in the repo table.
    #[tokio::test]
    async fn pull_message_is_free_of_progress_frames() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("remote.txt"), "remote update\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "remote update"]);
        git(&other, ["push", "origin", "main"]);

        let message = runner
            .run_remote_action(&clone, RemoteAction::PullFfOnly, None)
            .await
            .unwrap();

        assert!(message.contains("remote.txt"), "{message}");
        assert!(
            !message.contains('\r'),
            "progress frames leaked into the message: {message:?}"
        );
    }

    #[tokio::test]
    async fn checkout_remote_branch_preserves_nested_name_despite_short_name_collision() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();

        git(&clone, ["checkout", "-b", "feature/foo"]);
        git(&clone, ["push", "-u", "origin", "feature/foo"]);
        git(&clone, ["checkout", "main"]);
        git(&clone, ["branch", "foo"]);

        runner
            .checkout_remote_branch(&clone, "origin/feature/foo")
            .await
            .unwrap();

        assert_eq!(
            runner
                .run_simple(&clone, ["branch", "--show-current"])
                .await
                .unwrap(),
            "feature/foo"
        );
        assert_eq!(
            runner
                .run_simple(&clone, ["rev-parse", "--abbrev-ref", "@{upstream}"])
                .await
                .unwrap(),
            "origin/feature/foo"
        );
    }

    #[tokio::test]
    async fn force_push_refuses_when_tracking_ref_is_stale() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("remote.txt"), "remote update\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "remote update"]);
        git(&other, ["push", "origin", "main"]);
        let remote_head = git_output(&other, ["rev-parse", "HEAD"]);

        let result = runner
            .run_remote_action(&clone, RemoteAction::Push { force: true }, None)
            .await;

        assert!(result.is_err(), "a stale lease must reject the force push");
        assert_eq!(
            git_output(&other, ["rev-parse", "origin/main"]),
            remote_head,
            "the newer remote commit must not be overwritten"
        );
    }

    /// A plain `--force-with-lease` compares against the locally cached
    /// remote-tracking ref — which gitbatch's own background fetch keeps
    /// refreshing. This reproduces exactly that: `clone` fetches (as
    /// gitbatch's periodic refresh would) an `other` commit it never merges,
    /// then diverges locally. A lease alone would now see a tracking ref
    /// that matches the remote and let the force push through, silently
    /// discarding `other`'s commit. `--force-if-includes` must catch it.
    #[tokio::test]
    async fn force_push_refuses_when_own_background_fetch_masks_unmerged_remote_commit() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("remote.txt"), "remote update\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "remote update"]);
        git(&other, ["push", "origin", "main"]);
        let remote_head = git_output(&other, ["rev-parse", "HEAD"]);

        // The background fetch: refreshes `clone`'s origin/main tracking ref
        // to `remote_head` without merging it into `clone`'s local main.
        git(&clone, ["fetch", "origin"]);
        assert_eq!(
            git_output(&clone, ["rev-parse", "origin/main"]),
            remote_head
        );

        // `clone` now rewrites its own local history, unaware of the fetch.
        fs::write(clone.join("tracked.txt"), "local rewrite\n").unwrap();
        git(
            &clone,
            ["commit", "-am", "local rewrite unaware of remote_head"],
        );

        let result = runner
            .run_remote_action(&clone, RemoteAction::Push { force: true }, None)
            .await;

        assert!(
            result.is_err(),
            "force-if-includes must reject a force push that would discard \
             a remote commit our local branch never incorporated, even \
             though our tracking ref was refreshed by a prior fetch"
        );
        assert_eq!(
            git_output(&other, ["rev-parse", "origin/main"]),
            remote_head,
            "the un-integrated remote commit must not be overwritten"
        );
    }

    #[tokio::test]
    async fn fast_forward_safe_accepts_clean_behind_branch_and_rejects_divergence() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("remote.txt"), "remote update\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "remote update"]);
        git(&other, ["push", "origin", "main"]);
        git(&clone, ["fetch", "origin"]);

        assert!(runner.fast_forward_safe(&clone, "origin/main", true).await);

        fs::write(clone.join("local.txt"), "local update\n").unwrap();
        git(&clone, ["add", "."]);
        git(&clone, ["commit", "-m", "local update"]);
        assert!(
            !runner.fast_forward_safe(&clone, "origin/main", true).await,
            "a clean mergeable divergence still cannot be pulled with --ff-only"
        );
    }

    #[tokio::test]
    async fn fast_forward_safe_accepts_dirty_tree_with_non_overlapping_changes() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("remote.txt"), "remote update\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "remote update"]);
        git(&other, ["push", "origin", "main"]);
        git(&clone, ["fetch", "origin"]);

        // Dirty, but the local edit touches a different file than the
        // incoming commit — `git pull --ff-only` doesn't care.
        fs::write(clone.join("local.txt"), "local edit\n").unwrap();

        assert!(
            runner.fast_forward_safe(&clone, "origin/main", false).await,
            "a non-overlapping local edit must not block a fast-forward"
        );
    }

    /// `fast_forward_safe` must agree with what git itself would do, for
    /// every kind of local state: it is a prediction of `merge --ff-only`.
    #[tokio::test]
    async fn fast_forward_safe_agrees_with_a_real_ff_only_merge() {
        type Setup = fn(&Path);
        let scenarios: [(&str, Setup); 7] = [
            ("clean", |_| {}),
            ("unstaged edit elsewhere", |d| {
                fs::write(d.join("untouched.txt"), "local\n").unwrap();
            }),
            ("unstaged edit of incoming file", |d| {
                fs::write(d.join("tracked.txt"), "local\n").unwrap();
            }),
            ("staged edit elsewhere", |d| {
                fs::write(d.join("untouched.txt"), "local\n").unwrap();
                git(d, ["add", "untouched.txt"]);
            }),
            ("staged edit of incoming file", |d| {
                fs::write(d.join("tracked.txt"), "local\n").unwrap();
                git(d, ["add", "tracked.txt"]);
            }),
            ("untracked file elsewhere", |d| {
                fs::write(d.join("scratch.txt"), "local\n").unwrap();
            }),
            ("untracked file colliding with incoming", |d| {
                fs::write(d.join("incoming.txt"), "local\n").unwrap();
            }),
        ];

        for (name, setup) in scenarios {
            let (root, clone) = init_repo_with_origin();
            fs::write(clone.join("untouched.txt"), "base\n").unwrap();
            git(&clone, ["add", "untouched.txt"]);
            git(&clone, ["commit", "-m", "add untouched.txt"]);
            git(&clone, ["push", "origin", "main"]);

            let other = root.path().join("other");
            git(root.path(), ["clone", "origin.git", "other"]);
            git(&other, ["config", "user.name", "gitbatch"]);
            git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
            fs::write(other.join("tracked.txt"), "remote\n").unwrap();
            fs::write(other.join("incoming.txt"), "remote\n").unwrap();
            git(&other, ["add", "."]);
            git(&other, ["commit", "-m", "remote changes"]);
            git(&other, ["push", "origin", "main"]);
            git(&clone, ["fetch", "origin"]);
            setup(&clone);

            let dirty = !git_output(&clone, ["status", "--porcelain"]).is_empty();
            let predicted = GitRunner::default()
                .fast_forward_safe(&clone, "origin/main", !dirty)
                .await;
            let actual = Command::new("git")
                .args(["merge", "--ff-only", "origin/main"])
                .current_dir(&clone)
                .output()
                .unwrap()
                .status
                .success();

            assert_eq!(predicted, actual, "scenario: {name}");
        }
    }

    #[tokio::test]
    async fn fast_forward_safe_rejects_dirty_tree_with_overlapping_changes() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("tracked.txt"), "remote change\n").unwrap();
        git(&other, ["commit", "-am", "remote edits tracked.txt"]);
        git(&other, ["push", "origin", "main"]);
        git(&clone, ["fetch", "origin"]);

        // Same file the incoming commit touches — a real `--ff-only` pull
        // would refuse to clobber this local edit.
        fs::write(clone.join("tracked.txt"), "local edit\n").unwrap();

        assert!(
            !runner.fast_forward_safe(&clone, "origin/main", false).await,
            "an overlapping local edit must block the fast-forward"
        );
    }

    #[tokio::test]
    async fn fast_forward_safe_rejects_when_untracked_file_collides_with_incoming() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        let other = root.path().join("other");
        git(root.path(), ["clone", "origin.git", "other"]);
        git(&other, ["config", "user.name", "gitbatch"]);
        git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        fs::write(other.join("new_file.txt"), "incoming\n").unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", "add new_file.txt"]);
        git(&other, ["push", "origin", "main"]);
        git(&clone, ["fetch", "origin"]);

        // Untracked, same name as a file the incoming commit creates.
        fs::write(clone.join("new_file.txt"), "local, untracked\n").unwrap();

        assert!(
            !runner.fast_forward_safe(&clone, "origin/main", false).await,
            "an untracked path that incoming would create must block the fast-forward"
        );
    }

    #[tokio::test]
    async fn set_upstream_and_reset_to_upstream_round_trip() {
        let (_root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();

        // Break the tracking relationship, then restore it via set_upstream.
        git(&clone, ["branch", "--unset-upstream"]);
        runner.set_upstream(&clone, "origin", "main").await.unwrap();

        // A local commit puts us ahead; a mixed reset unwinds it but keeps the file.
        fs::write(clone.join("tracked.txt"), "changed\n").unwrap();
        git(&clone, ["commit", "-am", "local work"]);
        runner.reset_to_upstream(&clone).await.unwrap();
        let status = runner.status_text(&clone).await.unwrap();
        assert!(
            status.contains("tracked.txt"),
            "changes kept in working tree"
        );

        runner.hard_reset_to_upstream(&clone).await.unwrap();
        let status = runner.status_text(&clone).await.unwrap();
        assert!(
            !status.contains("tracked.txt"),
            "hard reset discards changes"
        );
    }

    // ── concurrency pools ─────────────────────────────────────────────────────

    #[test]
    fn only_network_subcommands_use_the_remote_pool() {
        for remote in ["fetch", "pull", "push", "clone", "ls-remote"] {
            assert!(is_remote_subcommand(remote), "{remote}");
        }
        for local in [
            "status", "log", "merge", "rebase", "stash", "config", "branch",
        ] {
            assert!(!is_remote_subcommand(local), "{local}");
        }
    }

    #[tokio::test]
    async fn remote_commands_queue_behind_the_remote_limit_but_local_ones_do_not() {
        let repo = init_repo();
        let runner = GitRunner::default();
        let exhausted = runner
            .limits
            .remote
            .acquire_many(REMOTE_CONCURRENCY as u32)
            .await
            .unwrap();

        // Local work is not held up by a saturated remote pool.
        runner
            .run_simple(repo.path(), ["status", "--short"])
            .await
            .unwrap();

        let fetch = runner.run(repo.path(), ["fetch"]);
        tokio::pin!(fetch);
        assert!(
            timeout(Duration::from_millis(150), &mut fetch)
                .await
                .is_err(),
            "a fetch must wait for a free remote slot"
        );

        drop(exhausted);
        // Outcome is irrelevant (the repo has no remote); it must just run.
        timeout(Duration::from_secs(10), fetch)
            .await
            .expect("the fetch proceeds once a slot is free")
            .ok();
    }

    // ── SSH command ───────────────────────────────────────────────────────────

    #[test]
    fn ssh_command_builds_on_the_users_own_setup() {
        let batch = SSH_BATCH_OPTIONS;
        // The user's GIT_SSH_COMMAND wins over core.sshCommand and is extended.
        assert_eq!(
            resolve_ssh_command(
                Some("ssh -i ~/.ssh/work".into()),
                false,
                Some("ssh -i ignored".into())
            ),
            Some(format!("ssh -i ~/.ssh/work {batch}"))
        );
        // GIT_SSH is a bare program path: options can't be added, so leave it.
        assert_eq!(
            resolve_ssh_command(None, true, Some("ssh -i k".into())),
            None
        );
        // Per-repo core.sshCommand (deploy keys, multi-account setups).
        assert_eq!(
            resolve_ssh_command(None, false, Some("ssh -i /keys/deploy".into())),
            Some(format!("ssh -i /keys/deploy {batch}"))
        );
        // Nothing configured: plain ssh.
        assert_eq!(
            resolve_ssh_command(None, false, None),
            Some(format!("ssh {batch}"))
        );
    }

    #[test]
    fn non_ssh_commands_are_left_untouched() {
        for command in [
            "plink -batch -i key",
            "/opt/wrap.sh --flag",
            "my-ssh-wrapper",
        ] {
            assert_eq!(with_batch_options(command), command);
        }
        assert_eq!(
            with_batch_options("/usr/bin/ssh -p 2222"),
            format!("/usr/bin/ssh -p 2222 {SSH_BATCH_OPTIONS}")
        );
    }

    /// End to end: a repo's own `core.sshCommand` (here a stub that records
    /// its arguments) must still be used for remote operations, with the
    /// batch-mode options added — it used to be silently overridden.
    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_uses_the_repos_core_ssh_command_plus_batch_options() {
        use std::os::unix::fs::PermissionsExt;

        if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
            return; // The environment would legitimately take precedence.
        }
        let repo = init_repo();
        let stub_dir = tempfile::tempdir().unwrap();
        let stub = stub_dir.path().join("ssh");
        let log = stub_dir.path().join("args.log");
        fs::write(
            &stub,
            format!("#!/bin/sh\necho \"$@\" > '{}'\nexit 1\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        git(
            repo.path(),
            ["remote", "add", "origin", "ssh://example.invalid/x.git"],
        );
        git(
            repo.path(),
            [
                "config",
                "core.sshCommand",
                &format!("{} -i deploy-key-marker", stub.display()),
            ],
        );

        let result = GitRunner::default().run(repo.path(), ["fetch"]).await;

        assert!(result.is_err(), "the stub always fails the connection");
        let recorded = fs::read_to_string(&log).expect("the repo's own ssh command was used");
        assert!(recorded.contains("deploy-key-marker"), "{recorded}");
        assert!(recorded.contains("BatchMode=yes"), "{recorded}");
    }

    // ── auto-stash around a remote action ─────────────────────────────────────

    /// Push a new file to `origin` from a second clone.
    fn push_from_other_clone(root: &TempDir, file: &str, content: &str) {
        let other = root.path().join("other");
        if !other.exists() {
            git(root.path(), ["clone", "origin.git", "other"]);
            git(&other, ["config", "user.name", "gitbatch"]);
            git(&other, ["config", "user.email", "gitbatch@example.invalid"]);
        }
        fs::write(other.join(file), content).unwrap();
        git(&other, ["add", "."]);
        git(&other, ["commit", "-m", &format!("update {file}")]);
        git(&other, ["push", "origin", "main"]);
    }

    #[tokio::test]
    async fn auto_stash_pull_restores_a_dirty_tree() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        push_from_other_clone(&root, "remote.txt", "remote\n");
        fs::write(clone.join("local.txt"), "my untracked work\n").unwrap();

        let message = runner
            .run_remote_action_auto_stash(&clone, RemoteAction::PullFfOnly, None, true)
            .await
            .unwrap();

        assert!(message.ends_with("auto-stash restored"), "{message}");
        assert!(clone.join("remote.txt").exists(), "the pull happened");
        // `core.autocrlf` (the default of git for Windows) may turn the LF the
        // file was written with into CRLF when git restores it; that is git's
        // own conversion, so only the content is compared.
        assert_eq!(
            fs::read_to_string(clone.join("local.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "my untracked work\n"
        );
        assert_eq!(
            runner.run_simple(&clone, ["stash", "list"]).await.unwrap(),
            "",
            "the auto-stash must be gone after a successful restore"
        );
    }

    #[tokio::test]
    async fn auto_stash_keeps_the_entry_when_restoring_conflicts() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        push_from_other_clone(&root, "tracked.txt", "remote version\n");
        fs::write(clone.join("tracked.txt"), "local version\n").unwrap();

        let message = runner
            .run_remote_action_auto_stash(&clone, RemoteAction::PullFfOnly, None, true)
            .await
            .unwrap();

        assert!(message.contains("auto-stash kept"), "{message}");
        let stashes = runner.run_simple(&clone, ["stash", "list"]).await.unwrap();
        assert!(stashes.contains("gitbatch auto-stash"), "{stashes}");
    }

    #[tokio::test]
    async fn auto_stash_leaves_a_clean_tree_and_other_actions_alone() {
        let (root, clone) = init_repo_with_origin();
        let runner = GitRunner::default();
        push_from_other_clone(&root, "remote.txt", "remote\n");

        let message = runner
            .run_remote_action_auto_stash(&clone, RemoteAction::PullFfOnly, None, true)
            .await
            .unwrap();
        assert!(!message.contains("auto-stash"), "{message}");
        assert_eq!(
            runner.run_simple(&clone, ["stash", "list"]).await.unwrap(),
            ""
        );

        // A push never needs a clean tree, so even a dirty one is not stashed.
        fs::write(clone.join("dirty.txt"), "x\n").unwrap();
        runner
            .run_remote_action_auto_stash(&clone, RemoteAction::Push { force: false }, None, true)
            .await
            .unwrap();
        assert!(clone.join("dirty.txt").exists());
        assert_eq!(
            runner.run_simple(&clone, ["stash", "list"]).await.unwrap(),
            ""
        );
    }

    fn init_repo() -> TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), ["init", "-b", "main"]);
        git(repo.path(), ["config", "user.name", "gitbatch"]);
        git(
            repo.path(),
            ["config", "user.email", "gitbatch@example.invalid"],
        );
        fs::write(repo.path().join("tracked.txt"), "hello\n").unwrap();
        git(repo.path(), ["add", "."]);
        git(repo.path(), ["commit", "-m", "initial"]);
        repo
    }

    fn git<const N: usize>(dir: &Path, args: [&str; N]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git command failed");
    }

    fn git_output<const N: usize>(dir: &Path, args: [&str; N]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git command failed");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }
}
