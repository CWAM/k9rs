//! HTTP routing and handlers.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{FromRequestParts, Request, State};
use axum::response::Response;
use bytes::Bytes;
use http::{Method, StatusCode, header};
use serde_json::{Value, json};

use crate::registry::Res;
use crate::select::{FieldSelector, Selector};
use crate::store::{ApiError, EvKind, Event, Key, Store, WatchStart};
use crate::{patch, stream, synth, table};

/// Request URIs of the streams that were opened.
pub type StreamLog = Arc<std::sync::Mutex<Vec<String>>>;

/// List and watch requests per resource: the plural, or `plural.group` outside
/// the core group (so polls of `pods.metrics.k8s.io` are not counted as pod lists).
pub type CountLog = Arc<std::sync::Mutex<std::collections::BTreeMap<String, RequestCount>>>;

/// How often one resource was listed and watched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestCount {
    /// `LIST` requests (each page of a paginated list counts once).
    pub list: u64,
    /// `WATCH` requests.
    pub watch: u64,
}

/// The `verb[:resource[:namespace]]` rules in force; tests may change them.
pub type DenyRules = std::sync::Arc<std::sync::RwLock<Vec<String>>>;

/// State shared by all handlers.
pub struct Shared {
    pub files: crate::files::SharedFs,
    /// Where opened streams are recorded.
    pub streams: StreamLog,
    /// The object store.
    pub store: Arc<Store>,
    /// Denied verbs (`*` = all); enforced and reported by access reviews.
    pub deny: DenyRules,
    /// Interval between lines of a followed log.
    pub log_interval: Duration,
    pub minor: u32,
    /// How many list and watch requests were served.
    pub counts: CountLog,
    /// Milliseconds to wait before answering a discovery request.
    pub discovery_delay: Delay,
    /// Milliseconds to wait before answering an access review.
    pub review_delay: Delay,
}

/// A delay in milliseconds that a test can change while the server runs.
pub type Delay = Arc<std::sync::atomic::AtomicU64>;

/// The requests a client makes before it can list anything.
fn is_discovery(path: &str) -> bool {
    matches!(path, "/version" | "/api" | "/apis")
}

type Query = HashMap<String, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fmt {
    Json,
    Table,
    Partial,
}

fn accept_fmt(accept: &str) -> Fmt {
    for part in accept.split(',') {
        if part.contains("as=Table") {
            return Fmt::Table;
        }
        if part.contains("as=PartialObjectMetadata") {
            return Fmt::Partial;
        }
        if part.trim().starts_with("application/json") {
            return Fmt::Json;
        }
    }
    Fmt::Json
}

fn resp(code: u16, ctype: &str, body: impl Into<Body>) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
    if let Ok(v) = header::HeaderValue::from_str(ctype) {
        r.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    r
}

fn json_resp(code: u16, v: &Value) -> Response {
    resp(code, "application/json", v.to_string())
}

fn err(e: &ApiError) -> Response {
    json_resp(e.code, &e.status())
}

enum Route {
    Health,
    Version,
    OpenApiIndex,
    OpenApi(String),
    CoreRoot,
    GroupsRoot,
    Group(String),
    GroupVersion(String, String),
    Resource {
        group: String,
        version: String,
        ns: Option<String>,
        plural: String,
        name: Option<String>,
        sub: Option<String>,
        legacy_watch: bool,
    },
    Unknown,
}

fn route(store: &Store, path: &str) -> Route {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (group, version, rest): (String, String, &[&str]) = match segs.as_slice() {
        ["healthz" | "readyz" | "livez", ..] => return Route::Health,
        ["version"] => return Route::Version,
        ["openapi", "v3"] => return Route::OpenApiIndex,
        ["openapi", "v3", rest @ ..] => return Route::OpenApi(rest.join("/")),
        ["api"] => return Route::CoreRoot,
        ["apis"] => return Route::GroupsRoot,
        ["apis", g] => return Route::Group((*g).into()),
        ["api", v, rest @ ..] => (String::new(), (*v).into(), rest),
        ["apis", g, v, rest @ ..] => ((*g).into(), (*v).into(), rest),
        _ => return Route::Unknown,
    };
    if rest.is_empty() {
        return Route::GroupVersion(group, version);
    }
    let (legacy_watch, rest) = if rest[0] == "watch" {
        (true, &rest[1..])
    } else {
        (false, rest)
    };
    if rest.is_empty() {
        return Route::Unknown;
    }
    let namespaced_form = rest[0] == "namespaces"
        && rest.len() >= 3
        && store
            .find(&group, &version, rest[2])
            .is_some_and(|r| r.namespaced);
    let (ns, r) = if namespaced_form {
        (Some(rest[1].to_owned()), &rest[2..])
    } else {
        (None, rest)
    };
    Route::Resource {
        group,
        version,
        ns,
        plural: r[0].into(),
        name: r.get(1).map(|s| (*s).into()),
        sub: r.get(2).map(|s| (*s).into()),
        legacy_watch,
    }
}

