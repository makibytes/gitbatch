use std::{io, path::PathBuf, time::Duration};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    /// A plain, already-user-facing message for failures that are neither
    /// configuration problems nor git command failures (e.g. "cannot remove
    /// primary worktree"). Displays as-is, with no category prefix.
    #[error("{0}")]
    Message(String),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_saphyr::Error),
    #[error("git command timed out after {timeout:?}: {command}")]
    CommandTimeout { command: String, timeout: Duration },
    #[error("git requested interactive credentials: {output}")]
    CredentialPromptDetected { output: String },
    #[error("git command failed ({command}, exit={code:?}): {output}")]
    GitCommandFailed {
        command: String,
        code: Option<i32>,
        output: String,
    },
    #[error("no git repositories found in the selected directories")]
    NoRepositoriesFound,
    #[error("auto-stash was not restored: {reason}")]
    AutoStashNotRestored { reason: String },
    #[error("path does not look like a git repository: {0}")]
    NotRepository(PathBuf),
    #[error("batch completed with failures: {failed}/{total}")]
    BatchFailures { failed: usize, total: usize },
}

pub type Result<T, E = AppError> = std::result::Result<T, E>;

/// What kind of failure an error is — drives the row's icon and colour and
/// whether a credentials prompt is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Authentication is needed (or was rejected).
    Credentials,
    /// A merge/rebase/pull stopped on conflicts.
    Conflict,
    /// The remote could not be reached (or a remote command timed out).
    Network,
    Other,
}

impl AppError {
    /// Classify this error. Credentials win over conflicts, which win over
    /// network problems: a 403 from a flaky proxy is still "log in", and a
    /// conflict message that happens to mention a connection is still a
    /// conflict. The message is lowercased once, not once per check.
    pub fn classify(&self) -> ErrorClass {
        // A timed-out remote command is a network problem. Its message says
        // "timed out", which the substring checks would not catch. A
        // timed-out *local* command (a hanging hook, say) is not.
        if let Self::CommandTimeout { command, .. } = self {
            let remote = ["git fetch", "git pull", "git push"]
                .iter()
                .any(|prefix| command.starts_with(prefix));
            return if remote {
                ErrorClass::Network
            } else {
                ErrorClass::Other
            };
        }

        let lower = self.to_string().to_lowercase();
        let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));

        if matches!(self, Self::CredentialPromptDetected { .. })
            || any(&[
                "authentication required",
                "authentication failed",
                "could not read username",
                "could not read password",
                "invalid username or password",
                "http basic: access denied",
                // Narrowed from a bare "permission denied": that phrase alone
                // also covers a plain filesystem permission error (e.g. a
                // repo directory unreadable by the current user), which a
                // credentials prompt can't fix.
                "permission denied (publickey",
                "401 unauthorized",
                "403 forbidden",
                "returned error: 403",
            ])
        {
            ErrorClass::Credentials
        } else if any(&["conflict", "automatic merge failed"]) {
            // Covers merge and rebase/apply conflicts alike (git's rebase
            // output says "CONFLICT" too).
            ErrorClass::Conflict
        } else if any(&[
            "connection",
            "network",
            "timeout",
            "unreachable",
            "could not resolve host",
            "failed to connect",
        ]) {
            ErrorClass::Network
        } else {
            ErrorClass::Other
        }
    }

    /// One-line text for the row of a failed operation: git's own message,
    /// without the `git command failed (git pull …, exit=Some(128)):`
    /// preamble that used to push the actual reason off-screen. The command
    /// and exit code are in the trace log (`--trace`).
    ///
    /// `fatal:`/`error:` prefixes and `hint:` lines are dropped; the
    /// remaining lines are joined with ` | `.
    pub fn summary(&self) -> String {
        let Self::GitCommandFailed { code, output, .. } = self else {
            return self.to_string();
        };
        let lines: Vec<&str> = output
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("hint:"))
            .map(|line| {
                line.strip_prefix("fatal: ")
                    .or_else(|| line.strip_prefix("error: "))
                    .unwrap_or(line)
            })
            .collect();
        if lines.is_empty() {
            match code {
                Some(code) => format!("git exited with status {code}"),
                None => "git was terminated by a signal".to_string(),
            }
        } else {
            lines.join(" | ")
        }
    }

    pub fn requires_credentials(&self) -> bool {
        self.classify() == ErrorClass::Credentials
    }

    /// Whether a failed push was rejected because the remote has history we
    /// don't, i.e. a (lease-protected) force push could actually succeed.
    ///
    /// Deliberately narrow: git prints `failed to push some refs` and a
    /// `[rejected]`/`[remote rejected]` marker for *every* refused push,
    /// including pre-receive hook and protected-branch declines and
    /// `(already exists)` tag rejections — none of which a force push fixes.
    pub fn suggests_force_push(&self) -> bool {
        let lower = self.to_string().to_lowercase();
        // "Updates were rejected because the tag already exists in the
        // remote" is about a tag, not the branch: forcing the branch would
        // not help and must not be offered.
        if lower.contains("tag already exists") {
            return false;
        }
        [
            "non-fast-forward",
            "updates were rejected because",
            "tip of your current branch is behind",
            "fetch first",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    }
}

