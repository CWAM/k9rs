//! The [`Component`] trait.

use k9rs_core::Action;
use ratatui::Frame;
use ratatui::layout::Rect;

/// A piece of UI with its own state.
pub trait Component {
    /// React to an action. Return follow-up actions (they are queued, not run
    /// recursively). The app redraws after any action other than `Tick`; return
    /// `Action::Render` from `Tick` handling to request a redraw.
    fn handle_action(&mut self, action: &Action) -> Vec<Action>;

    /// Draw into `area` of `frame`.
    fn draw(&mut self, frame: &mut Frame, area: Rect);
}
