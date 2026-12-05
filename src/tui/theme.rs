//! Layout constants, icons and the colour palette.

use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier},
};

// ── Constants ─────────────────────────────────────────────────────────────────

pub(super) const MIN_WIDTH: u16 = 50;
pub(super) const MIN_HEIGHT: u16 = 8;
pub(super) const TICK_MS: u64 = 80;
pub(super) const PAGE_JUMP: isize = 10;

/// Minimum column budget the status bar's center status (repo/branch/dirty
/// info) must keep after the mode badge and the right-hand key hint. Below
/// this, `fit_hint` steps down to a shorter hint tier instead of letting the
/// center status get squeezed to nothing.
pub(super) const STATUS_CENTER_FLOOR: usize = 20;

pub(super) const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
pub(super) const ICON_QUEUED: &str = "●";
pub(super) const ICON_SUCCESS: &str = "✓";
pub(super) const ICON_FAIL: &str = "✗";
pub(super) const ICON_CONFLICT: &str = "⚠";
pub(super) const ICON_LOCAL: &str = "~";
pub(super) const ICON_AHEAD: &str = "↖";
pub(super) const ICON_BEHIND: &str = "↘";
pub(super) const ICON_CURSOR: &str = "›";

pub(super) const SYM_PULL: &str = "↓";
pub(super) const SYM_MERGE: &str = "↣";
pub(super) const SYM_REBASE: &str = "↯";
pub(super) const SYM_PUSH: &str = "↑";
pub(super) const SYM_FETCH: &str = "↺";

// ── Color palette ─────────────────────────────────────────────────────────────

pub(super) const C_BORDER: Color = Color::Rgb(70, 70, 90);
pub(super) const C_TITLE_BG: Color = Color::Rgb(62, 35, 150);
pub(super) const C_TITLE_FG: Color = Color::White;
/// Column header of the repo table: the title bar's purple, as text.
pub(super) const C_HEADER_FG: Color = C_TITLE_BG;

pub(super) const C_MODE_PULL_BG: Color = Color::Rgb(21, 101, 192);
pub(super) const C_MODE_MERGE_BG: Color = Color::Rgb(0, 150, 136);
pub(super) const C_MODE_REBASE_BG: Color = Color::Rgb(46, 125, 50);
pub(super) const C_MODE_PUSH_BG: Color = Color::Rgb(230, 190, 40);
pub(super) const C_MODE_FETCH_BG: Color = Color::Rgb(21, 101, 192);
pub(super) const C_MODE_DARK_FG: Color = Color::Rgb(27, 27, 27);
pub(super) const C_MODE_LIGHT_FG: Color = Color::White;

pub(super) const C_SUCCESS_FG: Color = Color::Rgb(102, 187, 106);
pub(super) const C_FAIL_FG: Color = Color::Rgb(239, 83, 80);
pub(super) const C_QUEUED_FG: Color = Color::Rgb(66, 165, 245);
pub(super) const C_WORKING_FG: Color = Color::Rgb(38, 198, 218);
pub(super) const C_CONFLICT_FG: Color = Color::Rgb(180, 115, 55);
pub(super) const C_LOCAL_FG: Color = Color::Rgb(255, 213, 79);
pub(super) const C_NO_UPSTREAM_FG: Color = Color::Rgb(110, 110, 130);
pub(super) const C_CREDS_FG: Color = Color::Rgb(171, 71, 188);
pub(super) const C_HELP_FG: Color = Color::Rgb(140, 140, 160);
pub(super) const C_DIM_FG: Color = Color::Rgb(90, 90, 110);
pub(super) const C_NET_FG: Color = Color::Rgb(130, 140, 150);

pub(super) const C_SEL_DEFAULT_BG: Color = Color::Rgb(21, 101, 192);
pub(super) const C_SEL_SUCCESS_BG: Color = Color::Rgb(27, 94, 32);
pub(super) const C_SEL_FAIL_BG: Color = Color::Rgb(183, 28, 28);
pub(super) const C_SEL_CONFLICT_BG: Color = Color::Rgb(120, 68, 0);
pub(super) const C_SEL_LOCAL_BG: Color = Color::Rgb(130, 100, 0);
pub(super) const C_SEL_NO_UPSTREAM_BG: Color = Color::Rgb(55, 55, 70);
pub(super) const C_SEL_CREDS_BG: Color = Color::Rgb(74, 20, 140);
pub(super) const C_SEL_WORKING_BG: Color = Color::Rgb(0, 105, 120);
pub(super) const C_SEL_QUEUED_BG: Color = Color::Rgb(13, 71, 161);