#[cfg(test)]
mod tests {
    use super::{AppError, ErrorClass};

    #[test]
    fn detects_auth_related_git_errors() {
        let error = AppError::GitCommandFailed {
            command: "git fetch".into(),
            code: Some(128),
            output: "fatal: Authentication failed for 'https://example.invalid/repo.git/'".into(),
        };
        assert!(error.requires_credentials());
        assert!(!error.suggests_force_push());
    }

    #[test]
    fn detects_force_push_suggestion() {
        let error = AppError::GitCommandFailed {
            command: "git push".into(),
            code: Some(1),
            output: "! [rejected] main -> main (non-fast-forward)\nerror: failed to push some refs"
                .into(),
        };
        assert!(error.suggests_force_push());
        assert!(!error.requires_credentials());
    }

    #[test]
    fn plain_filesystem_permission_error_does_not_request_credentials() {
        let error = AppError::GitCommandFailed {
            command: "git status".into(),
            code: Some(128),
            output: "fatal: cannot open '.git/index': Permission denied".into(),
        };
        assert!(
            !error.requires_credentials(),
            "a filesystem permission error isn't something a credentials prompt can fix"
        );
    }

    #[test]
    fn ssh_publickey_permission_denied_requests_credentials() {
        let error = AppError::GitCommandFailed {
            command: "git fetch".into(),
            code: Some(128),
            output: "git@github.com: Permission denied (publickey).".into(),
        };
        assert!(error.requires_credentials());
    }

    fn push_failure(output: &str) -> AppError {
        AppError::GitCommandFailed {
            command: "git push".into(),
            code: Some(1),
            output: output.into(),
        }
    }

    #[test]
    fn fetch_first_rejection_suggests_force_push() {
        let error = push_failure(
            "! [rejected]        main -> main (fetch first)\n\
             error: failed to push some refs to 'origin'",
        );
        assert!(error.suggests_force_push());
    }

    #[test]
    fn hook_and_protected_branch_declines_do_not_suggest_force_push() {
        for output in [
            "! [remote rejected] main -> main (protected branch hook declined)\n\
             error: failed to push some refs to 'origin'",
            "! [remote rejected] main -> main (pre-receive hook declined)\n\
             error: failed to push some refs to 'origin'",
            "! [rejected]        v1.0 -> v1.0 (already exists)\n\
             error: failed to push some refs to 'origin'",
        ] {
            assert!(
                !push_failure(output).suggests_force_push(),
                "force push cannot fix: {output}"
            );
        }
    }

    /// git words a refused tag push like a refused branch push ("Updates were
    /// rejected because the tag already exists"), which must not open the
    /// force-push dialog for the branch.
    #[test]
    fn a_tag_that_already_exists_on_the_remote_does_not_suggest_force_push() {
        let error = push_failure(
            "To origin\n\
             ! [rejected]        v1.0 -> v1.0 (already exists)\n\
             error: failed to push some refs to 'origin'\n\
             hint: Updates were rejected because the tag already exists in the remote.",
        );
        assert!(!error.suggests_force_push());
    }

    #[test]
    fn remote_command_timeout_is_a_network_error() {
        let error = AppError::CommandTimeout {
            command: "git fetch --prune".into(),
            timeout: std::time::Duration::from_secs(90),
        };
        assert_eq!(error.classify(), ErrorClass::Network);
    }

    #[test]
    fn local_command_timeout_is_not_a_network_error() {
        let error = AppError::CommandTimeout {
            command: "git commit -m x".into(),
            timeout: std::time::Duration::from_secs(90),
        };
        assert_eq!(error.classify(), ErrorClass::Other);
    }

