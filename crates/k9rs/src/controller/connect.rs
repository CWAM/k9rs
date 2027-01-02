//! Connecting to a context and reading discovery again. The API server is asked
//! by tasks, so that a slow one does not hold up keys: the controller goes on,
//! and the answer is put to use when it comes (see [`super::fetches`]).

use std::path::PathBuf;
use std::sync::Arc;

use k9rs_config::state::SavedPane;
use k9rs_core::{Action, ConnState, Scope};
use k9rs_kube::{
    AccessCache, ClusterSession, Discovery, Kubeconfigs, MetricsClient, MetricsConfig,
};
use k9rs_tui::PaneId;
use k9rs_tui::chrome::{HeaderInfo, Rbac};

use super::fetches::Slot;
use super::{AppController, DISCOVERY_TTL, Live, connect, nav};
use crate::command::ResourceCmd;
use crate::favorites::Favorites;
use crate::msg::UiCmd;
use crate::nsstate;
use crate::pf;
use crate::pf::PfSession;

/// What to do once a context has been reached.
pub(super) struct Arrival {
    /// The context asked for (`None`: the kubeconfig's current one).
    pub context: Option<String>,
    /// The user switched from another one: a placeholder is on screen.
    pub switched: bool,
    /// Open this rather than what the context starts with.
    pub then: Option<ResourceCmd>,
    /// The other panes to open again.
    pub others: Vec<(PaneId, SavedPane)>,
    /// What to tell the user.
    pub note: Option<String>,
    /// A command line typed while connecting, run once there, with that
    /// context's aliases.
    pub typed: Option<String>,
}

/// The kinds `session` serves, from the cache in `cache_dir` if it is fresh.
pub(super) async fn discover(
    session: &ClusterSession,
    cache_dir: Option<PathBuf>,
) -> Result<Discovery, String> {
    let client = session.client();
    let context = session.context_name().unwrap_or("default");
    match cache_dir {
        Some(dir) => Discovery::load_or_fetch(client, &dir, context, DISCOVERY_TTL).await,
        None => Discovery::fetch(client).await,
    }
    .map_err(|e| e.to_string())
}

impl AppController {
    /// Connect to the context the command line or the kubeconfig names.
    pub(super) fn start(&mut self) {
        self.begin_connect(Arrival {
            context: self.cfg.context.clone(),
            switched: false,
            then: None,
            others: Vec::new(),
            note: None,
            typed: None,
        });
    }

    /// Connect in the background; [`Self::arrive`] follows. A connection still
    /// being made is given up.
    pub(super) fn begin_connect(&mut self, arrival: Arrival) {
        self.act(Action::ConnState(ConnState::Connecting));
        // It would be applied to the wrong cluster.
        self.cancel_session(Slot::Discovery);
        self.stale_groups.clear();
        // It is for the session being replaced.
        self.cancel_session(Slot::Credentials);
        self.reload_again = false;
        let options = match self.connect_options(arrival.context.as_deref()) {
            Ok(o) => o,
            Err(e) => {
                self.cancel_session(Slot::Connect);
                self.connecting = None;
                return self.connect_failed(arrival.context.as_deref(), &e);
            }
        };
        let kubeconfigs = Arc::clone(&self.cfg.kubeconfigs);
        let cache_dir = self.cfg.cache_dir.clone();
        let context = arrival.context.clone();
        self.connecting = Some(arrival);
        let get = async move {
            let session = ClusterSession::connect_with(&kubeconfigs, context.as_deref(), &options)
                .await
                .map_err(|e| match options.tls.unauthorized_hint(&e) {
                    Some(hint) => format!("{e}; {hint}"),
                    None => e.to_string(),
                })?;
            let discovery = discover(&session, cache_dir).await?;
            Ok((session, discovery))
        };
        self.fetch_session(Slot::Connect, get, |c, got| {
            Box::pin(async move { c.arrive(got) })
        });
    }