pub(super) const C_POPUP_BG: Color = Color::Rgb(18, 18, 28);
pub(super) const C_POPUP_BORDER: Color = Color::Rgb(100, 60, 200);
pub(super) const C_POPUP_TITLE: Color = Color::Rgb(180, 140, 255);
pub(super) const C_SECTION_HDR: Color = Color::Rgb(130, 100, 230);
pub(super) const C_KEY_FG: Color = Color::Rgb(100, 180, 255);
pub(super) const C_BRANCH_CUR: Color = Color::Rgb(77, 182, 172);
pub(super) const C_GAUGE_FG: Color = Color::Rgb(100, 60, 200);
pub(super) const C_GAUGE_BG: Color = Color::Rgb(40, 35, 55);

pub(super) const C_AHEAD_FG: Color = Color::Rgb(102, 217, 131); // vibrant green — commits to push
pub(super) const C_BEHIND_FG: Color = Color::Rgb(255, 183, 77); // amber — commits to pull
pub(super) const C_AGE_FG: Color = Color::Rgb(95, 95, 115); // muted — relative age column
pub(super) const C_NOTICE_FG: Color = Color::Rgb(179, 157, 219); // lavender — transient status-bar notice

// ── Colour support ────────────────────────────────────────────────────────────

/// What the terminal can show. The palette above is written in RGB; rather
/// than threading a capability through every style, the finished frame is
/// downgraded once per draw by [`ColorSupport::apply`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ColorSupport {
    TrueColor,
    /// The xterm 256-colour palette (macOS Terminal.app, plain `xterm-256color`).
    Indexed,
    /// `NO_COLOR` (<https://no-color.org>): no colours, bold/reverse only.
    Mono,
}

impl ColorSupport {
    pub(super) fn detect() -> Self {
        let var = |name| std::env::var(name).ok();
        Self::from_env(
            var("NO_COLOR").as_deref(),
            var("COLORTERM").as_deref(),
            var("TERM").as_deref(),
            cfg!(windows),
        )
    }

    /// Pure core of [`detect`](Self::detect). Terminals that do support 24-bit
    /// colour announce it with `COLORTERM`; Windows terminals don't set it but
    /// all current ones handle it, so Windows is assumed capable.
    fn from_env(
        no_color: Option<&str>,
        colorterm: Option<&str>,
        term: Option<&str>,
        windows: bool,
    ) -> Self {
        let announces_truecolor = colorterm.is_some_and(|v| {
            v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit")
        }) || term
            .is_some_and(|v| v.contains("truecolor") || v.contains("direct"));
        if no_color.is_some_and(|v| !v.is_empty()) {
            Self::Mono
        } else if announces_truecolor || windows {
            Self::TrueColor
        } else {
            Self::Indexed
        }
    }

    /// Rewrite every colour in `buf` for this terminal.
    pub(super) fn apply(self, buf: &mut Buffer) {
        if self == Self::TrueColor {
            return;
        }
        for cell in &mut buf.content {
            match self {
                Self::TrueColor => {}
                Self::Indexed => {
                    cell.fg = indexed(cell.fg);
                    cell.bg = indexed(cell.bg);
                }
                Self::Mono => {
                    // The cursor row is marked by its background colour (and
                    // a `›`); keep it visible as reverse video.
                    if is_selection_bg(cell.bg) {
                        cell.modifier |= Modifier::REVERSED;
                    }
                    cell.fg = Color::Reset;
                    cell.bg = Color::Reset;
                }
            }
        }
    }
}

fn is_selection_bg(color: Color) -> bool {
    [
        C_SEL_DEFAULT_BG,
        C_SEL_SUCCESS_BG,
        C_SEL_FAIL_BG,
        C_SEL_CONFLICT_BG,
        C_SEL_LOCAL_BG,
        C_SEL_NO_UPSTREAM_BG,
        C_SEL_CREDS_BG,
        C_SEL_WORKING_BG,
        C_SEL_QUEUED_BG,
    ]
    .contains(&color)
}

fn indexed(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => Color::Indexed(nearest_xterm_256(r, g, b)),
        other => other,
    }
}

