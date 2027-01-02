//! Why: a deterministic answer to "why is this object not healthy?" for one
//! object, built from the object, the objects around it ([`Related`]) and its
//! `Warning` events. No AI and no I/O: the caller gathers the evidence
//! (`k9rs_kube::fetch::why_related`) and [`diagnose`] reads it.
//!
//! The answer is a list of [`Finding`]s: lines with an indent, a [`Level`] and,
//! for a line about another object, the [`Finding::target`] to go to. A healthy
//! object gets one [`Level::Good`] line. Evidence that could not be read (RBAC,
//! say) is reported as unknown, never as none.
//!
//! Status logic is not repeated here: pod status, readiness and the health
//! of workloads come from [`crate::funcs`].

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/explain.rs @ 91ad233),
// MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use std::collections::BTreeSet;

use k9rs_core::value::format_age;
use k9rs_core::{Gvr, Health, ObjectKey, Quantity, Related, Timestamp, event_time};
use serde_json::Value;

use crate::funcs::pod::{is_sidecar, pod_phase, ready_counts};
use crate::funcs::report_of;
use crate::funcs::util::{arr_at, bool_at, field_str, i64_at, is_deleting, str_at};

/// Pods listed under one heading, at most.
pub const MAX_PODS: usize = 10;
/// A cron job's jobs listed, at most.
pub const MAX_JOBS: usize = 5;
/// `Warning` events listed, at most.
pub const MAX_EVENTS: usize = 6;

/// How a [`Finding`] reads; each level has its own skin colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// The title of a group of findings.
    Heading,
    /// A plain fact.
    Info,
    /// Healthy.
    Good,
    /// Degraded, or worth a look.
    Warn,
    /// Broken.
    Critical,
    /// What the cluster said: an event, a message.
    Evidence,
}

/// One line of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Nesting depth (0: headline or heading).
    pub indent: u8,
    /// How it reads.
    pub level: Level,
    /// The text, one line, as the cluster wrote it (not escaped).
    pub text: String,
    /// The object the line is about, when it is another one.
    pub target: Option<ObjectKey>,
}

impl Finding {
    /// A line without a target.
    pub fn new(indent: u8, level: Level, text: impl Into<String>) -> Self {
        Self {
            indent,
            level,
            text: text.into(),
            target: None,
        }
    }

    /// The same line, leading to `target`.
    #[must_use]
    pub fn to(mut self, target: ObjectKey) -> Self {
        self.target = Some(target);
        self
    }
}

/// What the kind analyses share.
struct Cx<'a> {
    gvr: &'a Gvr,
    obj: &'a Value,
    related: &'a Related,
    now: Timestamp,
    /// `Pod`, `Deployment`, …
    kind: String,
    name: &'a str,
}

/// Explain `obj`, an object of `gvr`, from `related` (what
/// `k9rs_kube::fetch::why_related` read around it). `now` dates events.
#[must_use]
pub fn diagnose(gvr: &Gvr, obj: &Value, related: &Related, now: Timestamp) -> Vec<Finding> {
    let cx = Cx {
        gvr,
        obj,
        related,
        now,
        kind: kind_of(gvr, obj),
        name: str_at(obj, "/metadata/name"),
    };
    let mut out = Vec::new();
    match (gvr.group.as_str(), gvr.resource.as_str()) {
        ("", "pods") => pod(&cx, &mut out),
        ("apps", "deployments" | "statefulsets" | "daemonsets" | "replicasets") => {
            workload(&cx, &mut out);
        }
        ("batch", "jobs") => job(&cx, &mut out),
        ("batch", "cronjobs") => cronjob(&cx, &mut out),
        ("", "persistentvolumeclaims") => claim(&cx, &mut out),
        ("", "nodes") => node(&cx, &mut out),
        ("", "services") => service(&cx, &mut out),
        _ => conditions_only(&cx, &mut out),
    }
    warnings(&cx, &mut out);
    out
}

/// `kind`, or a name made from the resource when the object lacks it.
fn kind_of(gvr: &Gvr, obj: &Value) -> String {
    let kind = str_at(obj, "/kind");
    if !kind.is_empty() {
        return kind.to_owned();
    }
    let one = gvr.resource.strip_suffix('s').unwrap_or(&gvr.resource);
    let mut chars = one.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().chain(chars).collect::<String>()
    })
}

// ------------------------------------------------------------------ helpers

/// Text on one line: runs of whitespace (newlines too) become one space.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `reason: message`, either part optional.
fn reason_message(reason: &str, message: &str) -> String {
    match (reason.is_empty(), message.is_empty()) {
        (false, false) => format!("{reason}: {}", one_line(message)),
        (false, true) => reason.to_owned(),
        (true, false) => one_line(message),
        (true, true) => String::new(),
    }
}

/// `text`, then ` — detail` when there is one.
fn with_detail(text: String, detail: &str) -> String {
    if detail.is_empty() {
        text
    } else {
        format!("{text} — {detail}")
    }
}

/// A list that could not be read, said so: never "none".
fn unknown(what: &str, error: &str) -> Finding {
    Finding::new(1, Level::Warn, format!("{what}: unknown ({error})"))
}

fn condition<'a>(obj: &'a Value, kind: &str) -> Option<&'a Value> {
    arr_at(obj, "/status/conditions")
        .iter()
        .find(|c| field_str(c, "type") == kind)
}

/// The worst of the problem levels in `lines`.
fn worst(lines: &[Finding]) -> Option<Level> {
    let mut worst = None;
    for l in lines {
        match l.level {
            Level::Critical => return Some(Level::Critical),
            Level::Warn => worst = Some(Level::Warn),
            _ => {}
        }
    }
    worst
}

/// How long ago `at` was, as the age columns write it.
fn ago(now: Timestamp, at: Timestamp) -> String {
    format!("{} ago", format_age(now.duration_since(at)))
}

fn ago_str(now: Timestamp, raw: &str) -> Option<String> {
    raw.parse().ok().map(|t| ago(now, t))
}

fn level_of(health: Health) -> Level {
    match health {
        Health::Error => Level::Critical,
        Health::Warn => Level::Warn,
        Health::Ok | Health::Completed | Health::Unknown => Level::Info,
    }
}

