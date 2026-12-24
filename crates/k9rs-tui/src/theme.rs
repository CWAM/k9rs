//! Colours and styles. [`Theme::from_skin`] maps a k9s skin onto [`Theme`];
//! [`Theme::downsampled`] fits it to the terminal's [`ColorMode`].

use k9rs_config::k9s::Skin;
use k9rs_core::Health;
use ratatui::style::{Color, Modifier, Style};

use crate::color::invert_lightness;
use crate::color::{ColorMode, contrast_fg, luminance, parse_color};

/// Light or dark base, used to pick syntax colours when a skin gives none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Variant {
    /// Light text on a dark background.
    #[default]
    Dark,
    /// Dark text on a light background.
    Light,
}

/// Every style the UI uses, in one place.
#[derive(Debug, Clone)]
pub struct Theme {
    /// Dark or light base.
    pub variant: Variant,
    /// App background and default text; painted under the table.
    pub body: Style,
    /// Frame borders.
    pub border: Style,
    /// Focused frame border.
    pub border_focus: Style,
    /// Border titles.
    pub title: Style,
    /// Highlighted part of a border title.
    pub title_highlight: Style,
    /// Counters in titles.
    pub title_counter: Style,
    /// Filter text in titles.
    pub title_filter: Style,
    /// The logo.
    pub logo: Style,
    /// Dialog body.
    pub dialog: Style,
    /// Dialog button.
    pub dialog_button: Style,
    /// Focused dialog button.
    pub dialog_button_focus: Style,
    /// Dialog labels.
    pub dialog_label: Style,
    /// Dialog input fields.
    pub dialog_field: Style,
    /// YAML keys, when a skin sets them (the highlighter falls back to its palette).
    pub yaml_key: Option<Style>,
    /// YAML values, when a skin sets them.
    pub yaml_value: Option<Style>,
    /// YAML colons, when a skin sets them.
    pub yaml_colon: Option<Style>,
    /// Table header cells.
    pub header: Style,
    /// The header cell of the sorted column.
    pub header_sorted: Style,
    /// Patched onto the selected row.
    pub selected: Style,
    /// Patched onto marked rows.
    pub marked: Style,
    /// Rows with [`Health::Ok`] or [`Health::Unknown`].
    pub row_ok: Style,
    /// Rows with [`Health::Warn`].
    pub row_warn: Style,
    /// Rows with [`Health::Error`].
    pub row_error: Style,
    /// Rows with [`Health::Completed`].
    pub row_completed: Style,
    /// Filter / search matches.
    pub match_: Style,
    /// The current search match in a detail view.
    pub match_current: Style,
    /// Prompt prefix and text.
    pub prompt: Style,
    /// Prompt completion ghost text.
    pub prompt_ghost: Style,
    /// Informational flash messages.
    pub flash_info: Style,
    /// Error flash messages.
    pub flash_error: Style,
    /// Header labels.
    pub label: Style,
    /// Header values.
    pub value: Style,
    /// Inactive crumbs.
    pub crumb: Style,
    /// The last (active) crumb.
    pub crumb_active: Style,
    /// Footer key names.
    pub key: Style,
    /// Footer key descriptions.
    pub key_desc: Style,
    /// Healthy connection badge.
    pub conn_ok: Style,
    /// Degraded connection badge (reconnecting / stale).
    pub conn_warn: Style,
    /// Failed connection badge.
    pub conn_error: Style,
}

impl Default for Theme {
    fn default() -> Self {
        let bold = Modifier::BOLD;
        Self {
            variant: Variant::Dark,
            body: Style::new(),
            border: Style::new().fg(Color::DarkGray),
            border_focus: Style::new().fg(Color::Cyan),
            title: Style::new().add_modifier(bold),
            title_highlight: Style::new().fg(Color::Yellow),
            title_counter: Style::new().fg(Color::Magenta),
            title_filter: Style::new().fg(Color::Cyan),
            logo: Style::new().fg(Color::Yellow),
            dialog: Style::new(),
            dialog_button: Style::new().fg(Color::Black).bg(Color::Gray),
            dialog_button_focus: Style::new().fg(Color::Black).bg(Color::Cyan),
            dialog_label: Style::new().fg(Color::Yellow),
            dialog_field: Style::new(),
            yaml_key: None,
            yaml_value: None,
            yaml_colon: None,
            header: Style::new().fg(Color::Cyan).add_modifier(bold),
            header_sorted: Style::new().fg(Color::Yellow).add_modifier(bold),
            selected: Style::new().add_modifier(Modifier::REVERSED),
            marked: Style::new().fg(Color::Magenta),
            row_ok: Style::new(),
            row_warn: Style::new().fg(Color::Yellow),
            row_error: Style::new().fg(Color::Red),
            row_completed: Style::new().fg(Color::DarkGray),
            match_: Style::new().fg(Color::Black).bg(Color::Yellow),
            match_current: Style::new().fg(Color::Black).bg(Color::LightRed),
            prompt: Style::new().fg(Color::White).add_modifier(bold),
            prompt_ghost: Style::new().fg(Color::DarkGray),
            flash_info: Style::new().fg(Color::Green),
            flash_error: Style::new().fg(Color::Red).add_modifier(bold),
            label: Style::new().fg(Color::DarkGray),
            value: Style::new().add_modifier(bold),
            crumb: Style::new().fg(Color::Black).bg(Color::Gray),
            crumb_active: Style::new().fg(Color::Black).bg(Color::Yellow),
            key: Style::new().fg(Color::Blue).add_modifier(bold),
            key_desc: Style::new().fg(Color::Gray),
            conn_ok: Style::new().fg(Color::Green),
            conn_warn: Style::new().fg(Color::Yellow),
            conn_error: Style::new().fg(Color::Red).add_modifier(bold),
        }
    }
}

