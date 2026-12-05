use std::{io::IsTerminal, path::PathBuf};

use futures::{StreamExt, stream};

use crate::{
    AppError, Result,
    git::{GitRunner, RemoteAction, worker_limit},
    mode::Mode,
};

enum Outcome {
    Done(String),
    /// Nothing to do for this repo (not an error).
    Skipped(&'static str),
}

/// Run `mode` over every repository without the TUI. `auto_stash` stashes a
/// dirty tree around pull/merge/rebase, exactly as the TUI does.
///
/// Repositories without an upstream are skipped (not failed) for the modes
/// that pull from it, so `gitbatch -q` over a directory of work-in-progress
/// repos doesn't exit 1 just because some have no remote branch yet.
pub async fn run(
    runner: &GitRunner,
    directories: Vec<PathBuf>,
    mode: Mode,
    auto_stash: bool,
) -> Result<()> {
    let concurrency = worker_limit();
    let action = RemoteAction::from_mode(mode);
    let needs_upstream = matches!(
        action,
        RemoteAction::PullFfOnly | RemoteAction::Merge | RemoteAction::Rebase
    );

    let total = directories.len();
    let show_progress = std::io::stderr().is_terminal();
    let started = std::time::Instant::now();
    let mut pending = stream::iter(directories.into_iter().map(|directory| {
        let runner = runner.clone();
        async move {
            if needs_upstream {
                match runner.has_upstream(&directory).await {
                    Ok(true) => {}
                    Ok(false) => return (directory, Ok(Outcome::Skipped("no upstream"))),
                    Err(error) => return (directory, Err(error)),
                }
            }
            let result = runner
                .run_remote_action_auto_stash(&directory, action, None, auto_stash)
                .await;
            (directory, result.map(Outcome::Done))
        }
    }))
    .buffer_unordered(concurrency);

    let mut results = Vec::with_capacity(total);
    while let Some(item) = pending.next().await {
        results.push(item);
        if show_progress {
            eprint!("\r{}/{total}", results.len());
        }
    }
    if show_progress {
        eprint!("\r\x1b[K"); // erase the counter
    }
    // `buffer_unordered` yields completion order, which varies run to run —
    // sort by path so two runs over the same repos print identically.
    // Script-friendly, deterministic output is the whole point of `-q`.
    results.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut failed = 0usize;
    let mut skipped = 0usize;
    for (directory, result) in results {
        match result {
            Ok(Outcome::Done(message)) => {
                if message.trim().is_empty() {
                    println!("{}: successful", directory.display());
                } else {
                    println!("{}: {}", directory.display(), message.replace('\n', " | "));
                }
            }
            Ok(Outcome::Skipped(reason)) => {
                skipped += 1;
                println!("{}: skipped ({reason})", directory.display());
            }
            Err(error) => {
                failed += 1;
                eprintln!(
                    "could not perform {} on {}: {}",
                    mode,
                    directory.display(),
                    error.summary()
                );
            }
        }
    }

    let skipped_note = if skipped > 0 {
        format!(" ({skipped} skipped)")
    } else {
        String::new()
    };
    println!(
        "{total} repositories{skipped_note} finished in: {:?}",
        started.elapsed()
    );
    if failed > 0 {
        return Err(AppError::BatchFailures { failed, total });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{path::Path, process::Command};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@e.invalid"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[tokio::test]
    async fn returns_batch_failure_when_any_repo_fails() {
        let temp = tempfile::tempdir().unwrap();
        let result = run(
            &GitRunner::default(),
            vec![temp.path().to_path_buf()],
            Mode::Pull,
            false,
        )
        .await;

        match result {
            Err(AppError::BatchFailures { failed, total }) => {
                assert_eq!(failed, 1);
                assert_eq!(total, 1);
            }
            other => panic!("expected batch failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_repo_without_an_upstream_is_skipped_not_failed() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        git(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );

        for mode in [Mode::Pull, Mode::Merge, Mode::Rebase] {
            let result = run(
                &GitRunner::default(),
                vec![repo.path().to_path_buf()],
                mode,
                false,
            )
            .await;
            assert!(result.is_ok(), "{mode}: {result:?}");
        }
    }

    #[tokio::test]
    async fn a_skipped_repo_does_not_hide_a_real_failure_next_to_it() {
        let no_upstream = tempfile::tempdir().unwrap();
        git(no_upstream.path(), &["init", "-q", "-b", "main"]);
        git(
            no_upstream.path(),
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        let not_a_repo = tempfile::tempdir().unwrap();

        let result = run(
            &GitRunner::default(),
            vec![
                no_upstream.path().to_path_buf(),
                not_a_repo.path().to_path_buf(),
            ],
            Mode::Pull,
            false,
        )
        .await;

        match result {
            Err(AppError::BatchFailures { failed, total }) => {
                assert_eq!((failed, total), (1, 2));
            }
            other => panic!("expected one failure out of two, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn has_upstream_distinguishes_no_upstream_from_not_a_repository() {
        let runner = GitRunner::default();
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        git(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        let plain = tempfile::tempdir().unwrap();

        assert!(!runner.has_upstream(repo.path()).await.unwrap());
        assert!(runner.has_upstream(plain.path()).await.is_err());
    }
}