/// The headline of an unhealthy object, above `body`: at least `floor`, or as
/// bad as the worst line below it.
fn headline(out: &mut Vec<Finding>, floor: Level, text: String, body: Vec<Finding>) {
    let level = match (floor, worst(&body)) {
        (Level::Critical, _) | (_, Some(Level::Critical)) => Level::Critical,
        _ => Level::Warn,
    };
    out.push(Finding::new(0, level, text));
    out.extend(body);
}

// ---------------------------------------------------------------------- pods

/// Waiting reasons that mean the container will not start without a change.
const BROKEN: &[&str] = &[
    "CrashLoopBackOff",
    "ImagePullBackOff",
    "ErrImagePull",
    "ErrImageNeverPull",
    "InvalidImageName",
    "CreateContainerConfigError",
    "CreateContainerError",
    "RunContainerError",
    "PreCreateHookError",
    "PostStartHookError",
];

/// Waiting reasons of a container that is on its way.
const STARTING: &[&str] = &["ContainerCreating", "PodInitializing"];

/// Is the pod fine as the pod table sees it?
fn pod_ok(pod: &Value) -> bool {
    report_of("pod_health", pod).is_none_or(|r| {
        matches!(r.health, Health::Ok | Health::Completed | Health::Unknown) && r.message.is_empty()
    })
}

fn pod_level(pod: &Value) -> Level {
    report_of("pod_health", pod).map_or(Level::Warn, |r| match level_of(r.health) {
        Level::Info => Level::Warn,
        l => l,
    })
}

fn pod_key(pod: &Value) -> ObjectKey {
    let ns = str_at(pod, "/metadata/namespace");
    let ns = (!ns.is_empty()).then(|| ns.to_owned());
    ObjectKey::new(Gvr::pods(), ns, str_at(pod, "/metadata/name"))
}

fn pod(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let pod = cx.obj;
    let status = pod_phase(pod);
    let (ready, total) = ready_counts(pod);
    if pod_ok(pod) {
        let text = if status == "Completed" {
            format!("Pod {} completed", cx.name)
        } else {
            format!("Pod {} is healthy ({ready}/{total} ready)", cx.name)
        };
        out.push(Finding::new(0, Level::Good, text));
        return;
    }
    let mut body = Vec::new();
    body.push(Finding::new(0, Level::Heading, "Status"));
    pod_status(cx, &mut body);
    let problems = pod_problems(pod, &cx.related.events, cx.now, 1);
    // A pod that never started has no container to speak of.
    let started = !arr_at(pod, "/status/containerStatuses").is_empty()
        || !arr_at(pod, "/status/initContainerStatuses").is_empty();
    if !problems.is_empty() {
        body.push(Finding::new(0, Level::Heading, "Containers"));
        body.extend(problems);
    } else if started {
        let why = report_of("pod_health", pod).map(|r| r.message);
        let why = why.filter(|m| !m.is_empty());
        body.push(Finding::new(0, Level::Heading, "Containers"));
        body.push(Finding::new(
            1,
            Level::Warn,
            why.unwrap_or_else(|| "no container reports a problem".to_owned()),
        ));
    }
    let node = str_at(pod, "/spec/nodeName");
    if !node.is_empty() {
        body.push(Finding::new(0, Level::Heading, "Placement"));
        body.push(Finding::new(1, Level::Info, format!("node {node}")));
    }
    let text = format!("Pod {} is {status} ({ready}/{total} ready)", cx.name);
    headline(out, pod_level(pod), text, body);
}

/// Phase and the conditions that are not met; an unschedulable pod gets the
/// scheduler's event.
fn pod_status(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let pod = cx.obj;
    let phase = str_at(pod, "/status/phase");
    out.push(Finding::new(
        1,
        Level::Info,
        format!("phase {}", if phase.is_empty() { "unknown" } else { phase }),
    ));
    let reason = str_at(pod, "/status/reason");
    if !reason.is_empty() {
        let text = reason_message(reason, str_at(pod, "/status/message"));
        out.push(Finding::new(1, Level::Critical, text));
    }
    for c in arr_at(pod, "/status/conditions") {
        let (kind, status) = (field_str(c, "type"), field_str(c, "status"));
        let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
        match (kind, status) {
            ("PodScheduled", "False") => {
                let text = with_detail("not scheduled".to_owned(), &detail);
                out.push(Finding::new(1, Level::Critical, text));
                scheduler_event(cx, out);
            }
            ("DisruptionTarget", "True") => {
                let text = with_detail("about to be evicted".to_owned(), &detail);
                out.push(Finding::new(1, Level::Warn, text));
            }
            ("Initialized" | "ContainersReady" | "Ready", "False" | "Unknown") => {
                let text = with_detail(format!("{kind}: {status}"), &detail);
                out.push(Finding::new(1, Level::Warn, text));
            }
            _ => {}
        }
    }
}

/// The newest `FailedScheduling` event, under the finding it explains.
fn scheduler_event(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    if let Some(error) = &cx.related.events_error {
        let text = format!("scheduler events: unknown ({error})");
        out.push(Finding::new(2, Level::Warn, text));
        return;
    }
    let newest = cx
        .related
        .events
        .iter()
        .filter(|e| str_at(e, "/reason") == "FailedScheduling")
        .max_by_key(|e| event_time(e));
    if let Some(e) = newest {
        let when = event_time(e).map(|t| format!(", {}", ago(cx.now, t)));
        let text = format!(
            "scheduler: {}{}",
            one_line(event_message(e)),
            when.unwrap_or_default()
        );
        out.push(Finding::new(2, Level::Evidence, text));
    }
}

