//! Screen furniture: header, breadcrumbs, footer hints and the flash line.

use jiff::tz::TimeZone;
use k9rs_core::{ConnState, Timestamp};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::component::KeyHint;
use crate::theme::Theme;

/// Whether the user may do what the current view needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rbac {
    /// Not checked yet.
    #[default]
    Unknown,
    /// Allowed.
    Allowed,
    /// Forbidden (the view will be empty or partial).
    Denied,
}

/// What the header shows about the session.
#[derive(Debug, Clone, Default)]
pub struct HeaderInfo {
    /// kubeconfig context name.
    pub context: String,
    /// Cluster name.
    pub cluster: String,
    /// Server version, e.g. `v1.31.2`.
    pub k8s_version: String,
    /// Active namespace (`all` for all namespaces).
    pub namespace: String,
    /// RBAC badge.
    pub rbac: Rbac,
    /// Favourite namespaces, reachable with the keys `1`..`9` (`0` is all
    /// namespaces). Empty: no namespace keys are shown.
    pub favorites: Vec<String>,
    /// Read-only mode: mutating actions are off.
    pub read_only: bool,
}

/// Layout switches of the chrome (`--headless`, `--logoless`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChromeOptions {
    /// Hide the header entirely (`--headless`).
    pub headless: bool,
    /// Hide the logo (`--logoless`).
    pub logoless: bool,
    /// Hide the breadcrumbs (`--crumbsless`).
    pub crumbsless: bool,
}

/// The two-row logo drawn at the right of the header.
pub const LOGO: [&str; 2] = ["█▄▀ ▀▀█ █▀▄ █▀▀", "█ █ ▄▄█ █▀▄ ▄▄█"];
/// Most rows a custom logo may take.
pub const LOGO_MAX_HEIGHT: u16 = 7;
/// Narrowest terminal that still has room for the logo next to the header text.
pub const LOGO_MIN_WIDTH: u16 = 80;

/// The frame around the main view: themed border, title in the top edge.
pub fn frame_block(title: &str, theme: &Theme) -> Block<'static> {
    titled_block(
        Line::from(Span::styled(title.to_owned(), theme.title)),
        theme,
    )
}

