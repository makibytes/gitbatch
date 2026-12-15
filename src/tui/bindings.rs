//! The key map: which key means what, as plain data.
//!
//! Every hotkey of the repo list, the panels, the help popup and the confirm
//! dialog is defined in this file and nowhere else. The functions here are
//! pure (`KeyCode` in, action out), so a binding can be unit-tested without
//! an `App`; `keys.rs` only *applies* the resulting actions.
//!
//! Bindings are fixed on purpose — they are not user-configurable.
//!
//! Modifier handling is not done here: `App::handle_key` drops Ctrl/Alt
//! chords before any of these functions run (see [`is_text_input`]), so
//! Ctrl+P can never be mistaken for `p`.

use crossterm::event::{KeyCode, KeyModifiers};

use super::state::PanelKind;

/// Whether a character key carries text rather than a command chord.
///
/// Ctrl/Alt chords (Ctrl+P, Alt+D, …) must never fall through to the plain
/// letter they share a key with — otherwise Ctrl+P would pull, Ctrl+F fetch
/// and, in worktree mode, Ctrl+D remove a worktree. Windows reports AltGr as
/// Ctrl+Alt together, and an AltGr character (`@`, `{`, `\` on many layouts)
/// is genuine text, so that combination passes.
pub(super) fn is_text_input(mods: KeyModifiers) -> bool {
    !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        || mods.contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

// ── Navigation (shared by the repo list, panels and the help popup) ──────────

/// Cursor/scroll movement. One definition, so `j`/`k`/`g`/`G`/PgUp/PgDn mean
/// the same thing everywhere something scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Nav {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

pub(super) fn nav_for(code: KeyCode) -> Option<Nav> {
    Some(match code {
        KeyCode::Up | KeyCode::Char('k') => Nav::Up,
        KeyCode::Down | KeyCode::Char('j') => Nav::Down,
        // lazygit's `,` `.` (page) and `<` `>` (top/bottom).
        KeyCode::PageUp | KeyCode::Char(',') => Nav::PageUp,
        KeyCode::PageDown | KeyCode::Char('.') => Nav::PageDown,
        KeyCode::Home | KeyCode::Char('<') => Nav::Top,
        KeyCode::End | KeyCode::Char('>') => Nav::Bottom,
        _ => return None,
    })
}

// ── Repo list ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Nav(Nav),
    Quit,
    Help,
    /// Clear the current row's result marker.
    Escape,
    MessageLeft,
    MessageRight,
    /// Re-read every repo's status now (otherwise: every 30 s).
    Refresh,
    /// `/`: filter the repo list by name.
    Filter,
    /// Shift+↑/↓: extend a selection over a range of rows.
    RangeUp,
    RangeDown,
    ToggleSelect,
    SelectAll,
    ClearSelection,
    /// `Enter`: run the current mode on the selection.
    Run,
    CycleMode,
    ToggleSort,
    Fetch,
    Pull,
    Push,
    Commit,
    /// New branch — or new worktree, in worktree mode.
    NewBranch,
    /// `T`: tag HEAD in every selected repo (lazygit's key for tags).
    NewTag,
    SetUpstream,
    ResetToUpstream,
    StashPush,
    StashPop,
    StashDrop,
    OpenBranches,
    OpenInfo,
    OpenCommits,
    ToggleWorktrees,
    RemoveWorktree,
    LockWorktree,
    PruneWorktrees,
    OpenLazygit,
}