/// What is wrong with each container of `pod`, init containers first, at
/// `indent`.
fn pod_problems(pod: &Value, events: &[Value], now: Timestamp, indent: u8) -> Vec<Finding> {
    let mut out = Vec::new();
    let inits = arr_at(pod, "/spec/initContainers");
    for cs in arr_at(pod, "/status/initContainerStatuses") {
        let name = field_str(cs, "name");
        let spec = inits.iter().find(|c| field_str(c, "name") == name);
        let sidecar = spec.is_some_and(is_sidecar);
        let label = if sidecar {
            format!("sidecar {name}")
        } else {
            format!("init {name}")
        };
        let c = Container {
            status: cs,
            spec,
            label,
            runs_on: sidecar,
        };
        c.problems(pod, events, now, indent, &mut out);
    }
    let specs = arr_at(pod, "/spec/containers");
    for cs in arr_at(pod, "/status/containerStatuses") {
        let name = field_str(cs, "name");
        let c = Container {
            status: cs,
            spec: specs.iter().find(|c| field_str(c, "name") == name),
            label: name.to_owned(),
            runs_on: true,
        };
        c.problems(pod, events, now, indent, &mut out);
    }
    out
}

/// One container status with its spec.
struct Container<'a> {
    status: &'a Value,
    spec: Option<&'a Value>,
    /// `app`, `init setup`, `sidecar proxy`.
    label: String,
    /// It should keep running (not an init container that runs once).
    runs_on: bool,
}

impl Container<'_> {
    fn problems(
        &self,
        pod: &Value,
        events: &[Value],
        now: Timestamp,
        indent: u8,
        out: &mut Vec<Finding>,
    ) {
        let cs = self.status;
        let restarts = i64_at(cs, "/restartCount");
        let waiting = str_at(cs, "/state/waiting/reason");
        let terminated = cs.pointer("/state/terminated").filter(|t| t.is_object());
        if !waiting.is_empty() {
            self.waiting(waiting, restarts, now, indent, out);
        } else if let Some(t) = terminated {
            let code = i64_at(t, "/exitCode");
            let reason = field_str(t, "reason");
            if code != 0 || !matches!(reason, "" | "Completed") {
                let reason = if reason.is_empty() { "Error" } else { reason };
                let text = format!("{}: terminated, {reason} (exit code {code})", self.label);
                out.push(Finding::new(indent, Level::Critical, text));
                self.oom_note(reason, indent + 1, out);
                let message = field_str(t, "message");
                if !message.is_empty() {
                    let text = one_line(message);
                    out.push(Finding::new(indent + 1, Level::Evidence, text));
                }
            }
        } else if self.runs_on && !bool_at(cs, "/ready") && !pod_finished(pod) {
            self.not_ready(events, indent, out);
        } else if !self.runs_on && cs.pointer("/state/running").is_some() {
            let text = format!("{}: running", self.label);
            out.push(Finding::new(indent, Level::Info, text));
        } else if restarts > 0
            && let Some(last) = self.last_exit(now)
        {
            let text = format!("{}: restarted {restarts} times, last {last}", self.label);
            out.push(Finding::new(indent, Level::Warn, text));
        }
    }

    fn waiting(
        &self,
        reason: &str,
        restarts: i64,
        now: Timestamp,
        indent: u8,
        out: &mut Vec<Finding>,
    ) {
        let cs = self.status;
        if STARTING.contains(&reason) {
            let text = format!("{}: {reason}", self.label);
            out.push(Finding::new(indent, Level::Info, text));
            return;
        }
        let level = if BROKEN.contains(&reason) {
            Level::Critical
        } else {
            Level::Warn
        };
        let mut text = format!("{}: {reason}", self.label);
        if restarts > 0 {
            text.push_str(&format!(", restarted {restarts} times"));
        }
        out.push(Finding::new(indent, level, text));
        let message = str_at(cs, "/state/waiting/message");
        if !message.is_empty() {
            out.push(Finding::new(indent + 1, Level::Evidence, one_line(message)));
        }
        if let Some(last) = self.last_exit(now) {
            let reason = str_at(cs, "/lastState/terminated/reason");
            let oom = reason == "OOMKilled";
            let level = if oom { Level::Critical } else { Level::Info };
            out.push(Finding::new(indent + 1, level, format!("last {last}")));
            self.oom_note(reason, indent + 1, out);
        }
    }

    /// `exit: Error (exit code 1), 6m ago` of the last terminated instance.
    fn last_exit(&self, now: Timestamp) -> Option<String> {
        let t = self.status.pointer("/lastState/terminated")?;
        if !t.is_object() {
            return None;
        }
        let reason = field_str(t, "reason");
        let reason = if reason.is_empty() { "Error" } else { reason };
        let code = i64_at(t, "/exitCode");
        let when = ago_str(now, field_str(t, "finishedAt"))
            .map(|a| format!(", {a}"))
            .unwrap_or_default();
        Some(format!("exit: {reason} (exit code {code}){when}"))
    }

    /// Why an `OOMKilled` container was killed, with its memory limit.
    fn oom_note(&self, reason: &str, indent: u8, out: &mut Vec<Finding>) {
        if reason != "OOMKilled" {
            return;
        }
        let limit = self
            .spec
            .map(|s| str_at(s, "/resources/limits/memory"))
            .filter(|l| !l.is_empty());
        let text = match limit {
            Some(l) => format!("it used more memory than its limit of {l}"),
            None => "the node ran out of memory (the container has no memory limit)".to_owned(),
        };
        out.push(Finding::new(indent, Level::Warn, text));
    }

    /// Running but not ready: what its probes say.
    fn not_ready(&self, events: &[Value], indent: u8, out: &mut Vec<Finding>) {
        let cs = self.status;
        let started = cs.get("started").and_then(Value::as_bool);
        let probe = |kind: &str| {
            self.spec
                .is_some_and(|s| s.get(kind).is_some_and(Value::is_object))
        };
        let text = if started == Some(false) && probe("startupProbe") {
            format!("{}: running, its startup probe has not passed", self.label)
        } else if probe("readinessProbe") {
            format!(
                "{}: running, not ready: its readiness probe fails",
                self.label
            )
        } else {
            format!("{}: running, not ready", self.label)
        };
        out.push(Finding::new(indent, Level::Warn, text));
        // `spec.containers{app}`, `spec.initContainers{proxy}`.
        let name = field_str(cs, "name");
        let field = format!("{{{name}}}");
        let failed = events
            .iter()
            .filter(|e| str_at(e, "/reason") == "Unhealthy")
            .filter(|e| str_at(e, "/involvedObject/fieldPath").ends_with(&field))
            .max_by_key(|e| event_time(e));
        if let Some(e) = failed {
            let text = one_line(event_message(e));
            out.push(Finding::new(indent + 1, Level::Evidence, text));
        }
    }
}

