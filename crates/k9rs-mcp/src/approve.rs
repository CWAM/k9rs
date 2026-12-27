//! Asking the user, through MCP elicitation, to approve a write.
//!
//! Up to protocol 2025-11-25 the server sends an `elicitation/create` request
//! while the tool call is open. Later revisions forbid such requests: the call
//! is answered with `input_required`, and the client repeats it with the
//! user's answer. Either way anything but an accept refuses the write.

use std::collections::BTreeMap;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationSchema, InputRequest, InputRequiredResult, ProtocolVersion,
};
use rmcp::service::{RequestContext, RoleServer};

use crate::error::ToolError;

/// Key of the one input request.
const KEY: &str = "approve";

/// How this request's client can be asked.
#[derive(Clone, Copy)]
pub(crate) enum Asker {
    /// A request from the server to the client.
    Request,
    /// An `input_required` result and a repeated call.
    Rounds,
}

pub(crate) enum Approval {
    Granted,
    /// Not answered yet: send this to the client.
    Ask(InputRequiredResult),
}

impl Asker {
    /// `None` if the client did not declare form elicitation: at `initialize`,
    /// or with this request on protocols without that handshake.
    pub(crate) fn of(context: &RequestContext<RoleServer>) -> Option<Self> {
        if !context.client_capabilities()?.elicitation?.supports_form() {
            return None;
        }
        let rounds = context
            .protocol_version()
            .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
        Some(if rounds { Self::Rounds } else { Self::Request })
    }

    pub(crate) async fn approve(
        self,
        prompt: &str,
        change: &str,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        timeout: Duration,
    ) -> Result<Approval, ToolError> {
        // Accepting is the answer; there is nothing to fill in.
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: prompt.to_owned(),
            requested_schema: ElicitationSchema::new(BTreeMap::new()),
        };
        let answer = match self {
            Self::Request => {
                let asked = context
                    .peer
                    .create_elicitation_with_timeout(params, Some(timeout));
                tokio::select! {
                    biased;
                    () = context.ct.cancelled() => return Err(refused("the call was cancelled")),
                    answer = asked => answer.map_err(|e| {
                        refused(&format!("the user could not be asked: {e}"))
                    })?,
                }
            }
            Self::Rounds => {
                if request.input_responses.is_none() && request.request_state.is_none() {
                    let ask = InputRequest::Elicitation(ElicitRequest::new(params));
                    // The state names the change, so that an answer cannot
                    // be spent on a different one.
                    return Ok(Approval::Ask(InputRequiredResult::new(
                        Some(BTreeMap::from([(KEY.to_owned(), ask)])),
                        Some(change.to_owned()),
                    )));
                }
                if request.request_state.as_deref() != Some(change) {
                    return Err(refused("the answer was given for a different change"));
                }
                request
                    .input_responses
                    .as_ref()
                    .and_then(|r| r.get(KEY))
                    .and_then(|v| serde_json::from_value::<ElicitResult>(v.clone()).ok())
                    .ok_or_else(|| refused("the client sent no answer"))?
            }
        };
        match answer.action {
            ElicitationAction::Accept => Ok(Approval::Granted),
            // Decline, cancel, and whatever a later revision adds.
            _ => Err(refused("declined by the user")),
        }
    }
}

fn refused(why: &str) -> ToolError {
    ToolError::Forbidden(format!("{why}; nothing changed"))
}