/// `base` with the foreground / background replaced by whichever skin colours are set.
fn paint(base: Style, fg: &str, bg: &str) -> Style {
    let mut st = base;
    if let Some(c) = parse_color(fg) {
        st = st.fg(c);
    }
    if let Some(c) = parse_color(bg) {
        st = st.bg(c);
    }
    st
}

fn fg_only(base: Style, fg: &str) -> Style {
    paint(base, fg, "")
}

impl Theme {
    /// A light-background theme.
    pub fn light() -> Self {
        Self {
            variant: Variant::Light,
            header: Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
            row_warn: Style::new().fg(Color::Rgb(0x9a, 0x67, 0x00)),
            row_completed: Style::new().fg(Color::Gray),
            match_: Style::new().fg(Color::Black).bg(Color::LightYellow),
            prompt: Style::new().fg(Color::Black).add_modifier(Modifier::BOLD),
            label: Style::new().fg(Color::Gray),
            crumb: Style::new().fg(Color::White).bg(Color::DarkGray),
            ..Self::default()
        }
    }

    /// The terminal's own colours: its default foreground and background and
    /// its 16-colour palette, nothing assumed about which is light or dark
    /// (k9s #1234). Text on a highlight is reverse video.
    pub fn system() -> Self {
        let bold = Modifier::BOLD;
        let reversed = Style::new().add_modifier(Modifier::REVERSED);
        let fg = |c| Style::new().fg(c);
        Self {
            dialog_button: Style::new(),
            dialog_button_focus: reversed,
            match_: reversed.fg(Color::Yellow),
            match_current: reversed.fg(Color::LightRed),
            prompt: Style::new().add_modifier(bold),
            crumb: Style::new(),
            crumb_active: reversed.add_modifier(bold),
            key_desc: Style::new(),
            yaml_key: Some(fg(Color::Blue)),
            yaml_value: Some(fg(Color::Green)),
            yaml_colon: Some(Style::new()),
            ..Self::default()
        }
    }

