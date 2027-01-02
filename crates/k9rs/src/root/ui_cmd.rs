//! Applying the controller's [`UiCmd`]s.

use k9rs_tui::{Component, TableView};

use super::Root;
use super::views::{Kind, Tag, ViewMeta};
use crate::logs::SharedLogView;
use crate::msg::{CtlMsg, UiCmd};

/// How to build the next table view.
#[derive(Default)]
pub(super) struct Prepared {
    pub(super) hide_completed: bool,
    pub(super) columns: Option<k9rs_config::state::ColumnLayout>,
    pub(super) filter: String,
    pub(super) is_default: bool,
    pub(super) selected: Option<(Option<String>, String)>,
    pub(super) saved: Vec<String>,
}

impl Root {
    pub(super) fn drain_ui(&mut self) {
        while let Ok(cmd) = self.ui_rx.try_recv() {
            match cmd {
                UiCmd::PushTable { gvr, title } => {
                    let prepared = std::mem::take(&mut self.prepared);
                    let mut v = TableView::new(gvr.clone(), self.table_map.clone())
                        .with_title(title)
                        .with_theme(self.theme.clone())
                        .with_mouse(self.mouse)
                        .with_levels(self.prefs.levels)
                        .with_hide_completed(prepared.hide_completed)
                        .on_hide_completed({
                            let (ctl, resource) = (self.ctl.clone(), gvr.resource.clone());
                            move |hide| {
                                let resource = resource.clone();
                                let _ = ctl.send(CtlMsg::HideCompleted { resource, hide });
                            }
                        })
                        .with_column_layout(prepared.columns)
                        .with_filter(&prepared.filter, prepared.is_default);
                    if let Some(wake) = &self.wake {
                        v = v.with_wake(wake.clone());
                    }
                    if let Some((column, newest_first)) = self.sort.take() {
                        v = v.with_sort(column, newest_first);
                    }
                    if let Some(probe) = self.sort_probe.take() {
                        v = v.with_sort_probe(probe);
                    }
                    if let Some((ns, name)) = prepared.selected {
                        v = v.with_selection(ns, name);
                    }
                    let meta = ViewMeta {
                        gvr: Some(gvr),
                        saved: prepared.saved,
                        ..ViewMeta::new(Kind::Table)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushDetail { title, text } => {
                    let v = self.detail_view(&title, &text);
                    let meta = ViewMeta {
                        title,
                        text: Some(text),
                        ..ViewMeta::new(Kind::Detail)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushLog(log) => {
                    log.lock().set_keymap(self.logs_map.clone());
                    if let Some(wake) = &self.wake {
                        log.lock().set_wake(wake.clone());
                    }
                    self.push(ViewMeta::new(Kind::Log), Box::new(SharedLogView(log)));
                }
                UiCmd::OpenPrompt(text) => self.shell.open_command(&text),
                UiCmd::PushPulses(v) => {
                    v.lock().set_levels(self.prefs.levels);
                    self.push(ViewMeta::new(Kind::Panel), Box::new(v));
                }
                UiCmd::PushCapacity(v) => {
                    v.lock().set_levels(self.prefs.levels);
                    self.push(ViewMeta::new(Kind::Panel), Box::new(v));
                }
                UiCmd::SetDetailText { view, text } => {
                    self.replace_detail(view, text, None, None);
                }
                UiCmd::SetDiff {
                    view,
                    text,
                    gutter,
                    feed,
                } => self.replace_detail(view, text, Some(gutter), Some(feed)),
                UiCmd::Tag {
                    id,
                    under,
                    replaces,
                } => {
                    if let Some(p) = self.panes.get_mut(&self.target) {
                        p.tag = Some(Tag {
                            id,
                            under,
                            replaces,
                        });
                        p.refused = false;
                    }
                }
                UiCmd::PushDiff {
                    title,
                    text,
                    gutter,
                    feed,
                } => {
                    let mut v = self.detail_view(&title, &text).with_gutter(gutter);
                    if let Some(f) = &feed {
                        v = v.with_feed(f.clone());
                    }
                    let meta = ViewMeta {
                        title,
                        feed,
                        text: Some(text),
                        ..ViewMeta::new(Kind::Detail)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushSchema(view) => {
                    self.push(ViewMeta::new(Kind::Panel), Box::new(view));
                }
                UiCmd::PushWhy(view) => {
                    self.push(ViewMeta::new(Kind::Panel), Box::new(view));
                }
                UiCmd::PushTimeline(view) => self.push(ViewMeta::new(Kind::Panel), view),
                UiCmd::PushTree(tree) => {
                    self.push(ViewMeta::new(Kind::Tree), Box::new(tree));
                }
                UiCmd::Target(pane) => self.target = pane,
                UiCmd::SetLayout(layout) => {
                    self.set_layout(layout);
                    self.sync_hints();
                }
                UiCmd::Layout { op, then } => {
                    // Its follow-ups are a status line or quitting.
                    let out = self.layout_op(op, then);
                    self.later.extend(out);
                }
                UiCmd::SetFilter(text) => {
                    if self.panes.get(&self.target).is_some_and(|p| p.refused) {
                        continue;
                    }
                    let out = self.shell.set_filter_in(self.target, &text);
                    self.later.extend(out);
                }
                UiCmd::ResetAll => {
                    if let Some(p) = self.panes.get_mut(&self.target) {
                        p.fresh = true;
                    }
                    self.busy = false;
                    self.prepared = Prepared::default();
                    self.sort = None;
                    self.sort_probe = None;
                }
                UiCmd::PopView(id) => self.pop_view(self.target, id),
                UiCmd::PrepareTable {
                    filter,
                    is_default,
                    selected,
                    saved,
                    hide_completed,
                    columns,
                } => {
                    self.prepared = Prepared {
                        hide_completed,
                        columns,
                        filter,
                        is_default,
                        selected,
                        saved,
                    };
                }
                UiCmd::SavedFilters(saved) => {
                    if let Some(v) = self.top_mut(self.target) {
                        v.saved = saved;
                    }
                    self.sync_hints();
                }
                UiCmd::ReadOnly(on) => self.read_only = on,
                UiCmd::Hotkeys(hotkeys) => {
                    self.hotkeys = hotkeys;
                    self.sync_hints();
                }
                UiCmd::Prefs(prefs) => self.set_prefs(prefs),
                UiCmd::Resort {
                    view,
                    column,
                    newest_first,
                } => self.shell.resort(&view, &column, newest_first),
                UiCmd::Keys(keys) => self.set_keys(keys),
                UiCmd::Mouse(on) => {
                    self.mouse = on;
                    self.shell.set_mouse(on);
                }
                UiCmd::SortProbe(probe) => self.sort_probe = Some(probe),
                UiCmd::PrepareSort {
                    column,
                    newest_first,
                } => self.sort = Some((column, newest_first)),
                UiCmd::Replay(k) => self.replay = Some(k),
                UiCmd::Theme(theme) => self.set_theme(*theme),
                UiCmd::Busy(busy) => self.busy = busy,
                UiCmd::Overrides { view, keys } => {
                    if let Some(m) = self.view_mut(&view) {
                        m.overrides = keys;
                    }
                }
                UiCmd::Header(h) => {
                    if let Some(t) = &mut self.title {
                        t.set(&h.context, &h.namespace);
                    }
                    self.shell.header.info = h;
                }
                UiCmd::Rbac(r) => self.shell.header.info.rbac = r,
                UiCmd::Completions(w) => self.shell.prompt_mut().set_completions(w),
                UiCmd::Dialog { token, mut dialog } => {
                    dialog.set_theme(&self.theme);
                    self.busy = false;
                    self.modals.push_back((token, dialog));
                }
                UiCmd::CloseDialog(token) => self.modals.retain(|(t, _)| *t != token),
                UiCmd::Hints { view, hints } => {
                    if let Some(m) = self.view_mut(&view) {
                        m.hints = hints;
                    }
                    self.sync_hints();
                }
            }
        }
    }
}
