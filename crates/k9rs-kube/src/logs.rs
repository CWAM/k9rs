//! Pod log streaming with resume-on-disconnect.
//!
//! [`LogStreamer::spawn`] starts one task per container stream and merges their
//! output into one [`LogStream`] (interleaved by arrival, every line tagged with
//! its [`LogSource`]). Every request asks the API for timestamps; the
//! `RFC3339Nano` prefix is parsed into the `ts` of [`LogEvent::Line`] and stripped from the
//! text. When a followed stream drops, the task reconnects with exponential
//! backoff using `sinceTime = last seen timestamp` and de-duplicates the lines
//! at the boundary. A stream ends cleanly when the pod is gone (404) or the
//! container has terminated. Tasks are aborted when the [`LogStream`] is dropped.
//!
//! [`LogStreamer::spawn_selector`] follows a label selector instead of a fixed
//! pod list: a pod watch starts a stream for every pod that appears, so a
//! workload that scales up or is rolled out keeps its logs.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::time::Duration;

use futures::{AsyncBufRead, AsyncBufReadExt, StreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{Api, ListParams, LogParams};
use kube::runtime::{WatchStreamExt, watcher};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

/// What to read logs from: one pod, optionally one container or all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTarget {
    /// Pod namespace.
    pub namespace: String,
    /// Pod name.
    pub pod: String,
    /// A specific container. `None` lets the API pick the pod's only container.
    pub container: Option<String>,
    /// Stream every container (init, regular and ephemeral); overrides `container`.
    pub all_containers: bool,
}

impl LogTarget {
    /// A target for one pod with the API's default container.
    pub fn pod(namespace: impl Into<String>, pod: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            pod: pod.into(),
            container: None,
            all_containers: false,
        }
    }
}

/// How to read.
#[derive(Debug, Clone, PartialEq)]
pub struct LogOptions {
    /// Keep the connection open and stream new lines (reconnecting on loss).
    pub follow: bool,
    /// Logs of the previous (terminated) container instance.
    pub previous: bool,
    /// Initial number of lines from the end.
    pub tail_lines: Option<i64>,
    /// Initial window in seconds before now.
    pub since_seconds: Option<i64>,
    /// Initial start time (ignored when `since_seconds` is set).
    pub since_time: Option<Timestamp>,
    /// Stop after this many bytes from the start (k9s "head"); usually with
    /// `follow = false` and no tail.
    pub limit_bytes: Option<i64>,
    /// First reconnect delay; doubles per consecutive failure.
    pub initial_backoff: Duration,
    /// Upper bound of the reconnect delay.
    pub max_backoff: Duration,
    /// Lines buffered between the stream and the reader (`logger.logBufferSize`).
    pub buffer: usize,
    /// Longest line delivered, in bytes (timestamp not counted). The rest of a
    /// longer one is discarded as it arrives, and the line says so.
    pub max_line: usize,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            follow: true,
            previous: false,
            tail_lines: Some(100),
            since_seconds: None,
            since_time: None,
            limit_bytes: None,
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
            buffer: CHANNEL_CAPACITY,
            max_line: 64 * 1024,
        }
    }
}

/// Which container stream a line or status belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LogSource {
    /// Pod name.
    pub pod: String,
    /// Container name; empty when the target did not name one.
    pub container: String,
}

/// State of one container stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogConn {
    /// Opening the first connection.
    Connecting,
    /// Receiving.
    Live,
    /// Lost; retrying.
    Reconnecting {
        /// Consecutive failed attempts.
        attempt: u32,
    },
    /// Finished; no more lines will come from this source.
    Ended {
        /// Why.
        reason: LogEnd,
    },
}

/// Why a stream ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEnd {
    /// Not following and everything was read.
    Completed,
    /// The pod no longer exists.
    PodGone,
    /// The container terminated (all its output was read).
    ContainerTerminated,
    /// A non-retryable error (also sent as [`LogEvent::Error`]).
    Failed(String),
}

impl fmt::Display for LogEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Completed => f.write_str("completed"),
            Self::PodGone => f.write_str("pod is gone"),
            Self::ContainerTerminated => f.write_str("container terminated"),
            Self::Failed(e) => write!(f, "failed: {e}"),
        }
    }
}