    #[test]
    fn message_errors_have_no_category_prefix() {
        let error = AppError::Message("cannot remove primary worktree".into());
        assert_eq!(error.to_string(), "cannot remove primary worktree");
    }

    #[test]
    fn merge_conflict_detected_case_insensitively() {
        let error = AppError::GitCommandFailed {
            command: "git merge".into(),
            code: Some(1),
            output: "CONFLICT (content): Merge conflict in f.txt".into(),
        };
        assert_eq!(error.classify(), ErrorClass::Conflict);
    }

    fn failed(output: &str) -> AppError {
        AppError::GitCommandFailed {
            command: "git pull".into(),
            code: Some(1),
            output: output.into(),
        }
    }

    #[test]
    fn classification_table() {
        let table = [
            // credentials
            (
                "fatal: Authentication failed for 'https://x.invalid/r.git/'",
                ErrorClass::Credentials,
            ),
            (
                "fatal: could not read Username for 'https://x.invalid'",
                ErrorClass::Credentials,
            ),
            (
                "git@x.invalid: Permission denied (publickey).",
                ErrorClass::Credentials,
            ),
            (
                "The requested URL returned error: 403",
                ErrorClass::Credentials,
            ),
            // conflicts (merge and rebase)
            (
                "CONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed",
                ErrorClass::Conflict,
            ),
            (
                "error: could not apply 1a2b3c... msg\nCONFLICT (content): in b.txt",
                ErrorClass::Conflict,
            ),
            // network
            (
                "fatal: unable to access 'https://x.invalid/': Could not resolve host: x.invalid",
                ErrorClass::Network,
            ),
            (
                "ssh: connect to host x.invalid port 22: Network is unreachable",
                ErrorClass::Network,
            ),
            ("fatal: Connection reset by peer", ErrorClass::Network),
            // everything else
            ("fatal: not a git repository", ErrorClass::Other),
            (
                "error: Your local changes would be overwritten by merge",
                ErrorClass::Other,
            ),
            (
                "fatal: Not possible to fast-forward, aborting.",
                ErrorClass::Other,
            ),
            // precedence: credentials > conflict > network
            (
                "403 Forbidden after a connection retry",
                ErrorClass::Credentials,
            ),
            (
                "CONFLICT while the connection was slow",
                ErrorClass::Conflict,
            ),
        ];
        for (output, expected) in table {
            assert_eq!(failed(output).classify(), expected, "{output}");
        }
        assert_eq!(
            AppError::CredentialPromptDetected {
                output: "Password:".into()
            }
            .classify(),
            ErrorClass::Credentials
        );
        assert_eq!(
            AppError::Message("cannot remove primary worktree".into()).classify(),
            ErrorClass::Other
        );
    }

    #[test]
    fn summary_drops_the_command_preamble_and_git_prefixes() {
        let error = AppError::GitCommandFailed {
            command: "git pull --ff-only --no-rebase --stat".into(),
            code: Some(128),
            output: "fatal: Not possible to fast-forward, aborting.".into(),
        };
        assert_eq!(error.summary(), "Not possible to fast-forward, aborting.");
        assert!(
            error.to_string().contains("git pull"),
            "Display keeps the detail"
        );
    }

    #[test]
    fn summary_joins_lines_and_drops_hints() {
        let error = AppError::GitCommandFailed {
            command: "git pull".into(),
            code: Some(1),
            output: "error: Your local changes to the following files would be overwritten by merge:\n\tf.txt\nPlease commit your changes or stash them before you merge.\nhint: use --rebase\n\nAborting"
                .into(),
        };
        assert_eq!(
            error.summary(),
            "Your local changes to the following files would be overwritten by merge: | f.txt | Please commit your changes or stash them before you merge. | Aborting"
        );
    }

    #[test]
    fn summary_of_a_silent_failure_names_the_exit_status() {
        let error = |code| AppError::GitCommandFailed {
            command: "git push".into(),
            code,
            output: String::new(),
        };
        assert_eq!(error(Some(1)).summary(), "git exited with status 1");
        assert_eq!(error(None).summary(), "git was terminated by a signal");
    }

    #[test]
    fn summary_of_other_errors_is_their_display_text() {
        let timeout = AppError::CommandTimeout {
            command: "git fetch --prune".into(),
            timeout: std::time::Duration::from_secs(90),
        };
        assert_eq!(timeout.summary(), timeout.to_string());
        let message = AppError::Message("cannot remove primary worktree".into());
        assert_eq!(message.summary(), "cannot remove primary worktree");
    }
}
