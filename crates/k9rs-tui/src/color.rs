//! Colour parsing (k9s skin syntax) and terminal colour capability handling.
//!
//! * [`parse_color`] reads what k9s skins contain: tcell colour names
//!   (`dodgerblue`, `aqua`, ...), `default`, `#rrggbb` / `#rgb` and palette
//!   numbers (`0`..`255`).
//! * [`ColorMode`] says how many colours the terminal can show, detected from the
//!   environment with [`ColorMode::detect`]. [`ColorMode::downsample`] maps any
//!   [`Color`] onto what the mode supports.

use ratatui::style::Color;

/// `color` with its lightness inverted and its hue kept (`ui.invert`). Colours
/// the terminal defines itself (and palette numbers) stay as they are, except
/// black and white.
pub fn invert_lightness(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => {
            // Flipping HSL lightness moves every channel by the same amount.
            let shift = 255 - i16::from(r.max(g).max(b)) - i16::from(r.min(g).min(b));
            let flip = |c: u8| u8::try_from((i16::from(c) + shift).clamp(0, 255)).unwrap_or(c);
            Color::Rgb(flip(r), flip(g), flip(b))
        }
        Color::Black => Color::White,
        Color::White => Color::Black,
        Color::Gray => Color::DarkGray,
        Color::DarkGray => Color::Gray,
        other => other,
    }
}

/// How many colours the terminal can display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ColorMode {
    /// The 16 ANSI colours.
    Ansi16,
    /// The xterm 256-colour palette.
    Ansi256,
    /// 24-bit colour.
    #[default]
    TrueColor,
}

impl ColorMode {
    /// Detect from the process environment (`COLORTERM`, `TERM`, `TMUX`,
    /// `STY`) and, inside tmux, from what tmux knows of the outer terminal.
    pub fn detect() -> Self {
        Self::from_env_with(|k| std::env::var(k).ok(), tmux_features)
    }

    /// [`from_env_with`](Self::from_env_with) without asking tmux.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        Self::from_env_with(get, || None)
    }

    /// Detect with a custom environment lookup, and `tmux_features` for the
    /// client's terminal features (`#{client_termfeatures}`), called only
    /// inside tmux when the variables do not settle it.
    ///
    /// Rules, in order:
    /// 1. GNU `screen` (`STY` set or a `TERM` starting with `screen`, outside
    ///    tmux) is capped at 256 colours unless its `TERM` says more: it passes
    ///    `COLORTERM` through but not 24-bit colour.
    /// 2. `COLORTERM` containing `truecolor` or `24bit` means true colour. This
    ///    is also trusted inside tmux, which converts what the outer terminal
    ///    cannot show.
    /// 3. `TERM` containing `truecolor`, `24bit` or `direct` (for example
    ///    `tmux-direct`, `xterm-direct`) means true colour.
    /// 4. Inside tmux, the client feature `RGB` (from `-T` or
    ///    `terminal-features`) means true colour, although `TERM` and
    ///    `COLORTERM` say nothing of it (k9s #4285).
    /// 5. `TERM` containing `256`, starting with `xterm`, `tmux` or `screen`, or
    ///    naming a modern emulator (`kitty`, `alacritty`, `wezterm`, `foot`,
    ///    `rxvt`) means 256 colours.
    /// 6. Anything else (`linux`, `vt100`, `dumb`, unset) is 16 colours.
    pub fn from_env_with(
        get: impl Fn(&str) -> Option<String>,
        tmux_features: impl FnOnce() -> Option<String>,
    ) -> Self {
        let term = get("TERM").unwrap_or_default().to_ascii_lowercase();
        let colorterm = get("COLORTERM").unwrap_or_default().to_ascii_lowercase();
        let in_tmux = get("TMUX").is_some_and(|v| !v.is_empty());
        let in_screen =
            !in_tmux && (term.starts_with("screen") || get("STY").is_some_and(|v| !v.is_empty()));
        if term == "dumb" {
            return Self::Ansi16;
        }
        if !in_screen && (colorterm.contains("truecolor") || colorterm.contains("24bit")) {
            return Self::TrueColor;
        }
        if ["truecolor", "24bit", "direct"]
            .iter()
            .any(|t| term.contains(t))
        {
            return Self::TrueColor;
        }
        let rgb = |features: String| features.split(',').any(|f| f.trim() == "RGB");
        if in_tmux && tmux_features().is_some_and(rgb) {
            return Self::TrueColor;
        }
        let modern = [
            "256",
            "xterm",
            "tmux",
            "screen",
            "kitty",
            "alacritty",
            "wezterm",
            "foot",
            "rxvt",
        ];
        if modern.iter().any(|t| term.contains(t)) {
            Self::Ansi256
        } else {
            Self::Ansi16
        }
    }

    /// Map `color` onto what this mode can show. Named ANSI colours, `Reset` and
    /// (outside 16-colour mode) palette indices are kept as they are.
    pub fn downsample(self, color: Color) -> Color {
        match (self, color) {
            (Self::Ansi256, Color::Rgb(r, g, b)) => Color::Indexed(nearest_256(r, g, b)),
            (Self::Ansi16, Color::Rgb(r, g, b)) => ansi16(nearest_16(r, g, b)),
            (Self::Ansi16, Color::Indexed(i)) if i < 16 => ansi16(i),
            (Self::Ansi16, Color::Indexed(i)) => {
                let (r, g, b) = indexed_rgb(i);
                ansi16(nearest_16(r, g, b))
            }
            (_, c) => c,
        }
    }
}