/// Something a log stream produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    /// One log line, timestamp prefix removed.
    Line {
        /// Where it came from.
        source: LogSource,
        /// The API-provided timestamp, when it could be parsed.
        ts: Option<Timestamp>,
        /// The line without trailing newline.
        text: String,
    },
    /// A source changed state.
    Status {
        /// The source.
        source: LogSource,
        /// Its new state.
        state: LogConn,
    },
    /// A problem worth showing (the stream may continue).
    Error(String),
    /// Selector streams only: `false` when no pod matches (at the first list,
    /// or because the last one was deleted), `true` when one does again.
    Matching(bool),
}

/// Which pods a followed stream reads: see [`LogStreamer::spawn_matching`].
#[derive(Debug, Clone, Default)]
pub struct PodQuery {
    /// Namespaces to look in; empty means all of them.
    pub namespaces: Vec<String>,
    /// Label selector; empty selects every pod.
    pub selector: String,
    /// Only pods whose name matches.
    pub name: Option<regex::Regex>,
}

/// The merged output of all container streams. Dropping it aborts the tasks.
#[derive(Debug)]
pub struct LogStream {
    /// Events from all sources, interleaved by arrival.
    pub rx: mpsc::Receiver<LogEvent>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for LogStream {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Entry point; see the [module docs](self).
#[derive(Debug, Clone, Copy)]
pub struct LogStreamer;

const CHANNEL_CAPACITY: usize = 1024;

impl LogStreamer {
    /// Start streaming `targets` (a workload's pods, or one pod) and merge them.
    ///
    /// Pod-level setup (listing containers for `all_containers`) runs inside the
    /// spawned tasks, so this returns immediately.
    pub fn spawn(client: &kube::Client, targets: Vec<LogTarget>, opts: &LogOptions) -> LogStream {
        let (tx, rx) = mpsc::channel(opts.buffer.max(1));
        let tasks = targets
            .into_iter()
            .map(|t| {
                let (client, tx, opts) = (client.clone(), tx.clone(), opts.clone());
                let shown = t.pod.clone();
                tokio::spawn(run_target(client, t, shown, opts, tx))
            })
            .collect();
        LogStream { rx, tasks }
    }

    /// Stream every container of every pod in `namespace` that matches
    /// `label_selector` (e.g. `app=web`), including pods that appear later.
    ///
    /// A pod watch with the selector runs as one task. Each pod it reports
    /// (initially or later) gets a stream of all its containers, as with
    /// [`LogTarget::all_containers`]. A deleted pod is forgotten, so a pod with
    /// the same name created later gets a new stream; the old stream ends on its
    /// own when the API reports the pod gone. A watch error is sent as
    /// [`LogEvent::Error`] and the watch retries with backoff. Dropping the
    /// returned [`LogStream`] aborts the watch and every pod stream.
    pub fn spawn_selector(
        client: &kube::Client,
        namespace: &str,
        label_selector: &str,
        opts: &LogOptions,
    ) -> LogStream {
        let query = PodQuery {
            namespaces: vec![namespace.to_owned()],
            selector: label_selector.to_owned(),
            name: None,
        };
        Self::spawn_matching(client, query, opts)
    }

    /// [`Self::spawn_selector`] over any [`PodQuery`]. When it spans several
    /// namespaces, sources are named `namespace/pod`.
    pub fn spawn_matching(client: &kube::Client, query: PodQuery, opts: &LogOptions) -> LogStream {
        let (tx, rx) = mpsc::channel(opts.buffer.max(1));
        let task = tokio::spawn(run_selector(client.clone(), query, opts.clone(), tx));
        LogStream {
            rx,
            tasks: vec![task],
        }
    }
}

impl PodQuery {
    /// Is `pod` in one of the namespaces and named as asked?
    fn wants(&self, pod: &Pod) -> bool {
        let ns = pod.namespace().unwrap_or_default();
        (self.namespaces.is_empty() || self.namespaces.contains(&ns))
            && self
                .name
                .as_ref()
                .is_none_or(|r| r.is_match(&pod.name_any()))
    }
}

/// The containers of `pod` that have a previous instance to read.
fn restarted_containers(pod: &Pod) -> Vec<String> {
    let Some(status) = &pod.status else {
        return Vec::new();
    };
    [
        &status.init_container_statuses,
        &status.container_statuses,
        &status.ephemeral_container_statuses,
    ]
    .into_iter()
    .flatten()
    .flatten()
    .filter(|c| c.restart_count > 0)
    .map(|c| c.name.clone())
    .collect()
}

/// Previous instances are finite: the pods are listed once, and only the
/// containers that restarted are read.
async fn run_previous(
    client: kube::Client,
    pods: Api<Pod>,
    query: PodQuery,
    opts: LogOptions,
    tx: mpsc::Sender<LogEvent>,
) {
    let mut params = ListParams::default();
    if !query.selector.is_empty() {
        params = params.labels(&query.selector);
    }
    let list = match pods.list(&params).await {
        Ok(list) => list,
        Err(e) => {
            let _ = tx.send(LogEvent::Error(format!("list pods: {e}"))).await;
            return;
        }
    };
    let mut streams: JoinSet<()> = JoinSet::new();
    for pod in list.items.iter().filter(|p| query.wants(p)) {
        let (namespace, name) = (pod.namespace().unwrap_or_default(), pod.name_any());
        let shown = match query.namespaces.len() {
            1 => name.clone(),
            _ => format!("{namespace}/{name}"),
        };
        for container in restarted_containers(pod) {
            let target = LogTarget {
                namespace: namespace.clone(),
                pod: name.clone(),
                container: Some(container),
                all_containers: false,
            };
            let task = run_target(
                client.clone(),
                target,
                shown.clone(),
                opts.clone(),
                tx.clone(),
            );
            streams.spawn(task);
        }
    }
    if streams.is_empty() {
        let none = "no previous logs: no matching container has restarted";
        let _ = tx.send(LogEvent::Error(none.to_owned())).await;
    }
    while streams.join_next().await.is_some() {}
}

/// The watch loop behind [`LogStreamer::spawn_matching`]. Owns the per-pod
/// tasks in a [`JoinSet`], so aborting this task aborts them too.
async fn run_selector(
    client: kube::Client,
    query: PodQuery,
    opts: LogOptions,
    tx: mpsc::Sender<LogEvent>,
) {
    let one = match query.namespaces.as_slice() {
        [ns] => Some(ns.as_str()),
        _ => None,
    };
    let pods: Api<Pod> = match one {
        Some(ns) => Api::namespaced(client.clone(), ns),
        None => Api::all(client.clone()),
    };
    if opts.previous {
        return run_previous(client, pods, query, opts, tx).await;
    }
    let mut wc = watcher::Config::default();
    if !query.selector.is_empty() {
        wc = wc.labels(&query.selector);
    }
    let mut events = Box::pin(watcher(pods, wc).default_backoff());
    let mut streams: JoinSet<()> = JoinSet::new();
    let mut started: HashSet<(String, String)> = HashSet::new();
    // Pods of the list in progress: a relist forgets the ones it lacks.
    let mut listed: HashSet<(String, String)> = HashSet::new();
    // What was last said with `LogEvent::Matching`; `true` needs no saying.
    let mut matching = true;
    while let Some(event) = events.next().await {
        let mut complete = true;
        match event {
            Ok(watcher::Event::Init) => {
                listed.clear();
                complete = false;
            }
            Ok(ref e @ (watcher::Event::InitApply(ref pod) | watcher::Event::Apply(ref pod))) => {
                complete = matches!(e, watcher::Event::Apply(_));
                if query.wants(pod) {
                    let key = (pod.namespace().unwrap_or_default(), pod.name_any());
                    listed.insert(key.clone());
                    if started.insert(key.clone()) {
                        let (namespace, name) = key;
                        let shown = match one {
                            Some(_) => name.clone(),
                            None => format!("{namespace}/{name}"),
                        };
                        let target = LogTarget {
                            namespace,
                            pod: name,
                            container: None,
                            all_containers: true,
                        };
                        let task =
                            run_target(client.clone(), target, shown, opts.clone(), tx.clone());
                        streams.spawn(task);
                    }
                }
            }
            Ok(watcher::Event::InitDone) => started.retain(|k| listed.contains(k)),
            Ok(watcher::Event::Delete(pod)) => {
                started.remove(&(pod.namespace().unwrap_or_default(), pod.name_any()));
            }
            Err(e) => {
                complete = false;
                let msg = LogEvent::Error(format!("watch pods ({}): {e}", query.selector));
                if tx.send(msg).await.is_err() {
                    return;
                }
            }
        }
        if complete && matching == started.is_empty() {
            matching = !matching;
            if tx.send(LogEvent::Matching(matching)).await.is_err() {
                return;
            }
        }
        // Forget finished pod streams so the set does not grow without bound.
        while streams.try_join_next().is_some() {}
    }
}

async fn run_target(
    client: kube::Client,
    target: LogTarget,
    shown: String,
    opts: LogOptions,
    tx: mpsc::Sender<LogEvent>,
) {
    let pods: Api<Pod> = Api::namespaced(client, &target.namespace);
    let containers: Vec<Option<String>> = if target.all_containers {
        match pods.get(&target.pod).await {
            Ok(pod) => all_container_names(&pod).into_iter().map(Some).collect(),
            Err(e) => {
                let source = LogSource {
                    pod: shown.clone(),
                    container: String::new(),
                };
                let reason = if is_not_found(&e) {
                    LogEnd::PodGone
                } else {
                    let msg = e.to_string();
                    let _ = tx
                        .send(LogEvent::Error(format!("{}: {msg}", target.pod)))
                        .await;
                    LogEnd::Failed(msg)
                };
                let _ = tx
                    .send(LogEvent::Status {
                        source,
                        state: LogConn::Ended { reason },
                    })
                    .await;
                return;
            }
        }
    } else {
        vec![target.container.clone()]
    };
    let mut set = tokio::task::JoinSet::new();
    for c in containers {
        let stream = ContainerStream {
            pods: pods.clone(),
            pod: target.pod.clone(),
            source: LogSource {
                pod: shown.clone(),
                container: c.clone().unwrap_or_default(),
            },
            container: c,
            opts: opts.clone(),
            tx: tx.clone(),
        };
        set.spawn(stream.run());
    }
    // Keep the JoinSet alive (its tasks abort when this task is aborted).
    while set.join_next().await.is_some() {}
}

fn all_container_names(pod: &Pod) -> Vec<String> {
    let Some(spec) = &pod.spec else {
        return Vec::new();
    };
    let init = spec
        .init_containers
        .iter()
        .flatten()
        .map(|c| c.name.clone());
    let main = spec.containers.iter().map(|c| c.name.clone());
    let eph = spec
        .ephemeral_containers
        .iter()
        .flatten()
        .map(|c| c.name.clone());
    init.chain(main).chain(eph).collect()
}

/// kube links a different jiff major than the workspace; convert via nanoseconds.
fn to_api_ts(ts: Timestamp) -> Option<k8s_openapi::jiff::Timestamp> {
    k8s_openapi::jiff::Timestamp::from_nanosecond(ts.as_nanosecond()).ok()
}

fn is_not_found(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 404)
}

/// Bytes of the `RFC3339Nano` prefix and its space, with a margin.
const TIMESTAMP_ROOM: usize = 40;

/// Read one line into `line`, without its newline and at most `cap` bytes of
/// it: the rest is consumed and counted, never stored. `None` at the end.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<Option<usize>> {
    line.clear();
    let mut dropped = 0;
    let mut any = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(any.then_some(dropped));
        }
        any = true;
        let newline = chunk.iter().position(|b| *b == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        let kept = part.len().min(cap - line.len());
        line.extend_from_slice(&part[..kept]);
        dropped += part.len() - kept;
        let used = part.len() + usize::from(newline.is_some());
        reader.consume_unpin(used);
        if newline.is_some() {
            return Ok(Some(dropped));
        }
    }
}

