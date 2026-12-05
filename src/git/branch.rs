//! Branch listing: a single `git for-each-ref` call parsed into rows.
//!
//! `git branch -a -vv` is meant for people: its columns shift with the
//! longest name, the tracking bracket is free text and the SHA is padded to
//! 40 characters. `for-each-ref` takes an explicit format, so the fields
//! below arrive separated by a character that cannot occur in them.

/// Unit separator between the fields; `%1f` is how `--format` spells it.
pub(super) const FORMAT: &str = "%(HEAD)%1f%(refname)%1f%(symref)%1f%(upstream:short)%1f\
%(upstream:track,nobracket)%1f%(committerdate:relative)%1f%(worktreepath)%1f%(contents:subject)";

const FIELD_SEPARATOR: char = '\u{1f}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    /// `main` for a local branch, `remotes/origin/main` for a remote-tracking
    /// one (the form `git branch -a` prints, which the panel's actions expect).
    pub name: String,
    pub is_remote: bool,
    /// Checked out in the repository directory the listing was taken in.
    pub is_current: bool,
    /// Checked out in a *different* worktree.
    pub in_other_worktree: bool,
    /// Short upstream ref (`origin/main`) of a local branch.
    pub upstream: Option<String>,
    /// `ahead 1, behind 2`, `gone`, or empty when in sync / untracked.
    pub track: String,
    /// Relative date of the tip commit (`2 days ago`).
    pub date: String,
    pub subject: String,
}

/// Parse the output of `git for-each-ref --format=FORMAT refs/heads
/// refs/remotes`. Symbolic refs (`origin/HEAD`) are dropped. Local branches
/// come first, each group keeping git's order (the caller sorts by date).
pub fn parse_branches(output: &str) -> Vec<BranchInfo> {
    let mut branches: Vec<BranchInfo> = output.lines().filter_map(parse_line).collect();
    branches.sort_by_key(|branch| branch.is_remote);
    branches
}

fn parse_line(line: &str) -> Option<BranchInfo> {
    let mut fields = line.splitn(8, FIELD_SEPARATOR);
    let head = fields.next()?;
    let refname = fields.next()?;
    let symref = fields.next()?;
    let upstream = fields.next()?;
    let track = fields.next()?;
    let date = fields.next()?;
    let worktree = fields.next()?;
    let subject = fields.next()?;

    if !symref.is_empty() {
        return None;
    }
    let (name, is_remote) = match refname.strip_prefix("refs/heads/") {
        Some(local) => (local.to_string(), false),
        None => (
            format!("remotes/{}", refname.strip_prefix("refs/remotes/")?),
            true,
        ),
    };
    let is_current = head == "*";
    Some(BranchInfo {
        name,
        is_remote,
        is_current,
        in_other_worktree: !is_current && !worktree.is_empty(),
        upstream: (!upstream.is_empty()).then(|| upstream.to_string()),
        track: track.to_string(),
        date: date.to_string(),
        subject: subject.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(
        head: &str,
        refname: &str,
        symref: &str,
        upstream: &str,
        track: &str,
        worktree: &str,
    ) -> String {
        [
            head,
            refname,
            symref,
            upstream,
            track,
            "2 days ago",
            worktree,
            "the subject",
        ]
        .join(&FIELD_SEPARATOR.to_string())
    }

    #[test]
    fn locals_come_first_and_keep_gits_order() {
        let output = [
            line(" ", "refs/remotes/origin/new", "", "", "", ""),
            line("*", "refs/heads/main", "", "origin/main", "", "/src/app"),
            line(
                " ",
                "refs/heads/feature/x",
                "",
                "origin/feature/x",
                "ahead 1, behind 2",
                "",
            ),
            line(" ", "refs/remotes/origin/old", "", "", "", ""),
        ]
        .join("\n");

        let names: Vec<_> = parse_branches(&output)
            .into_iter()
            .map(|b| b.name)
            .collect();

        assert_eq!(
            names,
            [
                "main",
                "feature/x",
                "remotes/origin/new",
                "remotes/origin/old"
            ]
        );
    }

    #[test]
    fn fields_are_decoded() {
        let output = [
            line("*", "refs/heads/main", "", "origin/main", "", "/src/app"),
            line(
                " ",
                "refs/heads/topic",
                "",
                "origin/topic",
                "gone",
                "/src/app.topic",
            ),
            line(" ", "refs/heads/plain", "", "", "", ""),
        ]
        .join("\n");

        let branches = parse_branches(&output);

        assert!(branches[0].is_current && !branches[0].in_other_worktree);
        assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
        assert!(!branches[1].is_current && branches[1].in_other_worktree);
        assert_eq!(branches[1].track, "gone");
        assert_eq!(branches[2].upstream, None);
        assert_eq!(
            (branches[2].date.as_str(), branches[2].subject.as_str()),
            ("2 days ago", "the subject")
        );
    }

    #[test]
    fn symbolic_remote_heads_are_dropped() {
        let output = line(
            " ",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            "",
            "",
            "",
        );
        assert!(parse_branches(&output).is_empty());
    }

    #[test]
    fn a_subject_may_contain_anything_but_the_separator() {
        let mut row = line(" ", "refs/heads/a", "", "", "", "");
        row = row.replace("the subject", "rename a -> b | [x] \t ok");

        assert_eq!(parse_branches(&row)[0].subject, "rename a -> b | [x] \t ok");
    }

    #[test]
    fn garbage_and_empty_output_yield_nothing() {
        assert!(parse_branches("").is_empty());
        assert!(parse_branches("not a ref line").is_empty());
        assert!(parse_branches(&line(" ", "refs/tags/v1", "", "", "", "")).is_empty());
    }
}