fn pod_finished(pod: &Value) -> bool {
    matches!(str_at(pod, "/status/phase"), "Succeeded" | "Failed")
}

/// The pods of `pods` that are not fine, under `heading`: at most
/// [`MAX_PODS`], each with its container problems.
fn pod_list(heading: &str, pods: &[&Value], cx: &Cx<'_>, out: &mut Vec<Finding>) {
    if pods.is_empty() {
        return;
    }
    let mut sorted = pods.to_vec();
    sorted.sort_by_key(|p| str_at(p, "/metadata/name"));
    out.push(Finding::new(0, Level::Heading, heading));
    for p in sorted.iter().take(MAX_PODS) {
        out.push(pod_line(
            p,
            if pod_ok(p) { Level::Info } else { pod_level(p) },
        ));
        if !pod_ok(p) {
            // The pod's events were not read: the object's alone were.
            out.extend(pod_problems(p, &[], cx.now, 2));
        }
    }
    if sorted.len() > MAX_PODS {
        let more = sorted.len() - MAX_PODS;
        out.push(Finding::new(1, Level::Info, format!("… and {more} more")));
    }
}

/// `name  ready/total  STATUS`, leading to the pod.
fn pod_line(pod: &Value, level: Level) -> Finding {
    let (ready, total) = ready_counts(pod);
    let text = format!(
        "{}  {ready}/{total}  {}",
        str_at(pod, "/metadata/name"),
        pod_phase(pod)
    );
    Finding::new(1, level, text).to(pod_key(pod))
}

/// The pods of `related`, or why they are not known.
fn related_pods<'a>(cx: &Cx<'a>, out: &mut Vec<Finding>) -> Option<Vec<&'a Value>> {
    if let Some(pods) = &cx.related.pods {
        return Some(pods.iter().collect());
    }
    if let Some(error) = &cx.related.pods_error {
        out.push(unknown("pods", error));
    }
    None
}

// ----------------------------------------------------------------- workloads

fn workload(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let daemon = cx.gvr.resource == "daemonsets";
    let at = |daemon_ptr: &str, ptr: &str| i64_at(o, if daemon { daemon_ptr } else { ptr });
    let desired = if daemon {
        i64_at(o, "/status/desiredNumberScheduled")
    } else {
        // An omitted `spec.replicas` means one.
        o.pointer("/spec/replicas")
            .and_then(Value::as_i64)
            .unwrap_or(1)
    };
    let ready = at("/status/numberReady", "/status/readyReplicas");
    let updated = at("/status/updatedNumberScheduled", "/status/updatedReplicas");
    let available = at("/status/numberAvailable", "/status/availableReplicas");
    let health = match cx.gvr.resource.as_str() {
        "deployments" => "deployment_health",
        "statefulsets" => "sts_health",
        "daemonsets" => "ds_health",
        _ => "rs_health",
    };
    let report = report_of(health, o).unwrap_or_default();

    let mut body = vec![Finding::new(0, Level::Heading, "Rollout")];
    let level = if ready >= desired {
        Level::Info
    } else if ready == 0 {
        Level::Critical
    } else {
        Level::Warn
    };
    let counts =
        format!("desired {desired}, updated {updated}, ready {ready}, available {available}");
    body.push(Finding::new(1, level, counts));
    rollout(cx, &mut body);
    let blocking: Vec<&Value> = related_pods(cx, &mut body)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !pod_ok(p))
        .collect();
    pod_list("Blocking pods", &blocking, cx, &mut body);

    if report.message.is_empty() && worst(&body).is_none() {
        let text = if desired == 0 {
            format!("{} {} is scaled to 0", cx.kind, cx.name)
        } else {
            format!(
                "{} {} is healthy ({ready}/{desired} ready)",
                cx.kind, cx.name
            )
        };
        out.push(Finding::new(0, Level::Good, text));
        return;
    }
    let what = if report.message.is_empty() {
        format!("{ready} of {desired} ready")
    } else {
        report.message
    };
    let floor = if ready == 0 && desired > 0 {
        Level::Critical
    } else {
        Level::Warn
    };
    headline(out, floor, format!("{} {}: {what}", cx.kind, cx.name), body);
}

/// A spec the controller has not acted on, a paused rollout, and the
/// conditions that say the rollout is stuck.
fn rollout(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let (generation, observed) = (
        o.pointer("/metadata/generation").and_then(Value::as_i64),
        o.pointer("/status/observedGeneration")
            .and_then(Value::as_i64),
    );
    if let (Some(g), Some(seen)) = (generation, observed)
        && g > seen
    {
        let text = format!("the controller has not acted on generation {g} yet (it is at {seen})");
        out.push(Finding::new(1, Level::Warn, text));
    }
    if bool_at(o, "/spec/paused") {
        out.push(Finding::new(1, Level::Warn, "the rollout is paused"));
    }
    let (current, update) = (
        str_at(o, "/status/currentRevision"),
        str_at(o, "/status/updateRevision"),
    );
    if !current.is_empty() && !update.is_empty() && current != update {
        let text = format!("rolling out revision {update} (from {current})");
        out.push(Finding::new(1, Level::Info, text));
    }
    for c in arr_at(o, "/status/conditions") {
        let (kind, status) = (field_str(c, "type"), field_str(c, "status"));
        let bad = match kind {
            "Available" | "Progressing" => status == "False",
            "ReplicaFailure" => status == "True",
            _ => false,
        };
        if bad {
            let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
            let text = with_detail(format!("{kind}: {status}"), &detail);
            out.push(Finding::new(1, Level::Critical, text));
        }
    }
}

// ---------------------------------------------------------------------- jobs

/// How a job ended, or that it has not: level and a word.
fn job_state(job: &Value) -> (Level, String) {
    let met = |kind: &str| condition(job, kind).filter(|c| field_str(c, "status") == "True");
    if let Some(c) = met("Failed").or_else(|| met("FailureTarget")) {
        let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
        return (Level::Critical, with_detail("failed".to_owned(), &detail));
    }
    if met("Complete")
        .or_else(|| met("SuccessCriteriaMet"))
        .is_some()
    {
        return (Level::Good, "succeeded".to_owned());
    }
    if bool_at(job, "/spec/suspend") || met("Suspended").is_some() {
        return (Level::Warn, "suspended".to_owned());
    }
    (Level::Info, "running".to_owned())
}