/// `text` cut to `max` bytes and marked, `dropped` bytes having been discarded
/// while reading.
fn truncated(text: &str, max: usize, dropped: usize) -> Cow<'_, str> {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text.len() - end + dropped;
    if cut == 0 {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("{} …[{cut} bytes truncated]", &text[..end]))
}

/// Splits `"<rfc3339nano> text"`. Lines without a parsable prefix keep their text.
fn parse_line(raw: &str) -> (Option<Timestamp>, &str) {
    let raw = raw.strip_suffix('\r').unwrap_or(raw);
    if let Some((head, rest)) = raw.split_once(' ')
        && head.len() >= 20
        && head.as_bytes()[0].is_ascii_digit()
        && let Ok(ts) = head.parse::<Timestamp>()
    {
        return (Some(ts), rest);
    }
    (None, raw)
}

/// Drops lines already delivered before a reconnect.
#[derive(Debug, Default)]
struct Dedup {
    last: Option<Timestamp>,
    /// Texts delivered at exactly `last`.
    at_last: Vec<String>,
    /// Boundary texts still to be skipped on the current connection.
    skip: Vec<String>,
}

impl Dedup {
    /// Prepare for a new connection.
    fn resume(&mut self) {
        self.skip = self.at_last.clone();
    }

    /// `true` if the line should be delivered.
    fn accept(&mut self, ts: Option<Timestamp>, text: &str) -> bool {
        let Some(ts) = ts else { return true };
        match self.last {
            Some(last) if ts < last => return false,
            Some(last) if ts == last => {
                if let Some(i) = self.skip.iter().position(|s| s == text) {
                    self.skip.remove(i);
                    return false;
                }
                self.at_last.push(text.to_owned());
            }
            _ => {
                self.last = Some(ts);
                self.at_last = vec![text.to_owned()];
            }
        }
        self.skip.clear();
        true
    }
}