/// What tmux knows the attached client's terminal can do; `None` if it does
/// not answer in time.
fn tmux_features() -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new("tmux")
        .args(["display-message", "-p", "#{client_termfeatures}"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(500);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let out = child.wait_with_output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// xterm's default RGB values for palette entries 0..16.
const SYSTEM: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];

const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// RGB of an xterm palette index.
pub fn indexed_rgb(i: u8) -> (u8, u8, u8) {
    match i {
        0..=15 => SYSTEM[usize::from(i)],
        16..=231 => {
            let n = usize::from(i - 16);
            (CUBE[n / 36], CUBE[(n / 6) % 6], CUBE[n % 6])
        }
        232..=255 => {
            let v = 8 + 10 * (i - 232);
            (v, v, v)
        }
    }
}

fn dist(a: (u8, u8, u8), b: (u8, u8, u8)) -> u32 {
    let d = |x: u8, y: u8| u32::from(x.abs_diff(y)).pow(2);
    d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2)
}

/// Nearest entry of the 6x6x6 cube or grayscale ramp (the first 16 are skipped
/// because terminals let users redefine them).
pub fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    (16..=255u8)
        .min_by_key(|&i| dist((r, g, b), indexed_rgb(i)))
        .unwrap_or(16)
}

/// Nearest of the 16 system colours.
pub fn nearest_16(r: u8, g: u8, b: u8) -> u8 {
    (0..16u8)
        .min_by_key(|&i| dist((r, g, b), indexed_rgb(i)))
        .unwrap_or(0)
}

fn ansi16(i: u8) -> Color {
    match i {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        _ => Color::White,
    }
}

/// Best-effort RGB of any colour (`None` for [`Color::Reset`]).
pub fn to_rgb(c: Color) -> Option<(u8, u8, u8)> {
    Some(match c {
        Color::Reset => return None,
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Indexed(i) => indexed_rgb(i),
        Color::Black => SYSTEM[0],
        Color::Red => SYSTEM[1],
        Color::Green => SYSTEM[2],
        Color::Yellow => SYSTEM[3],
        Color::Blue => SYSTEM[4],
        Color::Magenta => SYSTEM[5],
        Color::Cyan => SYSTEM[6],
        Color::Gray => SYSTEM[7],
        Color::DarkGray => SYSTEM[8],
        Color::LightRed => SYSTEM[9],
        Color::LightGreen => SYSTEM[10],
        Color::LightYellow => SYSTEM[11],
        Color::LightBlue => SYSTEM[12],
        Color::LightMagenta => SYSTEM[13],
        Color::LightCyan => SYSTEM[14],
        Color::White => SYSTEM[15],
    })
}

