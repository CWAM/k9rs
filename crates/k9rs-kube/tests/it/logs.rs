//! Log streaming tests against the fake API server.
#![allow(clippy::pedantic)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use k9rs_kube::{LogConn, LogEnd, LogEvent, LogOptions, LogStream, LogStreamer, LogTarget};
use k9rs_testkit::fake_api::{FakeServer, RecordedRequest, Reply, mock_client};
use serde_json::json;

const LOG: &str = "/api/v1/namespaces/ns/pods/web/log";
const POD: &str = "/api/v1/namespaces/ns/pods/web";

fn fast(follow: bool) -> LogOptions {
    LogOptions {
        follow,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(20),
        ..LogOptions::default()
    }
}

fn pod_json(terminated: bool) -> serde_json::Value {
    let state = if terminated {
        json!({"terminated":{"exitCode":0}})
    } else {
        json!({"running":{}})
    };
    json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"web","namespace":"ns"},
        "spec":{"containers":[{"name":"app"},{"name":"side"}],"initContainers":[{"name":"init"}]},
        "status":{"containerStatuses":[
            {"name":"app","state":state,"ready":true,"restartCount":0,"image":"i","imageID":"i"},
            {"name":"side","state":state,"ready":true,"restartCount":0,"image":"i","imageID":"i"}]}})
}

async fn collect(stream: &mut LogStream, until_ended: usize) -> Vec<LogEvent> {
    let mut out = Vec::new();
    let mut ended = 0;
    while ended < until_ended {
        let ev = tokio::time::timeout(Duration::from_secs(5), stream.rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out; saw {out:#?}"))
            .expect("closed");
        if matches!(
            ev,
            LogEvent::Status {
                state: LogConn::Ended { .. },
                ..
            }
        ) {
            ended += 1;
        }
        out.push(ev);
    }
    out
}

fn lines(events: &[LogEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            LogEvent::Line { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn ended(events: &[LogEvent]) -> Vec<LogEnd> {
    events
        .iter()
        .filter_map(|e| match e {
            LogEvent::Status {
                state: LogConn::Ended { reason },
                ..
            } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn parses_and_strips_timestamps_and_always_requests_them() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| {
        Reply::text("2026-12-21T10:00:00.123456789Z hello\n2026-12-21T10:00:01Z world\nplain\n")
    });
    let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(false));
    let ev = collect(&mut s, 1).await;
    assert_eq!(lines(&ev), ["hello", "world", "plain"]);
    let Some(LogEvent::Line { ts, source, .. }) =
        ev.iter().find(|e| matches!(e, LogEvent::Line { .. }))
    else {
        panic!("{ev:?}")
    };
    assert_eq!(ts.unwrap().to_string(), "2026-12-21T10:00:00.123456789Z");
    assert_eq!(source.pod, "web");
    assert_eq!(ended(&ev), [LogEnd::Completed]);
    let req = &server.requests()[0];
    assert_eq!(req.path, LOG);
    assert_eq!(req.query_param("timestamps"), Some("true"));
    assert_eq!(req.query_param("tailLines"), Some("100"));
    assert_eq!(req.query_param("follow"), None);

    let opts = LogOptions {
        previous: true,
        ..fast(false)
    };
    let mut t = LogTarget::pod("ns", "web");
    t.container = Some("app".into());
    let mut s = LogStreamer::spawn(&client, vec![t], &opts);
    collect(&mut s, 1).await;
    let req = &server.requests()[1];
    assert_eq!(req.query_param("previous"), Some("true"));
    assert_eq!(req.query_param("container"), Some("app"));
}

#[tokio::test]
async fn resumes_with_since_time_and_dedups_boundary() {
    let (client, handle) = mock_client();
    let reqs: Arc<Mutex<Vec<RecordedRequest>>> = Arc::default();
    let log_reqs = Arc::clone(&reqs);
    let mut n = 0;
    let server = FakeServer::spawn(handle, move |req| {
        if req.path == POD {
            return Reply::ok(pod_json(n >= 2));
        }
        log_reqs.lock().unwrap().push(req.clone());
        n += 1;
        match n {
            1 => Reply::text("2026-12-21T10:00:00Z a\n2026-12-21T10:00:01.5Z b\n"),
            // Server replays from the floored second: both old lines return.
            _ => Reply::text(
                "2026-12-21T10:00:00Z a\n2026-12-21T10:00:01.5Z b\n2026-12-21T10:00:02Z c\n",
            ),
        }
    });
    let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(true));
    let ev = collect(&mut s, 1).await;
    drop(server);
    assert_eq!(lines(&ev), ["a", "b", "c"]);
    assert!(ev.iter().any(|e| matches!(
        e,
        LogEvent::Status {
            state: LogConn::Reconnecting { attempt: 1 },
            ..
        }
    )));
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs[0].query_param("follow"), Some("true"));
    assert_eq!(reqs[0].query_param("sinceTime"), None);
    // client-go semantics: sinceTime floored to the second.
    assert_eq!(
        reqs[1].query_param("sinceTime"),
        Some("2026-12-21T10%3A00%3A01Z")
    );
    assert_eq!(reqs[1].query_param("tailLines"), None);
}

#[tokio::test]
async fn a_pod_that_is_gone_ends_the_stream() {
    for (case, log, want) in [
        ("missing from the start", None, &[][..]),
        (
            "deleted after the stream drops",
            Some("2026-12-21T10:00:00Z only\n"),
            &["only"][..],
        ),
    ] {
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, move |req| match log {
            Some(text) if req.path != POD => Reply::text(text),
            _ => Reply::not_found(),
        });
        let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(true));
        let ev = collect(&mut s, 1).await;
        assert_eq!(lines(&ev), want, "{case}");
        assert_eq!(ended(&ev), [LogEnd::PodGone], "{case}");
    }
}

#[tokio::test]
async fn retryable_errors_back_off_then_recover() {
    let (client, handle) = mock_client();
    let mut n = 0;
    let _server = FakeServer::spawn(handle, move |req| {
        if req.path == POD {
            return Reply::ok(pod_json(true));
        }
        n += 1;
        if n < 3 {
            Reply::status(400, "BadRequest", "container is waiting to start")
        } else {
            Reply::text("2026-12-21T10:00:00Z up\n")
        }
    });
    let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(true));
    let ev = collect(&mut s, 1).await;
    assert_eq!(lines(&ev), ["up"]);
    assert!(ev.iter().any(|e| matches!(
        e,
        LogEvent::Status {
            state: LogConn::Reconnecting { attempt: 2 },
            ..
        }
    )));
    assert_eq!(ended(&ev), [LogEnd::ContainerTerminated]);
}