struct ContainerStream {
    pods: Api<Pod>,
    /// The pod to read; `source.pod` is what it is shown as.
    pod: String,
    source: LogSource,
    container: Option<String>,
    opts: LogOptions,
    tx: mpsc::Sender<LogEvent>,
}

impl ContainerStream {
    async fn status(&self, state: LogConn) -> bool {
        self.tx
            .send(LogEvent::Status {
                source: self.source.clone(),
                state,
            })
            .await
            .is_ok()
    }

    async fn end(&self, reason: LogEnd) {
        let _ = self.status(LogConn::Ended { reason }).await;
    }

    async fn run(self) {
        let mut dedup = Dedup::default();
        let mut attempt: u32 = 0;
        let mut first = true;
        let mut final_pass = false;
        if !self.status(LogConn::Connecting).await {
            return;
        }
        loop {
            let params = self.params(first, final_pass, dedup.last);
            let follow = params.follow;
            match self.pods.log_stream(&self.pod, &params).await {
                Err(e) if is_not_found(&e) => return self.end(LogEnd::PodGone).await,
                Err(e) => {
                    let msg = e.to_string();
                    if !self.opts.follow || final_pass {
                        let _ = self
                            .tx
                            .send(LogEvent::Error(format!("{}: {msg}", self.label())))
                            .await;
                        return self.end(LogEnd::Failed(msg)).await;
                    }
                    attempt += 1;
                    if !self.status(LogConn::Reconnecting { attempt }).await {
                        return;
                    }
                    tokio::time::sleep(self.backoff(attempt)).await;
                }
                Ok(reader) => {
                    first = false;
                    dedup.resume();
                    if !self.status(LogConn::Live).await {
                        return;
                    }
                    let mut reader = std::pin::pin!(reader);
                    let mut raw = Vec::new();
                    let mut progressed = false;
                    // The cap is on the text: leave room for the timestamp.
                    let cap = self.opts.max_line.saturating_add(TIMESTAMP_ROOM);
                    loop {
                        let dropped = match read_line(&mut reader, &mut raw, cap).await {
                            Ok(Some(dropped)) => dropped,
                            Ok(None) => break,
                            // A followed stream reconnects; a finite one must
                            // not pass for complete.
                            Err(e) => {
                                if !follow {
                                    let msg = format!("{}: log cut short: {e}", self.label());
                                    let _ = self.tx.send(LogEvent::Error(msg)).await;
                                }
                                break;
                            }
                        };
                        // Not everything a container prints is UTF-8.
                        let line = String::from_utf8_lossy(&raw);
                        let (ts, text) = parse_line(&line);
                        let text = truncated(text, self.opts.max_line, dropped);
                        let text = text.as_ref();
                        if !dedup.accept(ts, text) {
                            continue;
                        }
                        progressed = true;
                        let ev = LogEvent::Line {
                            source: self.source.clone(),
                            ts,
                            text: text.to_owned(),
                        };
                        if self.tx.send(ev).await.is_err() {
                            return;
                        }
                    }
                    if !follow {
                        let reason = if final_pass {
                            LogEnd::ContainerTerminated
                        } else {
                            LogEnd::Completed
                        };
                        return self.end(reason).await;
                    }
                    // A followed stream ended: gone, finished, or dropped?
                    if progressed {
                        attempt = 0;
                    }
                    match self.pod_state().await {
                        PodState::Gone => return self.end(LogEnd::PodGone).await,
                        PodState::Terminated => {
                            if final_pass {
                                return self.end(LogEnd::ContainerTerminated).await;
                            }
                            // One last non-follow read to catch lines lost with the drop.
                            final_pass = true;
                            continue;
                        }
                        PodState::Running => {}
                    }
                    attempt += 1;
                    if !self.status(LogConn::Reconnecting { attempt }).await {
                        return;
                    }
                    tokio::time::sleep(self.backoff(attempt)).await;
                }
            }
        }
    }

