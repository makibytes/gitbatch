use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use crate::{AppError, Result};

pub fn discover_repositories(roots: &[PathBuf], depth: usize) -> Result<Vec<PathBuf>> {
    if roots.is_empty() {
        return Err(AppError::NoRepositoriesFound);
    }

    let mut repositories = Vec::new();
    for root in roots {
        if is_git_repository(root) {
            repositories.push(canonical_or_original(root.clone()));
        }
    }

    let mut search = roots.to_vec();
    let search_depth = if depth == 0 { 1 } else { depth };

    for _ in 0..search_depth {
        let (next_search, found) = walk_once(&search);
        search = next_search;
        repositories.extend(found);
    }

    repositories.sort();
    repositories.dedup();

    if repositories.is_empty() {
        return Err(AppError::NoRepositoriesFound);
    }

    Ok(repositories)
}

fn walk_once(search: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut next_search = Vec::new();
    let mut repositories = Vec::new();

    for directory in search {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };

        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            if entry.file_name() == ".git" {
                continue;
            }

            // Checked before the skip list on purpose: a hidden directory
            // that *is* a repository (`~/.dotfiles`) is still found; the
            // skip list only stops the walk from descending into the
            // thousands of directories of `node_modules` or `~/.cache`.
            if is_git_repository(&path) {
                repositories.push(canonical_or_original(path));
            } else if !is_skipped_dir(&entry.file_name()) {
                next_search.push(canonical_or_original(path));
            }
        }
    }

    (next_search, repositories)
}

/// Directories the recursive scan doesn't descend into: hidden ones and
/// well-known dependency/build trees, which can hold huge numbers of
/// folders but never the repositories the user manages.
fn is_skipped_dir(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with('.')
        || matches!(
            &*name,
            "node_modules" | "target" | "vendor" | "__pycache__" | "venv" | "site-packages"
        )
}

pub fn is_git_repository(path: &Path) -> bool {
    let marker = path.join(".git");
    let Ok(metadata) = fs::metadata(&marker) else {
        return false;
    };

    if metadata.is_dir() {
        return true;
    }
    if !metadata.is_file() {
        return false;
    }

    let Ok(file) = fs::File::open(marker) else {
        return false;
    };
    // A `.git` file is normally a one-line `gitdir: …` pointer (tens of
    // bytes); bound the read so a stray large file with that name can't
    // pull megabytes into memory just to check for a prefix.
    let mut first_line = String::new();
    BufReader::new(file.take(4096))
        .read_line(&mut first_line)
        .is_ok_and(|_| first_line.starts_with("gitdir:"))
}

fn canonical_or_original(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_zero_behaves_like_immediate_children() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo-a");
        fs::create_dir_all(repo.join(".git")).unwrap();

        let discovered = discover_repositories(&[root.path().to_path_buf()], 0).unwrap();
        assert_eq!(discovered, vec![repo.canonicalize().unwrap()]);
    }

    #[test]
    fn falls_back_to_root_when_no_child_repo_exists() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".git")).unwrap();

        let discovered = discover_repositories(&[root.path().to_path_buf()], 1).unwrap();
        assert_eq!(discovered, vec![root.path().canonicalize().unwrap()]);
    }

    #[test]
    fn includes_explicit_root_alongside_child_repositories() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        fs::create_dir_all(root.path().join(".git")).unwrap();
        fs::create_dir_all(child.join(".git")).unwrap();

        let discovered = discover_repositories(&[root.path().to_path_buf()], 1).unwrap();
        assert_eq!(
            discovered,
            vec![
                root.path().canonicalize().unwrap(),
                child.canonicalize().unwrap(),
            ]
        );
    }

    #[test]
    fn recognizes_linked_worktree_gitdir_marker_file() {
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("linked-worktree");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            "gitdir: /example/repo/.git/worktrees/linked-worktree\n",
        )
        .unwrap();

        assert!(is_git_repository(&worktree));
        assert_eq!(
            discover_repositories(&[root.path().to_path_buf()], 1).unwrap(),
            vec![worktree.canonicalize().unwrap()]
        );
    }

    #[test]
    fn rejects_malformed_git_marker_file() {
        let repo = tempfile::tempdir().unwrap();
        fs::write(repo.path().join(".git"), "this is not a gitdir marker\n").unwrap();

        assert!(!is_git_repository(repo.path()));
    }

    fn make_repo(path: &Path) {
        fs::create_dir_all(path.join(".git")).unwrap();
    }

    #[test]
    fn recursive_scan_skips_hidden_and_dependency_directories() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        make_repo(&base.join("work/real"));
        make_repo(&base.join(".cache/cloned"));
        make_repo(&base.join("work/node_modules/pkg"));
        make_repo(&base.join("work/target/debug-repo"));
        make_repo(&base.join("work/.hidden/inner"));

        let found = discover_repositories(&[base.to_path_buf()], 3).unwrap();

        assert_eq!(found, vec![base.join("work/real").canonicalize().unwrap()]);
    }

    /// `~/.dotfiles`-style repositories live in hidden directories: they must
    /// still be found when they are directly below a scanned path.
    #[test]
    fn a_hidden_directory_that_is_itself_a_repository_is_still_found() {
        let root = tempfile::tempdir().unwrap();
        make_repo(&root.path().join(".dotfiles"));
        make_repo(&root.path().join("project"));

        let found = discover_repositories(&[root.path().to_path_buf()], 1).unwrap();

        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|p| p.ends_with(".dotfiles")));
    }

    #[test]
    fn depth_controls_how_many_levels_are_scanned() {
        let root = tempfile::tempdir().unwrap();
        make_repo(&root.path().join("a/b/deep"));

        assert!(discover_repositories(&[root.path().to_path_buf()], 1).is_err());
        assert!(discover_repositories(&[root.path().to_path_buf()], 2).is_err());
        assert_eq!(
            discover_repositories(&[root.path().to_path_buf()], 3)
                .unwrap()
                .len(),
            1
        );
    }
}