/// `exec`, `attach` and `portforward` requests.
async fn stream_upgrade(sh: &Arc<Shared>, parts: &mut http::request::Parts) -> Response {
    let path = parts.uri.path().to_owned();
    let (ns, name, sub) = match route(&sh.store, &path) {
        Route::Resource {
            group,
            plural,
            ns: Some(ns),
            name: Some(name),
            sub: Some(sub),
            ..
        } if group.is_empty() && plural == "pods" => (ns, name, sub),
        _ => return err(&ApiError::not_found(format!("path {path}"))),
    };
    if denies(
        &rules(&sh.deny),
        "create",
        &format!("pods/{sub}"),
        Some(&ns),
    ) {
        return err(&ApiError::forbidden(format!("pods/{sub} is forbidden")));
    }
    let (_, pods) = sh.store.list("", "pods", Some(&ns));
    if !pods
        .iter()
        .any(|p| p.pointer("/metadata/name").and_then(Value::as_str) == Some(&name))
    {
        return err(&ApiError::not_found(format!("pods \"{name}\" not found")));
    }
    let upgrade = match WebSocketUpgrade::from_request_parts(parts, sh).await {
        Ok(u) => u,
        Err(e) => return err(&ApiError::bad_request(e.to_string())),
    };
    sh.streams
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(parts.uri.to_string());
    match sub.as_str() {
        "exec" => {
            let query: Vec<(String, String)> = parts
                .uri
                .query()
                .into_iter()
                .flat_map(|q| form_urlencoded::parse(q.as_bytes()).into_owned())
                .collect();
            let values = |key: &'static str| {
                query
                    .iter()
                    .filter(move |(k, _)| k == key)
                    .map(|(_, v)| v.clone())
            };
            let command: Vec<String> = values("command").collect();
            let container = values("container").next().unwrap_or_default();
            let target = format!("{ns}/{name}/{container}");
            stream::command(upgrade, sh.files.clone(), target, command)
        }
        "attach" => stream::exec(upgrade),
        "portforward" => {
            let requested = parts
                .uri
                .query()
                .into_iter()
                .flat_map(|q| form_urlencoded::parse(q.as_bytes()))
                .filter(|(k, _)| k == "ports")
                .flat_map(|(_, v)| {
                    v.split(',')
                        .filter_map(|p| p.parse().ok())
                        .collect::<Vec<u16>>()
                })
                .collect();
            stream::portforward(upgrade, requested)
        }
        _ => err(&ApiError::not_found(format!("path {path}"))),
    }
}