    fn arrive(&mut self, got: Result<(ClusterSession, Discovery), String>) {
        let Some(arrival) = self.connecting.take() else {
            return;
        };
        let (session, discovery) = match got {
            Ok(got) => got,
            Err(e) => return self.connect_failed(arrival.context.as_deref(), &e),
        };
        if arrival.switched {
            // The placeholder, and whatever was opened while waiting.
            self.drop_other_views();
            self.reset_views();
        }
        self.install(session, discovery, true);
        let restored = match arrival.then {
            Some(r) => {
                self.open_resource_cmd(r);
                false
            }
            None => self.open_initial(),
        };
        if !restored {
            self.reopen_others(arrival.others);
        }
        if arrival.switched
            && let Some(context) = &arrival.context
        {
            self.sync_kubectl_context(context);
        }
        if let Some(note) = arrival.note {
            self.act(Action::Status(note));
        }
        if let Some(line) = arrival.typed {
            // On top of what the context starts with, which may still be on its
            // way.
            if self.opening() {
                self.typed_next = Some((self.current_pane(), line));
            } else {
                self.command(&line);
            }
        }
    }

    /// The kubeconfig changed while connecting: start over if what is being
    /// connected to did.
    pub(super) fn reconnect_if_changed(&mut self, old: &Kubeconfigs) {
        let new = &self.cfg.kubeconfigs;
        let target = |k: &Kubeconfigs| {
            let context = self.connecting.as_ref().and_then(|a| a.context.as_deref());
            let context = context.or_else(|| k.current_context())?;
            k.fingerprint(context)
        };
        if target(old) != target(new)
            && let Some(arrival) = self.connecting.take()
        {
            self.begin_connect(arrival);
        }
    }

    /// `group` changed: discover it again in the background, one group at a
    /// time so that no answer undoes another.
    pub(super) fn on_discovery_changed(&mut self, group: String) {
        self.stale_groups.insert(group);
        self.refresh_discovery();
    }

    fn refresh_discovery(&mut self) {
        if self.session_busy(Slot::Discovery) {
            return;
        }
        let Some(live) = &self.live else { return };
        let Some(group) = self.stale_groups.pop_first() else {
            return;
        };
        let mut discovery = (*live.discovery).clone();
        let client = live.session.client().clone();
        let get = async move {
            let done = discovery.refresh_group(&client, &group).await;
            done.map(|()| discovery)
        };
        self.fetch_session(Slot::Discovery, get, |c, got| {
            Box::pin(async move {
                if let (Some(live), Ok(d)) = (&mut c.live, got) {
                    live.discovery = Arc::new(d);
                    c.send_completions();
                }
                c.refresh_discovery();
            })
        });
    }
}

impl AppController {
    // ------------------------------------------------------------ connecting

    /// Open what a context starts with; `true` when that was its saved tabs.
    fn open_initial(&mut self) -> bool {
        // As k9s: `-c` wins the first time, then each context returns to the
        // view it was left in.
        let asked = !std::mem::replace(&mut self.started, true) && self.cfg.initial_explicit;
        if !asked && self.restore_tabs() {
            return true;
        }
        let first = (!asked)
            .then(|| self.last_view())
            .flatten()
            .unwrap_or_else(|| self.cfg.initial_command.clone());
        self.command(&first);
        if self.views.is_empty() && !self.opening() {
            self.command("pods");
        }
        false
    }

    /// Use an existing session (tests pass a mock client). Runs discovery.
    pub async fn attach(&mut self, session: ClusterSession, watch: bool) -> Result<(), String> {
        let discovery = connect::discover(&session, self.cfg.cache_dir.clone()).await?;
        self.install(session, discovery, watch);
        Ok(())
    }