#[tokio::test]
async fn non_follow_error_is_reported_not_retried() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::forbidden());
    let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(false));
    let ev = collect(&mut s, 1).await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, LogEvent::Error(m) if m.contains("web")))
    );
    assert!(matches!(ended(&ev)[0], LogEnd::Failed(_)));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn all_containers_merge_and_tag_sources() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        if req.path == POD {
            return Reply::ok(pod_json(false));
        }
        match req.query_param("container") {
            Some(c) => Reply::text(format!("2026-12-21T10:00:00Z from-{c}\n")),
            None => Reply::status(400, "BadRequest", "container required"),
        }
    });
    let mut t = LogTarget::pod("ns", "web");
    t.all_containers = true;
    let mut s = LogStreamer::spawn(&client, vec![t], &fast(false));
    let ev = collect(&mut s, 3).await;
    let mut tagged: Vec<(String, String)> = ev
        .iter()
        .filter_map(|e| match e {
            LogEvent::Line { source, text, .. } => Some((source.container.clone(), text.clone())),
            _ => None,
        })
        .collect();
    tagged.sort();
    assert_eq!(
        tagged,
        [
            ("app".into(), "from-app".into()),
            ("init".into(), "from-init".into()),
            ("side".into(), "from-side".into()),
        ]
    );
    drop(server);
}

#[tokio::test]
async fn dropping_the_stream_stops_requests() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        if req.path == POD {
            Reply::ok(pod_json(false))
        } else {
            Reply::text("")
        }
    });
    let s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(true));
    tokio::time::sleep(Duration::from_millis(60)).await;
    drop(s);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let n = server.requests().len();
    assert!(n > 2, "should have been reconnecting: {n}");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(server.requests().len(), n);
}

#[tokio::test]
async fn bytes_that_are_not_utf8_do_not_end_the_log() {
    for follow in [false, true] {
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, |r: &RecordedRequest| {
            if r.path == LOG {
                Reply::Bytes(b"2026-12-21T10:00:00Z caf\xe9\n2026-12-21T10:00:01Z after\n".to_vec())
            } else {
                Reply::ok(pod_json(true))
            }
        });
        let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &fast(follow));
        let ev = collect(&mut s, 1).await;
        assert_eq!(lines(&ev), ["caf\u{fffd}", "after"], "follow {follow}");
    }
}

#[tokio::test]
async fn long_lines_are_cut_and_marked() {
    let (client, handle) = mock_client();
    let long = "x".repeat(5000);
    let body = format!("2026-12-21T10:00:00Z {long}\nnext\n{long}");
    let _server = FakeServer::spawn(handle, move |_| Reply::text(body.clone()));
    let opts = LogOptions {
        max_line: 100,
        ..fast(false)
    };
    let mut s = LogStreamer::spawn(&client, vec![LogTarget::pod("ns", "web")], &opts);
    let ev = collect(&mut s, 1).await;
    let cut = format!("{} …[4900 bytes truncated]", "x".repeat(100));
    assert_eq!(lines(&ev), [cut.as_str(), "next", cut.as_str()]);
}
