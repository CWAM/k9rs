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

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use futures::{AsyncBufReadExt, StreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, LogParams};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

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
        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
        let tasks = targets
            .into_iter()
            .map(|t| {
                let (client, tx, opts) = (client.clone(), tx.clone(), opts.clone());
                tokio::spawn(run_target(client, t, opts, tx))
            })
            .collect();
        LogStream { rx, tasks }
    }
}

async fn run_target(
    client: kube::Client,
    target: LogTarget,
    opts: LogOptions,
    tx: mpsc::Sender<LogEvent>,
) {
    let pods: Api<Pod> = Api::namespaced(client, &target.namespace);
    let containers: Vec<Option<String>> = if target.all_containers {
        match pods.get(&target.pod).await {
            Ok(pod) => all_container_names(&pod).into_iter().map(Some).collect(),
            Err(e) => {
                let source = LogSource {
                    pod: target.pod.clone(),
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
            source: LogSource {
                pod: target.pod.clone(),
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
            match self.pods.log_stream(&self.source.pod, &params).await {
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
                    let mut lines = reader.lines();
                    let mut progressed = false;
                    while let Some(item) = lines.next().await {
                        let Ok(raw) = item else { break };
                        let (ts, text) = parse_line(&raw);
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
        let mut p = LogParams {
            container: self.container.clone(),
            follow: self.opts.follow && !final_pass,
            previous: self.opts.previous,
            limit_bytes: self.opts.limit_bytes,
            timestamps: true,
            ..LogParams::default()
        };
        match last {
            Some(ts) if !first => p.since_time = to_api_ts(ts),
            _ => {
                p.tail_lines = self.opts.tail_lines;
                p.since_seconds = self.opts.since_seconds;
                if p.since_seconds.is_none() {
                    p.since_time = self.opts.since_time.and_then(to_api_ts);
                }
            }
        }
        p
    }

    async fn pod_state(&self) -> PodState {
        if self.opts.previous {
            // A previous instance's log is finite; a drop is just a drop.
            return PodState::Terminated;
        }
        match self.pods.get(&self.source.pod).await {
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