/// [`frame_block`] with a title already styled in parts.
pub fn titled_block(mut title: Line<'static>, theme: &Theme) -> Block<'static> {
    title.spans.insert(0, Span::styled(" ", theme.title));
    title.spans.push(Span::styled(" ", theme.title));
    Block::bordered().border_style(theme.border).title(title)
}

/// Two-line header: identity on the first line, namespace/RBAC/connection on the second.
#[derive(Debug, Clone)]
pub struct Header {
    /// Session info; update the fields directly.
    pub info: HeaderInfo,
    /// Draw the logo when the terminal is wide enough (default `true`).
    pub logo: bool,
    /// Custom ASCII art drawn instead of [`LOGO`] (`ui.logo`); empty for none.
    pub art: Vec<String>,
    conn: ConnState,
    tz: TimeZone,
}

impl Default for Header {
    fn default() -> Self {
        Self::new()
    }
}

impl Header {
    /// Height in rows.
    pub const HEIGHT: u16 = 2;

    /// An empty header showing local time for stale timestamps.
    pub fn new() -> Self {
        Self {
            info: HeaderInfo::default(),
            logo: true,
            art: Vec::new(),
            conn: ConnState::default(),
            tz: TimeZone::system(),
        }
    }

    /// Rows the header takes: more than [`Self::HEIGHT`] only for tall art.
    pub fn height(&self) -> u16 {
        let art = if self.logo { self.art.len() } else { 0 };
        u16::try_from(art)
            .unwrap_or(LOGO_MAX_HEIGHT)
            .clamp(Self::HEIGHT, LOGO_MAX_HEIGHT)
    }

    /// Format stale-since times in `tz` (tests use UTC).
    pub fn with_tz(mut self, tz: TimeZone) -> Self {
        self.tz = tz;
        self
    }

    /// Update the connection badge.
    pub fn set_conn(&mut self, conn: ConnState) {
        self.conn = conn;
    }

    /// The connection state shown.
    pub fn conn(&self) -> &ConnState {
        &self.conn
    }

    /// The connection badge text and style, per ADR-0001.
    pub fn conn_label(&self, theme: &Theme) -> (String, Style) {
        match &self.conn {
            ConnState::Connecting => ("◌ connecting…".into(), theme.conn_warn),
            ConnState::Live => ("● live".into(), theme.conn_ok),
            ConnState::Reconnecting { attempt } if *attempt > 1 => (
                format!("◌ reconnecting… (attempt {attempt})"),
                theme.conn_warn,
            ),
            ConnState::Reconnecting { .. } => ("◌ reconnecting…".into(), theme.conn_warn),
            ConnState::Stale { since } => (
                format!("◌ stale since {}", hms(*since, &self.tz)),
                theme.conn_warn,
            ),
            ConnState::Forbidden(msg) => (format!("✖ forbidden: {msg}"), theme.conn_error),
            ConnState::Failed(msg) => (format!("✖ {msg}"), theme.conn_error),
        }
    }

    /// Draw into `area` (use [`Header::HEIGHT`] rows).
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let kv = |k: &'static str, v: &str| {
            vec![
                Span::styled(format!("{k}: "), theme.label),
                Span::styled(v.to_owned(), theme.value),
                Span::raw("  "),
            ]
        };
        let or_dash = |s: &str| {
            if s.is_empty() {
                "-".to_owned()
            } else {
                s.to_owned()
            }
        };
        let mut l1 = Vec::new();
        l1.extend(kv("Context", &or_dash(&self.info.context)));
        l1.extend(kv("Cluster", &or_dash(&self.info.cluster)));
        l1.extend(kv("K8s", &or_dash(&self.info.k8s_version)));
        let mut l2 = Vec::new();
        l2.extend(kv("NS", &or_dash(&self.info.namespace)));
        if self.info.read_only {
            l2.push(Span::styled("[read-only]", theme.conn_warn));
            l2.push(Span::raw("  "));
        }
        let (rbac, rstyle) = match self.info.rbac {
            Rbac::Unknown => ("RBAC ?", theme.label),
            Rbac::Allowed => ("RBAC ✓", theme.conn_ok),
            Rbac::Denied => ("RBAC ✗", theme.conn_error),
        };
        l2.push(Span::styled(rbac, rstyle));
        l2.push(Span::raw("  "));
        let (label, cstyle) = self.conn_label(theme);
        l2.push(Span::styled(label, cstyle));
        if !self.info.favorites.is_empty() {
            l2.push(Span::raw("  "));
            let names =
                std::iter::once("all").chain(self.info.favorites.iter().map(String::as_str));
            for (i, ns) in names.enumerate().take(10) {
                l2.push(Span::styled(format!("<{i}>"), theme.key));
                l2.push(Span::styled(format!(" {ns} "), theme.key_desc));
            }
        }
        frame.render_widget(Paragraph::new(vec![Line::from(l1), Line::from(l2)]), area);
        if self.logo && area.width >= LOGO_MIN_WIDTH && area.height >= 2 {
            let art: Vec<&str> = if self.art.is_empty() {
                LOGO.to_vec()
            } else {
                self.art.iter().map(String::as_str).collect()
            };
            let width = art.iter().map(|l| l.width()).max().unwrap_or(0);
            let width = u16::try_from(width)
                .unwrap_or(area.width)
                .min(area.width / 2);
            let height = u16::try_from(art.len()).unwrap_or(area.height);
            let r = Rect::new(area.right() - width, area.y, width, height.min(area.height));
            let lines: Vec<Line<'static>> = art
                .iter()
                .map(|l| Line::from(Span::styled((*l).to_owned(), theme.logo)))
                .collect();
            frame.render_widget(Paragraph::new(lines), r);
        }
    }
}

/// `HH:MM:SS` of `ts` in `tz`.
pub fn hms(ts: Timestamp, tz: &TimeZone) -> String {
    ts.to_zoned_datetime(tz.clone())
        .strftime("%H:%M:%S")
        .to_string()
}