    /// Map a k9s skin onto a theme. Unset (empty) or unparseable skin colours
    /// keep the default value; `default` becomes the terminal's own colour.
    /// Mapping follows k9s `internal/config/styles.go` and `internal/ui`: table
    /// cursor/mark/header, row colours by status (`pendingColor` for warnings,
    /// `errorColor`, `completedColor`), prompt, crumbs, menu keys, logo colours
    /// for flashes, dialog and the yaml key/colon/value colours.
    pub fn from_skin(skin: &Skin) -> Self {
        let mut t = Self::default();
        let table = &skin.views.table;
        let frame = &skin.frame;
        let status = &frame.status;
        let body_bg = parse_color(&skin.body.bg_color);
        let table_bg = parse_color(&table.bg_color).or(body_bg);
        if body_bg.and_then(luminance).is_some_and(|l| l > 140) {
            t.variant = Variant::Light;
        }
        t.body = paint(Style::new(), &skin.body.fg_color, &skin.body.bg_color);
        t.border = fg_only(t.border, &frame.border.fg_color);
        t.border_focus = fg_only(t.border_focus, &frame.border.focus_color);
        t.title = paint(t.title, &frame.title.fg_color, &frame.title.bg_color);
        t.title_highlight = fg_only(t.title_highlight, &frame.title.highlight_color);
        t.title_counter = fg_only(t.title_counter, &frame.title.counter_color);
        t.title_filter = fg_only(t.title_filter, &frame.title.filter_color);
        t.logo = fg_only(t.logo, &skin.body.logo_color);
        t.dialog = paint(t.dialog, &skin.dialog.fg_color, &skin.dialog.bg_color);
        t.dialog_button = paint(
            t.dialog_button,
            &skin.dialog.button_fg_color,
            &skin.dialog.button_bg_color,
        );
        t.dialog_button_focus = paint(
            t.dialog_button_focus,
            &skin.dialog.button_focus_fg_color,
            &skin.dialog.button_focus_bg_color,
        );
        t.dialog_label = fg_only(t.dialog_label, &skin.dialog.label_fg_color);
        t.dialog_field = fg_only(t.dialog_field, &skin.dialog.field_fg_color);

        // Table.
        t.header = paint(t.header, &table.header.fg_color, &table.header.bg_color);
        t.header_sorted = fg_only(t.header_sorted, &table.header.sorter_color);
        let cursor = paint(Style::new(), &table.cursor_fg_color, &table.cursor_bg_color);
        if cursor.fg.is_some() || cursor.bg.is_some() {
            t.selected = cursor;
        }
        t.marked = fg_only(t.marked, &table.mark_color);
        // Row styles keep the table background.
        let row = |fg: &str, base: Style| {
            let mut s = fg_only(base, fg);
            if let Some(bg) = table_bg {
                s = s.bg(bg);
            }
            s
        };
        t.row_ok = row(&table.fg_color, Style::new());
        t.row_warn = row(&status.pending_color, t.row_warn);
        t.row_error = row(&status.error_color, t.row_error);
        t.row_completed = row(&status.completed_color, t.row_completed);

        // Matches: the title highlight colour marks filter hits.
        if let Some(bg) = parse_color(&frame.title.highlight_color) {
            t.match_ = Style::new().fg(contrast_fg(bg)).bg(bg);
        }
        if let Some(bg) = parse_color(&status.highlight_color) {
            t.match_current = Style::new().fg(contrast_fg(bg)).bg(bg);
        }

        // Prompt, flashes, header labels, crumbs, footer.
        t.prompt = paint(t.prompt, &skin.prompt.fg_color, &skin.prompt.bg_color);
        t.prompt_ghost = fg_only(t.prompt_ghost, &skin.prompt.suggest_color);
        t.flash_info = fg_only(t.flash_info, &skin.body.logo_color_info);
        t.flash_error = fg_only(t.flash_error, &skin.body.logo_color_error);
        t.label = fg_only(t.label, &skin.info.section_color);
        t.value = fg_only(t.value, &skin.info.fg_color);
        t.crumb = paint(t.crumb, &frame.crumbs.fg_color, &frame.crumbs.bg_color);
        t.crumb_active = paint(
            t.crumb_active,
            &frame.crumbs.fg_color,
            &frame.crumbs.active_color,
        );
        t.key = fg_only(t.key, &frame.menu.key_color);
        t.key_desc = fg_only(t.key_desc, &frame.menu.fg_color);
        t.conn_ok = fg_only(t.conn_ok, &status.add_color);
        t.conn_warn = fg_only(t.conn_warn, &status.modify_color);
        t.conn_error = fg_only(t.conn_error, &status.error_color);

        // YAML colours for the syntax highlighter.
        let yaml = &skin.views.yaml;
        let opt = |c: &str| parse_color(c).map(|c| Style::new().fg(c));
        t.yaml_key = opt(&yaml.key_color);
        t.yaml_value = opt(&yaml.value_color);
        t.yaml_colon = opt(&yaml.colon_color);
        t
    }

    /// Every style, mutably (for [`downsampled`](Self::downsampled)).
    fn styles_mut(&mut self) -> Vec<&mut Style> {
        let mut v = vec![
            &mut self.body,
            &mut self.border,
            &mut self.border_focus,
            &mut self.title,
            &mut self.title_highlight,
            &mut self.title_counter,
            &mut self.title_filter,
            &mut self.logo,
            &mut self.dialog,
            &mut self.dialog_button,
            &mut self.dialog_button_focus,
            &mut self.dialog_label,
            &mut self.dialog_field,
            &mut self.header,
            &mut self.header_sorted,
            &mut self.selected,
            &mut self.marked,
            &mut self.row_ok,
            &mut self.row_warn,
            &mut self.row_error,
            &mut self.row_completed,
            &mut self.match_,
            &mut self.match_current,
            &mut self.prompt,
            &mut self.prompt_ghost,
            &mut self.flash_info,
            &mut self.flash_error,
            &mut self.label,
            &mut self.value,
            &mut self.crumb,
            &mut self.crumb_active,
            &mut self.key,
            &mut self.key_desc,
            &mut self.conn_ok,
            &mut self.conn_warn,
            &mut self.conn_error,
        ];
        v.extend(
            [
                &mut self.yaml_key,
                &mut self.yaml_value,
                &mut self.yaml_colon,
            ]
            .into_iter()
            .flatten(),
        );
        v
    }