fn job(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let (level, state) = job_state(o);
    let succeeded = i64_at(o, "/status/succeeded");
    let failed = i64_at(o, "/status/failed");
    let active = i64_at(o, "/status/active");
    let completions = o
        .pointer("/spec/completions")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    match level {
        Level::Good => {
            let text = format!(
                "Job {} completed ({succeeded}/{completions} succeeded)",
                cx.name
            );
            out.push(Finding::new(0, Level::Good, text));
            return;
        }
        Level::Info if failed == 0 => {
            let text = format!("Job {} is running ({active} active)", cx.name);
            out.push(Finding::new(0, Level::Good, text));
            return;
        }
        _ => {}
    }
    let mut body = vec![Finding::new(0, Level::Heading, "Progress")];
    let counts =
        format!("succeeded {succeeded} of {completions}, active {active}, failed {failed}");
    body.push(Finding::new(1, Level::Info, counts));
    if failed > 0 {
        let limit = o
            .pointer("/spec/backoffLimit")
            .and_then(Value::as_i64)
            .unwrap_or(6);
        let used = if failed >= limit {
            Level::Critical
        } else {
            Level::Warn
        };
        let text = format!("{failed} of {limit} failures used (backoffLimit)");
        body.push(Finding::new(1, used, text));
    }
    let failing: Vec<&Value> = related_pods(cx, &mut body)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| str_at(p, "/status/phase") == "Failed" || !pod_ok(p))
        .collect();
    pod_list("Failed pods", &failing, cx, &mut body);
    let text = match level {
        Level::Critical => format!("Job {} {state}", cx.name),
        Level::Warn => format!("Job {} is {state}", cx.name),
        _ => format!("Job {} is running, {failed} pods failed so far", cx.name),
    };
    let floor = if level == Level::Critical {
        Level::Critical
    } else {
        Level::Warn
    };
    headline(out, floor, text, body);
}

/// The jobs `related` holds that `cronjob` owns, newest first.
fn owned_jobs<'a>(cronjob: &Value, related: &'a Related) -> Option<Vec<&'a Value>> {
    let uid = str_at(cronjob, "/metadata/uid");
    let name = str_at(cronjob, "/metadata/name");
    let mut jobs: Vec<&Value> = related
        .jobs
        .as_ref()?
        .iter()
        .filter(|j| {
            arr_at(j, "/metadata/ownerReferences").iter().any(|r| {
                field_str(r, "kind") == "CronJob"
                    && if uid.is_empty() {
                        field_str(r, "name") == name
                    } else {
                        field_str(r, "uid") == uid
                    }
            })
        })
        .collect();
    jobs.sort_by_key(|j| std::cmp::Reverse(str_at(j, "/metadata/creationTimestamp")));
    Some(jobs)
}

fn cronjob(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let mut body = vec![Finding::new(0, Level::Heading, "Schedule")];
    let zone = str_at(o, "/spec/timeZone");
    let zone = if zone.is_empty() {
        String::new()
    } else {
        format!(" ({zone})")
    };
    let schedule = format!("schedule {}{zone}", str_at(o, "/spec/schedule"));
    body.push(Finding::new(1, Level::Info, schedule));
    let scheduled = ago_str(cx.now, str_at(o, "/status/lastScheduleTime"));
    let succeeded = ago_str(cx.now, str_at(o, "/status/lastSuccessfulTime"));
    if let Some(a) = &scheduled {
        body.push(Finding::new(1, Level::Info, format!("last schedule {a}")));
    }
    match (&succeeded, &scheduled) {
        (Some(a), _) => body.push(Finding::new(1, Level::Info, format!("last success {a}"))),
        (None, Some(_)) => body.push(Finding::new(1, Level::Warn, "no successful run on record")),
        (None, None) => {}
    }
    let jobs = owned_jobs(o, cx.related);
    if jobs.is_none()
        && let Some(error) = &cx.related.jobs_error
    {
        body.push(unknown("jobs", error));
    }
    let jobs = jobs.unwrap_or_default();
    if !jobs.is_empty() {
        body.push(Finding::new(0, Level::Heading, "Recent jobs"));
    }
    for j in jobs.iter().take(MAX_JOBS) {
        let (level, state) = job_state(j);
        let age = ago_str(cx.now, str_at(j, "/metadata/creationTimestamp")).unwrap_or_default();
        let name = str_at(j, "/metadata/name");
        let key = ObjectKey::new(Gvr::jobs(), pod_key(j).namespace, name);
        let level = if level == Level::Good {
            Level::Info
        } else {
            level
        };
        body.push(Finding::new(1, level, format!("{name}  {age}  {state}")).to(key));
    }
    let last = jobs.first().map(|j| job_state(j).0);
    let (floor, text) = if bool_at(o, "/spec/suspend") {
        (Level::Warn, format!("CronJob {} is suspended", cx.name))
    } else {
        match last {
            Some(Level::Critical) => (
                Level::Critical,
                format!("CronJob {}: the last run failed", cx.name),
            ),
            Some(Level::Warn) => (
                Level::Warn,
                format!("CronJob {}: the last run is suspended", cx.name),
            ),
            _ if worst(&body).is_some() => {
                (Level::Warn, format!("CronJob {} needs a look", cx.name))
            }
            Some(Level::Good) => {
                let text = format!("CronJob {} is healthy (the last run succeeded)", cx.name);
                out.push(Finding::new(0, Level::Good, text));
                return;
            }
            Some(_) => {
                out.push(Finding::new(
                    0,
                    Level::Good,
                    format!("CronJob {} has a run in progress", cx.name),
                ));
                return;
            }
            None => {
                out.push(Finding::new(
                    0,
                    Level::Info,
                    format!("CronJob {} has not run yet", cx.name),
                ));
                out.extend(body);
                return;
            }
        }
    };
    headline(out, floor, text, body);
}

// ------------------------------------------------------------------- claims