/// Draw the breadcrumb trail (`pods > containers`), last crumb highlighted.
pub fn draw_crumbs(frame: &mut Frame, area: Rect, titles: &[String], theme: &Theme) {
    let mut spans = Vec::new();
    for (i, t) in titles.iter().enumerate() {
        let st = if i + 1 == titles.len() {
            theme.crumb_active
        } else {
            theme.crumb
        };
        spans.push(Span::styled(format!(" {t} "), st));
        if i + 1 < titles.len() {
            spans.push(Span::raw(" "));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Draw key hints, dropping the ones that do not fit.
pub fn draw_footer(frame: &mut Frame, area: Rect, hints: &[KeyHint], theme: &Theme) {
    let mut spans = Vec::new();
    let mut used = 0usize;
    for h in hints {
        let w = h.key.width() + 1 + h.desc.width() + 2;
        if used + w > usize::from(area.width) {
            break;
        }
        used += w;
        let grey = |style: Style| {
            if !h.denied {
                return style;
            }
            // Colourless themes stay colourless.
            let style = match style.fg {
                Some(_) => style.fg(Color::DarkGray),
                None => style,
            };
            style
                .remove_modifier(Modifier::BOLD)
                .add_modifier(Modifier::DIM)
        };
        spans.push(Span::styled(h.key.clone(), grey(theme.key)));
        spans.push(Span::styled(format!(" {}  ", h.desc), grey(theme.key_desc)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Flash severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashLevel {
    /// Informational.
    Info,
    /// Error.
    Error,
}

/// A transient status line. Expires after a number of `Tick`s.
#[derive(Debug, Clone, Default)]
pub struct Flash {
    current: Option<(FlashLevel, String, u32)>,
}

impl Flash {
    /// Ticks an info message stays up.
    pub const INFO_TICKS: u32 = 4;
    /// Ticks an error stays up.
    pub const ERROR_TICKS: u32 = 10;

    /// Show a message.
    pub fn set(&mut self, level: FlashLevel, text: impl Into<String>) {
        let ttl = match level {
            FlashLevel::Info => Self::INFO_TICKS,
            FlashLevel::Error => Self::ERROR_TICKS,
        };
        self.current = Some((level, text.into(), ttl));
    }

    /// Advance time by one tick. Returns true if the message expired.
    pub fn tick(&mut self) -> bool {
        match &mut self.current {
            Some((_, _, ttl)) if *ttl > 1 => {
                *ttl -= 1;
                false
            }
            Some(_) => {
                self.current = None;
                true
            }
            None => false,
        }
    }

    /// Drop the current message if it starts with `prefix`.
    pub fn clear_prefix(&mut self, prefix: &str) {
        if self
            .current
            .as_ref()
            .is_some_and(|(_, t, _)| t.starts_with(prefix))
        {
            self.current = None;
        }
    }

    /// The current message.
    pub fn message(&self) -> Option<(FlashLevel, &str)> {
        self.current.as_ref().map(|(l, t, _)| (*l, t.as_str()))
    }

    /// Draw the message, if any.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        if let Some((level, text)) = self.message() {
            let st = match level {
                FlashLevel::Info => theme.flash_info,
                FlashLevel::Error => theme.flash_error,
            };
            frame.render_widget(Paragraph::new(Span::styled(text.to_owned(), st)), area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::render_to_string;

    fn header() -> Header {
        let mut h = Header::new().with_tz(TimeZone::UTC);
        h.info = HeaderInfo {
            context: "prod-eu".into(),
            cluster: "eks-prod".into(),
            k8s_version: "v1.31.2".into(),
            namespace: "default".into(),
            rbac: Rbac::Allowed,
            favorites: Vec::new(),
            read_only: false,
        };
        h
    }

    #[test]
    fn header_live_snapshot() {
        let mut h = header();
        h.set_conn(ConnState::Live);
        let out = render_to_string(70, 2, |f| h.draw(f, f.area(), &Theme::default()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn header_stale_snapshot() {
        let mut h = header();
        let since: Timestamp = "2026-03-04T14:05:09Z".parse().unwrap();
        h.set_conn(ConnState::Stale { since });
        let out = render_to_string(70, 2, |f| h.draw(f, f.area(), &Theme::default()));
        assert!(out.contains("stale since 14:05:09"));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn conn_labels() {
        let t = Theme::default();
        let mut h = header();
        h.set_conn(ConnState::Reconnecting { attempt: 1 });
        assert!(h.conn_label(&t).0.contains("reconnecting…"));
        h.set_conn(ConnState::Reconnecting { attempt: 3 });
        assert!(h.conn_label(&t).0.contains("attempt 3"));
        h.set_conn(ConnState::Failed("boom".into()));
        assert!(h.conn_label(&t).0.contains("boom"));
    }

    #[test]
    fn flash_expires() {
        let mut f = Flash::default();
        f.set(FlashLevel::Info, "hi");
        for _ in 0..Flash::INFO_TICKS - 1 {
            assert!(!f.tick());
            assert!(f.message().is_some());
        }
        assert!(f.tick());
        assert!(f.message().is_none());
        f.set(FlashLevel::Error, "bad");
        assert_eq!(f.message(), Some((FlashLevel::Error, "bad")));
    }

    #[test]
    fn crumbs_and_footer_render() {
        let t = Theme::default();
        let out = render_to_string(40, 2, |f| {
            let [a, b] = ratatui::layout::Layout::vertical([
                ratatui::layout::Constraint::Length(1),
                ratatui::layout::Constraint::Length(1),
            ])
            .areas(f.area());
            draw_crumbs(f, a, &["pods".into(), "containers".into()], &t);
            draw_footer(
                f,
                b,
                &[KeyHint::new("enter", "view"), KeyHint::new("esc", "back")],
                &t,
            );
        });
        k9rs_testkit::insta::assert_snapshot!(out);
    }
}
