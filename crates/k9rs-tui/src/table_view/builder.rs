//! Options set while a view is built.

use std::sync::Arc;

use k9rs_config::state::ColumnLayout;
use k9rs_core::Timestamp;
use k9rs_filter::FilterSpec;

use crate::jobs::{Executor, LatestWins};
use crate::theme::Theme;
use crate::widgets::{SortDir, UsageLevels};

#[cfg(doc)]
use super::{ASYNC_THRESHOLD, INTERACTIVE_THRESHOLD};
use super::{SortProbe, TableView};

impl TableView {
    /// Set the title shown in the breadcrumbs and frame (default: the resource
    /// name), e.g. `pods(kube-system)`.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Colour usage percentages at these levels (`k9s.thresholds`).
    #[must_use]
    pub fn with_levels(mut self, levels: UsageLevels) -> Self {
        self.levels = levels;
        self
    }

    /// Open with completed pods hidden (`shift-h`).
    #[must_use]
    pub fn with_hide_completed(mut self, hide: bool) -> Self {
        self.hide_completed = hide;
        self
    }

    /// Call `f` when the user hides or shows completed pods.
    #[must_use]
    pub fn on_hide_completed(mut self, f: impl Fn(bool) + Send + 'static) -> Self {
        self.on_hide_completed = Some(Box::new(f));
        self
    }

    /// Show these columns, in this order.
    #[must_use]
    pub fn with_column_layout(mut self, layout: Option<ColumnLayout>) -> Self {
        self.layout = layout;
        self
    }

    /// Keep `probe` up to date with the sort column and direction.
    #[must_use]
    pub fn with_sort_probe(mut self, probe: SortProbe) -> Self {
        self.sort_probe = Some(probe);
        self
    }

    /// Sort by the column named `column` once the columns are known;
    /// `newest_first` puts the latest timestamps (youngest ages) on top.
    #[must_use]
    pub fn with_sort(mut self, column: impl Into<String>, newest_first: bool) -> Self {
        let dir = if newest_first {
            SortDir::Desc
        } else {
            SortDir::Asc
        };
        self.initial_sort = Some((column.into(), dir));
        self
    }

    /// Open with this filter already set (an unparsable one is ignored).
    /// `is_default` marks it in the title as coming from the configuration.
    #[must_use]
    pub fn with_filter(mut self, text: &str, is_default: bool) -> Self {
        if let Ok(spec) = FilterSpec::parse(text) {
            self.filter = spec;
            text.clone_into(&mut self.filter_text);
            self.default_filter = is_default.then(|| text.to_owned());
        }
        self
    }

    /// Put the cursor on this object as soon as its row arrives (unless the
    /// user moves first).
    #[must_use]
    pub fn with_selection(mut self, namespace: Option<String>, name: String) -> Self {
        self.pending_selection = Some((namespace, name));
        self
    }

    /// Replace the theme.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Replace the clock read on every `Tick` (tests, replays).
    pub fn with_clock(mut self, clock: fn() -> Timestamp) -> Self {
        self.clock = clock;
        self
    }

    /// Run large filter/sort jobs on `executor` (default: tokio's blocking pool).
    pub fn with_executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = executor;
        self.rebuild_jobs();
        self
    }

    /// Row count above which every filter and sort leaves the render path
    /// (defaults: [`ASYNC_THRESHOLD`], [`INTERACTIVE_THRESHOLD`]).
    pub fn with_async_threshold(mut self, rows: usize) -> Self {
        self.async_threshold = rows;
        self.interactive_threshold = rows;
        self
    }

    /// Called from the worker thread when a background result is ready; typically
    /// sends `Action::Render`. Without it the result is picked up on the next
    /// `Tick` or draw.
    pub fn with_wake(mut self, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.wake = Some(wake);
        self.rebuild_jobs();
        self
    }

    fn rebuild_jobs(&mut self) {
        let mut jobs = LatestWins::new(Arc::clone(&self.executor));
        if let Some(w) = &self.wake {
            jobs = jobs.with_wake(Arc::clone(w));
        }
        self.jobs = jobs;
    }

    /// Override the clock used to render ages (tests).
    pub fn with_now(mut self, now: Timestamp) -> Self {
        self.now = now;
        self
    }

    /// Honour mouse clicks and wheel (the app also has to enable capture).
    pub fn with_mouse(mut self, on: bool) -> Self {
        self.mouse_enabled = on;
        self
    }
}
