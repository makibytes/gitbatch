//! Pure text-parsing and text-editing helpers used by the TUI: branch-panel
//! formatting, and single-line prompt input editing
//! (char-boundary math, word-wise backspace, branch-name validation). None
//! of this touches `App` — it's plain string manipulation, split out so it
//! can be read and tested in isolation from the UI state machine.

use std::collections::HashSet;

use crate::git::BranchInfo;

// ── Branch panel ─────────────────────────────────────────────────────────────

/// Extract the branch name from one line of the branch panel: the first
/// word after the `*` / `+` markers and spaces.
pub(super) fn parse_branch_name(line: &str) -> Option<&str> {
    line.trim_start_matches(['*', '+', ' '])
        .split_whitespace()
        .next()
}

/// For a panel row naming a remote-tracking branch (`remotes/origin/x`),
/// return the `origin/x` form used by the remote flows.
pub(super) fn remote_short_ref(name: &str) -> Option<&str> {
    name.strip_prefix("remotes/")
}

/// The branches worth listing: `remotes/origin/x` rows are dropped when a
/// local branch in the same list already tracks `origin/x` — the tracking
/// info shown on the local row makes the remote row redundant.
pub(super) fn visible_branches(branches: &[BranchInfo]) -> Vec<&BranchInfo> {
    let tracked: HashSet<&str> = branches
        .iter()
        .filter(|branch| !branch.is_remote)
        .filter_map(|branch| branch.upstream.as_deref())
        .collect();
    branches
        .iter()
        .filter(|branch| {
            remote_short_ref(&branch.name).is_none_or(|short| !tracked.contains(short))
        })
        .collect()
}

/// Names of the branches [`visible_branches`] lists.
pub(super) fn branch_names(branches: &[BranchInfo]) -> HashSet<String> {
    visible_branches(branches)
        .into_iter()
        .map(|branch| branch.name.clone())
        .collect()
}

/// Longest name / tracking column before padding stops lining things up.
const MAX_COLUMN: usize = 40;