pub(super) fn action_for(code: KeyCode, mods: KeyModifiers, worktree_mode: bool) -> Option<Action> {
    // Range selection works on repos, not worktree rows: there, Shift+arrow
    // is an ordinary move.
    if mods.contains(KeyModifiers::SHIFT) && !worktree_mode {
        match code {
            KeyCode::Up => return Some(Action::RangeUp),
            KeyCode::Down => return Some(Action::RangeDown),
            _ => {}
        }
    }
    if let Some(nav) = nav_for(code) {
        return Some(Action::Nav(nav));
    }
    Some(match code {
        KeyCode::Char('q' | 'Q') => Action::Quit,
        KeyCode::Char('?') => Action::Help,
        KeyCode::Esc => Action::Escape,
        KeyCode::Left | KeyCode::Char('h') => Action::MessageLeft,
        KeyCode::Right | KeyCode::Char('l') => Action::MessageRight,
        KeyCode::Char('R') => Action::Refresh,
        KeyCode::Char('/') => Action::Filter,
        KeyCode::Char(' ') => Action::ToggleSelect,
        KeyCode::Char('a') => Action::SelectAll,
        KeyCode::Char('A') => Action::ClearSelection,
        KeyCode::Enter => Action::Run,
        KeyCode::Char('m') => Action::CycleMode,
        KeyCode::Char('t') => Action::ToggleSort,
        KeyCode::Char('f') => Action::Fetch,
        KeyCode::Char('p') => Action::Pull,
        KeyCode::Char('P') => Action::Push,
        KeyCode::Char('c') => Action::Commit,
        KeyCode::Char('n') => Action::NewBranch,
        KeyCode::Char('T') => Action::NewTag,
        KeyCode::Char('u') => Action::SetUpstream,
        KeyCode::Char('U') => Action::ResetToUpstream,
        // Stash keys are lazygit's: `s` stash, `g` pop, `d` drop.
        KeyCode::Char('s') => Action::StashPush,
        KeyCode::Char('g') => Action::StashPop,
        KeyCode::Char('b') => Action::OpenBranches,
        KeyCode::Char('i') => Action::OpenInfo,
        KeyCode::Char('v') => Action::OpenCommits,
        KeyCode::Char('W') => Action::ToggleWorktrees,
        // `d` is "remove worktree" in worktree mode, "drop stash" otherwise.
        KeyCode::Char('d') if worktree_mode => Action::RemoveWorktree,
        KeyCode::Char('d') => Action::StashDrop,
        KeyCode::Char('L') if worktree_mode => Action::LockWorktree,
        KeyCode::Char('X') if worktree_mode => Action::PruneWorktrees,
        KeyCode::Tab => Action::OpenLazygit,
        _ => return None,
    })
}

// ── Panels (branches / status / commit log) ───────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PanelAction {
    Nav(Nav),
    Close,
    NewBranch,
    Checkout,
    Delete,
    ForceDelete,
}

/// Keys inside an open panel. Anything not listed here is swallowed, so
/// repo-list hotkeys never fire behind the popup.
pub(super) fn panel_action_for(code: KeyCode, kind: PanelKind) -> Option<PanelAction> {
    if let Some(nav) = nav_for(code) {
        return Some(PanelAction::Nav(nav));
    }
    let branches = kind == PanelKind::Branches;
    Some(match code {
        KeyCode::Esc | KeyCode::Char('q') => PanelAction::Close,
        KeyCode::Char('n') if branches => PanelAction::NewBranch,
        KeyCode::Char('c' | ' ') if branches => PanelAction::Checkout,
        KeyCode::Char('d') if branches => PanelAction::Delete,
        KeyCode::Char('D') if branches => PanelAction::ForceDelete,
        _ => return None,
    })
}

// ── Help popup ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HelpAction {
    Nav(Nav),
    Close,
}

pub(super) fn help_action_for(code: KeyCode) -> Option<HelpAction> {
    if let Some(nav) = nav_for(code) {
        return Some(HelpAction::Nav(nav));
    }
    match code {
        KeyCode::Esc | KeyCode::Char('?' | 'q') => Some(HelpAction::Close),
        _ => None,
    }
}

// ── Confirm dialog ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfirmReply {
    No,
    Yes,
    /// `H`: the "hard" variant of a reset (only meaningful for resets).
    Hard,
}

