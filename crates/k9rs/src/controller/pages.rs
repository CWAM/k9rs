//! Tables of what k9rs itself knows: contexts, aliases, help and port-forwards.

use k9rs_core::{Action, CellValue, ColumnSpec, Delta, Gvr, Health, ObjectKey, Row};
use k9rs_tui::KeyHint;

use super::{AppController, Special, ViewKind, ViewState, extras, view_gvr};
use crate::live::TaskGuard;
use crate::msg::UiCmd;
use crate::{command, pf};

impl AppController {
    // -------------------------------------------------------- static tables

    pub(super) fn push_static(
        &mut self,
        title: &str,
        special: Special,
        cols: Vec<ColumnSpec>,
        rows: Vec<(String, Vec<String>)>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &Gvr::new("k9rs.local", "v1", title));
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|(name, cells)| Row {
                key: ObjectKey::new(vg.clone(), None, name),
                cells: cells.into_iter().map(CellValue::Text).collect(),
                health: Health::Unknown,
                labels: k9rs_core::Labels::default(),
            })
            .collect();
        let view = extras::blank(ViewKind::Table, vg.clone());
        let view = ViewState { special, ..view };
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title: title.to_owned(),
            },
        );
        self.act(Action::SetColumns(vg.clone(), cols));
        self.act(Action::TableDelta(vg, Delta::reset(rows)));
    }

    pub(super) fn push_contexts(&mut self) {
        let cur = self.live.as_ref().map(|l| l.context.clone());
        let pinned = self.pinned_contexts();
        let mut rows: Vec<(String, Vec<String>)> = self
            .cfg
            .kubeconfigs
            .contexts()
            .into_iter()
            .map(|c| {
                let mark = if cur.as_deref() == Some(&c.name) {
                    "*"
                } else {
                    ""
                };
                (
                    c.name.clone(),
                    vec![
                        format!("{}{mark}", c.name),
                        c.cluster,
                        c.user.unwrap_or_default(),
                        c.namespace.unwrap_or_default(),
                        c.server.unwrap_or_default(),
                    ],
                )
            })
            .collect();
        let mut cols = ["NAME", "CLUSTER", "USER", "NAMESPACE", "SERVER"]
            .map(ColumnSpec::text)
            .to_vec();
        // The keys, only once something is pinned.
        if !pinned.is_empty() {
            cols.push(ColumnSpec::text("PIN"));
            for (name, cells) in &mut rows {
                let slot = pinned.iter().position(|p| p == name);
                cells.push(slot.map_or_else(String::new, |i| format!("alt-{}", i + 1)));
            }
        }
        self.push_static("contexts", Special::Contexts, cols, rows);
        let rename = self
            .svc
            .keys()
            .first(crate::keys::Scope::Table, "context.rename");
        if let (Some(key), Some(view)) = (rename, self.views.last()) {
            self.ui(UiCmd::Hints {
                view: view.view_gvr.clone(),
                hints: vec![KeyHint::new(key, "rename")],
            });
        }
    }

    pub(super) fn push_aliases(&mut self) {
        let Some(l) = &self.live else {
            self.err("not connected");
            return;
        };
        let mut rows: Vec<(String, Vec<String>)> = Vec::new();
        for (g, i) in l.discovery.iter().filter(|(_, i)| i.preferred) {
            let mut names = vec![
                g.resource.clone(),
                i.singular.clone(),
                i.kind.to_lowercase(),
            ];
            names.extend(i.short_names.iter().cloned());
            names.sort();
            names.dedup();
            rows.push((g.resource.clone(), vec![names.join(","), g.to_string()]));
        }
        for (a, t) in &self.cfg.aliases {
            rows.push((a.clone(), vec![a.clone(), t.clone()]));
        }
        rows.sort();
        let cols = ["ALIASES", "RESOURCE"].map(ColumnSpec::text).to_vec();
        self.push_static("aliases", Special::Aliases, cols, rows);
    }

    pub(super) fn push_help(&mut self) {
        let keys = self.svc.keys();
        let rows = [
            (
                ":pods [ns] [-l sel] [@ctx] [/filter]",
                "open a resource list (any order; aliases may have arguments)",
            ),
            (":pods,svc / :workloads", "several kinds in one table"),
            (
                "{history.back} / {history.forward} / :history",
                "back / forward / visited views",
            ),
            ("{history.last}", "the previous view (again to come back)"),
            (
                "{tab.new} / {tab.close} (:tab, :tabclose)",
                "new tab of this view / close the tab",
            ),
            (
                "{tab.next} / {tab.prev}, {tab.go_1}-{tab.go_9}",
                "next / previous tab, tab by number",
            ),
            (
                "{pane.split_vertical} / {pane.split_horizontal} (:vsplit, :split)",
                "split side by side / one above the other",
            ),
            (
                "{pane.focus_next} / {pane.close} (:focus, :close)",
                "focus the next pane / close the pane",
            ),
            ("{palette}", "command palette"),
            ("{help} / {aliases}", "this help / aliases (again to close)"),
            (
                "{header.toggle} / {crumbs.toggle}",
                "hide or show the header / breadcrumbs",
            ),
            ("{table.save}", "save the table as CSV"),
            ("{sanitize} (pods)", "delete the completed and failed pods"),
            ("{used_by}", "what uses this config map, secret, account, …"),
            (
                "{table.copy_namespace} / {table.warp}",
                "copy the row's namespace / show the kind in it",
            ),
            (
                "{context.rename} (:ctx)",
                "rename a context (writes the kubeconfig)",
            ),
            (
                "{logs:logs.mark} / {logs:logs.all_containers} (logs)",
                "mark the place / all containers or one",
            ),
            (
                "{logs:logs.save} / {logs:logs.column_lock} (logs)",
                "save to a file / lock the columns",
            ),
            ("{table.faults}", "show only unhealthy rows"),
            ("{table.hide_completed}", "hide or show completed pods"),
            ("ctrl-s (filter)", "save the filter for this kind"),
            ("{table.events}", "events of the selected object"),
            (
                "{table.why} / :why",
                "why the selected object is unhealthy; enter opens a → line, {panels:why.refresh} reads again",
            ),
            (
                "{table.timeline} / :timeline",
                "state changes of the selected object this session",
            ),
            ("{shell} / {attach}", "shell (node shell on nodes) / attach"),
            ("{port_forward}", "port-forward"),
            ("{delete} (:pf)", "stop a port-forward"),
            ("{table.xray}", "relationship tree of the selected object"),
            ("{table.columns}", "choose the columns of this kind"),
            ("{table.warnings}", "mark rows with recent warning events"),
            (
                "{table.explain} / :explain <kind>[.field]",
                "schema browser: enter into, backspace up, / search fields",
            ),
            (
                "enter (:helm)",
                "release history; {helm.values}/{helm.manifest}/{helm.notes}: values, manifest, notes",
            ),
            ("{node.debug} (nodes)", "node debug: a pod on the node, then attach"),
            ("{debug} (pods)", "add a debug container and attach"),
            ("{transfer} (pods)", "copy files to or from a container"),
            ("{create}", "create from a template in $EDITOR"),
            ("{table.enter}", "drill down"),
            ("{detail:detail.diff} (YAML)", "diff against last-applied"),
            ("{yaml} / {describe}", "YAML / describe the selected row"),
            (
                "{namespace.all} / {namespace.favorite_1}-{namespace.favorite_9}",
                "all namespaces / favourite namespace",
            ),
            (
                "{logs} / {logs_previous}",
                "logs / previous logs (pods, containers, workloads)",
            ),
            (
                "{logs:logs.tail}-{logs:logs.since_1h} (logs)",
                "tail, head, last 1m, 5m, 15m, 30m, 1h",
            ),
            (
                "{logs:logs.json} / {logs:logs.level} / {logs:logs.sources} (logs)",
                "JSON pretty, level filter, sources",
            ),
            (
                "{logs:logs.pipe} (logs)",
                "pipe the shown lines into a command",
            ),
            ("{logs:logs.jaq} (logs)", "jaq expression over JSON lines"),
            ("{decode}", "decode a secret (again to toggle back)"),
            (
                "{table.copy}",
                "copy the name or view text (on nodes: cordon, unless read-only)",
            ),
            ("{delete} / {edit} / …", "actions: see the footer"),
            ("{prompt.filter}", "filter (regex, !inverse, -l selector)"),
            (
                "{view.back} / {view.quit}",
                "back / at the bottom: close the pane or tab, else quit",
            ),
        ]
        .into_iter()
        .map(|(k, v)| {
            let (k, v) = (keys.expand(k), keys.expand(v));
            // Unbound actions would otherwise share a row name.
            (format!("{k} {v}"), vec![k, v])
        })
        .chain(command::COMMANDS.iter().filter(|c| c.everywhere).map(|c| {
            let names = c.names.iter().map(|n| format!(":{n}")).take(2);
            let usage = format!("{} {}", names.collect::<Vec<_>>().join(" / "), c.args);
            let usage = usage.trim_end().to_owned();
            (usage.clone(), vec![usage, c.help.to_owned()])
        }))
        .chain(self.cfg.hotkeys.iter().map(|h| {
            let what = if h.description.is_empty() {
                format!(":{}", h.command)
            } else {
                format!("{} (:{})", h.description, h.command)
            };
            (h.name.clone(), vec![h.short_cut.clone(), what])
        }))
        .collect::<Vec<_>>();
        let cols = ["KEY", "ACTION"].map(ColumnSpec::text).to_vec();
        self.push_static("help", Special::Help, cols, rows);
    }

    /// The `:pf` view.
    pub(super) fn push_forwards(&mut self) {
        let Some(live) = &self.live else {
            self.err("not connected");
            return;
        };
        let forwards = live.forwards.forwards();
        self.push_static("portforwards", Special::Forwards, pf::columns(), Vec::new());
        if let Some(top) = self.views.last_mut() {
            let task = tokio::spawn(pf::run_view(
                top.view_gvr.clone(),
                forwards,
                self.actions.clone(),
            ));
            top.task = Some(TaskGuard(task));
        }
    }
}
