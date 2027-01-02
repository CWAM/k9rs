//! Reusable widgets.

pub mod table;

use k9rs_core::KeyCode;

pub use table::{
    CellHighlight, ResourceTable, RowRef, RowSource, SortDir, SortIndicator, TableState,
    UsageLevels,
};

/// How far a list key moves a cursor: `j`/`k`, arrows, pages of `page` rows,
/// `g`/`G` and `home`/`end` (as [`isize::MIN`] and [`isize::MAX`]). `None`
/// for other keys.
pub(crate) fn cursor_step(code: KeyCode, page: usize) -> Option<isize> {
    let page = isize::try_from(page).unwrap_or(1);
    Some(match code {
        KeyCode::Char('j') | KeyCode::Down => 1,
        KeyCode::Char('k') | KeyCode::Up => -1,
        KeyCode::PageDown => page,
        KeyCode::PageUp => -page,
        KeyCode::Char('g') | KeyCode::Home => isize::MIN,
        KeyCode::Char('G') | KeyCode::End => isize::MAX,
        _ => return None,
    })
}
