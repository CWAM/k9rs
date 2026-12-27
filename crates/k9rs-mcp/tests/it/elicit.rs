//! Writes approved by the user: an `rmcp` client that answers (or cannot
//! answer) elicitation, against the fake API server. Both ways of asking are
//! covered: a request from the server (up to protocol 2025-11-25) and
//! `input_required` (from 2026-07-28).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use k9rs_fakeapi::{FakeApi, Options};
use k9rs_kube::Kubeconfigs;
use k9rs_mcp::{McpServer, ServerOptions};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, ElicitRequestParams,
    ElicitResult, ElicitationAction, ElicitationCapability, ProtocolVersion,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, RequestContext, RoleClient, RunningService,
};
use rmcp::{ClientHandler, ErrorData, ServiceExt};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Answer {
    Accept,
    Decline,
    Cancel,
    Fail,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Lifecycle {
    Initialize,
    Discover,
}

const BOTH: [Lifecycle; 2] = [Lifecycle::Initialize, Lifecycle::Discover];

#[derive(Clone)]
struct User {
    /// `None`: the client does not declare elicitation.
    answer: Option<Answer>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for User {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        let mut capabilities = ClientCapabilities::default();
        capabilities.elicitation = self.answer.map(|_| ElicitationCapability::default());
        info.capabilities = capabilities;
        info
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::FormElicitationParams { message, .. } = request else {
            panic!("not a form: {request:?}");
        };
        self.asked.lock().unwrap().push(message);
        match self.answer.unwrap() {
            Answer::Accept => {
                Ok(ElicitResult::new(ElicitationAction::Accept).with_content(json!({})))
            }
            Answer::Decline => Ok(ElicitResult::new(ElicitationAction::Decline)),
            Answer::Cancel => Ok(ElicitResult::new(ElicitationAction::Cancel)),
            Answer::Fail => Err(ErrorData::internal_error("no window", None)),
            Answer::Never => std::future::pending().await,
        }
    }
}

struct Fixture {
    api: FakeApi,
    client: RunningService<RoleClient, User>,
    asked: Arc<Mutex<Vec<String>>>,
    audit: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn replicas(&self) -> Value {
        self.api
            .store()
            .list("apps", "deployments", Some("default"))
            .1
            .iter()
            .find(|o| o["metadata"]["name"] == "web")
            .unwrap()["spec"]["replicas"]
            .clone()
    }

    async fn call(&self, params: CallToolRequestParams) -> Result<String, String> {
        let result = tokio::time::timeout(Duration::from_secs(30), self.client.call_tool(params))
            .await
            .expect("an answer in time")
            .unwrap();
        let text = result.content[0].as_text().unwrap().text.clone();
        if result.is_error == Some(true) {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

fn scale(extra: &Value) -> CallToolRequestParams {
    let mut args = json!({"kind": "deploy", "name": "web", "namespace": "default", "replicas": 5});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    CallToolRequestParams::new("scale").with_arguments(args.as_object().unwrap().clone())
}

async fn start(lifecycle: Lifecycle, answer: Option<Answer>, opts: ServerOptions) -> Fixture {
    let (_, api) = FakeApi::start(Options::default()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kubeconfig");
    api.write_kubeconfig(&path).unwrap();
    let kubeconfigs = Kubeconfigs::load(&[path]).unwrap();
    let audit = Arc::new(Mutex::new(Vec::new()));
    let sink = audit.clone();
    let opts = ServerOptions {
        allow_write: true,
        audit: Arc::new(move |line| sink.lock().unwrap().push(line.to_owned())),
        ..opts
    };
    let server = McpServer::new(kubeconfigs, opts).unwrap();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let running = server.serve(theirs).await.unwrap();
        let _ = running.waiting().await;
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let user = User {
        answer,
        asked: asked.clone(),
    };
    let client = match lifecycle {
        Lifecycle::Initialize => user.serve(ours).await.unwrap(),
        Lifecycle::Discover => user
            .serve_with_lifecycle(
                ours,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .unwrap(),
    };
    Fixture {
        api,
        client,
        asked,
        audit,
    }
}

#[tokio::test]
async fn accepting_makes_the_change_without_confirm() {
    for lifecycle in BOTH {
        let f = start(lifecycle, Some(Answer::Accept), ServerOptions::default()).await;
        f.call(scale(&json!({}))).await.unwrap();
        assert_eq!(f.replicas(), 5, "{lifecycle:?}");
        let asked = f.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "{lifecycle:?}");
        for want in [
            "Action: scale",
            "Context: k9rs-fake",
            "apps/v1/deployments",
            "default/web",
            "Replicas: 5",
        ] {
            assert!(asked[0].contains(want), "{want}: {}", asked[0]);
        }
        assert!(f.audit.lock().unwrap().join("\n").contains("succeeded"));
    }
}

#[tokio::test]
async fn anything_but_accept_changes_nothing() {
    for lifecycle in BOTH {
        for answer in [Answer::Decline, Answer::Cancel] {
            let f = start(lifecycle, Some(answer), ServerOptions::default()).await;
            let before = f.replicas();
            // The model's own `confirm` does not stand in for the user.
            let e = f.call(scale(&json!({"confirm": true}))).await.unwrap_err();
            assert!(e.contains("declined by the user; nothing changed"), "{e}");
            assert_eq!(f.replicas(), before);
            let audit = f.audit.lock().unwrap().join("\n");
            assert!(audit.starts_with("refused context=k9rs-fake"), "{audit}");
            assert!(!audit.contains("requested"), "{audit}");
        }
    }
}

#[tokio::test]
async fn an_error_or_no_answer_changes_nothing() {
    for answer in [Answer::Fail, Answer::Never] {
        let opts = ServerOptions {
            elicitation_timeout: Duration::from_millis(200),
            ..ServerOptions::default()
        };
        let f = start(Lifecycle::Initialize, Some(answer), opts).await;
        let before = f.replicas();
        let e = f.call(scale(&json!({"confirm": true}))).await.unwrap_err();
        assert!(e.contains("could not be asked"), "{e}");
        assert!(e.contains("nothing changed"), "{e}");
        assert_eq!(f.replicas(), before);
    }
}

#[tokio::test]
async fn an_answer_is_only_good_for_the_change_it_was_given_for() {
    let f = start(
        Lifecycle::Discover,
        Some(Answer::Accept),
        ServerOptions::default(),
    )
    .await;
    let before = f.replicas();
    let first = f.client.call_tool_once(scale(&json!({}))).await.unwrap();
    let CallToolResponse::InputRequired(required) = first else {
        panic!("{first:?}");
    };
    let answers = [("approve".to_owned(), json!({"action": "accept"}))];
    let other = scale(&json!({"replicas": 0}))
        .with_input_responses(answers.into())
        .with_request_state(required.request_state.unwrap());
    let e = f.call(other).await.unwrap_err();
    assert!(e.contains("different change"), "{e}");
    assert_eq!(f.replicas(), before);
}

#[tokio::test]
async fn without_elicitation_confirm_is_the_fallback() {
    for lifecycle in BOTH {
        let f = start(lifecycle, None, ServerOptions::default()).await;
        let e = f.call(scale(&json!({}))).await.unwrap_err();
        assert!(e.contains("confirm=true"), "{e}");
        f.call(scale(&json!({"confirm": true}))).await.unwrap();
        assert_eq!(f.replicas(), 5);
        assert!(f.asked.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn require_elicitation_refuses_clients_that_cannot_ask() {
    let opts = || ServerOptions {
        require_elicitation: true,
        ..ServerOptions::default()
    };
    for lifecycle in BOTH {
        let f = start(lifecycle, None, opts()).await;
        let before = f.replicas();
        let e = f.call(scale(&json!({"confirm": true}))).await.unwrap_err();
        assert!(e.contains("--require-elicitation"), "{e}");
        assert_eq!(f.replicas(), before);
        assert!(f.audit.lock().unwrap().is_empty());

        let f = start(lifecycle, Some(Answer::Accept), opts()).await;
        f.call(scale(&json!({}))).await.unwrap();
        assert_eq!(f.replicas(), 5);
    }
}
