//! What happens to text on the way in: escape and control character removal.

use jiff::{SignedDuration, Timestamp};
use k9rs_core::is_hidden_char;
use k9rs_core::text::push_visible;

/// No control or hidden characters: the text can be kept as it came.
pub(super) fn is_clean(s: &str) -> bool {
    // Printable ASCII, most of any log, is settled byte by byte.
    s.bytes()
        .position(|b| !(b' '..=b'~').contains(&b))
        .is_none_or(|i| !s[i..].contains(|c: char| c.is_control() || is_hidden_char(c)))
}

/// Remove ANSI escape sequences (CSI, OSC, two-byte escapes) and other control
/// characters; tabs become four spaces. Bidi and zero-width characters
/// ([`is_hidden_char`]) are shown as `<U+XXXX>`.
///
/// 8-bit C1 introducers (U+009B, U+009D, …) are dropped as controls, but what
/// follows them stays as visible text: terminals rarely honour them, and
/// eating up to a terminator could hide part of the line.
pub fn strip_ansi(s: &str) -> String {
    if is_clean(s) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                Some('[') => {
                    // CSI: parameters/intermediates until a final byte 0x40..=0x7e.
                    for n in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    // OSC & friends: until BEL or ST (ESC \).
                    while let Some(n) = it.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c if is_hidden_char(c) => push_visible(&mut out, c),
            c => out.push(c),
        }
    }
    out
}

/// A timestamp `secs` after the Unix epoch, handy for tests and fixtures.
#[doc(hidden)]
pub fn ts_from_secs(secs: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH
        .checked_add(SignedDuration::from_secs(secs))
        .unwrap_or(Timestamp::UNIX_EPOCH)
}