/// The catch-all handler.
pub async fn handle(State(sh): State<Arc<Shared>>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    let delay = sh
        .discovery_delay
        .load(std::sync::atomic::Ordering::Relaxed);
    if delay > 0 && is_discovery(parts.uri.path()) {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let delay = sh.review_delay.load(std::sync::atomic::Ordering::Relaxed);
    if delay > 0 && parts.uri.path().ends_with("accessreviews") {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    if parts.headers.contains_key(header::UPGRADE) {
        return stream_upgrade(&sh, &mut parts).await;
    }
    let body = match axum::body::to_bytes(body, 64 << 20).await {
        Ok(b) => b,
        Err(e) => return err(&ApiError::bad_request(e.to_string())),
    };
    let q: Query = parts
        .uri
        .query()
        .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let hdr = |n: header::HeaderName| {
        parts
            .headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let accept = hdr(header::ACCEPT);
    let ctype = hdr(header::CONTENT_TYPE);
    let ctx = Ctx {
        sh: &sh,
        q,
        accept,
        ctype,
        body,
    };
    ctx.dispatch(&parts.method, parts.uri.path())
}

/// One event of a watch response.
fn line(kind: &str, object: &Value, partial: bool) -> Bytes {
    let object = if partial {
        table::partial(object)
    } else {
        object.clone()
    };
    let mut s = json!({"type": kind, "object": object}).to_string();
    s.push('\n');
    Bytes::from(s)
}

/// What a change looks like to a watch with selectors: an object that stops
/// matching is deleted from its point of view, one that starts matching is added.
fn change_line(e: &Event, selected: &impl Fn(&Value) -> bool, partial: bool) -> Option<Bytes> {
    let now = selected(&e.obj);
    let before = e.old.as_ref().filter(|o| selected(o));
    match (e.kind, before) {
        (EvKind::Modified, Some(old)) if !now => {
            let mut gone = old.clone();
            gone["metadata"]["resourceVersion"] = json!(e.rv.to_string());
            Some(line(EvKind::Deleted.as_str(), &gone, partial))
        }
        (EvKind::Modified, None) if now => Some(line(EvKind::Added.as_str(), &e.obj, partial)),
        _ => now.then(|| line(e.kind.as_str(), &e.obj, partial)),
    }
}

fn rules(deny: &DenyRules) -> std::sync::RwLockReadGuard<'_, Vec<String>> {
    deny.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Is a request refused by the `--deny` rules `verb[:resource[:namespace]]`?
///
/// `*` matches anything. A rule naming only a verb (and resource) covers every
/// namespace; the namespace `@cluster` covers only cluster-wide requests, which
/// is what a user bound to some namespaces by `RoleBinding`s sees.
fn denies(rules: &[String], verb: &str, resource: &str, ns: Option<&str>) -> bool {
    let (base, _) = resource.split_once('/').unwrap_or((resource, ""));
    rules.iter().any(|rule| {
        let mut parts = rule.split(':');
        let v = parts.next().unwrap_or_default();
        if v != "*" && v != verb {
            return false;
        }
        let r = parts.next().unwrap_or("*");
        if r != "*" && r != resource && r != base {
            return false;
        }
        match parts.next().unwrap_or("*") {
            "*" => true,
            "@cluster" => ns.is_none(),
            n => ns == Some(n),
        }
    })
}

struct Ctx<'a> {
    sh: &'a Shared,
    q: Query,
    accept: String,
    ctype: String,
    body: Bytes,
}

impl Ctx<'_> {
    fn denied(&self, verb: &str, resource: &str, ns: Option<&str>) -> bool {
        denies(&rules(&self.sh.deny), verb, resource, ns)
    }

    fn body_json(&self) -> Result<Value, ApiError> {
        if self.ctype.contains("yaml") {
            let text = std::str::from_utf8(&self.body)
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            serde_saphyr::from_str(text).map_err(|e| ApiError::bad_request(e.to_string()))
        } else {
            serde_json::from_slice(&self.body).map_err(|e| ApiError::bad_request(e.to_string()))
        }
    }

    /// The UID precondition at `at` in the request body, if it has one.
    fn precondition_uid(&self, at: &str) -> Option<String> {
        let body = self.body_json().ok()?;
        body.pointer(at)?.as_str().map(str::to_owned)
    }

    fn flag(&self, k: &str) -> bool {
        self.q.get(k).is_some_and(|v| v == "true" || v == "1")
    }

    fn dispatch(&self, method: &Method, path: &str) -> Response {
        let store = &self.sh.store;
        match route(store, path) {
            Route::Health => resp(200, "text/plain", "ok"),
            Route::Version => json_resp(
                200,
                &json!({"major": "1", "minor": self.sh.minor.to_string(),
                        "gitVersion": format!("v1.{}.0-k9rs-fake", self.sh.minor),
                        "gitCommit": "fake", "gitTreeState": "clean", "buildDate": "2026-01-01T00:00:00Z",
                        "goVersion": "go1.23", "compiler": "gc", "platform": "linux/amd64"}),
            ),
            Route::OpenApiIndex => json_resp(200, &crate::openapi::index(store)),
            Route::OpenApi(key) => match crate::openapi::document(store, &key) {
                Some(doc) => json_resp(200, &doc),
                None => err(&ApiError::not_found(format!("path {path}"))),
            },
            Route::CoreRoot => self.core_root(),
            Route::GroupsRoot => self.groups_root(),
            Route::Group(g) => self.group(&g),
            Route::GroupVersion(g, v) => self.group_version(&g, &v),
            Route::Resource {
                group,
                version,
                ns,
                plural,
                name,
                sub,
                legacy_watch,
            } => {
                let Some(res) = store.find(&group, &version, &plural) else {
                    return err(&ApiError::not_found(format!(
                        "the server could not find the requested resource ({path})"
                    )));
                };
                if res.namespaced && ns.is_none() && name.is_some() {
                    return err(&ApiError::not_found("namespace-less object"));
                }
                self.resource(
                    method,
                    &res,
                    ns.as_deref(),
                    name.as_deref(),
                    sub.as_deref(),
                    legacy_watch,
                )
            }
            Route::Unknown => err(&ApiError::not_found(format!("path {path}"))),
        }
    }

    // ---- discovery ------------------------------------------------------

    fn aggregated(&self) -> Option<&'static str> {
        // A broken group only shows in the per-group-version documents.
        if rules(&self.sh.deny)
            .iter()
            .any(|d| d.starts_with("discover:"))
        {
            return None;
        }
        self.accept.contains("as=APIGroupDiscoveryList").then(|| {
            if self.accept.contains("v=v2;")
                || self.accept.contains("v=v2,")
                || self.accept.ends_with("v=v2")
                || self.accept.contains("v=v2;as")
            {
                "v2"
            } else {
                "v2beta1"
            }
        })
    }

    fn discovery_group(group: &str, resources: &[Res]) -> Value {
        let mut versions: Vec<String> = vec![];
        for r in resources.iter().filter(|r| r.group == group) {
            if !versions.contains(&r.version) {
                versions.push(r.version.clone());
            }
        }
        let vs: Vec<Value> = versions
            .iter()
            .map(|v| {
                let rs: Vec<Value> = resources
                    .iter()
                    .filter(|r| r.group == group && &r.version == v)
                    .map(|r| {
                        let gvk = json!({"group": r.group, "version": r.version, "kind": r.kind});
                        let mut subs = vec![];
                        if r.stored {
                            subs.push(json!({"subresource": "status", "responseKind": gvk, "verbs": ["get", "patch", "update"]}));
                        }
                        if r.group.is_empty() && r.plural == "pods" {
                            subs.push(json!({"subresource": "log", "responseKind": {"group": "", "version": "v1", "kind": "Pod"}, "verbs": ["get"]}));
                        }
                        if r.group == "apps" && r.plural != "daemonsets" {
                            subs.push(json!({"subresource": "scale", "responseKind": {"group": "autoscaling", "version": "v1", "kind": "Scale"}, "verbs": ["get", "patch", "update"]}));
                        }
                        json!({
                            "resource": r.plural, "responseKind": gvk,
                            "scope": if r.namespaced { "Namespaced" } else { "Cluster" },
                            "singularResource": r.singular, "verbs": r.verbs,
                            "shortNames": r.short, "categories": r.cats, "subresources": subs,
                        })
                    })
                    .collect();
                json!({"version": v, "resources": rs, "freshness": "Current"})
            })
            .collect();
        let mut item = json!({"versions": vs});
        item["metadata"] = if group.is_empty() {
            json!({})
        } else {
            json!({"name": group})
        };
        item
    }

    fn agg_resp(ver: &str, items: &[Value]) -> Response {
        resp(
            200,
            &format!("application/json;g=apidiscovery.k8s.io;v={ver};as=APIGroupDiscoveryList"),
            json!({"kind": "APIGroupDiscoveryList", "apiVersion": format!("apidiscovery.k8s.io/{ver}"),
                   "metadata": {}, "items": items})
            .to_string(),
        )
    }

    fn core_root(&self) -> Response {
        let all = self.sh.store.resources();
        if let Some(ver) = self.aggregated() {
            return Self::agg_resp(ver, &[Self::discovery_group("", &all)]);
        }
        json_resp(
            200,
            &json!({"kind": "APIVersions", "versions": ["v1"],
                    "serverAddressByClientCIDRs": [{"clientCIDR": "0.0.0.0/0", "serverAddress": "127.0.0.1:6443"}]}),
        )
    }

    fn groups(all: &[Res]) -> Vec<String> {
        let mut gs: Vec<String> = all
            .iter()
            .filter(|r| !r.group.is_empty())
            .map(|r| r.group.clone())
            .collect();
        gs.sort();
        gs.dedup();
        gs
    }

    fn groups_root(&self) -> Response {
        let all = self.sh.store.resources();
        let gs = Self::groups(&all);
        if let Some(ver) = self.aggregated() {
            return Self::agg_resp(
                ver,
                &gs.iter()
                    .map(|g| Self::discovery_group(g, &all))
                    .collect::<Vec<_>>(),
            );
        }
        json_resp(
            200,
            &json!({"kind": "APIGroupList", "apiVersion": "v1",
                    "groups": gs.iter().map(|g| Self::group_doc(g, &all)).collect::<Vec<_>>()}),
        )
    }

    fn group_doc(group: &str, all: &[Res]) -> Value {
        let mut vs: Vec<String> = vec![];
        for r in all.iter().filter(|r| r.group == group) {
            if !vs.contains(&r.version) {
                vs.push(r.version.clone());
            }
        }
        let versions: Vec<Value> = vs
            .iter()
            .map(|v| json!({"groupVersion": format!("{group}/{v}"), "version": v}))
            .collect();
        json!({"name": group, "versions": versions, "preferredVersion": versions.first()})
    }

    fn group(&self, g: &str) -> Response {
        let all = self.sh.store.resources();
        if all.iter().any(|r| r.group == g) {
            let mut d = Self::group_doc(g, &all);
            d["kind"] = json!("APIGroup");
            d["apiVersion"] = json!("v1");
            json_resp(200, &d)
        } else {
            err(&ApiError::not_found(format!("group {g}")))
        }
    }

    fn group_version(&self, g: &str, v: &str) -> Response {
        if self.denied("discover", g, None) {
            return err(&ApiError::forbidden(format!(
                "cannot discover the group {g}/{v}"
            )));
        }
        let all = self.sh.store.resources();
        let here: Vec<&Res> = all
            .iter()
            .filter(|r| r.group == g && r.version == v)
            .collect();
        if here.is_empty() {
            return err(&ApiError::not_found(format!("group version {g}/{v}")));
        }
        let mut rs: Vec<Value> = vec![];
        for r in here {
            rs.push(json!({"name": r.plural, "singularName": r.singular, "namespaced": r.namespaced,
                           "kind": r.kind, "verbs": r.verbs, "shortNames": r.short, "categories": r.cats}));
            if r.stored {
                rs.push(json!({"name": format!("{}/status", r.plural), "singularName": "", "namespaced": r.namespaced,
                               "kind": r.kind, "verbs": ["get", "patch", "update"]}));
            }
            if r.group.is_empty() && r.plural == "pods" {
                rs.push(json!({"name": "pods/log", "singularName": "", "namespaced": true, "kind": "Pod", "verbs": ["get"]}));
            }
        }
        json_resp(
            200,
            &json!({"kind": "APIResourceList", "apiVersion": "v1",
                    "groupVersion": if g.is_empty() { v.to_owned() } else { format!("{g}/{v}") },
                    "resources": rs}),
        )
    }

    // ---- resources --------------------------------------------------------

    fn resource(
        &self,
        method: &Method,
        res: &Res,
        ns: Option<&str>,
        name: Option<&str>,
        sub: Option<&str>,
        legacy_watch: bool,
    ) -> Response {
        if res.group == "authorization.k8s.io" {
            return self.access_review(method, res);
        }
        let verb = match (method.as_str(), name) {
            ("GET", Some(_)) => "get",
            ("GET", None) if legacy_watch || self.flag("watch") => "watch",
            ("GET", None) => "list",
            ("POST", _) => "create",
            ("PUT", _) => "update",
            ("PATCH", _) => "patch",
            ("DELETE", Some(_)) => "delete",
            ("DELETE", None) => "deletecollection",
            _ => "",
        };
        // Metrics have their own RBAC: `pods.metrics.k8s.io`, not `pods`.
        let qualified;
        let asked = match res.group.as_str() {
            "metrics.k8s.io" => {
                qualified = format!("{}.{}", res.plural, res.group);
                &qualified
            }
            _ => &res.plural,
        };
        if self.denied(verb, asked, ns) {
            return err(&ApiError::forbidden(format!(
                "{} is forbidden: User \"fake\" cannot {verb} resource \"{}\"",
                res.plural, res.plural
            )));
        }
        if verb == "list" || verb == "watch" {
            let mut counts = self
                .sh
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = if res.group.is_empty() {
                res.plural.clone()
            } else {
                format!("{}.{}", res.plural, res.group)
            };
            let c = counts.entry(key).or_default();
            if verb == "list" {
                c.list += 1;
            } else {
                c.watch += 1;
            }
        }
        let res_ref = res;
        match (method.as_str(), name, sub) {
            ("GET", None, None) if legacy_watch || self.flag("watch") => self.watch(res_ref, ns),
            ("GET", None, None) => self.list(res_ref, ns),
            ("GET", Some(n), Some("log")) => self.logs(ns, n),
            ("GET", Some(n), Some("scale")) => self.scale(res_ref, ns, n, None),
            ("GET", Some(n), None | Some("status")) => self.get(res_ref, ns, n),
            ("POST", None, None) => self.create(res_ref, ns),
            ("POST", Some(n), Some("eviction")) => self.evict(res_ref, ns, n),
            ("POST", Some(_), Some(_)) => json_resp(
                200,
                &json!({"kind": "Status", "apiVersion": "v1", "status": "Success", "metadata": {}}),
            ),
            ("PUT" | "PATCH", Some(n), Some("scale")) => match self.body_json() {
                Ok(b) => self.scale(
                    res_ref,
                    ns,
                    n,
                    b.pointer("/spec/replicas").and_then(Value::as_i64),
                ),
                Err(e) => err(&e),
            },
            ("PUT", Some(n), sub @ (None | Some("status"))) => {
                self.replace(res_ref, ns, n, sub.is_some())
            }
            ("PATCH", Some(n), None | Some("status")) => self.patch(res_ref, ns, n),
            ("PATCH", Some(n), Some("ephemeralcontainers")) if res.plural == "pods" => {
                self.ephemeral(res_ref, ns, n)
            }
            ("DELETE", Some(n), None) => self.delete(res_ref, ns, n),
            ("DELETE", None, None) => self.delete_collection(res_ref, ns),
            _ => err(&ApiError {
                code: 405,
                reason: "MethodNotAllowed",
                message: format!("{method} not supported here"),
            }),
        }
    }

    fn selectors(&self) -> (Selector, FieldSelector) {
        (
            Selector::parse(self.q.get("labelSelector").map_or("", String::as_str)),
            FieldSelector::parse(self.q.get("fieldSelector").map_or("", String::as_str)),
        )
    }

    fn matching(&self, res: &Res, ns: Option<&str>) -> (u64, Vec<Value>) {
        let (ls, fs) = self.selectors();
        let store = &self.sh.store;
        let (rv, items) = if res.stored {
            store.list(&res.group, &res.plural, ns)
        } else if res.group == "metrics.k8s.io" {
            let (plural, ns, f): (_, _, fn(&Value) -> Option<Value>) = if res.plural == "pods" {
                ("pods", ns, synth::pod_metrics)
            } else {
                ("nodes", None, synth::node_metrics)
            };
            // Selectors apply to the underlying pods / nodes.
            return store.filter_map("", plural, ns, |o| {
                (ls.matches(&o) && fs.matches(&o)).then(|| f(&o)).flatten()
            });
        } else {
            (store.rv(), vec![])
        };
        (
            rv,
            items
                .into_iter()
                .filter(|o| ls.matches(o) && fs.matches(o))
                .collect(),
        )
    }

    /// The requested page of a stored resource, when a `limit` is given.
    /// Selectors apply before the limit. Returns the items and the `continue`
    /// token.
    fn page(&self, res: &Res, ns: Option<&str>) -> Option<(u64, Vec<Value>, Option<String>)> {
        let limit: usize = self.q.get("limit")?.parse().ok().filter(|n| *n > 0)?;
        if !res.stored {
            return None;
        }
        let after = self.q.get("continue").and_then(|t| t.split_once('/'));
        let (ls, fs) = self.selectors();
        let keep = |o: &Value| ls.matches(o) && fs.matches(o);
        let (rv, items, next) =
            self.sh
                .store
                .list_page(&res.group, &res.plural, ns, after, limit, keep);
        Some((rv, items, next.map(|(ns, name)| format!("{ns}/{name}"))))
    }

    fn list(&self, res: &Res, ns: Option<&str>) -> Response {
        let (rv, items, next) = self.page(res, ns).unwrap_or_else(|| {
            let (rv, items) = self.matching(res, ns);
            (rv, items, None)
        });
        let fmt = accept_fmt(&self.accept);
        if fmt == Fmt::Table && res.stored {
            let include = self
                .q
                .get("includeObject")
                .map_or("Metadata", String::as_str);
            let mut table = table::table(res, &items, rv, include);
            if let Some(next) = next {
                table["metadata"]["continue"] = json!(next);
            }
            return resp(200, "application/json", table.to_string());
        }
        let (kind, items): (String, Vec<Value>) = if fmt == Fmt::Partial {
            (
                "PartialObjectMetadataList".into(),
                items.iter().map(table::partial).collect(),
            )
        } else {
            (
                format!("{}List", res.kind),
                items
                    .into_iter()
                    .map(|mut o| {
                        if res.stored
                            && let Some(m) = o.as_object_mut()
                        {
                            // Like the real server, list items carry no type meta.
                            m.remove("apiVersion");
                            m.remove("kind");
                        }
                        o
                    })
                    .collect(),
            )
        };
        let api = if fmt == Fmt::Partial {
            "meta.k8s.io/v1".to_owned()
        } else {
            res.api_version()
        };
        let mut metadata = json!({"resourceVersion": rv.to_string()});
        if let Some(next) = next {
            metadata["continue"] = json!(next);
        }
        json_resp(
            200,
            &json!({"kind": kind, "apiVersion": api, "metadata": metadata, "items": items}),
        )
    }

    fn get(&self, res: &Res, ns: Option<&str>, name: &str) -> Response {
        let key = Key {
            group: res.group.clone(),
            plural: res.plural.clone(),
            ns: ns.unwrap_or_default().into(),
            name: name.into(),
        };
        let obj = if res.stored {
            self.sh.store.get(&key)
        } else if res.group == "metrics.k8s.io" {
            let src = if res.plural == "pods" {
                self.sh.store.get(&Key {
                    group: String::new(),
                    ..key.clone()
                })
            } else {
                self.sh.store.get(&Key {
                    group: String::new(),
                    ns: String::new(),
                    ..key.clone()
                })
            };
            src.as_ref().and_then(|o| {
                if res.plural == "pods" {
                    synth::pod_metrics(o)
                } else {
                    synth::node_metrics(o)
                }
            })
        } else {
            None
        };
        match obj {
            None => err(&ApiError::not_found(format!("{} \"{name}\"", res.plural))),
            Some(o) => match accept_fmt(&self.accept) {
                Fmt::Table if res.stored => resp(
                    200,
                    "application/json",
                    table::table(res, &[o], self.sh.store.rv(), "Object").to_string(),
                ),
                Fmt::Partial => json_resp(200, &table::partial(&o)),
                _ => json_resp(200, &o),
            },
        }
    }

    fn create(&self, res: &Res, ns: Option<&str>) -> Response {
        if !res.stored {
            return err(&ApiError::bad_request("resource is read-only"));
        }
        match self
            .body_json()
            .and_then(|b| self.sh.store.create(res, ns, b))
        {
            Ok(o) => {
                if res.plural == "pods" && res.group.is_empty() {
                    self.promote_later(&o);
                }
                json_resp(201, &o)
            }
            Err(e) => err(&e),
        }
    }

    /// Created pods start `Pending`; make them `Running` a moment later.
    fn promote_later(&self, pod: &Value) {
        if pod.pointer("/status/phase").and_then(Value::as_str) != Some("Pending") {
            return;
        }
        let (Some(ns), Some(name)) = (
            pod.pointer("/metadata/namespace")
                .and_then(Value::as_str)
                .map(String::from),
            pod.pointer("/metadata/name")
                .and_then(Value::as_str)
                .map(String::from),
        ) else {
            return;
        };
        let store = self.sh.store.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            promote(&store, &ns, &name);
        });
    }

    fn replace(&self, res: &Res, ns: Option<&str>, name: &str, status_sub: bool) -> Response {
        let new = match self.body_json() {
            Ok(b) => b,
            Err(e) => return err(&e),
        };
        let r = self.sh.store.update(res, ns, name, |old| {
            let mut new = new;
            for k in ["uid", "creationTimestamp", "generation"] {
                new["metadata"][k] = old["metadata"][k].clone();
            }
            if !status_sub && let Some(s) = old.get("status") {
                new["status"] = s.clone();
            }
            new["apiVersion"] = old["apiVersion"].clone();
            new["kind"] = old["kind"].clone();
            *old = new;
            Ok(())
        });
        r.map_or_else(|e| err(&e), |o| json_resp(200, &o))
    }

    fn patch(&self, res: &Res, ns: Option<&str>, name: &str) -> Response {
        let body = match self.body_json() {
            Ok(b) => b,
            Err(e) => return err(&e),
        };
        let ct = self.ctype.as_str();
        let apply = ct.contains("apply-patch");
        let exists = self
            .sh
            .store
            .get(&Key {
                group: res.group.clone(),
                plural: res.plural.clone(),
                ns: ns.unwrap_or_default().into(),
                name: name.into(),
            })
            .is_some();
        if apply && !exists {
            let mut b = body;
            b["metadata"]["name"] = json!(name);
            return match self.sh.store.create(res, ns, b) {
                Ok(o) => json_resp(201, &o),
                Err(e) => err(&e),
            };
        }
        let r = self.sh.store.update(res, ns, name, |o| {
            // A patch that names a version applies to that version only.
            if let Some(version) = body.pointer("/metadata/resourceVersion")
                && o.pointer("/metadata/resourceVersion") != Some(version)
            {
                return Err(ApiError {
                    code: 409,
                    reason: "Conflict",
                    message: "the object has been modified".into(),
                });
            }
            if ct.contains("json-patch+json") {
                patch::json_patch(o, &body)
            } else {
                patch::merge(o, &body);
                Ok(())
            }
        });
        r.map_or_else(|e| err(&e), |o| json_resp(200, &o))
    }

    /// Add ephemeral containers; they are running at once.
    fn ephemeral(&self, res: &Res, ns: Option<&str>, name: &str) -> Response {
        let body = match self.body_json() {
            Ok(b) => b,
            Err(e) => return err(&e),
        };
        let added = body
            .pointer("/spec/ephemeralContainers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let r = self.sh.store.update(res, ns, name, |pod| {
            for c in added {
                let status = json!({"name": c["name"], "image": c["image"], "ready": false,
                    "restartCount": 0, "state": {"running": {"startedAt": crate::store::now_rfc3339()}}});
                for (path, key, item) in [
                    ("spec", "ephemeralContainers", c),
                    ("status", "ephemeralContainerStatuses", status),
                ] {
                    match pod[path][key].as_array_mut() {
                        Some(list) => list.push(item),
                        None => pod[path][key] = json!([item]),
                    }
                }
            }
            Ok(())
        });
        r.map_or_else(|e| err(&e), |o| json_resp(200, &o))
    }

    fn scale(&self, res: &Res, ns: Option<&str>, name: &str, set: Option<i64>) -> Response {
        let result = if let Some(n) = set {
            self.sh.store.update(res, ns, name, |o| {
                o["spec"]["replicas"] = json!(n);
                if res.plural != "daemonsets" {
                    for f in [
                        "replicas",
                        "readyReplicas",
                        "availableReplicas",
                        "updatedReplicas",
                    ] {
                        o["status"][f] = json!(n);
                    }
                }
                Ok(())
            })
        } else {
            self.sh
                .store
                .get(&Key {
                    group: res.group.clone(),
                    plural: res.plural.clone(),
                    ns: ns.unwrap_or_default().into(),
                    name: name.into(),
                })
                .ok_or_else(|| ApiError::not_found(format!("{} \"{name}\"", res.plural)))
        };
        match result {
            Ok(o) => json_resp(
                200,
                &json!({"apiVersion": "autoscaling/v1", "kind": "Scale",
                        "metadata": {"name": name, "namespace": ns, "uid": o["metadata"]["uid"],
                                     "resourceVersion": o["metadata"]["resourceVersion"]},
                        "spec": {"replicas": o["spec"]["replicas"]},
                        "status": {"replicas": o["status"]["replicas"], "selector": ""}}),
            ),
            Err(e) => err(&e),
        }
    }

    fn delete(&self, res: &Res, ns: Option<&str>, name: &str) -> Response {
        let uid = self.precondition_uid("/preconditions/uid");
        match self.sh.store.delete_if(res, ns, name, uid.as_deref()) {
            Ok(o) => {
                if let Some(uid) = o.pointer("/metadata/uid").and_then(Value::as_str) {
                    cascade(&self.sh.store, uid);
                }
                json_resp(
                    200,
                    &json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success",
                            "details": {"name": name, "kind": res.singular, "group": res.group, "uid": o["metadata"]["uid"]}}),
                )
            }
            Err(e) => err(&e),
        }
    }

    fn delete_collection(&self, res: &Res, ns: Option<&str>) -> Response {
        let (_, items) = self.matching(res, ns);
        for o in items {
            let n = o["metadata"]["name"].as_str().unwrap_or_default();
            let item_ns = o.pointer("/metadata/namespace").and_then(Value::as_str);
            let _ = self.sh.store.delete(res, item_ns, n);
        }
        json_resp(
            200,
            &json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success"}),
        )
    }

    fn evict(&self, res: &Res, ns: Option<&str>, name: &str) -> Response {
        let uid = self.precondition_uid("/deleteOptions/preconditions/uid");
        match self.sh.store.delete_if(res, ns, name, uid.as_deref()) {
            Ok(_) => json_resp(
                201,
                &json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success"}),
            ),
            Err(e) => err(&e),
        }
    }

    fn access_review(&self, method: &Method, res: &Res) -> Response {
        if method != Method::POST {
            return err(&ApiError::bad_request("access reviews are POST-only"));
        }
        let rules_review = res.plural == "selfsubjectrulesreviews";
        let body = if self.ctype.contains("protobuf") {
            crate::proto::access_review(&self.body, rules_review)
                .ok_or_else(|| ApiError::bad_request("unreadable protobuf access review"))
        } else {
            self.body_json()
        };
        let mut body = match body {
            Ok(b) => b,
            Err(e) => return err(&e),
        };
        if rules_review {
            let ns = body
                .pointer("/spec/namespace")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let verbs: Vec<&str> = if rules(&self.sh.deny).is_empty() {
                vec!["*"]
            } else {
                [
                    "get",
                    "list",
                    "watch",
                    "create",
                    "update",
                    "patch",
                    "delete",
                    "deletecollection",
                ]
                .into_iter()
                .filter(|v| !self.denied(v, "*", ns.as_deref()))
                .collect()
            };
            body["status"] = json!({"resourceRules": [{"verbs": verbs, "apiGroups": ["*"], "resources": ["*"]}],
                                    "nonResourceRules": [{"verbs": ["get"], "nonResourceURLs": ["*"]}], "incomplete": false});
        } else {
            let attr = |k: &str| {
                body.pointer(&format!("/spec/resourceAttributes/{k}"))
                    .and_then(Value::as_str)
            };
            let allowed = !self.denied(
                attr("verb").unwrap_or("get"),
                attr("resource").unwrap_or("*"),
                attr("namespace"),
            );
            body["status"] = json!({"allowed": allowed,
                "reason": if allowed { "fake API allows everything" } else { "denied by --deny" }});
        }
        body["apiVersion"] = json!("authorization.k8s.io/v1");
        body["kind"] = json!(res.kind);
        json_resp(201, &body)
    }

    // ---- watch ------------------------------------------------------------

    fn watch(&self, res: &Res, ns: Option<&str>) -> Response {
        if !res.stored {
            return err(&ApiError::bad_request(
                "watch is not supported for this resource",
            ));
        }
        let since = self
            .q
            .get("resourceVersion")
            .and_then(|v| v.parse::<u64>().ok());
        let initial = self.flag("sendInitialEvents");
        let bookmarks = self.flag("allowWatchBookmarks");
        let timeout = self
            .q
            .get("timeoutSeconds")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1800);
        let partial = accept_fmt(&self.accept) == Fmt::Partial;
        let (ls, fs) = self.selectors();
        let start = self.sh.store.watch(&res.group, &res.plural, since);
        let (group, plural, ns) = (res.group.clone(), res.plural.clone(), ns.map(String::from));
        let api_version = res.api_version();
        let kind = res.kind.clone();

        let in_scope = move |k: &Key| {
            k.group == group && k.plural == plural && ns.as_ref().is_none_or(|n| &k.ns == n)
        };
        let selected = move |o: &Value| ls.matches(o) && fs.matches(o);
        let bookmark = move |rv: u64, end: bool| -> Result<Bytes, Infallible> {
            let mut meta = json!({"resourceVersion": rv.to_string()});
            if end {
                meta["annotations"] = json!({"k8s.io/initial-events-end": "true"});
            }
            let mut s = json!({"type": "BOOKMARK", "object": {"apiVersion": api_version, "kind": kind, "metadata": meta}}).to_string();
            s.push('\n');
            Ok(Bytes::from(s))
        };

        let stream = async_stream::stream! {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
            let mut last_rv;
            let mut rx = match start {
                WatchStart::Gone => {
                    let e = json!({"type": "ERROR", "object": {"kind": "Status", "apiVersion": "v1", "metadata": {},
                        "status": "Failure", "message": "too old resource version", "reason": "Expired", "code": 410}});
                    yield Ok(Bytes::from(format!("{e}\n")));
                    return;
                }
                WatchStart::Snapshot { rv, items, rx } => {
                    last_rv = rv;
                    for (k, o) in &items {
                        if in_scope(k) && selected(o) {
                            yield Ok(line("ADDED", o, partial));
                        }
                    }
                    if initial {
                        yield bookmark(rv, true);
                    }
                    rx
                }
                WatchStart::Replay { events, rx } => {
                    last_rv = since.unwrap_or(0);
                    for e in &events {
                        last_rv = e.rv;
                        if in_scope(&e.key)
                            && let Some(line) = change_line(e, &selected, partial)
                        {
                            yield Ok(line);
                        }
                    }
                    rx
                }
            };
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.tick().await;
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => break,
                    _ = tick.tick(), if bookmarks => yield bookmark(last_rv, false),
                    ev = rx.recv() => match ev {
                        Ok(e) => {
                            last_rv = e.rv;
                            if in_scope(&e.key)
                                && let Some(line) = change_line(&e, &selected, partial)
                            {
                                yield Ok(line);
                            }
                        }
                        // Lagged or closed: end the stream, the client re-lists.
                        Err(_) => break,
                    },
                }
            }
        };
        resp(200, "application/json", Body::from_stream(stream))
    }

    // ---- logs -------------------------------------------------------------

    fn logs(&self, ns: Option<&str>, name: &str) -> Response {
        let key = Key {
            group: String::new(),
            plural: "pods".into(),
            ns: ns.unwrap_or_default().into(),
            name: name.into(),
        };
        let Some(pod) = self.sh.store.get(&key) else {
            return err(&ApiError::not_found(format!("pods \"{name}\"")));
        };
        let container = self
            .q
            .get("container")
            .cloned()
            .or_else(|| {
                pod.pointer("/spec/containers/0/name")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default();
        let known = pod
            .pointer("/spec/containers")
            .and_then(Value::as_array)
            .is_some_and(|cs| cs.iter().any(|c| c["name"] == container.as_str()));
        if !known {
            return err(&ApiError::bad_request(format!(
                "container {container} is not valid for pod {name}"
            )));
        }
        let stamps = self.flag("timestamps");
        let follow = self.flag("follow");
        let tail = self
            .q
            .get("tailLines")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(30)
            .min(1000);
        let interval = self.sh.log_interval;
        let label = format!("{name}/{container}");
        let json = pod
            .pointer("/metadata/annotations/k9rs.fake~1log-format")
            .and_then(Value::as_str)
            == Some("json");
        // Every line is this text, for tests of what a hostile log does.
        let fixed = pod
            .pointer("/metadata/annotations/k9rs.fake~1log-line")
            .and_then(Value::as_str)
            .map(String::from);
        let line = move |label: &str, i, back| {
            if let Some(text) = &fixed {
                format!("{text}\n")
            } else if json {
                json_log_line(i, stamps, back)
            } else {
                log_line(label, i, stamps, back)
            }
        };
        let stream = async_stream::stream! {
            let mut i = 0usize;
            let initial = tail;
            while i < initial {
                let back = i64::try_from(initial - i).unwrap_or(0);
                yield Ok::<_, Infallible>(Bytes::from(line(&label, i, back)));
                i += 1;
            }
            if follow {
                loop {
                    tokio::time::sleep(interval).await;
                    yield Ok(Bytes::from(line(&label, i, 0)));
                    i += 1;
                }
            }
        };
        resp(200, "text/plain", Body::from_stream(stream))
    }
}

fn log_line(label: &str, i: usize, stamps: bool, seconds_ago: i64) -> String {
    let ts = if stamps {
        let t = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds_ago);
        format!("{t} ")
    } else {
        String::new()
    };
    let h = synth::hash(&format!("{label}{i}"));
    let msg = match i % 23 {
        22 => format!(
            "ERROR upstream connection reset by peer id={:04x}",
            h & 0xffff
        ),
        0 if i > 0 => format!(
            "WARN slow request path=/api/items latency={}ms",
            800 + h % 900
        ),
        _ => format!(
            "INFO request handled path=/api/items/{} status=200 latency={}ms",
            h % 97,
            1 + h % 40
        ),
    };
    format!("{ts}{label} #{i} {msg}\n")
}