/// Nearest entry of the xterm 256-colour palette: the 6×6×6 colour cube
/// (indices 16–231) or the 24-step grey ramp (232–255), whichever is closer.
fn nearest_xterm_256(r: u8, g: u8, b: u8) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let nearest_level = |v: u8| {
        (0..6)
            .min_by_key(|&i| (LEVELS[i] - i32::from(v)).abs())
            .unwrap_or(0)
    };
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let distance = |(cr, cg, cb): (i32, i32, i32)| {
        (cr - i32::from(r)).pow(2) + (cg - i32::from(g)).pow(2) + (cb - i32::from(b)).pow(2)
    };
    let cube_distance = distance((LEVELS[ri], LEVELS[gi], LEVELS[bi]));

    let average = (i32::from(r) + i32::from(g) + i32::from(b)) / 3;
    let grey_step = ((average - 8 + 5) / 10).clamp(0, 23);
    let grey = 8 + 10 * grey_step;
    if distance((grey, grey, grey)) < cube_distance {
        u8::try_from(232 + grey_step).unwrap_or(255)
    } else {
        u8::try_from(16 + 36 * ri + 6 * gi + bi).unwrap_or(255)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{layout::Rect, style::Style};

    use super::*;

    #[test]
    fn colour_support_follows_the_environment() {
        let support = |no_color, colorterm, term, windows| {
            ColorSupport::from_env(no_color, colorterm, term, windows)
        };
        assert_eq!(
            support(None, Some("truecolor"), Some("xterm-256color"), false),
            ColorSupport::TrueColor
        );
        assert_eq!(
            support(None, Some("24bit"), None, false),
            ColorSupport::TrueColor
        );
        assert_eq!(
            support(None, None, Some("xterm-direct"), false),
            ColorSupport::TrueColor
        );
        assert_eq!(
            support(None, None, Some("xterm-256color"), false),
            ColorSupport::Indexed
        );
        assert_eq!(support(None, None, None, true), ColorSupport::TrueColor);
        // NO_COLOR wins over everything, but only when non-empty (per the spec).
        assert_eq!(
            support(Some("1"), Some("truecolor"), None, true),
            ColorSupport::Mono
        );
        assert_eq!(
            support(Some(""), Some("truecolor"), None, false),
            ColorSupport::TrueColor
        );
    }

    #[test]
    fn rgb_maps_to_the_nearest_xterm_colour() {
        assert_eq!(nearest_xterm_256(0, 0, 0), 16);
        assert_eq!(nearest_xterm_256(255, 255, 255), 231);
        assert_eq!(nearest_xterm_256(255, 0, 0), 196);
        assert_eq!(nearest_xterm_256(0, 0, 255), 21);
        assert_eq!(nearest_xterm_256(95, 135, 175), 16 + 36 + 6 * 2 + 3);
        // Greys prefer the finer 24-step ramp over the coarse cube.
        assert_eq!(nearest_xterm_256(128, 128, 128), 244);
        assert_eq!(nearest_xterm_256(12, 12, 20), 233);
    }

    fn painted(style: Style) -> Buffer {
        let area = Rect::new(0, 0, 2, 1);
        let mut buf = Buffer::empty(area);
        buf.set_string(0, 0, "ab", style);
        buf
    }

    #[test]
    fn truecolor_leaves_the_frame_alone() {
        let mut buf = painted(Style::default().fg(C_FAIL_FG).bg(C_POPUP_BG));
        ColorSupport::TrueColor.apply(&mut buf);
        assert_eq!(buf[(0, 0)].fg, C_FAIL_FG);
        assert_eq!(buf[(0, 0)].bg, C_POPUP_BG);
    }

    #[test]
    fn indexed_replaces_rgb_and_keeps_named_colours() {
        let mut buf = painted(Style::default().fg(C_FAIL_FG).bg(Color::White));
        ColorSupport::Indexed.apply(&mut buf);
        assert!(matches!(buf[(0, 0)].fg, Color::Indexed(_)));
        assert_eq!(buf[(0, 0)].bg, Color::White);
    }

    #[test]
    fn mono_strips_colour_and_marks_the_selection_with_reverse_video() {
        let mut buf = painted(
            Style::default()
                .fg(C_FAIL_FG)
                .bg(C_SEL_FAIL_BG)
                .add_modifier(Modifier::BOLD),
        );
        ColorSupport::Mono.apply(&mut buf);
        let cell = &buf[(0, 0)];
        assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
        assert!(cell.modifier.contains(Modifier::REVERSED | Modifier::BOLD));

        // Other backgrounds (title bar, popups) are just dropped.
        let mut buf = painted(Style::default().bg(C_POPUP_BG));
        ColorSupport::Mono.apply(&mut buf);
        assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));
    }
}