    /// Make `session`, whose kinds are `discovery`, the one in use.
    fn install(&mut self, session: ClusterSession, discovery: Discovery, watch: bool) {
        let client = session.client().clone();
        let context = session.context_name().unwrap_or("default").to_owned();
        let key = self
            .cfg
            .kubeconfigs
            .context(&context)
            .map_or_else(|| context.clone(), |c| c.cluster);
        let watcher = watch.then(|| Discovery::watch_changes(session.reflectors()));
        let metrics = MetricsClient::new(
            client.clone(),
            MetricsConfig {
                interval: self.cfg.metrics_interval,
            },
        );
        let client_for_forwards = client.clone();
        let access = Arc::new(AccessCache::new(client));
        let permissions = watch.then(|| {
            k9rs_kube::watch_permissions(
                session.reflectors(),
                access.clone(),
                k9rs_kube::rbac::UNWATCHED_TTL,
            )
        });
        // Active namespace: CLI > persisted > context default.
        if self.cfg.namespace.is_none() {
            let ns = nsstate::starting(
                None,
                self.cfg.state_path.as_deref(),
                &key,
                &context,
                session.default_namespace(),
            );
            self.set_active(ns);
        }
        let saved = self
            .cfg
            .exec
            .forwards_path
            .clone()
            .map(|path| pf::Saved::new(path, self.state_key(&key, &context)));
        let forwards = PfSession::new(
            client_for_forwards,
            saved,
            self.marks.clone(),
            self.actions.clone(),
        );
        if self.cfg.exec.restore_port_forwards {
            self.restore_forwards(forwards.forwards());
        }
        let loaded =
            self.cfg.config_dir.as_deref().map(|d| {
                k9rs_config::load_context_config(d, &key, &context).map_err(|e| e.summary())
            });
        let (context_config, context_read_only) = match loaded {
            Some(Ok(c)) => {
                let read_only = c.as_ref().and_then(|c| c.read_only);
                (c, read_only)
            }
            // Do not guess that an unreadable file allows changes.
            Some(Err(e)) => {
                self.err(format!("context config, staying read-only: {e}"));
                (None, Some(true))
            }
            None => (None, None),
        };
        let context_config = context_config.unwrap_or_default();
        self.context_view = context_config.view.active;
        self.context_logo = context_config.logo;
        let configured = context_config.namespace;
        self.load_user_files(&key, &context);
        self.favorites = Favorites::open(
            self.cfg.state_path.as_deref(),
            self.state_key(&key, &context),
            configured.favorites,
            configured.lock_favorites,
        );
        if let Scope::Namespace(n) = &self.namespace {
            self.favorites.visit(n);
        }
        let auth = session.auth_failures();
        let unauthorized = session.unauthorized_hint();
        self.live = Some(Live {
            tables: Arc::default(),
            auth,
            unauthorized,
            forwards,
            session,
            discovery: Arc::new(discovery),
            metrics,
            access,
            permissions,
            context,
            cluster: key,
            watcher,
            namespaces: nav::NamespaceCache::default(),
        });
        self.metrics_fallback(&Scope::AllNamespaces.into());
        self.apply_context_read_only(context_read_only);
        self.send_prefs();
        self.refresh_namespaces();
        self.send_completions();
        self.act(Action::ConnState(ConnState::Live));
        self.send_header(Rbac::Unknown);
        self.report_partial_discovery();
        self.say_after_connecting();
    }

    /// Say once, after connecting, what is unusual about this connection:
    /// TLS workarounds that are on (ADR-0016), and a server outside the
    /// supported range.
    fn say_after_connecting(&self) {
        let tls = self.live.as_ref().and_then(|l| l.session.tls().summary());
        let notes: Vec<String> = [tls, self.unsupported_version()]
            .into_iter()
            .flatten()
            .collect();
        if !notes.is_empty() {
            self.act(Action::Status(notes.join("; ")));
        }
    }

    fn restore_forwards(&self, forwards: pf::Forwards) {
        let actions = self.actions.clone();
        tokio::spawn(async move {
            let (ok, failed) = forwards.restore().await;
            if !failed.is_empty() {
                let _ = actions.send(Action::Error(format!(
                    "cannot restore port-forward {}",
                    failed.join("; ")
                )));
            } else if ok > 0 {
                let _ = actions.send(Action::Status(format!("restored {ok} port-forward(s)")));
            }
        });
    }