    /// A copy with the lightness of every colour inverted (`ui.invert`).
    #[must_use]
    pub fn inverted(mut self) -> Self {
        for st in self.styles_mut() {
            st.fg = st.fg.map(invert_lightness);
            st.bg = st.bg.map(invert_lightness);
            st.underline_color = st.underline_color.map(invert_lightness);
        }
        self
    }

    /// A copy whose colours are reduced to what `mode` can show.
    #[must_use]
    pub fn downsampled(mut self, mode: ColorMode) -> Self {
        if mode == ColorMode::TrueColor {
            return self;
        }
        for st in self.styles_mut() {
            st.fg = st.fg.map(|c| mode.downsample(c));
            st.bg = st.bg.map(|c| mode.downsample(c));
            st.underline_color = st.underline_color.map(|c| mode.downsample(c));
        }
        self
    }

    /// The row style for a [`Health`].
    pub fn health_style(&self, health: Health) -> Style {
        match health {
            Health::Ok | Health::Unknown => self.row_ok,
            Health::Warn => self.row_warn,
            Health::Error => self.row_error,
            Health::Completed => self.row_completed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skin(src: &str) -> Skin {
        k9rs_config::k9s::parse_skin("test", src)
            .expect("skin")
            .value
            .k9s
    }

    #[test]
    fn from_skin_maps_colours() {
        let t = Theme::from_skin(&skin(
            "k9s:\n  body:\n    bgColor: '#282a36'\n  views:\n    table:\n      cursorFgColor: black\n      cursorBgColor: aqua\n      fgColor: dodgerblue\n    yaml:\n      keyColor: '#ff79c6'\n  frame:\n    status:\n      errorColor: red\n",
        ));
        assert_eq!(t.variant, Variant::Dark);
        assert_eq!(
            t.selected,
            Style::new().fg(Color::Indexed(0)).bg(Color::Indexed(14))
        );
        assert_eq!(t.row_ok.fg, Some(Color::Rgb(0x1e, 0x90, 0xff)));
        assert_eq!(t.row_ok.bg, Some(Color::Rgb(0x28, 0x2a, 0x36)));
        assert_eq!(t.row_error.fg, Some(Color::Indexed(9)));
        assert_eq!(
            t.yaml_key,
            Some(Style::new().fg(Color::Rgb(0xff, 0x79, 0xc6)))
        );
        assert_eq!(t.yaml_value, None);
    }

    #[test]
    fn empty_skin_is_default_and_light_bg_is_light() {
        let t = Theme::from_skin(&Skin::default());
        assert_eq!(t.selected, Theme::default().selected);
        let l = Theme::from_skin(&skin("k9s:\n  body:\n    bgColor: '#ffffff'\n"));
        assert_eq!(l.variant, Variant::Light);
    }

    #[test]
    fn downsample_theme() {
        let t = Theme::from_skin(&skin(
            "k9s:\n  views:\n    table:\n      fgColor: '#1e90ff'\n",
        ));
        assert_eq!(
            t.clone().downsampled(ColorMode::Ansi256).row_ok.fg,
            Some(Color::Indexed(33))
        );
        assert_eq!(
            t.downsampled(ColorMode::Ansi16).row_ok.fg,
            Some(Color::LightBlue)
        );
    }

    #[test]
    fn all_k9s_skins_convert() {
        let dir = std::path::Path::new("/home/claude/k9s-src/skins");
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut n = 0;
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "yaml") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let l = k9rs_config::k9s::parse_skin("skin", &src)
                .unwrap_or_else(|e| panic!("skin {path:?} fails to parse: {e}"));
            let t = Theme::from_skin(&l.value.k9s);
            for m in [ColorMode::TrueColor, ColorMode::Ansi256, ColorMode::Ansi16] {
                let _ = t.clone().downsampled(m);
            }
            n += 1;
        }
        assert!(n >= 40, "expected the 44 stock skins, saw {n}");
    }

    #[test]
    fn inverting_keeps_hues_and_flips_lightness() {
        use ratatui::style::Color;
        let dark = Color::Rgb(0, 0, 80);
        assert_eq!(invert_lightness(dark), Color::Rgb(175, 175, 255));
        assert_eq!(invert_lightness(invert_lightness(dark)), dark);
        assert_eq!(invert_lightness(Color::Black), Color::White);
        assert_eq!(invert_lightness(Color::Reset), Color::Reset);
    }
}