/// A structured log record (`level`, `msg` and a few fields); levels cycle
/// through info, info, warn, info, error.
fn json_log_line(i: usize, stamps: bool, seconds_ago: i64) -> String {
    let now = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds_ago);
    let ts = if stamps {
        format!("{now} ")
    } else {
        String::new()
    };
    let (level, msg, status) = match i % 5 {
        2 => ("warn", "slow request", 200),
        4 => ("error", "upstream reset", 502),
        _ => ("info", "request handled", 200),
    };
    let record = serde_json::json!({
        "time": now.to_string(), "level": level, "msg": msg, "status": status, "seq": i,
    });
    format!("{ts}{record}\n")
}

/// Mark pod `ns/name` as started.
pub fn promote(store: &Store, ns: &str, name: &str) {
    let Some(res) = store.find("", "v1", "pods") else {
        return;
    };
    let _ = store.update(&res, Some(ns), name, |p| {
        if p.pointer("/status/phase").and_then(Value::as_str) == Some("Pending") {
            p["status"] = synth::running_status(p);
        }
        Ok(())
    });
}

/// Delete every object owned (transitively) by `uid`.
fn cascade(store: &Store, uid: &str) {
    for key in store.owned_by(uid) {
        if let Some(o) = store.delete_key(&key)
            && let Some(u) = o.pointer("/metadata/uid").and_then(Value::as_str)
        {
            cascade(store, u);
        }
    }
}
