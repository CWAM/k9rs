//! Key handling.

use k9rs_core::{Action, Key, KeyCode};

use crate::keymap::{Lookup, ids};

use super::{ALL_CONTAINERS_COMMAND, JAQ_COMMAND, LogView, PIPE_COMMAND};

pub(super) const HSCROLL_STEP: usize = 8;

impl LogView {
    fn do_nav(&mut self, id: &str) -> bool {
        let page = isize::try_from(self.height.max(1)).unwrap_or(isize::MAX);
        match id {
            ids::UP => self.scroll_by(-1),
            ids::DOWN => self.scroll_by(1),
            ids::PAGE_UP => self.scroll_by(-page),
            ids::PAGE_DOWN => self.scroll_by(page),
            ids::HALF_UP => self.scroll_by(-(page / 2).max(1)),
            ids::HALF_DOWN => self.scroll_by((page / 2).max(1)),
            ids::TOP => {
                self.follow = false;
                self.top_id = self.first_id;
            }
            ids::BOTTOM => self.resume_follow(),
            ids::LEFT => self.hscroll = self.hscroll.saturating_sub(HSCROLL_STEP),
            ids::RIGHT => self.hscroll += HSCROLL_STEP,
            ids::TOGGLE_WIDE => {
                self.cfg.wrap = !self.cfg.wrap;
                self.hscroll = 0;
            }
            ids::SEARCH_NEXT => self.step_match(true),
            ids::SEARCH_PREV => self.step_match(false),
            _ => return false,
        }
        true
    }

    /// Keys while the source list is open: move, mute/unmute, close.
    fn handle_source_list_key(&mut self, cur: usize, key: Key) -> Vec<Action> {
        let last = self.sources.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('P') => self.sources_open = None,
            KeyCode::Up | KeyCode::Char('k') => self.sources_open = Some(cur.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.sources_open = Some((cur + 1).min(last)),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(name) = self.sources.get(cur).map(ToString::to_string) {
                    let now_muted = !self.muted.contains(&name);
                    self.set_source_muted(&name, now_muted);
                }
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    pub(super) fn handle_key(&mut self, key: Key) -> Vec<Action> {
        if let Some(cur) = self.sources_open {
            return self.handle_source_list_key(cur, key);
        }
        let plain = !key.ctrl && !key.alt;
        // k9s saves with `ctrl-s`; `s` does too.
        if key.ctrl && !key.alt && key.code == KeyCode::Char('s') {
            return self.save();
        }
        if plain
            && !self.matcher.is_pending()
            && let KeyCode::Char(c) = key.code
        {
            let handled = match c {
                't' => {
                    self.cfg.show_time = !self.cfg.show_time;
                    true
                }
                'T' => {
                    self.cfg.utc = !self.cfg.utc;
                    true
                }
                'p' => {
                    self.cfg.show_source = !self.cfg.show_source;
                    true
                }
                'P' => {
                    self.sources_open = Some(0);
                    true
                }
                'J' => {
                    self.cfg.json_pretty = !self.cfg.json_pretty;
                    self.recount();
                    true
                }
                'L' => {
                    self.level_filter = self.level_filter.next();
                    true
                }
                '|' => return vec![Action::Command(PIPE_COMMAND.to_owned())],
                'E' => return vec![Action::Command(JAQ_COMMAND.to_owned())],
                'f' => {
                    if self.follow {
                        self.pause_at_current();
                    } else {
                        self.resume_follow();
                    }
                    true
                }
                'c' => {
                    self.clear();
                    true
                }
                's' => return self.save(),
                'm' => {
                    self.mark();
                    true
                }
                'a' => return vec![Action::Command(ALL_CONTAINERS_COMMAND.to_owned())],
                'K' => {
                    self.cfg.column_lock = !self.cfg.column_lock;
                    let state = if self.cfg.column_lock { "on" } else { "off" };
                    return vec![
                        Action::Status(format!("column lock {state}")),
                        Action::Render,
                    ];
                }
                _ => false,
            };
            if handled {
                return vec![Action::Render];
            }
        }
        match self.matcher.feed(&self.keymap, key) {
            Lookup::Action(id) if self.do_nav(&id) => vec![Action::Render],
            _ => Vec::new(),
        }
    }
}
