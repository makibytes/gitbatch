//! Layout constants, icons and the colour palette.

use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier},
};

use crate::{config::ThemeChoice, mode::Mode};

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

// ── Colour palettes ───────────────────────────────────────────────────────────
//
// Colours are named for what they *mean*, never for their hue, and each
// meaning has exactly one hue, so the table, the status bar, the help legend
// and the README can't disagree:
//
//   accent    violet  gitbatch itself and your interaction: headers, popup
//                     titles, notices, rows selected for a batch (`●`)
//   ok        green   `✓`
//   error     red     `✗`, `?` (credentials), `!` (push rejected), warnings
//   conflict  orange  `⚠`, active or predicted merge conflicts
//   local     gold    `~` local changes, `↖` commits to push, the PUSH badge
//   incoming  blue    `↘` commits to pull, the PULL/MERGE/REBASE badges
//   working   cyan    spinner, running operations
//   muted     grey    network failure, no upstream, hints
//
// Two palettes exist because a colour that reads on black fails on white
// (yellow on white is 1.4:1). Each value was generated in OKLCH — fixed hue
// per meaning, lightness solved per theme — until it reached WCAG AA (4.5:1)
// on the darkest/lightest terminal backgrounds in common use *and* on the
// cursor bar. The tests below keep it that way.
//
// The cursor row is one tinted bar (`cursor_bg`); the text keeps its status
// colour, so a row never changes colour when the cursor moves onto it.

/// Everything that differs between a dark and a light terminal.
pub(super) struct Palette {
    /// Popup and loading-screen background.
    pub(super) surface: Color,
    /// Body text on `surface`, and bold keys / names.
    pub(super) text: Color,
    /// Secondary text: key descriptions, key hints, the status bar's hints.
    pub(super) hint: Color,
    /// Faint text: "more above", counters, the age column.
    pub(super) dim: Color,
    /// Table border and rules.
    pub(super) border: Color,
    pub(super) popup_border: Color,
    /// Background of the row under the cursor.
    pub(super) cursor_bg: Color,
    pub(super) accent: Color,
    /// Column headers of the repo table.
    pub(super) header: Color,
    pub(super) ok: Color,
    pub(super) error: Color,
    pub(super) conflict: Color,
    pub(super) local: Color,
    pub(super) incoming: Color,
    pub(super) working: Color,
    pub(super) muted: Color,
}

pub(super) static DARK: Palette = Palette {
    surface: hex(0x0e0e18),      // oklch(0.17 0.02 285)
    text: hex(0xe7e7ee),         // oklch(0.93 0.01 285)
    hint: hex(0xaaabb9),         // oklch(0.74 0.02 285)
    dim: hex(0x848592),          // oklch(0.62 0.02 285)
    border: hex(0x6c6c80),       // oklch(0.55 0.03 285)
    popup_border: hex(0x705dc8), // oklch(0.55 0.16 288)
    cursor_bg: hex(0x3f3c5d),    // oklch(0.375 0.055 288)
    accent: hex(0xb3a6ff),       // oklch(0.77 0.13 290)
    header: hex(0xb3a6ff),
    ok: hex(0x69d67e),       // oklch(0.79 0.16 148)
    error: hex(0xff8a83),    // oklch(0.74 0.16 25)
    conflict: hex(0xfb9f44), // oklch(0.78 0.15 62)
    local: hex(0xf5d240),    // oklch(0.87 0.16 95)
    incoming: hex(0x80c5ff), // oklch(0.80 0.12 245)
    working: hex(0x4cd9d2),  // oklch(0.81 0.12 190)
    muted: hex(0xababb5),    // oklch(0.70 0.015 285)
};