/// The pods of `related` that mount the claim `name`.
fn claim_users<'a>(name: &str, pods: &[&'a Value]) -> Vec<&'a Value> {
    pods.iter()
        .copied()
        .filter(|p| {
            arr_at(p, "/spec/volumes")
                .iter()
                .any(|v| str_at(v, "/persistentVolumeClaim/claimName") == name)
        })
        .collect()
}

fn claim(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let phase = str_at(o, "/status/phase");
    let phase = if phase.is_empty() { "Pending" } else { phase };
    let volume = str_at(o, "/spec/volumeName");
    let mut body = Vec::new();
    let users = related_pods(cx, &mut body).map(|pods| claim_users(cx.name, &pods));
    match phase {
        "Bound" => resize(o, &mut body),
        "Lost" => {
            let text = format!("its PersistentVolume {volume} is gone: the data cannot be reached");
            body.push(Finding::new(1, Level::Critical, text));
        }
        _ => binding(o, users.as_deref(), &mut body),
    }
    if let Some(users) = &users {
        if is_deleting(o) && !users.is_empty() {
            let text = "being deleted: kept until no pod uses it (pvc-protection)";
            body.push(Finding::new(1, Level::Warn, text));
        }
        let unready: Vec<&Value> = users.iter().copied().filter(|p| !pod_ok(p)).collect();
        pod_list(
            "Pods that use it and are not ready",
            &unready,
            cx,
            &mut body,
        );
    }
    let kind = &cx.kind;
    if phase == "Bound" && worst(&body).is_none() {
        let capacity = str_at(o, "/status/capacity/storage");
        let used = match &users {
            Some(u) if u.is_empty() => ", used by no pod".to_owned(),
            Some(u) => format!(", used by {}", plural(u.len(), "pod")),
            None => String::new(),
        };
        let text = format!("{kind} {} is bound to {volume} ({capacity}){used}", cx.name);
        out.push(Finding::new(0, Level::Good, text));
        out.extend(body);
        return;
    }
    let floor = if phase == "Bound" {
        Level::Warn
    } else {
        Level::Critical
    };
    let text = if phase == "Bound" {
        format!("{kind} {} is bound, with problems", cx.name)
    } else {
        format!("{kind} {} is not bound ({phase})", cx.name)
    };
    headline(out, floor, text, body);
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// A resize that has not reached the volume yet.
fn resize(o: &Value, out: &mut Vec<Finding>) {
    let asked = str_at(o, "/spec/resources/requests/storage");
    let has = str_at(o, "/status/capacity/storage");
    if let (Ok(a), Ok(h)) = (Quantity::parse(asked), Quantity::parse(has))
        && a > h
    {
        let text = format!("resize pending: {asked} asked for, the volume has {has}");
        out.push(Finding::new(1, Level::Warn, text));
    }
    for c in arr_at(o, "/status/conditions") {
        if field_str(c, "status") == "True" {
            let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
            let text = with_detail(field_str(c, "type").to_owned(), &detail);
            out.push(Finding::new(1, Level::Warn, text));
        }
    }
}

/// Why a claim is not bound, as far as the claim tells.
fn binding(o: &Value, users: Option<&[&Value]>, out: &mut Vec<Finding>) {
    out.push(Finding::new(0, Level::Heading, "Binding"));
    let volume = str_at(o, "/spec/volumeName");
    if !volume.is_empty() {
        let text = format!("waiting to bind to PersistentVolume {volume}");
        out.push(Finding::new(1, Level::Warn, text));
    }
    match o.pointer("/spec/storageClassName").and_then(Value::as_str) {
        Some("") => out.push(Finding::new(
            1,
            Level::Warn,
            "storageClassName is empty: only a PersistentVolume made for it can bind it",
        )),
        Some(class) => out.push(Finding::new(
            1,
            Level::Info,
            format!("storage class {class}"),
        )),
        None => out.push(Finding::new(
            1,
            Level::Info,
            "no storage class named: the default one is used, if there is one",
        )),
    }
    let annotation = |key: &str| {
        o.pointer("/metadata/annotations")
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    if let Some(p) = annotation("volume.kubernetes.io/storage-provisioner") {
        out.push(Finding::new(1, Level::Info, format!("provisioner {p}")));
    }
    if let Some(n) = annotation("volume.kubernetes.io/selected-node") {
        let text = format!("the scheduler chose node {n} for its volume");
        out.push(Finding::new(1, Level::Info, text));
    }
    if users.is_some_and(<[&Value]>::is_empty) {
        let text = "no pod uses it: a WaitForFirstConsumer class binds it only once one does";
        out.push(Finding::new(1, Level::Info, text));
    }
}

// --------------------------------------------------------------------- nodes

fn node(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let mut body = Vec::new();
    match condition(o, "Ready") {
        Some(c) => {
            let since = ago_str(cx.now, field_str(c, "lastTransitionTime"))
                .map(|a| format!(" since {a}"))
                .unwrap_or_default();
            let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
            match field_str(c, "status") {
                "True" => {}
                "False" => {
                    let text = with_detail(format!("not Ready{since}"), &detail);
                    body.push(Finding::new(1, Level::Critical, text));
                }
                _ => {
                    let text = format!("the kubelet stopped reporting (Ready is Unknown{since})");
                    body.push(Finding::new(1, Level::Critical, with_detail(text, &detail)));
                }
            }
        }
        None => body.push(Finding::new(1, Level::Warn, "reports no Ready condition")),
    }
    for c in arr_at(o, "/status/conditions") {
        let (kind, status) = (field_str(c, "type"), field_str(c, "status"));
        let pressure = kind.ends_with("Pressure") || kind == "NetworkUnavailable";
        if kind != "Ready" && (status == "Unknown" || pressure && status == "True") {
            let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
            let text = with_detail(format!("{kind}: {status}"), &detail);
            body.push(Finding::new(1, Level::Warn, text));
        }
    }
    let cordoned = bool_at(o, "/spec/unschedulable");
    if cordoned {
        body.push(Finding::new(
            1,
            Level::Warn,
            "cordoned: no new pods are scheduled here",
        ));
    }
    let mut taints = Vec::new();
    for t in arr_at(o, "/spec/taints") {
        let (key, effect) = (field_str(t, "key"), field_str(t, "effect"));
        if cordoned && key == "node.kubernetes.io/unschedulable" {
            continue;
        }
        let value = field_str(t, "value");
        let text = if value.is_empty() {
            format!("taint {key}:{effect}")
        } else {
            format!("taint {key}={value}:{effect}")
        };
        // The node lifecycle controller's taints say something is wrong.
        let level = if key.starts_with("node.kubernetes.io/") && effect != "PreferNoSchedule" {
            Level::Warn
        } else {
            Level::Info
        };
        taints.push(Finding::new(1, level, text));
    }
    if worst(&body).is_none() && worst(&taints).is_none() {
        let tainted = if taints.is_empty() {
            String::new()
        } else {
            format!(" ({})", plural(taints.len(), "taint"))
        };
        let text = format!("Node {} is Ready{tainted}", cx.name);
        out.push(Finding::new(0, Level::Good, text));
        return;
    }
    if !taints.is_empty() {
        body.push(Finding::new(0, Level::Heading, "Scheduling"));
        body.extend(taints);
    }
    let text = format!("Node {} has problems", cx.name);
    headline(out, Level::Warn, text, body);
}

// ------------------------------------------------------------------ services

fn service(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    if str_at(o, "/spec/type") == "ExternalName" {
        let target = str_at(o, "/spec/externalName");
        if target.is_empty() {
            let text = format!(
                "Service {} is an ExternalName service without a name",
                cx.name
            );
            out.push(Finding::new(0, Level::Critical, text));
        } else {
            let text = format!("Service {} points at {target} (ExternalName)", cx.name);
            out.push(Finding::new(0, Level::Good, text));
        }
        return;
    }
    let mut body = vec![Finding::new(0, Level::Heading, "Routing")];
    let pods = selected_pods(cx, &mut body);
    let ready = endpoints(cx, &mut body);
    if let Some(pods) = pods.as_deref().filter(|p| !p.is_empty()) {
        target_ports(o, pods, &mut body);
    }
    if str_at(o, "/spec/type") == "LoadBalancer"
        && arr_at(o, "/status/loadBalancer/ingress").is_empty()
    {
        body.push(Finding::new(
            1,
            Level::Warn,
            "the load balancer has no address yet",
        ));
    }
    let unready: Vec<&Value> = pods
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !pod_ok(p))
        .collect();
    pod_list("Matching pods that are not ready", &unready, cx, &mut body);
    if worst(&body).is_none() {
        let text = match ready {
            Some(n) => format!("Service {} has {}", cx.name, plural(n, "ready endpoint")),
            None => format!("Service {} looks fine", cx.name),
        };
        out.push(Finding::new(0, Level::Good, text));
        return;
    }
    let text = match ready {
        Some(0) => format!("Service {} has no ready endpoints", cx.name),
        _ => format!("Service {} has routing problems", cx.name),
    };
    headline(out, Level::Warn, text, body);
}

/// The pods the selector matches, and what that means.
fn selected_pods<'a>(cx: &Cx<'a>, out: &mut Vec<Finding>) -> Option<Vec<&'a Value>> {
    let selector = cx
        .obj
        .pointer("/spec/selector")
        .filter(|s| s.as_object().is_some_and(|m| !m.is_empty()));
    let Some(selector) = selector else {
        let text = "no selector: its endpoints are managed by hand";
        out.push(Finding::new(1, Level::Info, text));
        return None;
    };
    let text = k9rs_filter::selector_string(selector).unwrap_or_default();
    if cx.related.pods.is_none()
        && let Some(error) = &cx.related.pods_error
    {
        out.push(unknown(&format!("pods matching {text}"), error));
        return None;
    }
    let pods: Vec<&Value> = cx.related.pods.as_ref()?.iter().collect();
    let ready = pods.iter().filter(|p| pod_ok(p)).count();
    let (level, line) = match (pods.len(), ready) {
        (0, _) => (Level::Critical, format!("selector {text} matches no pods")),
        (n, 0) => (
            Level::Critical,
            format!("selector {text} matches {}, none ready", plural(n, "pod")),
        ),
        (n, r) if r < n => (
            Level::Warn,
            format!("selector {text} matches {}, {r} ready", plural(n, "pod")),
        ),
        (n, _) => (
            Level::Info,
            format!("selector {text} matches {}, all ready", plural(n, "pod")),
        ),
    };
    out.push(Finding::new(1, level, line));
    Some(pods)
}