/// Perceived brightness in `0..=255` (`None` for [`Color::Reset`]).
pub fn luminance(c: Color) -> Option<u8> {
    let (r, g, b) = to_rgb(c)?;
    let y = (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000;
    u8::try_from(y).ok()
}

/// Black or white, whichever reads better on `bg`.
pub fn contrast_fg(bg: Color) -> Color {
    match luminance(bg) {
        Some(l) if l > 140 => Color::Black,
        _ => Color::White,
    }
}

/// Parse a skin colour. Returns `None` for empty or unknown values;
/// `"default"` gives [`Color::Reset`].
///
/// Like tcell (k9s), the 16 base names map to palette entries 0..16 (so they
/// follow the terminal's theme) and the other names to their CSS RGB value.
pub fn parse_color(s: &str) -> Option<Color> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower == "default" {
        return Some(Color::Reset);
    }
    if let Some(hex) = lower.strip_prefix('#') {
        return parse_hex(hex);
    }
    if let Some(i) = BASE.iter().position(|n| *n == lower) {
        return u8::try_from(i).ok().map(Color::Indexed);
    }
    if let Some((_, rgb)) = NAMED.iter().find(|(n, _)| *n == lower) {
        return Some(rgb_color(*rgb));
    }
    lower.parse::<u8>().ok().map(Color::Indexed)
}

fn rgb_color(v: u32) -> Color {
    let [_, r, g, b] = v.to_be_bytes();
    Color::Rgb(r, g, b)
}

fn parse_hex(hex: &str) -> Option<Color> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(rgb_color(v)),
        3 => {
            let x = |shift: u32| u8::try_from((v >> shift) & 0xf).unwrap_or(0) * 17;
            Some(Color::Rgb(x(8), x(4), x(0)))
        }
        _ => None,
    }
}

/// tcell's first 16 names, in palette order.
const BASE: [&str; 16] = [
    "black", "maroon", "green", "olive", "navy", "purple", "teal", "silver", "gray", "red", "lime",
    "yellow", "blue", "fuchsia", "aqua", "white",
];

