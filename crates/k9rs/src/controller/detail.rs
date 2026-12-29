//! YAML, describe and other text views.

use k9rs_core::json::fill_type_meta;
use k9rs_core::{Gvr, Related, Timestamp};
use k9rs_resources::{describe, redact, strip_managed_fields};
use serde_json::Value;

use super::{AppController, Detail, ViewKind, ViewState, extras};
use crate::msg::{Intent, UiCmd};
use crate::secret;

impl AppController {
    pub(super) fn push_detail(
        &mut self,
        title: String,
        gvr: Gvr,
        obj: &Value,
        intent: Intent,
        decoded: bool,
        related: Related,
    ) {
        let detail = Detail {
            obj: obj.clone(),
            intent,
            related,
        };
        let text = self.detail_text(&gvr, &detail, decoded);
        let view = ViewState {
            detail: Some(detail),
            decoded,
            ..extras::blank(ViewKind::Detail, gvr)
        };
        self.push_view(view, UiCmd::PushDetail { title, text });
    }

    /// A text view of `text` that shows no object.
    pub(super) fn push_text(&mut self, title: &str, text: String) {
        let gvr = Gvr::new("k9rs.local", "v1", title);
        let view = extras::blank(ViewKind::Detail, gvr);
        let title = title.to_owned();
        self.push_view(view, UiCmd::PushDetail { title, text });
    }

    /// Re-render the top detail view (after `m` or `x`).
    pub(super) fn refresh_detail(&self) {
        let Some(top) = self.views.last() else { return };
        if let Some(detail) = &top.detail {
            let text = self.detail_text(&top.gvr, detail, top.decoded);
            let view = Some(top.id);
            self.ui(UiCmd::SetDetailText { view, text });
        }
    }

    fn detail_text(&self, gvr: &Gvr, detail: &Detail, decoded: bool) -> String {
        let Detail {
            obj,
            intent,
            related,
        } = detail;
        let mut obj = if decoded {
            secret::decode(obj)
        } else {
            obj.clone()
        };
        // Watched and listed objects carry no `kind`; discovery knows it.
        let kind = self
            .live
            .as_ref()
            .and_then(|l| l.discovery.get(gvr))
            .map(|i| i.kind.clone());
        if let Some(kind) = kind {
            fill_type_meta(&mut obj, "", &kind);
        }
        if *intent == Intent::Describe {
            fill_type_meta(&mut obj, &gvr.api_version(), "");
            return describe::describe(gvr, &obj, related, Timestamp::now());
        }
        if !self.show_managed {
            strip_managed_fields(&mut obj);
        }
        // It repeats the values, so it is shown only with them.
        let hidden = !decoded && redact::drop_secret_last_applied(&mut obj, gvr);
        let mut text = serde_saphyr::to_string(&obj).unwrap_or_else(|e| format!("# {e}"));
        if hidden {
            text.insert_str(0, "# last-applied-configuration hidden; x shows it\n");
        }
        if decoded {
            text.insert_str(0, "# values decoded; x toggles back\n");
        }
        text
    }
}