/// Ready and not-ready addresses of the endpoint slices: the ready count.
fn endpoints(cx: &Cx<'_>, out: &mut Vec<Finding>) -> Option<usize> {
    let Some(slices) = &cx.related.endpoint_slices else {
        if let Some(error) = &cx.related.endpoint_slices_error {
            out.push(unknown("endpoints", error));
        }
        return None;
    };
    let (mut ready, mut unready) = (BTreeSet::new(), BTreeSet::new());
    for ep in slices.iter().flat_map(|s| arr_at(s, "/endpoints")) {
        // `ready` unset means ready; a terminating endpoint takes no traffic.
        let is_ready = ep.pointer("/conditions/ready").and_then(Value::as_bool) != Some(false)
            && !bool_at(ep, "/conditions/terminating");
        for a in arr_at(ep, "/addresses").iter().filter_map(Value::as_str) {
            if is_ready {
                ready.insert(a);
            } else {
                unready.insert(a);
            }
        }
    }
    unready.retain(|a| !ready.contains(a));
    let (r, u) = (ready.len(), unready.len());
    let (level, text) = match (r, u) {
        (0, 0) => (Level::Critical, "no endpoints".to_owned()),
        (0, u) => (
            Level::Critical,
            format!("no ready endpoints ({u} not ready)"),
        ),
        (r, 0) => (Level::Info, plural(r, "ready endpoint")),
        (r, u) => (
            Level::Warn,
            format!("{}, {u} not ready", plural(r, "ready endpoint")),
        ),
    };
    out.push(Finding::new(1, level, text));
    Some(r)
}