/// CSS colour names (what tcell calls X11 names), lowercase.
#[allow(clippy::unreadable_literal)] // plain `rrggbb` hex reads best here
const NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("blanchedalmond", 0xffebcd),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("oldlace", 0xfdf5e6),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("rebeccapurple", 0x663399),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("whitesmoke", 0xf5f5f5),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn parses_names_hex_default_and_numbers() {
        assert_eq!(parse_color("default"), Some(Color::Reset));
        assert_eq!(
            parse_color("DodgerBlue"),
            Some(Color::Rgb(0x1e, 0x90, 0xff))
        );
        assert_eq!(parse_color("#f8f8f2"), Some(Color::Rgb(0xf8, 0xf8, 0xf2)));
        assert_eq!(parse_color("#fa0"), Some(Color::Rgb(0xff, 0xaa, 0)));
        assert_eq!(parse_color("aqua"), Some(Color::Indexed(14)));
        assert_eq!(parse_color("white"), Some(Color::Indexed(15)));
        assert_eq!(parse_color("202"), Some(Color::Indexed(202)));
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("#12"), None);
        assert_eq!(parse_color("#gggggg"), None);
        assert_eq!(parse_color("notacolor"), None);
        assert_eq!(parse_color("999"), None);
    }

    #[test]
    fn detects_truecolor() {
        assert_eq!(
            ColorMode::from_env(env(&[("COLORTERM", "truecolor"), ("TERM", "xterm")])),
            ColorMode::TrueColor
        );
        assert_eq!(
            ColorMode::from_env(env(&[("COLORTERM", "24bit")])),
            ColorMode::TrueColor
        );
        assert_eq!(
            ColorMode::from_env(env(&[("TERM", "tmux-direct")])),
            ColorMode::TrueColor
        );
        // tmux passes COLORTERM through.
        assert_eq!(
            ColorMode::from_env(env(&[
                ("TMUX", "/tmp/tmux-0/default,1,0"),
                ("TERM", "tmux-256color"),
                ("COLORTERM", "truecolor")
            ])),
            ColorMode::TrueColor
        );
    }

    #[test]
    fn tmux_is_asked_about_the_outer_terminal() {
        let inside = [("TMUX", "x"), ("TERM", "tmux-256color")];
        let mode = |features: &str| {
            let features = features.to_owned();
            ColorMode::from_env_with(env(&inside), move || Some(features))
        };
        assert_eq!(mode("256,RGB,title\n"), ColorMode::TrueColor);
        assert_eq!(mode("256,title\n"), ColorMode::Ansi256);
        // Not inside tmux: nobody is asked.
        let outside = [("TERM", "xterm-256color")];
        let asked = ColorMode::from_env_with(env(&outside), || panic!("asked tmux"));
        assert_eq!(asked, ColorMode::Ansi256);
        // screen passes COLORTERM on but not the colours themselves.
        let screen = [
            ("STY", "1.pts"),
            ("TERM", "screen-256color"),
            ("COLORTERM", "truecolor"),
        ];
        assert_eq!(ColorMode::from_env(env(&screen)), ColorMode::Ansi256);
    }

    #[test]
    fn tmux_screen_and_fallbacks() {
        assert_eq!(
            ColorMode::from_env(env(&[("TMUX", "x"), ("TERM", "screen-256color")])),
            ColorMode::Ansi256
        );
        assert_eq!(
            ColorMode::from_env(env(&[("TERM", "screen"), ("COLORTERM", "truecolor")])),
            ColorMode::Ansi256
        );
        assert_eq!(
            ColorMode::from_env(env(&[("TERM", "xterm-256color")])),
            ColorMode::Ansi256
        );
        assert_eq!(
            ColorMode::from_env(env(&[("TERM", "linux")])),
            ColorMode::Ansi16
        );
        assert_eq!(
            ColorMode::from_env(env(&[("TERM", "dumb"), ("COLORTERM", "truecolor")])),
            ColorMode::Ansi16
        );
        assert_eq!(ColorMode::from_env(env(&[])), ColorMode::Ansi16);
    }

    #[test]
    fn downsamples() {
        let c = Color::Rgb(0x1e, 0x90, 0xff);
        assert_eq!(ColorMode::TrueColor.downsample(c), c);
        assert_eq!(ColorMode::Ansi256.downsample(c), Color::Indexed(33));
        assert_eq!(ColorMode::Ansi16.downsample(c), Color::LightBlue);
        assert_eq!(
            ColorMode::Ansi256.downsample(Color::Rgb(128, 128, 128)),
            Color::Indexed(244)
        );
        assert_eq!(
            ColorMode::Ansi16.downsample(Color::Indexed(9)),
            Color::LightRed
        );
        assert_eq!(
            ColorMode::Ansi16.downsample(Color::Indexed(196)),
            Color::LightRed
        );
        assert_eq!(ColorMode::Ansi16.downsample(Color::Red), Color::Red);
        assert_eq!(ColorMode::Ansi16.downsample(Color::Reset), Color::Reset);
        assert_eq!(
            ColorMode::Ansi256.downsample(Color::Indexed(7)),
            Color::Indexed(7)
        );
    }

    #[test]
    fn contrast() {
        assert_eq!(contrast_fg(Color::Rgb(250, 250, 200)), Color::Black);
        assert_eq!(contrast_fg(Color::Rgb(10, 10, 60)), Color::White);
        assert_eq!(contrast_fg(Color::Reset), Color::White);
    }
}
