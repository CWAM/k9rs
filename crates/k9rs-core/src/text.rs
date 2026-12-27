//! Making untrusted text safe to hand to something other than the screen:
//! files, pipes, the clipboard and MCP clients.
//!
//! Cluster text (log lines, annotations, event messages, decoded Secrets) can
//! carry characters that do nothing visible but change what a later reader
//! sees or runs: terminal control codes (including the 8-bit C1 forms such as
//! U+009B, "CSI") and Unicode bidi controls, which reorder text as in the
//! "Trojan Source" attack (CVE-2021-42574; the controls are defined by Unicode
//! Standard Annex #9). They are shown as `<U+XXXX>` instead.

use std::borrow::Cow;
use std::fmt::Write as _;

/// `true` for characters that are invisible or reorder the text around them,
/// and are not [controls](char::is_control):
///
/// * bidi controls (UAX #9): U+061C, U+200E, U+200F, U+202A–U+202E,
///   U+2066–U+2069;
/// * zero-width characters: U+200B, U+2060, U+FEFF;
/// * invisible operators U+2061–U+2064, and the "tag" characters
///   U+E0000–U+E007F, which spell ASCII text nobody can see.
///
/// The zero-width joiner and non-joiner (U+200D, U+200C) are left alone:
/// Persian, Indic scripts and emoji sequences need them, and they cannot
/// reorder or hide text. Tags also occur in a few flag emoji (England,
/// Scotland, Wales), which then show their parts.
#[must_use]
pub fn is_hidden_char(c: char) -> bool {
    matches!(
        c,
        '\u{61c}'
            | '\u{200b}'
            | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// Append the visible form of `c`, `<U+XXXX>`.
pub fn push_visible(out: &mut String, c: char) {
    // Writing to a String cannot fail.
    let _ = write!(out, "<U+{:04X}>", u32::from(c));
}

fn needs_escape(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t') || is_hidden_char(c)
}

/// Replace every [control](char::is_control) character except `\n` and `\t`,
/// and every [hidden](is_hidden_char) one, with `<U+XXXX>`. Clean text is
/// returned as it is, without allocating.
#[must_use]
pub fn escape_untrusted(s: &str) -> Cow<'_, str> {
    // Skip the printable ASCII most text consists of without decoding it.
    let ascii = s
        .bytes()
        .position(|b| !matches!(b, b' '..=b'~' | b'\n' | b'\t'))
        .unwrap_or(s.len());
    let Some(first) = s[ascii..].find(needs_escape) else {
        return Cow::Borrowed(s);
    };
    let (clean, rest) = s.split_at(ascii + first);
    let mut out = String::with_capacity(s.len() + 16);
    out.push_str(clean);
    for c in rest.chars() {
        if needs_escape(c) {
            push_visible(&mut out, c);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_hidden_characters_become_visible() {
        let listed = [
            0x00, 0x07, 0x0d, 0x1b, 0x7f, 0x80, 0x9b, 0x9f, 0x061c, 0x200b, 0x200e, 0x200f, 0x202a,
            0x202b, 0x202c, 0x202d, 0x202e, 0x2060, 0x2064, 0x2066, 0x2067, 0x2068, 0x2069, 0xfeff,
            0xe0000, 0xe0041, 0xe007f,
        ];
        for code in listed {
            let c = char::from_u32(code).unwrap();
            assert_eq!(
                escape_untrusted(&format!("é{c}b")),
                format!("é<U+{code:04X}>b")
            );
        }
        assert_eq!(escape_untrusted("a\x1b]0;x\x07"), "a<U+001B>]0;x<U+0007>");
    }

    #[test]
    fn clean_text_is_borrowed() {
        // The joiners stay: "mi\u{200c}khâham" (Persian), a family emoji.
        for s in [
            "",
            "plain\ttext\n",
            "héllo — 日本語 🎉 <U+202E>",
            "می\u{200c}خواهم",
            "👩\u{200d}👩\u{200d}👧",
        ] {
            assert!(matches!(escape_untrusted(s), Cow::Borrowed(b) if b == s));
        }
    }
}