    fn label(&self) -> String {
        if self.source.container.is_empty() {
            self.source.pod.clone()
        } else {
            format!("{}/{}", self.source.pod, self.source.container)
        }
    }

    fn backoff(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(16);
        self.opts
            .initial_backoff
            .saturating_mul(1 << shift)
            .min(self.opts.max_backoff)
    }

    fn params(&self, first: bool, final_pass: bool, last: Option<Timestamp>) -> LogParams {
        request_params(&self.opts, self.container.clone(), first, final_pass, last)
    }

    async fn pod_state(&self) -> PodState {
        if self.opts.previous {
            // A previous instance's log is finite; a drop is just a drop.
            return PodState::Terminated;
        }
        match self.pods.get(&self.pod).await {
            Err(e) if is_not_found(&e) => PodState::Gone,
            Err(_) => PodState::Running,
            Ok(pod) => {
                if container_terminated(&pod, &self.source.container) {
                    PodState::Terminated
                } else {
                    PodState::Running
                }
            }
        }
    }
}

enum PodState {
    Running,
    Terminated,
    Gone,
}

/// The request for one connection. The first connection uses the initial
/// window (`tail_lines`, `since_seconds`, else `since_time`). A reconnect resumes
/// from the last delivered timestamp (`since_time`) with no tail.
fn request_params(
    opts: &LogOptions,
    container: Option<String>,
    first: bool,
    final_pass: bool,
    last: Option<Timestamp>,
) -> LogParams {
    let mut p = LogParams {
        container,
        follow: opts.follow && !final_pass,
        previous: opts.previous,
        limit_bytes: opts.limit_bytes,
        timestamps: true,
        ..LogParams::default()
    };
    match last {
        Some(ts) if !first => p.since_time = to_api_ts(ts),
        _ => {
            p.tail_lines = opts.tail_lines;
            p.since_seconds = opts.since_seconds;
            if p.since_seconds.is_none() {
                p.since_time = opts.since_time.and_then(to_api_ts);
            }
        }
    }
    p
}

