[![MIT License](https://img.shields.io/badge/license-MIT-brightgreen.svg)](/LICENSE) [![CI](https://github.com/makibytes/gitbatch/actions/workflows/ci.yml/badge.svg)](https://github.com/makibytes/gitbatch/actions/workflows/ci.yml)

## gitbatch

Managing multiple git repositories is easier than ever. I (*was*) often end up working on many directories and manually pulling updates etc. To make this routine faster, I created a simple tool to handle this job. Although the focus is batch jobs, you can still do de facto micro management of your git repositories (e.g *add/reset, stash, commit etc.*). And for the more complex stuff, you can always open lazygit from within gitbatch.

![gitbatch demo](.github/assets/gitbatch-demo.gif)

## Installation

Download the latest release artifact from the [GitHub Releases page](https://github.com/makibytes/gitbatch/releases/latest), then extract and place the binary on your `PATH`.

Release artifacts include binaries for `linux` (amd64/arm64, fully static), `darwin` (amd64/arm64), and `windows` (amd64).

> **Windows:** the Windows binary is released, and CI builds it and runs the test suite on Windows (a non-blocking job, green so far). The TUI itself has not been tried interactively on Windows, though. The in-app credentials dialog hands git a small POSIX shell script (`GIT_ASKPASS`), so it can only work where git can run `sh` scripts (Git for Windows bundles one); if it doesn't, configure a credential helper instead.

Example (macOS/Linux):
```bash
# 1) Download the archive for your OS/architecture from the latest release page
# 2) Extract it
tar -xzf gitbatch_<version>_<os>_<arch>.tar.gz

# 3) Move binary to PATH
chmod +x gitbatch
sudo mv gitbatch /usr/local/bin/gitbatch
```

Windows:
1. Download the `windows` release artifact from [Releases](https://github.com/makibytes/gitbatch/releases/latest).
2. Extract `gitbatch.exe`.
3. Add its directory to your `PATH`.

From source (for developers and advanced users):
1. install a recent version of Rust 
2. run `cargo install --path .`

gitbatch requires a `git` binary on `PATH` — version 2.30 or newer (for `--force-if-includes`, used by force-push). The optional `Tab` handoff needs [lazygit](https://github.com/jesseduffield/lazygit) installed.

## Use

Run `gitbatch` from the parent directory of your git repositories. The TUI starts in **pull** mode and fetches all repositories automatically.

```bash
gitbatch                          # scan current directory
gitbatch -d ~/src                 # scan a specific directory
gitbatch -d ~/src -r 2            # scan recursively (depth 2)
gitbatch --no-fetch               # don't fetch all remotes at startup
gitbatch --theme light            # force the light palette (auto | dark | light)
gitbatch -q                       # quick mode: batch pull without TUI
gitbatch -q -m merge              # quick mode: batch merge
gitbatch -m push                  # start TUI in push mode
gitbatch --trace                  # append git command traces to gitbatch.log
gitbatch --help                   # show all options
```

Quick mode exits with a non-zero status if at least one repository operation fails. Repositories without an upstream branch are reported as `skipped (no upstream)` for pull/merge/rebase rather than counted as failures; progress is shown on stderr when it is a terminal.

`-r` is the number of directory levels scanned below each path (`-r 0` and `-r 1` both mean the immediate children). Hidden directories and common dependency trees (`node_modules`, `target`, `vendor`, `venv`, …) are not descended into, but a hidden directory that is itself a repository (such as `~/.dotfiles`) is still found.

### Key bindings

Where gitbatch does the same thing as [lazygit](https://github.com/jesseduffield/lazygit), it uses lazygit's key (`<` `>` `,` `.` `/` `s` `g` `d` `T`, Shift+arrows). Where the function differs, gitbatch keeps its own. The keys are fixed, not configurable.

| Key | Action |
| --- | --- |
| `j` / `k`, `↑` / `↓` | Move cursor |
| `,` / `.`, `PgUp` / `PgDn` | Jump by 10 rows |
| `<` / `>`, `Home` / `End` | Jump to top / bottom |
| `h` / `l`, `←` / `→` | Scroll message column |
| `/` | Filter repositories by name (live; `Enter` keeps the filter, `Esc` clears it) |
| `R` | Refresh all repositories now (otherwise every 30 s) |
| `Space` | Select / deselect repository |
| `Shift+↑` / `Shift+↓` | Select a range of repositories |
| `Enter` | Run on the selection, or on the current repo if nothing is selected |
| `a` / `A` | Select all visible / clear selection **and** all result markers |
| `m` | Cycle mode: `Pull → Merge → Rebase → Push → Pull` |
| `f` | Fetch current repository |
| `p` | Pull current repository (fast-forward) |
| `P` | Push current repository |
| `b` | Branches panel (local and remote branches) |
| `i` | Info panel (short `git status`) |
| `v` | Commit log panel |
| `c` | Commit prompt |
| `n` | New branch prompt (also inside the branches panel), or new worktree branch in worktree mode |
| `T` | Tag prompt: create the same tag in every selected repo — annotated by default, or tick *lightweight tag* for a local-only one (see [Tags](#tags)) |
| `u` | Set upstream tracking branch (e.g. `origin` or `origin/main`) |
| `U` | Reset to upstream — confirm with `y` (mixed) or `H` (hard) |
| `s` / `g` / `d` | Stash push / pop / drop (drop asks for confirmation) |
| `W` | Toggle worktree mode |
| `d` / `L` / `X` | Remove worktree / lock-unlock worktree / prune worktrees (in worktree mode; `d` is stash drop outside it) |
| `t` | Toggle sorting by name / last commit time |
| `Tab` | Open lazygit for the selected repository |
| `Esc` | Clear the filter, then a result marker; closes panels and dialogs |
| `?` | Toggle help |
| `q` / `Ctrl+C` | Quit (`q` closes an open panel first) |

Ctrl/Alt combinations never trigger a command. `Ctrl+C` always quits.

**The filter** narrows the list to repositories whose name contains the text (case-insensitive). Batch actions only ever touch what is visible: `a` selects visible repositories, and repositories you selected earlier but have filtered out are ignored until the filter is cleared (the title bar shows `selected:2 (+1 hidden)`).

Inside the branches panel: `Space`/`c` checkout, `n` new branch, `d` delete, `D` force-delete. The panel lists local branches followed by remote branches, each group with the most recently committed branch first. Every row shows the branch (`*` = checked out here, `+` = checked out in another worktree), its upstream with ahead/behind counts such as `[origin/main: ahead 1]`, the age of its last commit and that commit's subject. Remote branches that are already tracked by a local branch are hidden (the tracking info on the local line covers them). Checking out a remote branch creates a local tracking branch; `d` on a remote branch deletes it on the remote. When several repos are selected, panels show the branches common to all of them and every action fans out over the whole selection — destructive ones after a confirmation dialog.

### Mode cycle

The `m` key cycles through git operations:

1. **Pull (FF)** — `git pull --ff-only` — merge only if it's a fast-forward (safe default; fails visibly if branches diverged)
2. **Merge** — `git merge @{upstream}` — create a merge commit from upstream
3. **Rebase** — `git pull --rebase` — rebase local commits on upstream (linear history)
4. **Push** — `git push --follow-tags` — push local commits to remote, together with the annotated tags that point at them (with a confirmation dialog for `--force` if rejected). If the branch has no upstream yet, gitbatch pushes with `-u` so the remote branch is created and tracking is set — create a branch locally and simply push to publish it.

Fetch is not part of the cycle: gitbatch fetches all repositories automatically at startup. Use `f` for an on-demand fetch of the current/selected repos, or `-q -m fetch` for a headless fetch.

### Worktree mode

Press `W` to switch the overview into **worktree mode**. Repositories that share a common Git directory are grouped into a single worktree family so you can inspect the main worktree and linked worktrees together.

Available worktree actions:

- `n` — create a new linked worktree: enter a branch name — an existing local branch is checked out, otherwise a new one is created from HEAD
- `d` — remove the selected linked worktree (asks for confirmation; the main worktree can't be removed)
- `L` — lock or unlock the selected linked worktree
- `X` — prune stale worktree metadata

When you type a branch name in the worktree prompt, gitbatch prefills the path with a sibling directory named `<repo>.<branch-sanitized>`, for example `myproject.feature-auth`.

Each checkout of a repository gets its own row, labelled `[main]` or `[directory]` and followed by *that* checkout's branch (with ahead/behind counts); its changes marker and last commit message are the checkout's own too. A repository that is found through several of its checkouts is listed once. The rows are re-read together with the periodic refresh.

The info panel (`i`) also reflects the selected worktree.

### Configuration

Configuration is stored at `$XDG_CONFIG_HOME/gitbatch/config.yml` (macOS: `~/Library/Application Support/gitbatch/config.yml`). On first run gitbatch writes a fully commented template there; every setting is optional, and command-line flags override the file. Unknown keys are rejected with an error naming the file, so a typo like `auto-stash:` can't silently do nothing.

```yaml
# Directories to scan (used when no -d flag is given)
paths:
  - ~/projects
  - ~/work/repos

mode: pull          # default mode: pull | merge | rebase | push (fetch is quick-mode-only)
recursion: 1        # directory scan depth
quick: false        # start in quick mode by default
trace: false        # append git command traces to gitbatch.log
auto_stash: false   # stash a dirty tree before pull/merge/rebase, restore after
fetch_on_start: true  # fetch all remotes when the TUI starts (--no-fetch turns it off)
refresh_interval: 30  # seconds between status refreshes; 0 = only on R (otherwise >= 5)
fetch_interval: 0     # seconds between repeated fetches; 0 = only at startup (otherwise >= 60)
theme: auto         # colour palette: auto | dark | light (--theme overrides it)
```

`~` at the start of a path is expanded; directories that don't exist are reported when the TUI starts. With `fetch_interval` set, repositories that fall behind during a session are queued for pulling just like after the startup fetch.

### Colours

gitbatch has a dark and a light palette and picks the one that fits your terminal: at startup it asks the terminal for its background colour (the OSC 11 query that most current terminals answer: kitty, Alacritty, WezTerm, iTerm2, GNOME Terminal, Konsole, macOS Terminal, Windows Terminal ≥ 1.22, tmux ≥ 3.4, …). If the terminal doesn't answer, gitbatch assumes dark. Override the guess with `theme: dark` / `theme: light` in the config file or `--theme dark` / `--theme light` on the command line. The light palette is meant for light backgrounds; set it explicitly if auto-detection is wrong (for example through some SSH or multiplexer setups).

Every colour carries one meaning, in both palettes:

| Colour | Meaning | Where |
|--------|---------|-------|
| violet | gitbatch itself, your selection | title bar, column and popup headers, notices, repos selected for a batch (`●`) |
| green | success | `✓` |
| red | error | `✗`, `?` credentials needed, `!` push rejected, warnings |
| orange | conflict | `⚠` active or predicted merge conflicts |
| gold | local work to push | `~` uncommitted/unpushed changes, `↖` ahead counts, the **PUSH** badge |
| blue | incoming | `↘` behind counts, the **PULL**, **MERGE** and **REBASE** badges |
| cyan | running | spinner, rows being worked on |
| gray | nothing to act on | network failures, no upstream, hints |

The mode badge in the bottom-left corner says which way commits travel: blue for the modes that bring commits in, gold for the one that sends yours out. The three blues differ in lightness, so they stay apart even without colour vision: the more a mode rewrites history, the darker the blue — PULL (fast-forward only) is light, MERGE is mid blue, REBASE is deep indigo.

The row under the cursor is one tinted bar (violet-grey) with bold text. The text keeps its status colour, so a row doesn't change colour when you move onto it.

All text colours reach at least 4.5:1 contrast (WCAG AA) on typical dark (black, `#1e1e1e`, Nord) and light (white, Solarized cream, light grey) backgrounds, and the cursor bar. The palettes are generated in OKLCH (one hue per meaning, lightness solved per theme) and checked by the test suite.

gitbatch uses 24-bit colour when the terminal announces it (`COLORTERM=truecolor`, or on Windows). Otherwise, for example in macOS Terminal.app or over SSH without `COLORTERM`, it falls back to the nearest colours of the 256-colour palette. Set [`NO_COLOR`](https://no-color.org) to drop colours entirely; the cursor row is then shown in reverse video.

## Error handling

Failures show per-repo with a categorized icon and color, plus the git message in the row:

- **🔐 Authentication**: `?` icon (red) — a credentials prompt opens and the operation is retried via `GIT_ASKPASS`
- **⚠️ Conflicts**: orange — merge/rebase conflicts detected, use lazygit (`Tab`) to resolve
- **🔄 Non-FF push**: `!` icon (red) — a force-push confirmation dialog opens
- **📡 Network**: gray — connection/timeout/unreachable-host failures
- everything else: red with the git output inline

### Conflict resolution

When `git pull` or `git merge` results in conflicts:

1. Conflicts are highlighted with the ⚠ icon and orange color
2. The info panel (`i`) shows the working-tree state
3. Press `Tab` to open lazygit for detailed conflict resolution
4. After resolving in lazygit, return and press `Enter` to retry

### Force-push safety

When a push is rejected as non-fast-forward, a force-push confirmation dialog opens automatically. Confirm with `y` / `Enter`, or cancel with `n` / `Esc`. Use this **only when intentional** — force-push overwrites remote history. The retry uses `--force-with-lease --force-if-includes`, so it still refuses if the remote moved again after your last fetch — even gitbatch's own background fetch — rather than overwriting an unseen commit.

### Batch confirmation

`P` (push) over more than one selected repo opens a confirmation naming the repo count first (e.g. "Push to 12 remotes") — a multi-repo push, the one operation that changes what's on the remote, never fires without you seeing its scope. `Enter`, `p`, and `f` fan out immediately regardless of selection size: fetch/pull/merge/rebase only read from the remote and write locally, so a bad result is a local, cheaply-reverted mistake, not something that touches the remote.

### Reset operations

Press `U` to reset the current (or all selected) repositories to upstream:

- `y` / `Enter` — `git reset --mixed @{upstream}` — keep changes, unstage commits
- `H` — `git reset --hard @{upstream}` — discard all local changes and commits

Repos without an upstream are skipped automatically.

### Auto-stash

With `auto_stash: true` in the config, pull/merge/rebase on a dirty repository automatically runs `git stash push --include-untracked` first and `git stash pop` afterwards:

- on success the result message ends with `auto-stash restored`
- if the pop conflicts, or if the stash stack changed underneath the operation (e.g. you stashed something else manually while it was running), the stash entry (`gitbatch auto-stash`) is kept rather than risk popping the wrong one — the message says so, resolve manually; the stash badge `{N}` marks the repo
- if the operation itself fails, the stash is restored the same way
- a clean tree never creates a stash entry in the first place, so a stale "dirty" reading can never pop a stash you made yourself
- untracked files are stashed too, so pull/rebase/merge can proceed on trees with new files

Note: `a` (select-all) has its own, more conservative safety gating — a repo with incoming changes that overlap the dirty tree still isn't auto-selected; auto-stash only comes into play once you run the operation.

### Tags

`T` opens a prompt for a tag name and an optional description and creates that tag in every selected repo (or just the current one when nothing is selected). gitbatch follows git's own conventions:

- **Annotated** tags (the default) are for releases and are shared. The description becomes the tag message; left empty, the tag name is used as the message. `Tab` moves between the name, the description and the checkbox.
- **Lightweight** tags are for temporary, local use. Tick the *lightweight tag* checkbox (`Tab` to it, `Space`) and the description is ignored — it keeps its text, so unticking brings it back — and a plain `git tag <name>` is made.

Push mode runs `git push --follow-tags`, which sends **annotated tags only**; gitbatch never pushes lightweight tags. A repo with annotated tags that haven't been pushed shows `tag v1.2.0 to push` in the status bar. Only tags created in this gitbatch session are tracked that way. `--follow-tags` itself is broader: it sends every annotated tag the remote is missing that is reachable from the pushed branch, including ones made earlier or elsewhere — they just don't count as "something to push" on their own. Pull and fetch are unchanged (git has no "annotated tags only" fetch filter); if a push is refused because the tag already exists on the remote, gitbatch reports it and does not offer a force-push.

Cherry-picks are not built into gitbatch — press `Tab` to handle them interactively in lazygit.

### Follow-up modes

Some actions are usually followed by the same next step, so when a batch of them has finished in every repo gitbatch keeps the repos that succeeded selected and switches to the matching mode — `Enter` then carries on:

| After | Next mode |
| --- | --- |
| `T` annotated tag | Push |
| `c` commit | Push |
| `n` new branch | Push (publishes it with `-u`) |
| checkout in the branches panel or prompt | Pull |
| `T` lightweight tag | — (nothing changes) |

Repos where the action failed keep their `✗` and drop out of the selection; if every repo failed, nothing changes. With nothing selected (the action ran on the current repo only) just the mode switches. A mode you pick yourself while the batch is still running is kept. Push to more than one repo still asks for confirmation first.

## For git power users

### Recommended workflows

**Daily sync (safe default)**

1. Start `gitbatch -d ~/projects -r 2`
2. gitbatch fetches every repo automatically at startup; repos that can fast-forward cleanly are pre-selected (`●`) for you
3. Mode is "Pull (FF)" by default — press `Enter` and it pulls every selected repo immediately
4. Verify results: green `✓`, orange `⚠` for conflicts, red `✗` for FF failures
5. Press `m` → "Merge" or "Rebase" for diverged branches, reselect with `Space`/`a` and retry

**Feature branch cleanup**: press `W` for worktree mode, `X` to prune dead worktrees, `L` to lock/unlock, then commit and `P` to push.

**Staged release**: select only your staging repos with `Space`, switch to "Push" mode, `Enter`, verify results are clean — then repeat for the production repos. Test with a subset first; the best batch operation is one you can undo.

**Batch release**: select the repos with `Space`/`a`, press `T`, type `v1.2.0` and `Enter` — every selected repo is tagged and gitbatch switches to push mode with the same repos still selected. `Enter`, then `y` at the confirmation, pushes the commits and the new tags.

**Batch branch management**: select repos with `Space`, press `b` — the panel shows the branches **common** to all selected repos. `n` creates and checks out the same branch everywhere; later `d` on that branch deletes it everywhere (destructive variants always ask for confirmation first).

### Error recovery

- **Red ✗** (e.g. `no tracking information`): press `u` to set an upstream directly (accepts `origin` or `origin/branch`, works across all selected repos), or `Tab` for lazygit diagnosis
- **Gray ✗** (network): check connectivity, then `f` to retry the fetch
- **Amber ⚠** (conflicts): `Tab` → resolve in lazygit → `git merge --continue` / `git rebase --continue` → back in gitbatch press `Enter` to retry
- **`?`** (auth): the credentials prompt opens automatically and retries; if it fails again, check SSH keys or token permissions
- **`!`** (force-push): review whether you really intend to rewrite history before confirming
- **Bad merge**: press `U` — `y` for a mixed reset (keeps your changes), `H` for a hard reset (discards them) — or `Tab` for surgical history editing in lazygit

### Visual indicators

| Icon | Meaning |
|------|---------|
| ` ` (space) | Idle |
| `●` | Selected — will run on Enter (violet) |
| `⠋` | Working (cyan) |
| `✓` | Success (green) |
| `✗` | Failed (red; gray = network problem) |
| `⚠` | Merge/rebase conflict, active or predicted (orange) |
| `~` | Local changes — uncommitted or unpushed, safe to pull (gold) |
| `?` | Credentials needed (red) |
| `!` | Force-push requires confirmation (red) |
| `!` (gray) | Startup auto-fetch failed; `f` retries, `A` clears |

| Branch indicator | Meaning |
|------------------|---------|
| `↖3` | 3 commits ahead (to push), gold |
| `↘2` | 2 commits behind (to pull), blue |
| `↖1 ↘1` | Diverged |
| gray row | No upstream set |

### Pro tips

- `t` toggles sorting between name and last commit time — use commit-time sort to find stale repos
- `h` / `l` (or `←` / `→`) scroll the message column to read long error messages
- `/` narrows the list while you type; `Shift+↓` then extends a selection over the rows you can see
- `a` then a glance at the `●` count is a quick sanity check before a mass operation; `A` clears the selection and all result markers in one stroke
- `v` opens the commit log panel — check what you're about to push before switching to push mode
- Stash workflow: `s` stash → pull → `g` pop — or set `auto_stash: true` and let gitbatch do exactly this around every pull/merge/rebase
- On a slow network, start with `--no-fetch` (or `fetch_on_start: false`) and press `f` on just the repos you care about
- Select first, review, then press `Enter` — don't run blindly, and verify before force-pushes, hard resets, and batch deletes

### Debugging

Run with `--trace` (or `trace: true` in the config) and gitbatch appends every git invocation to `gitbatch.log` in the current directory:

```
[1718123456] cwd=/home/user/projects/repo1 code=0 cmd=git fetch --prune output=From github.com:user/repo1
```

## Credits

- [ratatui](https://github.com/ratatui/ratatui) and [crossterm](https://github.com/crossterm-rs/crossterm) for the terminal user interface
- [clap](https://github.com/clap-rs/clap) for command-line flags & options
- [tokio](https://github.com/tokio-rs/tokio) for async runtime
- [serde](https://github.com/serde-rs/serde) for configuration management
- [lazygit](https://github.com/jesseduffield/lazygit) for everything gitbatch hands off
- the original Go [gitbatch](https://github.com/makibytes/gitbatch-legacy) by Thorsten Hirsch and Ibrahim Serdar Acikgoz, which this project reimplements

## License

[MIT](/LICENSE) — Copyright (c) 2026 [Maki Bytes UG](https://github.com/makibytes)