pub(super) static LIGHT: Palette = Palette {
    surface: hex(0xf6f6fb),      // oklch(0.975 0.006 285)
    text: hex(0x1e1e29),         // oklch(0.24 0.02 285)
    hint: hex(0x62626f),         // oklch(0.50 0.02 285)
    dim: hex(0x888896),          // oklch(0.64 0.02 285)
    border: hex(0xa4a4b4),       // oklch(0.72 0.03 285)
    popup_border: hex(0x7d70ce), // oklch(0.60 0.14 288)
    cursor_bg: hex(0xe4e3ff),    // oklch(0.925 0.04 288)
    accent: hex(0x5d41b1),       // oklch(0.47 0.17 290)
    header: TITLE_BG,            // the title bar's purple, as text
    ok: hex(0x09762f),           // oklch(0.50 0.14 148)
    error: hex(0xbe222a),        // oklch(0.52 0.19 25)
    conflict: hex(0xa05101),     // oklch(0.54 0.15 55)
    local: hex(0x796502),        // oklch(0.54 0.115 95)
    incoming: hex(0x005bb3),     // oklch(0.48 0.16 255)
    working: hex(0x027275),      // oklch(0.51 0.10 198)
    muted: hex(0x65656f),        // oklch(0.52 0.015 285)
};

const fn hex(rgb: u32) -> Color {
    Color::Rgb(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    )
}

// Identical in both themes: they are filled chips with their own text colour.

/// Title bar. White on this violet is 11:1.
pub(super) const TITLE_BG: Color = hex(0x3e2396);
pub(super) const TITLE_FG: Color = WHITE;

/// Text on the filled chips. Explicit RGB rather than the terminal's ANSI
/// "white"/"black", which a terminal colour scheme is free to remap — and
/// these sit on fills that don't change with it.
const WHITE: Color = hex(0xffffff);
const INK: Color = hex(0x1b1b1b);

/// The mode badge says which way commits travel: incoming modes are blue,
/// outgoing PUSH is the gold of "local work to push". The three incoming
/// blues differ in *lightness*, so they stay apart in greyscale and for
/// colour-blind users: the more a mode rewrites your history, the darker the
/// blue. PULL (fast-forward only) is the lightest, MERGE adds a commit,
/// REBASE rewrites them.
pub(super) struct Badge {
    pub(super) bg: Color,
    pub(super) fg: Color,
}

pub(super) const BADGE_PULL: Badge = Badge {
    bg: hex(0x77c9f3), // oklch(0.80 0.10 232)
    fg: INK,
};
pub(super) const BADGE_MERGE: Badge = Badge {
    bg: hex(0x0871c9), // oklch(0.545 0.16 252)
    fg: WHITE,
};
pub(super) const BADGE_REBASE: Badge = Badge {
    bg: hex(0x1f348d), // oklch(0.37 0.15 268)
    fg: WHITE,
};
pub(super) const BADGE_PUSH: Badge = Badge {
    bg: hex(0xf0c630), // oklch(0.84 0.16 92)
    fg: INK,
};

/// "Terminal too small" screen.
pub(super) const ALERT_BG: Color = hex(0x961414);
pub(super) const ALERT_FG: Color = WHITE;

/// The badge of `mode`. Fetch (headless-only) is incoming like pull.
pub(super) const fn badge(mode: Mode) -> &'static Badge {
    match mode {
        Mode::Pull | Mode::Fetch => &BADGE_PULL,
        Mode::Merge => &BADGE_MERGE,
        Mode::Rebase => &BADGE_REBASE,
        Mode::Push => &BADGE_PUSH,
    }
}

// ── Theme detection ───────────────────────────────────────────────────────────

/// The palette for `choice`. `Auto` asks the terminal for its background
/// colour (OSC 11) and falls back to dark when it doesn't answer — most
/// terminals are dark, and a terminal that can't be queried (the Linux
/// console, GNU screen, a pipe) is far more often dark than light.
///
/// Must run *before* the terminal is switched to raw mode and the alternate
/// screen: the query reads its reply from the terminal itself, and the TUI's
/// own event reader would race it for those bytes.
pub(super) fn palette_for(choice: ThemeChoice, colors: ColorSupport) -> &'static Palette {
    pick_palette(choice, colors, || {
        terminal_colorsaurus::theme_mode(terminal_colorsaurus::QueryOptions::default()).ok()
    })
}

