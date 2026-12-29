//! [`ActionService`]: the controller's way into the flows.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use k9rs_core::{Action, Key};
use k9rs_plugin::PluginSet;
use k9rs_resources::actions::ACTIONS;
use k9rs_tui::keymap::normalize;
use k9rs_tui::{DialogValue, KeyHint, Selection};
use tokio::sync::mpsc::UnboundedSender;

use super::bindings::scope_gvr;
use super::dispatch::dispatch;
use super::hints::{action_hints, add_hints, plugin_hints};
use super::{Io, Override, Runtime, Suspend, ViewCtx, single_key};
use crate::keys::{Keys, Press};
use crate::msg::UiCmd;

// ------------------------------------------------------------------ service

/// Owned by the controller: runs flows on background tasks.
pub struct ActionService {
    io: Io,
    rt: Runtime,
}

impl ActionService {
    /// A service talking through `ui` and `actions`.
    pub fn new(ui: UnboundedSender<UiCmd>, actions: UnboundedSender<Action>, rt: Runtime) -> Self {
        Self {
            io: Io::new(ui, actions),
            rt,
        }
    }

    /// The switch [`Io::writable`] reads. The controller owns its value; the
    /// xray tree shares it.
    pub fn read_only_gate(&self) -> Arc<AtomicBool> {
        self.io.gate.clone()
    }

    /// What suspends the UI.
    pub fn suspender(&self) -> Arc<dyn Suspend> {
        self.rt.suspend.clone()
    }

    /// Replace the runtime (terminal suspender, plugins, editor).
    pub fn set_runtime(&mut self, rt: Runtime) {
        self.rt = rt;
    }

    /// Replace the key bindings (`keymap.yaml` was read again).
    pub fn set_keys(&mut self, keys: Arc<Keys>) {
        self.rt.keys = keys;
    }

    /// Replace the loaded plugins (another context, or changed files).
    pub fn set_plugins(&mut self, plugins: Arc<PluginSet>) {
        self.rt.plugins = plugins;
    }

    /// Dialog channel and runtime for a flow that lives elsewhere (helm) and
    /// always opens a dialog: keys are held back until that first dialog.
    pub fn flow_holding_keys(&self) -> (Io, Runtime) {
        let io = self.io.for_flow();
        io.hold_keys();
        (io, self.rt.clone())
    }

    /// Deliver a dialog answer to the flow waiting for it.
    pub fn answer(&self, token: u64, value: Option<DialogValue>) {
        self.io.answer(token, value);
    }

    /// Handle a key pressed in `ctx`'s table. Spawns; never blocks the controller.
    pub fn on_key(&self, ctx: ViewCtx, press: Press, sel: Selection) {
        let (io, rt) = (self.io.for_flow(), self.rt.clone());
        // In a mixed view the row under the cursor says which kind acts.
        let ctx = match &sel.key {
            Some(key) => match ctx.of_row(key) {
                Some(c) => ViewCtx {
                    peers: ctx.peers.clone(),
                    ..c.clone()
                },
                None => return self.io.error("this row's kind is not ready yet"),
            },
            None => ctx,
        };
        if sel.key.is_some() && ctx.action_descriptor().is_some() && could_be_bound(&rt, press.key)
        {
            // Sent from here, before any waiting, so no later key slips through.
            io.hold_keys();
        }
        tokio::spawn(async move {
            dispatch(&ctx, &rt, &io, &press, &sel).await;
            io.idle();
        });
    }

    /// The keys of the `override: true` plugins of `ctx`'s view.
    pub fn override_keys(&self, ctx: &ViewCtx) -> Vec<Override> {
        let mut keys = Vec::new();
        let mixed = !ctx.peers.is_empty();
        for ctx in ctx.kinds() {
            if ctx.action_descriptor().is_none() {
                continue;
            }
            let gvr = scope_gvr(ctx);
            let mut sc = ctx.scope_ctx();
            sc.gvr_string = &gvr;
            let kind = mixed.then(|| ctx.gvr.to_string());
            keys.extend(
                self.rt
                    .plugins
                    .plugins_for(&sc, ctx.read_only)
                    .into_iter()
                    .filter(|e| e.plugin.override_)
                    .filter_map(|e| single_key(e.shortcut.as_str()))
                    .map(|key| (kind.clone(), key)),
            );
        }
        keys.dedup();
        keys
    }

    /// The channels and environment of a new flow that is not an action.
    pub fn flow(&self) -> (Io, Runtime) {
        (self.io.for_flow(), self.rt.clone())
    }

    /// The key bindings.
    pub fn keys(&self) -> Arc<Keys> {
        self.rt.keys.clone()
    }

    /// Forget flows of the previous cluster session (context switch).
    pub fn reset(&self) {
        self.io.reset();
    }

    /// Recompute the footer hints of `ctx`'s view (for a mixed view, those of
    /// all its kinds).
    pub fn refresh_hints(&self, ctx: ViewCtx) {
        let (io, rt) = (self.io.clone(), self.rt.clone());
        tokio::spawn(async move {
            // Plugins of every kind first: the footer is one line, so what the
            // user configured must not be the part that is cut off.
            let mut hints: Vec<KeyHint> = Vec::new();
            for kind in ctx.kinds() {
                if kind.action_descriptor().is_some() {
                    add_hints(&mut hints, plugin_hints(kind, &rt));
                }
            }
            for kind in ctx.kinds() {
                if let Some(desc) = kind.action_descriptor() {
                    let acts = kind
                        .actions(&desc, kind.scope_ctx_ns(), kind.read_only)
                        .await;
                    add_hints(&mut hints, action_hints(&rt, &acts));
                }
                add_hints(&mut hints, crate::shell::extra_hints(kind, &rt.keys));
            }
            // Stable: refused ones go last, the first a narrow footer drops.
            hints.sort_by_key(|h| h.denied);
            if hints.is_empty() {
                return;
            }
            io.ui(UiCmd::Hints {
                view: ctx.view_gvr.clone(),
                hints,
            });
        });
    }
}

/// Might `key` start an action or a plugin?
fn could_be_bound(rt: &Runtime, key: Key) -> bool {
    let key = Some(normalize(key));
    ACTIONS
        .iter()
        .flat_map(|a| a.default_keys)
        .any(|k| single_key(k) == key)
        || rt
            .plugins
            .entries()
            .iter()
            .any(|e| single_key(e.shortcut.as_str()) == key)
}
