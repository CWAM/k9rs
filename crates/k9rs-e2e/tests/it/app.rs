//! The app controller against a real cluster (skipped unless `K9RS_E2E_KUBECONFIG` is set).

use std::time::Duration;

use k9rs::command::NsArg;
use k9rs::controller::{AppController, ControllerConfig};
use k9rs::msg::{CtlMsg, Intent, UiCmd};
use k9rs_core::{Action, Delta, Row};
use k9rs_e2e::{NS, e2e_client};
use k9rs_kube::{ClusterSession, Kubeconfigs};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

async fn next_reset(
    rx: &mut UnboundedReceiver<Action>,
    view: &k9rs_core::Gvr,
    want: impl Fn(&[Row]) -> bool,
) -> Vec<Row> {
    let fut = async {
        loop {
            match rx.recv().await.expect("action channel closed") {
                Action::TableDelta(g, Delta::Reset(rows)) if &g == view => {
                    let rows: Vec<Row> = rows.iter().map(|r| Row::clone(r)).collect();
                    if want(&rows) {
                        return rows;
                    }
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_mins(1), fut)
        .await
        .expect("timed out waiting for rows")
}

#[tokio::test]
async fn pods_view_shows_fixtures_and_drills_into_containers() {
    let Some(client) = e2e_client().await else {
        return;
    };
    let (ui_tx, mut ui_rx) = unbounded_channel();
    let (act_tx, mut act_rx) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).expect("empty kubeconfigs"));
    cfg.namespace = Some(NsArg::Named(NS.into()));
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .expect("attach");

    ctl.handle(CtlMsg::Command("pods".into())).await;
    let view = loop {
        if let UiCmd::PushTable { gvr, .. } = ui_rx.recv().await.expect("ui") {
            break gvr;
        }
    };
    let rows = next_reset(&mut act_rx, &view, |r| {
        r.iter().filter(|r| r.key.name.starts_with("web-")).count() >= 2
    })
    .await;
    assert!(rows.iter().any(|r| r.key.name == "crashloop"));

    let web = rows
        .iter()
        .find(|r| r.key.name.starts_with("web-"))
        .expect("web pod");
    ctl.handle(CtlMsg::Select {
        key: format!("{NS}/{}", web.key.name),
        intent: Intent::Drill,
    })
    .await;
    let cview = loop {
        if let UiCmd::PushTable { gvr, .. } = ui_rx.recv().await.expect("ui") {
            break gvr;
        }
    };
    let containers = next_reset(&mut act_rx, &cview, |r| !r.is_empty()).await;
    assert!(!containers.is_empty(), "no containers");
}
