//! Log views: which container, opening the stream and its keys.

use std::sync::Arc;

use k9rs_core::{Action, Gvr};
use k9rs_tui::{DialogValue, PickerDialog};
use serde_json::Value;

use super::{
    ALL_CONTAINERS, AppController, ContainerPick, PICKER_TOKENS, ViewKind, ViewState, extras,
};
use crate::history::ObjectView;
use crate::logs::LogSession;
use crate::msg::UiCmd;
use crate::{cluster, logs};

impl AppController {
    /// Ask which container's logs to read.
    pub(super) fn pick_container(
        &mut self,
        gvr: Gvr,
        pod: Arc<Value>,
        containers: Vec<String>,
        previous: bool,
    ) {
        let token = PICKER_TOKENS + self.next_id;
        self.next_id += 1;
        let items = std::iter::once(ALL_CONTAINERS.to_owned())
            .chain(containers.iter().cloned())
            .collect();
        self.pick = Some(ContainerPick {
            token,
            view: self.top_id(),
            gvr,
            pod,
            containers,
            previous,
        });
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(PickerDialog::new("Logs of which container?", items)),
        });
    }

    /// The answer of the container picker.
    pub(super) async fn picked(&mut self, pick: ContainerPick, value: Option<DialogValue>) {
        let Some(DialogValue::Picked(i)) = value else {
            return;
        };
        if pick.view != self.top_id() {
            return;
        }
        // Item 0 is "all containers".
        let container = i
            .checked_sub(1)
            .and_then(|i| pick.containers.get(i).cloned());
        self.open_logs(&pick.gvr, &pick.pod, container, pick.previous)
            .await;
    }

    // ------------------------------------------------------------------ logs

    pub(super) async fn open_logs(
        &mut self,
        gvr: &Gvr,
        obj: &Value,
        container: Option<String>,
        previous: bool,
    ) {
        let Some(live) = &self.live else { return };
        let request = if gvr.is_core() && gvr.resource == "pods" {
            logs::pod_request(obj, container.as_deref(), previous)
        } else if let Some(sel) = logs::workload_selector(gvr, obj) {
            // Following watches the selector; previous logs need the pods now.
            if previous {
                let client = live.session.client().clone();
                let ns = obj
                    .pointer("/metadata/namespace")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let (gvr, obj) = (gvr.clone(), obj.clone());
                let get = {
                    let sel = sel.clone();
                    async move { cluster::pod_names(&client, &ns, &sel).await }
                };
                self.fetch(get, move |c, pods| {
                    Box::pin(async move {
                        match pods {
                            Ok(pods) if pods.is_empty() => c.err(format!("no pods match {sel}")),
                            Ok(pods) => {
                                let request = logs::workload_request(&obj, &sel, &pods, true);
                                c.push_logs(&gvr, &obj, request, None, true);
                            }
                            Err(e) => c.err(e),
                        }
                    })
                });
                return;
            }
            logs::workload_request(obj, &sel, &[], false)
        } else {
            self.act(Action::Status(format!(
                "logs are not available for {}",
                gvr.resource
            )));
            return;
        };
        self.push_logs(gvr, obj, request, container, previous);
    }

    fn push_logs(
        &mut self,
        gvr: &Gvr,
        obj: &Value,
        request: Option<logs::LogRequest>,
        container: Option<String>,
        previous: bool,
    ) {
        let Some(request) = request else {
            self.err("cannot work out which pod to read");
            return;
        };
        let view = ObjectView::Logs {
            container: container.clone(),
            previous,
        };
        let task_actions = self.task_actions();
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let window = logs::Window::from_config(&self.cfg.logger);
        let (session, shared) = LogSession::start(
            &client,
            request,
            &self.cfg.logger,
            window,
            &self.cfg.theme,
            &self.cfg.logs,
            task_actions,
        );
        self.set_log_save_dir(&shared);
        let view_state = ViewState {
            log: Some(session),
            ..extras::blank(ViewKind::Log, gvr.clone())
        };
        self.push_view(view_state, UiCmd::PushLog(shared));
        self.record_object(gvr, obj, view);
    }

    /// A time-window key in the log view: read again with the new window.
    pub(super) fn restart_logs(&mut self, window: logs::Window) {
        let task_actions = self.task_actions();
        let (Some(live), Some(top)) = (&self.live, self.views.last_mut()) else {
            return;
        };
        if let Some(session) = &mut top.log {
            session.restart(
                live.session.client(),
                &self.cfg.logger,
                window,
                task_actions,
            );
        }
    }

    /// `a` in the log view (k9s): every container of the pod, or back.
    pub(super) fn toggle_all_containers(&mut self) {
        let task_actions = self.task_actions();
        let (Some(live), Some(top)) = (&self.live, self.views.last_mut()) else {
            return;
        };
        let Some(session) = &mut top.log else {
            return self.err("all-containers works in a log view");
        };
        let logger = &self.cfg.logger;
        match session.toggle_all_containers(live.session.client(), logger, task_actions) {
            Ok(true) => self.act(Action::Status("all containers".into())),
            Ok(false) => self.act(Action::Status("one container".into())),
            Err(why) => self.act(Action::Status(why.into())),
        }
    }

    /// Point a log view's save command at the screen-dump directory
    /// (`screenDumpDir`) of the current cluster and context.
    pub(crate) fn set_log_save_dir(&self, shared: &crate::logs::SharedLog) {
        let place = self
            .live
            .as_ref()
            .map(|l| (l.cluster.as_str(), l.context.as_str()));
        if let Some(dir) = self.cfg.dump_dir(place) {
            shared.lock().set_save_dir(dir);
        }
    }
}