/// Pure core of [`palette_for`]; `query` is only called when it can matter.
fn pick_palette(
    choice: ThemeChoice,
    colors: ColorSupport,
    query: impl FnOnce() -> Option<terminal_colorsaurus::ThemeMode>,
) -> &'static Palette {
    match choice {
        ThemeChoice::Dark => &DARK,
        ThemeChoice::Light => &LIGHT,
        // `NO_COLOR` draws no colours at all, so there is nothing to choose
        // (and nothing to gain from a terminal round trip).
        ThemeChoice::Auto if colors == ColorSupport::Mono => &DARK,
        ThemeChoice::Auto => match query() {
            Some(terminal_colorsaurus::ThemeMode::Light) => &LIGHT,
            Some(terminal_colorsaurus::ThemeMode::Dark) | None => &DARK,
        },
    }
}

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
    color == DARK.cursor_bg || color == LIGHT.cursor_bg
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
        let mut buf = painted(Style::default().fg(DARK.error).bg(DARK.surface));
        ColorSupport::TrueColor.apply(&mut buf);
        assert_eq!(buf[(0, 0)].fg, DARK.error);
        assert_eq!(buf[(0, 0)].bg, DARK.surface);
    }

    #[test]
    fn indexed_replaces_rgb_and_keeps_named_colours() {
        let mut buf = painted(Style::default().fg(DARK.error).bg(Color::White));
        ColorSupport::Indexed.apply(&mut buf);
        assert!(matches!(buf[(0, 0)].fg, Color::Indexed(_)));
        assert_eq!(buf[(0, 0)].bg, Color::White);
    }

    #[test]
    fn mono_strips_colour_and_marks_the_selection_with_reverse_video() {
        let mut buf = painted(
            Style::default()
                .fg(DARK.error)
                .bg(DARK.cursor_bg)
                .add_modifier(Modifier::BOLD),
        );
        ColorSupport::Mono.apply(&mut buf);
        let cell = &buf[(0, 0)];
        assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
        assert!(cell.modifier.contains(Modifier::REVERSED | Modifier::BOLD));

        // The light theme's cursor bar is recognised too.
        let mut buf = painted(Style::default().bg(LIGHT.cursor_bg));
        ColorSupport::Mono.apply(&mut buf);
        assert!(buf[(0, 0)].modifier.contains(Modifier::REVERSED));

        // Other backgrounds (title bar, popups) are just dropped.
        let mut buf = painted(Style::default().bg(DARK.surface));
        ColorSupport::Mono.apply(&mut buf);
        assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));
    }

    // ── Palette quality ───────────────────────────────────────────────────

    type Rgb = (u8, u8, u8);

    fn rgb(color: Color) -> Rgb {
        match color {
            Color::Rgb(r, g, b) => (r, g, b),
            other => panic!("palettes use RGB colours only, not {other:?}"),
        }
    }

    fn linear(channel: u8) -> f64 {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// WCAG relative luminance.
    fn luminance((r, g, b): Rgb) -> f64 {
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    /// WCAG contrast ratio, 1 (identical) to 21 (black on white).
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// OKLab coordinates: distances in this space follow perceived difference.
    fn oklab((r, g, b): Rgb) -> [f64; 3] {
        let (r, g, b) = (linear(r), linear(g), linear(b));
        let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
        let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
        let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
        [
            0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
            1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
            0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
        ]
    }

    fn distance(a: Rgb, b: Rgb) -> f64 {
        let (a, b) = (oklab(a), oklab(b));
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    /// The RGB value of an xterm-256 colour-cube or grey-ramp index.
    fn xterm_rgb(index: u8) -> Rgb {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        if index >= 232 {
            let grey = 8 + 10 * (index - 232);
            (grey, grey, grey)
        } else {
            let i = usize::from(index - 16);
            (LEVELS[i / 36], LEVELS[i / 6 % 6], LEVELS[i % 6])
        }
    }

    fn quantised(color: Color) -> (u8, Rgb) {
        let (r, g, b) = rgb(color);
        let index = nearest_xterm_256(r, g, b);
        (index, xterm_rgb(index))
    }

    /// The terminal backgrounds each palette must read on: pure black, a
    /// typical editor grey and Nord for the dark one; white, Solarized
    /// Light's cream and a light grey for the light one.
    fn backgrounds(palette: &Palette) -> [Rgb; 3] {
        if std::ptr::eq(palette, &DARK) {
            [(0, 0, 0), (30, 30, 30), (46, 52, 64)]
        } else {
            [(255, 255, 255), (253, 246, 227), (238, 238, 238)]
        }
    }

    fn palettes() -> [(&'static str, &'static Palette); 2] {
        [("dark", &DARK), ("light", &LIGHT)]
    }

    /// The colours that carry a meaning (or are read as text on the table).
    fn status_colours(p: &Palette) -> [(&'static str, Color); 8] {
        [
            ("accent", p.accent),
            ("ok", p.ok),
            ("error", p.error),
            ("conflict", p.conflict),
            ("local", p.local),
            ("incoming", p.incoming),
            ("working", p.working),
            ("muted", p.muted),
        ]
    }

    #[test]
    fn every_colour_with_a_meaning_is_readable_on_its_themes_backgrounds_and_cursor_bar() {
        for (theme, p) in palettes() {
            let cursor = rgb(p.cursor_bg);
            let readable = status_colours(p).into_iter().chain([
                ("header", p.header),
                ("hint", p.hint),
                ("text", p.text),
            ]);
            for (name, colour) in readable {
                for background in backgrounds(p).into_iter().chain([cursor]) {
                    let ratio = contrast(rgb(colour), background);
                    assert!(
                        ratio >= 4.5,
                        "{theme} {name} on {background:?}: {ratio:.2}:1 (AA needs 4.5)"
                    );
                }
            }
        }
    }

    #[test]
    fn popups_are_readable_on_their_own_surface() {
        for (theme, p) in palettes() {
            let surface = rgb(p.surface);
            let ratio = |c: Color| contrast(rgb(c), surface);
            assert!(ratio(p.text) >= 7.0, "{theme} text {:.2}", ratio(p.text));
            for (name, colour) in status_colours(p).into_iter().chain([("hint", p.hint)]) {
                assert!(ratio(colour) >= 4.5, "{theme} {name} {:.2}", ratio(colour));
            }
            assert!(ratio(p.dim) >= 3.0, "{theme} dim {:.2}", ratio(p.dim));
            // A border is not text, but it is the popup's only edge on a
            // terminal whose background is nearly the surface colour.
            assert!(
                ratio(p.popup_border) >= 3.0,
                "{theme} popup border {:.2}",
                ratio(p.popup_border)
            );
        }
    }

    #[test]
    fn faint_text_and_borders_stay_visible_on_every_background() {
        for (theme, p) in palettes() {
            for background in backgrounds(p) {
                let dim = contrast(rgb(p.dim), background);
                let border = contrast(rgb(p.border), background);
                assert!(dim >= 3.0, "{theme} dim on {background:?}: {dim:.2}");
                assert!(
                    border >= 2.0,
                    "{theme} border on {background:?}: {border:.2}"
                );
            }
        }
    }

    #[test]
    fn the_cursor_bar_stands_out_from_every_background() {
        for (theme, p) in palettes() {
            for background in backgrounds(p) {
                let d = distance(rgb(p.cursor_bg), background);
                assert!(d >= 0.04, "{theme} cursor bar on {background:?}: {d:.3}");
            }
        }
    }

    #[test]
    fn the_header_purple_is_the_title_bars_in_light_mode_and_readable_in_dark_mode() {
        assert_eq!(LIGHT.header, TITLE_BG);
        // The title bar's purple on black is 1.9:1, which is what made the
        // header unreadable in dark mode.
        assert!(contrast(rgb(TITLE_BG), (0, 0, 0)) < 2.5);
        assert!(contrast(rgb(DARK.header), (0, 0, 0)) >= 7.0);
    }

    #[test]
    fn colours_with_different_meanings_are_easy_to_tell_apart() {
        for (theme, p) in palettes() {
            let colours = status_colours(p);
            for (i, (a, ca)) in colours.iter().enumerate() {
                for (b, cb) in &colours[i + 1..] {
                    let d = distance(rgb(*ca), rgb(*cb));
                    assert!(d >= 0.08, "{theme}: {a} and {b} are only {d:.3} apart");
                }
            }
        }
    }

    #[test]
    fn the_256_colour_fallback_keeps_them_distinct_and_still_legible() {
        // The 256-colour cube is coarse (6 levels per channel), so this is a
        // degraded mode: 3:1, not the 4.5:1 the true-colour palettes reach.
        for (theme, p) in palettes() {
            let colours = status_colours(p);
            let indices: Vec<u8> = colours.iter().map(|(_, c)| quantised(*c).0).collect();
            let mut unique = indices.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), indices.len(), "{theme}: {indices:?}");

            let cursor = quantised(p.cursor_bg).1;
            for (name, colour) in colours {
                for background in backgrounds(p) {
                    let background =
                        xterm_rgb(nearest_xterm_256(background.0, background.1, background.2));
                    for on in [background, cursor] {
                        let ratio = contrast(quantised(colour).1, on);
                        assert!(ratio >= 3.0, "{theme} {name} on {on:?}: {ratio:.2}");
                    }
                }
            }
        }
    }

    #[test]
    fn badges_are_readable_and_the_incoming_blues_differ_in_lightness() {
        for mode in [
            Mode::Pull,
            Mode::Merge,
            Mode::Rebase,
            Mode::Push,
            Mode::Fetch,
        ] {
            let chip = badge(mode);
            let ratio = contrast(rgb(chip.fg), rgb(chip.bg));
            assert!(ratio >= 4.5, "{mode}: {ratio:.2}:1");
        }
        let title = contrast(rgb(TITLE_FG), rgb(TITLE_BG));
        assert!(title >= 7.0, "title bar {title:.2}:1");

        // The more a mode rewrites history, the darker its blue, with clear
        // steps so the three can't be mistaken for each other.
        let lightness = |mode| oklab(rgb(badge(mode).bg))[0];
        let (pull, merge, rebase) = (
            lightness(Mode::Pull),
            lightness(Mode::Merge),
            lightness(Mode::Rebase),
        );
        assert!(pull - merge >= 0.2, "pull {pull:.2} vs merge {merge:.2}");
        assert!(
            merge - rebase >= 0.15,
            "merge {merge:.2} vs rebase {rebase:.2}"
        );
        for (a, b) in [(Mode::Pull, Mode::Merge), (Mode::Merge, Mode::Rebase)] {
            assert!(distance(rgb(badge(a).bg), rgb(badge(b).bg)) >= 0.15);
        }
        // Outgoing is gold, not a blue; fetch is incoming like pull.
        assert_eq!(rgb(badge(Mode::Fetch).bg), rgb(badge(Mode::Pull).bg));
        assert!(oklab(rgb(badge(Mode::Push).bg))[2] > 0.0);
        assert!(oklab(rgb(badge(Mode::Pull).bg))[2] < 0.0);
    }

    #[test]
    fn auto_theme_follows_the_terminal_and_falls_back_to_dark() {
        use terminal_colorsaurus::ThemeMode;

        let pick = |choice, colors, answer| pick_palette(choice, colors, || answer);
        let truecolor = ColorSupport::TrueColor;
        assert!(std::ptr::eq(
            pick(ThemeChoice::Auto, truecolor, Some(ThemeMode::Light)),
            &LIGHT
        ));
        assert!(std::ptr::eq(
            pick(ThemeChoice::Auto, truecolor, Some(ThemeMode::Dark)),
            &DARK
        ));
        // A terminal that doesn't answer is assumed dark.
        assert!(std::ptr::eq(
            pick(ThemeChoice::Auto, truecolor, None),
            &DARK
        ));
        // The 256-colour fallback is detected the same way.
        assert!(std::ptr::eq(
            pick(
                ThemeChoice::Auto,
                ColorSupport::Indexed,
                Some(ThemeMode::Light)
            ),
            &LIGHT
        ));
    }

    #[test]
    fn an_explicit_theme_never_asks_the_terminal() {
        let never = || -> Option<terminal_colorsaurus::ThemeMode> {
            panic!("the terminal must not be queried");
        };
        let truecolor = ColorSupport::TrueColor;
        assert!(std::ptr::eq(
            pick_palette(ThemeChoice::Dark, truecolor, never),
            &DARK
        ));
        assert!(std::ptr::eq(
            pick_palette(ThemeChoice::Light, truecolor, never),
            &LIGHT
        ));
        // NO_COLOR has no colours to choose between, so no round trip either.
        assert!(std::ptr::eq(
            pick_palette(ThemeChoice::Auto, ColorSupport::Mono, never),
            &DARK
        ));
    }
}