fn container_terminated(pod: &Pod, name: &str) -> bool {
    let Some(status) = &pod.status else {
        return false;
    };
    let all: VecDeque<_> = status
        .container_statuses
        .iter()
        .flatten()
        .chain(status.init_container_statuses.iter().flatten())
        .chain(status.ephemeral_container_statuses.iter().flatten())
        .collect();
    let terminated = |s: &&k8s_openapi::api::core::v1::ContainerStatus| {
        s.state.as_ref().is_some_and(|st| st.terminated.is_some())
    };
    if name.is_empty() {
        // Default container: terminated only if every container is.
        !all.is_empty() && all.iter().all(terminated)
    } else {
        all.iter().filter(|s| s.name == name).any(terminated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_honour_since_time_windows_and_resume_points() {
        let at: Timestamp = "2026-01-01T00:00:05Z".parse().unwrap();
        let base = LogOptions {
            tail_lines: Some(7),
            ..LogOptions::default()
        };
        // since_time is sent on the first connection when no relative window is set.
        let with_time = LogOptions {
            since_time: Some(at),
            ..base.clone()
        };
        let p = request_params(&with_time, None, true, false, None);
        assert_eq!(p.since_time, to_api_ts(at));
        assert_eq!(p.tail_lines, Some(7));
        assert!(p.follow && p.timestamps);
        // A relative window wins over since_time.
        let both = LogOptions {
            since_seconds: Some(60),
            ..with_time.clone()
        };
        let p = request_params(&both, None, true, false, None);
        assert_eq!(p.since_seconds, Some(60));
        assert_eq!(p.since_time, None);
        // A reconnect resumes from the last line seen, without a tail.
        let last: Timestamp = "2026-01-01T00:00:09Z".parse().unwrap();
        let p = request_params(&with_time, Some("app".into()), false, false, Some(last));
        assert_eq!(p.since_time, to_api_ts(last));
        assert_eq!(p.tail_lines, None);
        assert_eq!(p.container.as_deref(), Some("app"));
        // The final non-follow pass reads to the end.
        let p = request_params(&with_time, None, false, true, Some(last));
        assert!(!p.follow);
    }

    #[test]
    fn parses_timestamp_prefix() {
        let (ts, text) = parse_line("2026-12-21T10:00:00.123456789Z hello world\r");
        assert_eq!(ts, Some("2026-12-21T10:00:00.123456789Z".parse().unwrap()));
        assert_eq!(text, "hello world");
        assert_eq!(parse_line("no timestamp here"), (None, "no timestamp here"));
        assert_eq!(parse_line("2026-12-21T10:00:00Z").1, "2026-12-21T10:00:00Z");
    }

    #[test]
    fn dedup_drops_boundary_lines_once() {
        let t1: Timestamp = "2026-01-01T00:00:01Z".parse().unwrap();
        let t2: Timestamp = "2026-01-01T00:00:02Z".parse().unwrap();
        let mut d = Dedup::default();
        assert!(d.accept(Some(t1), "a"));
        assert!(d.accept(Some(t2), "b"));
        assert!(d.accept(Some(t2), "b")); // genuinely repeated line, first connection
        d.resume();
        assert!(!d.accept(Some(t1), "a"));
        assert!(!d.accept(Some(t2), "b"));
        assert!(!d.accept(Some(t2), "b"));
        assert!(d.accept(Some(t2), "b")); // third copy is new
        assert!(d.accept(None, "untimed"));
    }
}

#[cfg(test)]
mod selector_tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use k9rs_fakeapi::{FakeApi, Options};
    use serde_json::{Value, json};

    use super::*;

    fn pod(name: &str, app: &str) -> Value {
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": name, "namespace": "default", "labels": {"app": app}},
            "spec": {"containers": [{"name": "app", "image": "fake"}]},
        })
    }

    /// Read events until a line from pod `want` arrives, recording every pod seen.
    async fn until_line_from(
        rx: &mut mpsc::Receiver<LogEvent>,
        seen: &mut BTreeSet<String>,
        want: &str,
    ) {
        let watch = async {
            while let Some(ev) = rx.recv().await {
                if let LogEvent::Line { source, .. } = ev {
                    seen.insert(source.pod.clone());
                    if source.pod == want {
                        return;
                    }
                }
            }
            panic!("log stream closed before {want} logged");
        };
        tokio::time::timeout(Duration::from_secs(15), watch)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for lines from {want}"));
    }

    #[tokio::test]
    async fn selector_stream_adds_pods_that_appear_later() {
        let (addr, api) = FakeApi::start(Options {
            builtin_fixtures: false,
            log_interval: Duration::from_millis(20),
            ..Options::default()
        })
        .await
        .expect("start fake API");
        let config = kube::Config::new(format!("http://{addr}").parse().expect("uri"));
        let client = kube::Client::try_from(config).expect("client");
        // One matching pod exists before the stream starts; one non-matching pod.
        api.store().seed(pod("web-a", "web")).expect("seed web-a");
        api.store().seed(pod("db-a", "db")).expect("seed db-a");

        let opts = LogOptions {
            tail_lines: Some(2),
            ..LogOptions::default()
        };
        let mut stream = LogStreamer::spawn_selector(&client, "default", "app=web", &opts);
        let mut seen = BTreeSet::new();
        until_line_from(&mut stream.rx, &mut seen, "web-a").await;

        // A matching pod appears after the stream started: its logs must follow.
        let res = api.store().find("", "v1", "pods").expect("pods resource");
        api.store()
            .create(&res, Some("default"), pod("web-b", "web"))
            .expect("create web-b");
        until_line_from(&mut stream.rx, &mut seen, "web-b").await;

        assert!(seen.contains("web-a") && seen.contains("web-b"), "{seen:?}");
        assert!(
            !seen.contains("db-a"),
            "non-matching pod must not stream: {seen:?}"
        );
    }
}
