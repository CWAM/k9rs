//! k9s skins (`skins/*.yaml`): the full colour tree of `internal/config/styles.go`.
//!
//! Generated from the Go struct tags and then hand-edited; every colour is a
//! string (`"default"`, an X11/ANSI name or `#rrggbb`) that is empty when unset.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A colour as written in a skin (`""` = unset, `"default"`, name or `#rrggbb`).
pub type Color = String;

/// A skin file: `k9s: { ... }`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkinFile {
    /// The style root.
    pub k9s: Skin,
}

/// `Style` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Skin {
    /// `body`.
    pub body: BodyStyle,
    /// `prompt`.
    pub prompt: PromptStyle,
    /// `help`.
    pub help: HelpStyle,
    /// `frame`.
    pub frame: FrameStyle,
    /// `info`.
    pub info: InfoStyle,
    /// `views`.
    pub views: ViewStyles,
    /// `dialog`.
    pub dialog: DialogStyle,
}

/// `Prompt` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct PromptStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `suggestColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub suggest_color: Color,
    /// `border`.
    pub border: PromptBorderStyle,
}

/// `PromptBorder` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct PromptBorderStyle {
    /// `command`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: Color,
    /// `default`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default: Color,
}

/// `Help` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct HelpStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `sectionColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub section_color: Color,
    /// `keyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_color: Color,
    /// `numKeyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub num_key_color: Color,
}

/// `Body` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct BodyStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `logoColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo_color: Color,
    /// `logoColorMsg`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo_color_msg: Color,
    /// `logoColorInfo`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo_color_info: Color,
    /// `logoColorWarn`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo_color_warn: Color,
    /// `logoColorError`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo_color_error: Color,
}

/// `Dialog` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct DialogStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `buttonFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub button_fg_color: Color,
    /// `buttonBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub button_bg_color: Color,
    /// `buttonFocusFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub button_focus_fg_color: Color,
    /// `buttonFocusBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub button_focus_bg_color: Color,
    /// `labelFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label_fg_color: Color,
    /// `fieldFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub field_fg_color: Color,
}

/// `Frame` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct FrameStyle {
    /// `title`.
    pub title: TitleStyle,
    /// `border`.
    pub border: BorderStyle,
    /// `menu`.
    pub menu: MenuStyle,
    /// `crumbs`.
    pub crumbs: CrumbStyle,
    /// `status`.
    pub status: StatusStyle,
}

/// `Views` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ViewStyles {
    /// `table`.
    pub table: TableStyle,
    /// `xray`.
    pub xray: XrayStyle,
    /// `charts`.
    pub charts: ChartStyle,
    /// `yaml`.
    pub yaml: YamlStyle,
    /// `picker`.
    pub picker: PickerStyle,
    /// `logs`.
    pub logs: LogStyle,
}

/// `Status` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct StatusStyle {
    /// `newColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub new_color: Color,
    /// `modifyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub modify_color: Color,
    /// `addColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub add_color: Color,
    /// `pendingColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pending_color: Color,
    /// `errorColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error_color: Color,
    /// `highlightColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub highlight_color: Color,
    /// `killColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kill_color: Color,
    /// `completedColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub completed_color: Color,
}

/// `Log` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct LogStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `indicator`.
    pub indicator: LogIndicatorStyle,
}

/// `Picker` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct PickerStyle {
    /// `mainColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub main_color: Color,
    /// `focusColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_color: Color,
    /// `shortcutColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub shortcut_color: Color,
}

/// `LogIndicator` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct LogIndicatorStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `toggleOnColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub toggle_on_color: Color,
    /// `toggleOffColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub toggle_off_color: Color,
}

/// `Yaml` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct YamlStyle {
    /// `keyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_color: Color,
    /// `valueColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub value_color: Color,
    /// `colonColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub colon_color: Color,
}

/// `Title` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct TitleStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `highlightColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub highlight_color: Color,
    /// `counterColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub counter_color: Color,
    /// `filterColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub filter_color: Color,
}

/// `Info` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct InfoStyle {
    /// `sectionColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub section_color: Color,
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `cpuColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cpu_color: Color,
    /// `memColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mem_color: Color,
    /// `k9sRevColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub k9s_rev_color: Color,
}

/// `Border` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct BorderStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `focusColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_color: Color,
}

/// `Crumb` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct CrumbStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `activeColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub active_color: Color,
}

/// `Table` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct TableStyle {
    /// `cursorColor` (accepted by many skins, ignored by k9s).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_color: Color,
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `cursorFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_fg_color: Color,
    /// `cursorBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_bg_color: Color,
    /// `markColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mark_color: Color,
    /// `header`.
    pub header: TableHeaderStyle,
}

/// `TableHeader` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct TableHeaderStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `sorterColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sorter_color: Color,
    /// `selectedSortColumnColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub selected_sort_column_color: Color,
}

/// `Xray` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct XrayStyle {
    /// `showIcons` (present in k9s's stock skin).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_icons: Option<bool>,
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `cursorColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_color: Color,
    /// `cursorTextColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_text_color: Color,
    /// `graphicColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub graphic_color: Color,
}

/// `Menu` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct MenuStyle {
    /// `fgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_color: Color,
    /// `fgStyle`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fg_style: Color,
    /// `keyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_color: Color,
    /// `numKeyColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub num_key_color: Color,
}

/// `Charts` section of a skin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ChartStyle {
    /// `bgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bg_color: Color,
    /// `dialBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dial_bg_color: Color,
    /// `chartBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chart_bg_color: Color,
    /// `defaultDialColors`.
    pub default_dial_colors: Vec<Color>,
    /// `defaultChartColors`.
    pub default_chart_colors: Vec<Color>,
    /// `resourceColors`.
    pub resource_colors: BTreeMap<String, Vec<Color>>,
    /// `focusFgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_fg_color: Color,
    /// `focusBgColor`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_bg_color: Color,
}

/// Parse a skin file. Top-level keys other than `k9s` are allowed (skins use
/// them as YAML anchors, e.g. `blue: &blue "#00f"`) and are not reported.
pub fn parse_skin(name: &str, src: &str) -> Result<crate::Loaded<SkinFile>, crate::ConfigError> {
    let mut l = crate::parse_str::<SkinFile>(name, src)?;
    l.warnings.retain(|w| {
        w.path
            .as_deref()
            .is_none_or(|p| p == "k9s" || p.starts_with("k9s."))
    });
    Ok(l)
}