/// One row per branch for the panel: marker (`*` current, `+` checked out in
/// another worktree), name, `[upstream: ahead 1]`, relative date, subject.
/// The name stays the first word so [`parse_branch_name`] can read it back.
pub(super) fn branch_lines(branches: &[BranchInfo]) -> String {
    let rows: Vec<(char, &str, String, &str, &str)> = visible_branches(branches)
        .into_iter()
        .map(|branch| {
            let marker = if branch.is_current {
                '*'
            } else if branch.in_other_worktree {
                '+'
            } else {
                ' '
            };
            let tracking = match (&branch.upstream, branch.track.as_str()) {
                (Some(upstream), "") => format!("[{upstream}]"),
                (Some(upstream), track) => format!("[{upstream}: {track}]"),
                (None, _) => String::new(),
            };
            (
                marker,
                branch.name.as_str(),
                tracking,
                branch.date.as_str(),
                branch.subject.as_str(),
            )
        })
        .collect();
    let widest = |len: fn(&(char, &str, String, &str, &str)) -> usize| {
        rows.iter().map(len).max().unwrap_or(0).min(MAX_COLUMN)
    };
    let name_width = widest(|row| row.1.chars().count());
    let tracking_width = widest(|row| row.2.chars().count());
    let date_width = rows
        .iter()
        .map(|row| row.3.chars().count())
        .max()
        .unwrap_or(0);

    rows.iter()
        .map(|(marker, name, tracking, date, subject)| {
            format!(
                "{marker} {name:<name_width$}  {tracking:<tracking_width$}  {date:<date_width$}  {subject}"
            )
            .trim_end()
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ── Prompt editing helpers ────────────────────────────────────────────────────

/// Byte offset of the char boundary before `idx` (0 if already at the start).
pub(super) fn prev_char_boundary(s: &str, idx: usize) -> usize {
    s[..idx]
        .chars()
        .next_back()
        .map_or(0, |c| idx - c.len_utf8())
}

/// Byte offset of the char boundary after `idx` (unchanged if at the end).
pub(super) fn next_char_boundary(s: &str, idx: usize) -> usize {
    s[idx..].chars().next().map_or(idx, |c| idx + c.len_utf8())
}

/// Start of the "word" preceding `cursor`: skips separators backwards, then
/// the run of non-separator chars — so `feat/my-branch` deletes one segment
/// at a time.
pub(super) fn word_back_start(s: &str, cursor: usize) -> usize {
    let is_sep = |c: char| matches!(c, '/' | '-' | '_' | '.' | ' ');
    let char_at = |idx: usize| s[idx..].chars().next();
    let mut idx = cursor;
    loop {
        let prev = prev_char_boundary(s, idx);
        if prev == idx || !char_at(prev).is_some_and(is_sep) {
            break;
        }
        idx = prev;
    }
    loop {
        let prev = prev_char_boundary(s, idx);
        if prev == idx || char_at(prev).is_some_and(is_sep) {
            break;
        }
        idx = prev;
    }
    idx
}

/// Approximate `git check-ref-format --branch`: catch obviously invalid names
/// before handing them to git.
pub(super) fn validate_branch_name(name: &str) -> std::result::Result<(), &'static str> {
    if name.is_empty() {
        return Err("branch name is empty");
    }
    if name == "@" {
        return Err("'@' is not a valid branch name");
    }
    if name.starts_with('-') {
        return Err("branch name must not start with '-'");
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err("invalid '/' placement in branch name");
    }
    if name.ends_with('.') || name.contains("..") {
        return Err("invalid '.' placement in branch name");
    }
    if name.contains("@{") {
        return Err("branch name must not contain '@{'");
    }
    if name
        .split('/')
        .any(|seg| seg.starts_with('.') || seg.ends_with(".lock"))
    {
        return Err("segment must not start with '.' or end with '.lock'");
    }
    if name.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return Err("branch name contains invalid characters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_branch_name_accepts_normal_names() {
        for name in ["main", "feature/foo", "release-1.2", "hotfix_x", "a/b/c"] {
            assert!(validate_branch_name(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn validate_branch_name_rejects_invalid_names() {
        for name in [
            "",
            "@",
            "-x",
            "a b",
            "a..b",
            "a.",
            "/a",
            "a/",
            "a//b",
            "a@{b",
            "a~b",
            "a^b",
            "a:b",
            "a?b",
            "a*b",
            "a[b",
            "a\\b",
            ".hidden",
            "a/.hidden",
            "a.lock",
            "a/b.lock",
            "a\tb",
        ] {
            assert!(validate_branch_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn word_back_start_deletes_segment_wise() {
        let s = "feat/my-branch";
        // From the end: deletes "branch".
        assert_eq!(word_back_start(s, s.len()), "feat/my-".len());
        // From "feat/my-": skips the '-' separator and deletes "my".
        assert_eq!(word_back_start(s, "feat/my-".len()), "feat/".len());
        // From "feat/": deletes everything back to the start.
        assert_eq!(word_back_start(s, "feat/".len()), 0);
        assert_eq!(word_back_start("", 0), 0);
    }

    #[test]
    fn remote_short_ref_strips_remotes_prefix() {
        assert_eq!(remote_short_ref("remotes/origin/main"), Some("origin/main"));
        assert_eq!(
            remote_short_ref("remotes/origin/feat/x"),
            Some("origin/feat/x")
        );
        assert_eq!(remote_short_ref("main"), None);
        assert_eq!(remote_short_ref("feature/remotes"), None);
    }

    #[test]
    fn char_boundary_helpers_handle_multibyte() {
        let s = "aöb";
        assert_eq!(next_char_boundary(s, 0), 1);
        assert_eq!(next_char_boundary(s, 1), 3); // 'ö' is two bytes
        assert_eq!(next_char_boundary(s, s.len()), s.len());
        assert_eq!(prev_char_boundary(s, 3), 1);
        assert_eq!(prev_char_boundary(s, 1), 0);
        assert_eq!(prev_char_boundary(s, 0), 0);
    }

    fn branch(name: &str, upstream: Option<&str>, track: &str) -> BranchInfo {
        BranchInfo {
            is_remote: name.starts_with("remotes/"),
            name: name.to_string(),
            is_current: false,
            in_other_worktree: false,
            upstream: upstream.map(ToString::to_string),
            track: track.to_string(),
            date: "2 days ago".into(),
            subject: "a subject".into(),
        }
    }

    #[test]
    fn remotes_tracked_by_a_local_branch_are_hidden_and_others_kept() {
        let branches = [
            branch("main", Some("origin/main"), ""),
            branch("feature", Some("origin/feature"), "ahead 1, behind 2"),
            branch("stale", Some("origin/stale"), "gone"),
            branch("local-only", None, ""),
            branch("remotes/origin/main", None, ""),
            branch("remotes/origin/feature", None, ""),
            branch("remotes/origin/other", None, ""),
        ];

        let names: Vec<_> = visible_branches(&branches)
            .iter()
            .map(|b| b.name.as_str())
            .collect();

        assert_eq!(
            names,
            [
                "main",
                "feature",
                "stale",
                "local-only",
                "remotes/origin/other"
            ]
        );
        assert_eq!(branch_names(&branches).len(), 5);
    }

    #[test]
    fn panel_rows_start_with_a_marker_and_the_name_and_align_their_columns() {
        let mut current = branch("main", Some("origin/main"), "");
        current.is_current = true;
        let mut elsewhere = branch("topic", Some("origin/topic"), "ahead 1");
        elsewhere.in_other_worktree = true;
        let plain = branch("a-much-longer-branch", None, "");

        let text = branch_lines(&[current, elsewhere, plain]);
        let lines: Vec<&str> = text.lines().collect();

        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("* main "), "{}", lines[0]);
        assert!(lines[1].starts_with("+ topic "), "{}", lines[1]);
        assert!(
            lines[2].starts_with("  a-much-longer-branch "),
            "{}",
            lines[2]
        );
        assert!(lines[0].contains("[origin/main]"));
        assert!(lines[1].contains("[origin/topic: ahead 1]"));
        // The date column lines up whatever the width of the columns before it.
        let date_at = |line: &str| line.find("2 days ago").unwrap();
        assert_eq!(date_at(lines[0]), date_at(lines[1]));
        assert_eq!(date_at(lines[1]), date_at(lines[2]));
        assert!(lines.iter().all(|line| line.ends_with("a subject")));
        for (line, name) in lines.iter().zip(["main", "topic", "a-much-longer-branch"]) {
            assert_eq!(parse_branch_name(line), Some(name));
        }
    }

    #[test]
    fn parse_branch_name_reads_panel_rows_and_plain_names() {
        assert_eq!(
            parse_branch_name("* main  [origin/main]  now  tip"),
            Some("main")
        );
        assert_eq!(parse_branch_name("+ develop  now  msg"), Some("develop"));
        assert_eq!(
            parse_branch_name("  remotes/origin/x  1 day ago  rename a -> b"),
            Some("remotes/origin/x")
        );
        // The multi-repo panel lists bare names.
        assert_eq!(parse_branch_name("feature/foo"), Some("feature/foo"));
        assert_eq!(parse_branch_name("   "), None);
    }

    #[test]
    fn no_branches_make_an_empty_panel() {
        assert_eq!(branch_lines(&[]), "");
        assert!(branch_names(&[]).is_empty());
    }
}