pub(super) fn confirm_reply_for(code: KeyCode) -> Option<ConfirmReply> {
    match code {
        KeyCode::Esc | KeyCode::Char('n' | 'N') => Some(ConfirmReply::No),
        KeyCode::Char('y' | 'Y') | KeyCode::Enter => Some(ConfirmReply::Yes),
        KeyCode::Char('H') => Some(ConfirmReply::Hard),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_keys_are_the_same_in_every_context() {
        let table = [
            (KeyCode::Up, Nav::Up),
            (KeyCode::Char('k'), Nav::Up),
            (KeyCode::Down, Nav::Down),
            (KeyCode::Char('j'), Nav::Down),
            (KeyCode::PageUp, Nav::PageUp),
            (KeyCode::PageDown, Nav::PageDown),
            (KeyCode::Char(','), Nav::PageUp),
            (KeyCode::Char('.'), Nav::PageDown),
            (KeyCode::Home, Nav::Top),
            (KeyCode::Char('<'), Nav::Top),
            (KeyCode::End, Nav::Bottom),
            (KeyCode::Char('>'), Nav::Bottom),
        ];
        for (code, nav) in table {
            assert_eq!(nav_for(code), Some(nav), "{code:?}");
            assert_eq!(
                action_for(code, KeyModifiers::NONE, false),
                Some(Action::Nav(nav)),
                "{code:?}"
            );
            assert_eq!(
                panel_action_for(code, PanelKind::Info),
                Some(PanelAction::Nav(nav)),
                "{code:?}"
            );
            assert_eq!(
                help_action_for(code),
                Some(HelpAction::Nav(nav)),
                "{code:?}"
            );
        }
    }

    #[test]
    fn repo_list_bindings() {
        let table = [
            (KeyCode::Char('q'), Action::Quit),
            (KeyCode::Char('Q'), Action::Quit),
            (KeyCode::Char('?'), Action::Help),
            (KeyCode::Esc, Action::Escape),
            (KeyCode::Left, Action::MessageLeft),
            (KeyCode::Char('h'), Action::MessageLeft),
            (KeyCode::Right, Action::MessageRight),
            (KeyCode::Char('l'), Action::MessageRight),
            (KeyCode::Char('R'), Action::Refresh),
            (KeyCode::Char('/'), Action::Filter),
            (KeyCode::Char(' '), Action::ToggleSelect),
            (KeyCode::Char('a'), Action::SelectAll),
            (KeyCode::Char('A'), Action::ClearSelection),
            (KeyCode::Enter, Action::Run),
            (KeyCode::Char('m'), Action::CycleMode),
            (KeyCode::Char('t'), Action::ToggleSort),
            (KeyCode::Char('f'), Action::Fetch),
            (KeyCode::Char('p'), Action::Pull),
            (KeyCode::Char('P'), Action::Push),
            (KeyCode::Char('c'), Action::Commit),
            (KeyCode::Char('n'), Action::NewBranch),
            (KeyCode::Char('T'), Action::NewTag),
            (KeyCode::Char('u'), Action::SetUpstream),
            (KeyCode::Char('U'), Action::ResetToUpstream),
            (KeyCode::Char('s'), Action::StashPush),
            (KeyCode::Char('g'), Action::StashPop),
            (KeyCode::Char('b'), Action::OpenBranches),
            (KeyCode::Char('i'), Action::OpenInfo),
            (KeyCode::Char('v'), Action::OpenCommits),
            (KeyCode::Char('W'), Action::ToggleWorktrees),
            (KeyCode::Tab, Action::OpenLazygit),
        ];
        for (code, action) in table {
            for worktree_mode in [false, true] {
                assert_eq!(
                    action_for(code, KeyModifiers::NONE, worktree_mode),
                    Some(action),
                    "{code:?} (worktree mode: {worktree_mode})"
                );
            }
        }
    }

    #[test]
    fn worktree_keys_only_exist_in_worktree_mode() {
        let table = [
            (KeyCode::Char('L'), Action::LockWorktree),
            (KeyCode::Char('X'), Action::PruneWorktrees),
        ];
        for (code, action) in table {
            assert_eq!(
                action_for(code, KeyModifiers::NONE, true),
                Some(action),
                "{code:?}"
            );
            assert_eq!(
                action_for(code, KeyModifiers::NONE, false),
                None,
                "{code:?}"
            );
        }
    }

    /// `d` is lazygit's drop (stash) and, in worktree mode, "remove worktree".
    #[test]
    fn d_is_stash_drop_except_in_worktree_mode() {
        assert_eq!(
            action_for(KeyCode::Char('d'), KeyModifiers::NONE, false),
            Some(Action::StashDrop)
        );
        assert_eq!(
            action_for(KeyCode::Char('d'), KeyModifiers::NONE, true),
            Some(Action::RemoveWorktree)
        );
    }

    /// The old stash keys (`S`/`O`/`D`) and the old jump keys (`G`) are gone
    /// with no aliases: `D` is lazygit's "reset" menu, so leaving it as a
    /// destructive stash-drop would be a trap for anyone coming from there.
    #[test]
    fn retired_keys_are_unbound_in_every_context() {
        for code in [
            KeyCode::Char('S'),
            KeyCode::Char('O'),
            KeyCode::Char('D'),
            KeyCode::Char('G'),
        ] {
            for worktree_mode in [false, true] {
                assert_eq!(
                    action_for(code, KeyModifiers::NONE, worktree_mode),
                    None,
                    "{code:?}"
                );
            }
            assert_eq!(nav_for(code), None, "{code:?}");
            assert_eq!(help_action_for(code), None, "{code:?}");
        }
        // `g` used to jump to the top; it is stash-pop now and must not
        // navigate anywhere (list, panels or help).
        assert_eq!(nav_for(KeyCode::Char('g')), None);
        assert_eq!(
            panel_action_for(KeyCode::Char('g'), PanelKind::Branches),
            None
        );
        assert_eq!(help_action_for(KeyCode::Char('g')), None);
    }

    /// Panels only interpret their own keys: the repo-list stash keys must
    /// not leak through while a panel is open.
    #[test]
    fn stash_keys_are_swallowed_by_panels() {
        for code in [KeyCode::Char('s'), KeyCode::Char('g'), KeyCode::Char('d')] {
            let in_text_panel = panel_action_for(code, PanelKind::Info);
            assert_eq!(in_text_panel, None, "{code:?}");
        }
    }

    #[test]
    fn shift_arrows_select_a_range_but_only_in_the_repo_list() {
        let shift = KeyModifiers::SHIFT;
        assert_eq!(action_for(KeyCode::Up, shift, false), Some(Action::RangeUp));
        assert_eq!(
            action_for(KeyCode::Down, shift, false),
            Some(Action::RangeDown)
        );
        // Worktree rows have no selection: Shift+arrow is a plain move there.
        assert_eq!(
            action_for(KeyCode::Up, shift, true),
            Some(Action::Nav(Nav::Up))
        );
        assert_eq!(
            action_for(KeyCode::Down, shift, true),
            Some(Action::Nav(Nav::Down))
        );
        // Without Shift they are ordinary moves.
        assert_eq!(
            action_for(KeyCode::Up, KeyModifiers::NONE, false),
            Some(Action::Nav(Nav::Up))
        );
        // Shift+Left/Right are not bound to anything special.
        assert_eq!(
            action_for(KeyCode::Left, shift, false),
            Some(Action::MessageLeft)
        );
    }

    #[test]
    fn unbound_keys_do_nothing() {
        for code in [
            KeyCode::Char('z'),
            KeyCode::Char('x'),
            KeyCode::F(5),
            KeyCode::Backspace,
        ] {
            assert_eq!(
                action_for(code, KeyModifiers::NONE, false),
                None,
                "{code:?}"
            );
        }
    }

    #[test]
    fn branch_panel_keys_are_ignored_in_text_panels() {
        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('c'),
            KeyCode::Char(' '),
            KeyCode::Char('d'),
            KeyCode::Char('D'),
        ] {
            assert!(
                panel_action_for(code, PanelKind::Branches).is_some(),
                "{code:?}"
            );
            assert_eq!(panel_action_for(code, PanelKind::Info), None, "{code:?}");
            assert_eq!(panel_action_for(code, PanelKind::Commits), None, "{code:?}");
        }
        // Close works everywhere; repo-list hotkeys are swallowed.
        for kind in [PanelKind::Branches, PanelKind::Info, PanelKind::Commits] {
            assert_eq!(
                panel_action_for(KeyCode::Esc, kind),
                Some(PanelAction::Close)
            );
            assert_eq!(
                panel_action_for(KeyCode::Char('q'), kind),
                Some(PanelAction::Close)
            );
            assert_eq!(panel_action_for(KeyCode::Char('p'), kind), None);
            assert_eq!(panel_action_for(KeyCode::Char('P'), kind), None);
        }
    }

    #[test]
    fn confirm_and_help_keys() {
        assert_eq!(confirm_reply_for(KeyCode::Esc), Some(ConfirmReply::No));
        assert_eq!(
            confirm_reply_for(KeyCode::Char('n')),
            Some(ConfirmReply::No)
        );
        assert_eq!(
            confirm_reply_for(KeyCode::Char('y')),
            Some(ConfirmReply::Yes)
        );
        assert_eq!(confirm_reply_for(KeyCode::Enter), Some(ConfirmReply::Yes));
        assert_eq!(
            confirm_reply_for(KeyCode::Char('H')),
            Some(ConfirmReply::Hard)
        );
        assert_eq!(confirm_reply_for(KeyCode::Char('x')), None);

        for code in [KeyCode::Esc, KeyCode::Char('?'), KeyCode::Char('q')] {
            assert_eq!(help_action_for(code), Some(HelpAction::Close), "{code:?}");
        }
        assert_eq!(help_action_for(KeyCode::Char('p')), None);
    }

    #[test]
    fn altgr_counts_as_text_but_ctrl_and_alt_alone_do_not() {
        assert!(is_text_input(KeyModifiers::NONE));
        assert!(is_text_input(KeyModifiers::SHIFT));
        assert!(!is_text_input(KeyModifiers::CONTROL));
        assert!(!is_text_input(KeyModifiers::ALT));
        assert!(is_text_input(KeyModifiers::CONTROL | KeyModifiers::ALT));
    }
}