/// The ports the containers of `pod` declare: `(number, name, protocol)`.
fn declared_ports(pod: &Value) -> Vec<(i64, &str, &str)> {
    let inits = arr_at(pod, "/spec/initContainers")
        .iter()
        .filter(|c| is_sidecar(c));
    arr_at(pod, "/spec/containers")
        .iter()
        .chain(inits)
        .flat_map(|c| arr_at(c, "/ports"))
        .map(|p| {
            let protocol = field_str(p, "protocol");
            (
                i64_at(p, "/containerPort"),
                field_str(p, "name"),
                if protocol.is_empty() { "TCP" } else { protocol },
            )
        })
        .collect()
}

/// Service ports whose `targetPort` no matching pod declares.
fn target_ports(svc: &Value, pods: &[&Value], out: &mut Vec<Finding>) {
    let declared: Vec<Vec<(i64, &str, &str)>> = pods.iter().map(|p| declared_ports(p)).collect();
    for sp in arr_at(svc, "/spec/ports") {
        let port = i64_at(sp, "/port");
        let protocol = field_str(sp, "protocol");
        let protocol = if protocol.is_empty() { "TCP" } else { protocol };
        match sp.get("targetPort") {
            Some(Value::String(name)) if !name.is_empty() => {
                let have = declared
                    .iter()
                    .filter(|d| {
                        d.iter()
                            .any(|(_, n, p)| n == name && p.eq_ignore_ascii_case(protocol))
                    })
                    .count();
                if have == 0 {
                    let text = format!(
                        "port {port}/{protocol}: targetPort \"{name}\" names no container port of the matching pods"
                    );
                    out.push(Finding::new(1, Level::Critical, text));
                } else if have < pods.len() {
                    let text = format!(
                        "port {port}/{protocol}: targetPort \"{name}\" is missing on {} of {} matching pods",
                        pods.len() - have,
                        pods.len()
                    );
                    out.push(Finding::new(1, Level::Warn, text));
                }
            }
            target => {
                let number = target.and_then(Value::as_i64).unwrap_or(port);
                // Declaring container ports is optional: only pods that
                // declare some can disagree.
                let declaring: Vec<_> = declared.iter().filter(|d| !d.is_empty()).collect();
                let have = declaring
                    .iter()
                    .filter(|d| {
                        d.iter()
                            .any(|(n, _, p)| *n == number && p.eq_ignore_ascii_case(protocol))
                    })
                    .count();
                if !declaring.is_empty() && have == 0 {
                    let text = format!(
                        "port {port}/{protocol}: targetPort {number} is not a container port of the matching pods"
                    );
                    out.push(Finding::new(1, Level::Warn, text));
                }
            }
        }
    }
}

// --------------------------------------------------------------- other kinds

/// Condition types for which `True` is the bad news.
fn negative(kind: &str) -> bool {
    [
        "Degraded",
        "Stalled",
        "Failed",
        "Failure",
        "Error",
        "Pressure",
        "Unavailable",
        "Limited",
    ]
    .iter()
    .any(|w| kind.contains(w))
}

fn conditions_only(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    let o = cx.obj;
    let mut body = Vec::new();
    let ready = condition(o, "Ready");
    if let Some(c) = ready {
        let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
        match field_str(c, "status") {
            "True" => {}
            "False" => body.push(Finding::new(
                1,
                Level::Critical,
                with_detail("not Ready".to_owned(), &detail),
            )),
            s => body.push(Finding::new(
                1,
                Level::Warn,
                with_detail(format!("Ready is {s}"), &detail),
            )),
        }
    }
    let conditions = arr_at(o, "/status/conditions");
    for c in conditions {
        let (kind, status) = (field_str(c, "type"), field_str(c, "status"));
        let bad = match status {
            "True" => negative(kind),
            "False" => !negative(kind),
            _ => true,
        };
        if kind != "Ready" && bad {
            let detail = reason_message(field_str(c, "reason"), field_str(c, "message"));
            let text = with_detail(format!("{kind}: {status}"), &detail);
            body.push(Finding::new(1, Level::Warn, text));
        }
    }
    let (kind, name) = (&cx.kind, cx.name);
    if conditions.is_empty() {
        let text = format!("{kind} {name} reports no conditions to judge it by");
        out.push(Finding::new(0, Level::Info, text));
        return;
    }
    if worst(&body).is_none() {
        let text = if ready.is_some() {
            format!("{kind} {name} is Ready")
        } else {
            format!("{kind} {name} reports no failing condition")
        };
        out.push(Finding::new(0, Level::Good, text));
        return;
    }
    let mut all = vec![Finding::new(0, Level::Heading, "Conditions")];
    all.extend(body);
    headline(
        out,
        Level::Warn,
        format!("{kind} {name} has failing conditions"),
        all,
    );
}

// -------------------------------------------------------------------- events

fn event_message(e: &Value) -> &str {
    let m = str_at(e, "/message");
    if m.is_empty() { str_at(e, "/note") } else { m }
}

/// The newest `Warning` events of the object, last of every answer.
fn warnings(cx: &Cx<'_>, out: &mut Vec<Finding>) {
    if let Some(error) = &cx.related.events_error {
        out.push(Finding::new(0, Level::Heading, "Recent warnings"));
        out.push(unknown("events", error));
        return;
    }
    let mut warnings: Vec<&Value> = cx
        .related
        .events
        .iter()
        .filter(|e| str_at(e, "/type") == "Warning")
        .collect();
    if warnings.is_empty() {
        return;
    }
    warnings.sort_by_key(|e| std::cmp::Reverse(event_time(e)));
    out.push(Finding::new(0, Level::Heading, "Recent warnings"));
    for e in warnings.into_iter().take(MAX_EVENTS) {
        let when = event_time(e).map_or_else(|| "?".to_owned(), |t| ago(cx.now, t));
        let count = ["/series/count", "/count", "/deprecatedCount"]
            .iter()
            .find_map(|p| e.pointer(p).and_then(Value::as_i64))
            .filter(|n| *n > 1)
            .map(|n| format!(" (×{n})"))
            .unwrap_or_default();
        let text = format!(
            "{when}  {}{count}",
            reason_message(str_at(e, "/reason"), event_message(e))
        );
        out.push(Finding::new(1, Level::Evidence, text));
    }
}

#[cfg(test)]
mod tests;