    /// `attempted`: the context that could not be reached (`None`: the kubeconfig default).
    fn connect_failed(&mut self, attempted: Option<&str>, error: &str) {
        self.act(Action::ConnState(ConnState::Failed(error.to_owned())));
        self.err(format!("cannot connect: {error}"));
        self.live = None;
        self.reset_views();
        self.collapse_panes();
        // The header keeps saying where we tried to go, not "-".
        let ctx = attempted
            .map(str::to_owned)
            .or_else(|| self.cfg.kubeconfigs.current_context().map(str::to_owned))
            .unwrap_or_default();
        let info = self.cfg.kubeconfigs.context(&ctx);
        self.ui(UiCmd::Header(HeaderInfo {
            cluster: info.as_ref().map(|c| c.cluster.clone()).unwrap_or_default(),
            namespace: info
                .and_then(|c| c.namespace)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| self.ns_label()),
            context: ctx,
            ..HeaderInfo::default()
        }));
        self.push_contexts();
    }

    // ------------------------------------------------------- ctx / ns switch

    pub(super) fn switch_context(&mut self, name: &str, then: Option<ResourceCmd>) {
        if self.cfg.kubeconfigs.context(name).is_none() {
            self.err(format!("context {name:?} not found"));
            return;
        }
        // Drop the old session cleanly: views (and their watches) first.
        let mut others = self.other_specs();
        // A switch that had not arrived yet: its panes are still wanted.
        if let Some(superseded) = self.connecting.take()
            && others.is_empty()
        {
            others = superseded.others;
        }
        self.drop_other_views();
        self.svc.reset();
        self.views.clear();
        self.replacing = None;
        self.filters.clear();
        self.restrictions.clear();
        // Asked of the context being left.
        self.drop_requests();
        self.typed_next = None;
        self.pick = None;
        self.pipe.forget();
        self.cancel_compare();
        self.live = None;
        // The timeline is of one context.
        self.timeline.clear();
        self.cfg.namespace = None;
        self.ui(UiCmd::ResetAll);
        self.apply_skin(name);
        self.ui(UiCmd::Header(HeaderInfo {
            context: name.to_owned(),
            ..HeaderInfo::default()
        }));
        self.push_text(
            "connecting",
            format!("Connecting to {name}…\n\n`:ctx` picks another context, `:q` quits."),
        );
        self.act(Action::Status(format!("connecting to {name}…")));
        self.begin_connect(connect::Arrival {
            context: Some(name.to_owned()),
            switched: true,
            then,
            others,
            note: None,
            typed: None,
        });
    }

    /// Pick the skin of context `name` (its own, else `ui.skin`).
    pub(super) fn apply_skin(&mut self, name: &str) {
        let (Some(themes), Some(info)) = (&self.cfg.themes, self.cfg.kubeconfigs.context(name))
        else {
            return;
        };
        let choice = themes.for_context(&info.cluster, name);
        if let Some(w) = choice.warning {
            self.err(w);
        }
        self.cfg.theme = choice.theme.clone();
        self.ui(UiCmd::Theme(Box::new(choice.theme)));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use k9rs_core::Gvr;
    use k9rs_kube::{ClusterSession, Kubeconfigs};
    use k9rs_testkit::fake_api::{FakeServer, Handle, Reply, mock_client};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::unbounded_channel;

    use crate::controller::{AppController, ControllerConfig};
    use crate::msg::CtlMsg;

    /// How long the slow answers take.
    const SLOW: Duration = Duration::from_secs(1);

    fn resources(group: &str, plural: &str, kind: &str) -> Value {
        let version = json!({"group":group,"version":"v1","kind":kind});
        json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
            "items":[{"metadata":{"name":group},"versions":[{"version":"v1","freshness":"Current",
                "resources":[{"resource":plural,"responseKind":version,"scope":"Namespaced",
                    "singularResource":kind.to_lowercase(),"verbs":["get","list","watch"]}]}]}]})
    }

    fn review(allowed: bool) -> Reply {
        Reply::Json(
            201,
            json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview",
                "metadata":{},"spec":{},"status":{"allowed":allowed}}),
        )
    }

    /// Serves pods; once `changed`, everything may be listed, and answers
    /// about that and about new API groups are slow.
    fn server(handle: Handle, changed: Arc<AtomicBool>) -> FakeServer {
        FakeServer::spawn(handle, move |req| {
            let changed = changed.load(Ordering::SeqCst);
            let slow = |r| Reply::Delayed(SLOW, Box::new(r));
            match (req.path.as_str(), req.is_watch()) {
                ("/api", _) => Reply::ok(resources("", "pods", "Pod")),
                ("/apis", _) if !changed => Reply::ok(
                    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":[]}),
                ),
                ("/apis", _) => slow(Reply::ok(json!({"kind":"APIGroupList","apiVersion":"v1",
                    "groups":[{"name":"example.com",
                        "versions":[{"groupVersion":"example.com/v1","version":"v1"}],
                        "preferredVersion":{"groupVersion":"example.com/v1","version":"v1"}}]}))),
                ("/apis/example.com/v1", _) => Reply::ok(json!({"kind":"APIResourceList",
                    "apiVersion":"v1","groupVersion":"example.com/v1",
                    "resources":[{"name":"widgets","singularName":"widget","namespaced":true,
                        "kind":"Widget","verbs":["list","watch"]}]})),
                ("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", _) => {
                    let cluster_wide =
                        !String::from_utf8_lossy(&req.body).contains("\"namespace\"");
                    if changed {
                        slow(review(true))
                    } else {
                        review(!cluster_wide)
                    }
                }
                (path, false) if path.ends_with("/pods") => Reply::list(Vec::new(), "1"),
                (path, true) if path.ends_with("/pods") => Reply::Hang,
                _ => Reply::not_found(),
            }
        })
    }

    async fn controller(changed: &Arc<AtomicBool>) -> (AppController, FakeServer, impl Sized) {
        let (client, handle) = mock_client();
        let server = server(handle, Arc::clone(changed));
        let (ui, ui_rx) = unbounded_channel();
        let (actions, actions_rx) = unbounded_channel();
        let cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
        let mut c = AppController::new(cfg, ui, actions);
        c.attach(ClusterSession::from_client(client), false)
            .await
            .unwrap();
        (c, server, (ui_rx, actions_rx))
    }

    #[tokio::test]
    async fn a_changed_api_group_is_discovered_without_waiting_for_it() {
        let changed = Arc::new(AtomicBool::new(false));
        let (mut c, _server, _rx) = controller(&changed).await;
        changed.store(true, Ordering::SeqCst);
        let began = Instant::now();
        c.on_discovery_changed("example.com".into());
        // A second change meanwhile waits its turn.
        c.on_discovery_changed("example.com".into());
        assert!(began.elapsed() < SLOW / 2);
        assert_eq!(c.resolve("widgets"), None);
        c.settle().await;
        let widgets = Gvr::new("example.com", "v1", "widgets");
        assert_eq!(c.resolve("widgets"), Some(widgets));
        assert!(c.stale_groups.is_empty());
    }

    #[tokio::test]
    async fn permissions_are_asked_again_without_waiting_for_the_answer() {
        let changed = Arc::new(AtomicBool::new(false));
        let (mut c, _server, _rx) = controller(&changed).await;
        c.handle(CtlMsg::Command("pods all".into())).await;
        let view = c.views.last().unwrap().view_gvr.clone();
        assert!(c.restrictions.contains_key(&view), "pods are restricted");
        changed.store(true, Ordering::SeqCst);
        c.live.as_ref().unwrap().access.invalidate_all();
        let began = Instant::now();
        c.on_permissions_changed();
        assert!(began.elapsed() < SLOW / 2);
        assert_eq!(c.views.last().unwrap().view_gvr, view);
        c.settle().await;
        let now = c.views.last().unwrap().view_gvr.clone();
        assert_ne!(now, view, "the table was opened again");
        assert!(!c.restrictions.get(&now).is_some_and(|r| r.limited));
    }
}
