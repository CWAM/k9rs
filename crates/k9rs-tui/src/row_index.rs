//! The rows of one table and their display order, kept up to date incrementally.
//!
//! [`Index`] holds every row by key, all rows in sort order, and the filtered
//! rows shown on screen. A small delta moves only the rows it names (binary
//! search, no re-sort). Sort or filter changes and bulk deltas produce a
//! [`Task`] that can run on a background thread: it only holds `Arc`s, so
//! taking the snapshot copies no row.

use std::cmp::{Ordering, Reverse};
use std::collections::HashMap;
use std::sync::Arc;

use k9rs_core::{CellValue, Delta, ObjectKey, Row, Timestamp};
use k9rs_filter::FilterSpec;

/// Deltas naming more rows than this are recomputed instead of moved one by one.
const BULK: usize = 500;

type Rows = Vec<Arc<Row>>;
/// Filter score and row.
type Shown = Vec<(u32, Arc<Row>)>;

/// What the order of the shown rows depends on.
#[derive(Clone)]
pub(crate) struct Spec {
    pub column: usize,
    pub desc: bool,
    pub filter: FilterSpec,
    /// The `STATUS` column, when rows of completed pods are hidden.
    pub hidden_status: Option<usize>,
    /// Clock used to render time cells for the filter.
    pub now: Timestamp,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            column: 0,
            desc: false,
            filter: FilterSpec::compile(""),
            hidden_status: None,
            now: Timestamp::UNIX_EPOCH,
        }
    }
}

/// Case-insensitive, then exact: the order of [`CellValue::sort_cmp`] for
/// text, without its two allocations per comparison (which dominate a sort of
/// 50k rows).
fn cmp_text(a: &str, b: &str) -> Ordering {
    let folded = if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.chars()
            .flat_map(char::to_lowercase)
            .cmp(b.chars().flat_map(char::to_lowercase))
    };
    folded.then_with(|| a.cmp(b))
}

/// The order of [`Row::sort_cmp`]: typed value, missing last, then
/// `(namespace, name)` ascending.
fn cmp_rows(a: &Row, b: &Row, column: usize, desc: bool) -> Ordering {
    let missing = CellValue::Missing;
    let (x, y) = (
        a.cells.get(column).unwrap_or(&missing),
        b.cells.get(column).unwrap_or(&missing),
    );
    let value = |x: &CellValue, y: &CellValue| match (x, y) {
        (CellValue::Text(x), CellValue::Text(y)) => cmp_text(x, y),
        _ => x.sort_cmp(y),
    };
    let by_value = match (x, y) {
        (CellValue::Missing, CellValue::Missing) => Ordering::Equal,
        (CellValue::Missing, _) => Ordering::Greater,
        (_, CellValue::Missing) => Ordering::Less,
        _ if desc => value(y, x),
        _ => value(x, y),
    };
    by_value
        .then_with(|| a.key.namespace.cmp(&b.key.namespace))
        .then_with(|| a.key.name.cmp(&b.key.name))
}

/// Write the displayed text of `row` (cells joined with single spaces), which
/// is what filters match, into `out`.
fn row_text(out: &mut String, row: &Row, now: Timestamp) {
    out.clear();
    for c in &row.cells {
        if !out.is_empty() {
            out.push(' ');
        }
        match c {
            CellValue::Text(s) => out.push_str(s),
            other => out.push_str(&other.display(now)),
        }
    }
}

/// Did the pod of this row finish successfully? `status` is the STATUS column.
fn is_completed(row: &Row, status: usize, now: Timestamp) -> bool {
    match row.cells.get(status) {
        Some(CellValue::Text(s)) => s == "Completed" || s == "Succeeded",
        Some(c) => matches!(c.display(now).as_str(), "Completed" | "Succeeded"),
        None => false,
    }
}

impl Spec {
    /// The filter score of `row`, `None` if it is filtered out.
    fn score(&self, buf: &mut String, row: &Row) -> Option<u32> {
        if self
            .hidden_status
            .is_some_and(|col| is_completed(row, col, self.now))
        {
            return None;
        }
        if self.filter.is_empty() {
            return Some(0);
        }
        row_text(buf, row, self.now);
        self.filter.matches_row(buf, &row.labels).map(|m| m.score)
    }

    fn cmp(&self, a: &Row, b: &Row) -> Ordering {
        cmp_rows(a, b, self.column, self.desc)
    }

    /// Order of the shown rows: best fuzzy score first, then the sort order.
    fn cmp_shown(&self, score: u32, row: &Row, other: &(u32, Arc<Row>)) -> Ordering {
        let by_score = if self.filter.ranks_by_score() {
            Reverse(other.0).cmp(&Reverse(score))
        } else {
            Ordering::Equal
        };
        by_score.then_with(|| self.cmp(&other.1, row))
    }
}

/// A full recomputation, runnable on any thread.
pub(crate) struct Task {
    rows: Rows,
    sorted: bool,
    spec: Spec,
}

/// The result of a [`Task`].
pub(crate) struct Computed {
    sorted: Rows,
    shown: Shown,
    spec: Spec,
}

impl Task {
    pub fn run(self) -> Computed {
        let Self {
            mut rows,
            sorted,
            spec,
        } = self;
        if !sorted {
            rows.sort_unstable_by(|a, b| spec.cmp(a, b));
        }
        let mut buf = String::new();
        let mut shown: Shown = rows
            .iter()
            .filter_map(|r| spec.score(&mut buf, r).map(|s| (s, Arc::clone(r))))
            .collect();
        if spec.filter.ranks_by_score() {
            // Stable: the sort order breaks ties.
            shown.sort_by_key(|h| Reverse(h.0));
        }
        Computed {
            sorted: rows,
            shown,
            spec,
        }
    }
}

/// What [`Index::apply`] did with a delta.
pub(crate) enum Applied {
    /// The shown rows are up to date.
    InPlace,
    /// The caller must compute a new [`Task`].
    Rebuild,
    /// A task is already running; [`Index::install`] will ask for another.
    Deferred,
}

#[derive(Default)]
pub(crate) struct Index {
    rows: HashMap<ObjectKey, Arc<Row>>,
    sorted: Rows,
    shown: Shown,
    /// What `sorted` and `shown` were computed with.
    spec: Spec,
    /// `sorted` no longer mirrors `rows` (a bulk change is being computed).
    behind: bool,
    /// Bulk changes arrived after the running task took its snapshot.
    outdated: bool,
    /// While a task runs: rows changed since its snapshot, as they were in it.
    touched: HashMap<ObjectKey, Option<Arc<Row>>>,
}

impl Index {
    /// Number of shown (filtered) rows.
    pub fn len(&self) -> usize {
        self.shown.len()
    }

    /// Number of rows before filtering.
    pub fn total(&self) -> usize {
        self.rows.len()
    }

    pub fn contains(&self, key: &ObjectKey) -> bool {
        self.rows.contains_key(key)
    }

    /// The shown row at `i`.
    pub fn row(&self, i: usize) -> Option<&Row> {
        self.shown.get(i).map(|(_, r)| &**r)
    }

    /// The shown rows in order.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.shown.iter().map(|(_, r)| &**r)
    }

    /// Where the row with `key` is shown.
    pub fn position(&self, key: &ObjectKey) -> Option<usize> {
        if !self.behind
            && let Some(row) = self.rows.get(key)
        {
            let score = self.spec.score(&mut String::new(), row)?;
            if let Ok(i) = self
                .shown
                .binary_search_by(|e| self.spec.cmp_shown(score, row, e))
            {
                return Some(i);
            }
        }
        self.shown.iter().position(|(_, r)| r.key == *key)
    }

    /// Snapshot for a full recomputation with `spec`. `background` says the
    /// task runs while further deltas arrive.
    pub fn task(&mut self, spec: Spec, background: bool) -> Task {
        let sorted = !self.behind && (spec.column, spec.desc) == (self.spec.column, self.spec.desc);
        let rows = if sorted {
            self.sorted.clone()
        } else {
            self.rows.values().cloned().collect()
        };
        self.touched.clear();
        self.outdated = false;
        if !background {
            self.behind = false;
        }
        Task { rows, sorted, spec }
    }

    /// Take over a task's result and replay what changed meanwhile. Returns
    /// `true` if bulk changes made it outdated and another task is needed.
    pub fn install(&mut self, computed: Computed) -> bool {
        self.sorted = computed.sorted;
        self.shown = computed.shown;
        self.spec = computed.spec;
        let touched = std::mem::take(&mut self.touched);
        self.behind = std::mem::take(&mut self.outdated);
        if !self.behind {
            for (key, old) in touched {
                let new = self.rows.get(&key).cloned();
                self.reposition(old.as_ref(), new.as_ref());
            }
        }
        self.behind
    }

    /// Apply a delta; `busy` says a task is running.
    pub fn apply(&mut self, delta: &Delta, busy: bool) -> Applied {
        let bulk = match delta {
            Delta::Reset(rows) => {
                self.rows.clear();
                self.rows.reserve(rows.len());
                for r in rows {
                    self.rows.insert(r.key.clone(), Arc::new(r.clone()));
                }
                true
            }
            Delta::Upsert(rows) => rows.len() > BULK || rows.len() * 4 > self.rows.len(),
            Delta::Delete(keys) => keys.len() > BULK || keys.len() * 4 > self.rows.len(),
        };
        match delta {
            Delta::Reset(_) => {}
            Delta::Upsert(rows) => {
                for r in rows {
                    let new = Arc::new(r.clone());
                    let old = self.rows.insert(r.key.clone(), Arc::clone(&new));
                    if !bulk {
                        self.changed(&r.key, old.as_ref(), Some(&new), busy);
                    }
                }
            }
            Delta::Delete(keys) => {
                for k in keys {
                    let old = self.rows.remove(k);
                    if !bulk && old.is_some() {
                        self.changed(k, old.as_ref(), None, busy);
                    }
                }
            }
        }
        if !bulk {
            return Applied::InPlace;
        }
        self.behind = true;
        if busy {
            self.outdated = true;
            Applied::Deferred
        } else {
            Applied::Rebuild
        }
    }

    fn changed(
        &mut self,
        key: &ObjectKey,
        old: Option<&Arc<Row>>,
        new: Option<&Arc<Row>>,
        busy: bool,
    ) {
        if busy {
            self.touched
                .entry(key.clone())
                .or_insert_with(|| old.cloned());
        }
        if !self.behind {
            self.reposition(old, new);
        }
    }

    /// Move one row from where `old` is to where `new` belongs.
    fn reposition(&mut self, old: Option<&Arc<Row>>, new: Option<&Arc<Row>>) {
        let spec = &self.spec;
        let mut buf = String::new();

        let from = old.and_then(|o| self.sorted.binary_search_by(|e| spec.cmp(e, o)).ok());
        let to = |v: &Rows, n: &Row| v.binary_search_by(|e| spec.cmp(e, n)).unwrap_or_else(|i| i);
        match (from, new) {
            (Some(i), Some(n)) if spec.cmp(&self.sorted[i], n) == Ordering::Equal => {
                self.sorted[i] = Arc::clone(n);
            }
            (from, new) => {
                if let Some(i) = from {
                    self.sorted.remove(i);
                }
                if let Some(n) = new {
                    let i = to(&self.sorted, n);
                    self.sorted.insert(i, Arc::clone(n));
                }
            }
        }

        let from = old.and_then(|o| {
            let score = spec.score(&mut buf, o)?;
            self.shown
                .binary_search_by(|e| spec.cmp_shown(score, o, e))
                .ok()
        });
        let new = new.and_then(|n| spec.score(&mut buf, n).map(|s| (s, n)));
        match (from, new) {
            (Some(i), Some((s, n))) if spec.cmp_shown(s, n, &self.shown[i]) == Ordering::Equal => {
                self.shown[i] = (s, Arc::clone(n));
            }
            (from, new) => {
                if let Some(i) = from {
                    self.shown.remove(i);
                }
                if let Some((s, n)) = new {
                    let i = self
                        .shown
                        .binary_search_by(|e| spec.cmp_shown(s, n, e))
                        .unwrap_or_else(|i| i);
                    self.shown.insert(i, (s, Arc::clone(n)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{Gvr, Health, sort_rows};

    fn row(name: &str, value: CellValue) -> Row {
        Row {
            key: ObjectKey::new(Gvr::pods(), Some("ns".into()), name),
            cells: vec![CellValue::Text(name.into()), value],
            health: Health::Ok,
            labels: std::collections::BTreeMap::default(),
        }
    }

    /// Deterministic pseudo random numbers.
    fn next(seed: &mut u64) -> usize {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        usize::try_from(*seed >> 33).unwrap_or(0)
    }

    fn random_row(seed: &mut u64) -> Row {
        let name = format!(
            "{}{}",
            ["a", "B", "ä", "b"][next(seed) % 4],
            next(seed) % 60
        );
        let value = match next(seed) % 4 {
            0 => CellValue::Missing,
            1 => CellValue::Text(["Run", "run", "Err", "ÄB"][next(seed) % 4].into()),
            _ => CellValue::Int(i64::try_from(next(seed) % 5).unwrap_or(0)),
        };
        row(&name, value)
    }

    #[test]
    fn hidden_completed_rows_stay_hidden_across_updates() {
        let s = Spec {
            hidden_status: Some(1),
            ..spec(0, false, "")
        };
        let mut index = Index::default();
        let status = |n: &str, v: &str| row(n, CellValue::Text(v.into()));
        // Enough hidden rows that one upsert is applied in place, not as a bulk.
        let mut rows: Vec<Row> = ["b", "c", "d", "e"]
            .iter()
            .map(|n| status(n, "Completed"))
            .collect();
        rows.push(status("a", "Running"));
        index.apply(&Delta::Reset(rows), false);
        let task = index.task(s, false);
        index.install(task.run());
        assert_eq!(names(&index), ["a"]);
        for (value, shown) in [("Completed", 0), ("Running", 1)] {
            index.apply(&Delta::Upsert(vec![status("a", value)]), false);
            assert_eq!(index.len(), shown, "{value}");
        }
    }

    fn names(index: &Index) -> Vec<String> {
        index.rows().map(|r| r.key.name.clone()).collect()
    }

    fn spec(column: usize, desc: bool, filter: &str) -> Spec {
        Spec {
            column,
            desc,
            filter: FilterSpec::compile(filter),
            hidden_status: None,
            now: Timestamp::UNIX_EPOCH,
        }
    }

    /// What a from-scratch computation shows.
    fn expected(index: &Index, s: &Spec) -> Vec<String> {
        let mut rows: Vec<Row> = index.rows.values().map(|r| (**r).clone()).collect();
        sort_rows(&mut rows, s.column, s.desc);
        let mut buf = String::new();
        let mut hits: Vec<(u32, String)> = rows
            .iter()
            .filter_map(|r| s.score(&mut buf, r).map(|n| (n, r.key.name.clone())))
            .collect();
        if s.filter.ranks_by_score() {
            hits.sort_by_key(|h| Reverse(h.0));
        }
        hits.into_iter().map(|h| h.1).collect()
    }

    /// Incremental updates, also while a task is running, must end up exactly
    /// where sorting and filtering everything from scratch does.
    #[test]
    fn incremental_updates_match_a_full_recomputation() {
        let mut seed = 7;
        for (column, desc, filter) in [(0, false, ""), (1, true, "a|run"), (1, false, "~a1")] {
            let s = spec(column, desc, filter);
            let mut index = Index::default();
            let initial: Vec<Row> = (0..80).map(|_| random_row(&mut seed)).collect();
            index.apply(&Delta::Reset(initial), false);
            let task = index.task(s.clone(), false);
            index.install(task.run());

            let mut running: Option<Task> = None;
            for step in 0..600 {
                if step % 37 == 0 {
                    running = Some(index.task(s.clone(), true));
                }
                let row = random_row(&mut seed);
                let delta = if next(&mut seed).is_multiple_of(3) {
                    Delta::Delete(vec![row.key])
                } else {
                    Delta::Upsert(vec![row])
                };
                let applied = index.apply(&delta, running.is_some());
                assert!(matches!(applied, Applied::InPlace));
                if step % 37 == 9
                    && let Some(task) = running.take()
                {
                    assert!(!index.install(task.run()));
                }
                assert_eq!(names(&index), expected(&index, &s), "step {step} {filter}");
            }
        }
    }

    #[test]
    fn bulk_changes_during_a_task_ask_for_another_one() {
        let s = spec(0, false, "");
        let mut index = Index::default();
        index.apply(&Delta::Reset(vec![row("b", CellValue::Int(1))]), false);
        let task = index.task(s.clone(), true);
        let more = Delta::Upsert(vec![
            row("a", CellValue::Int(1)),
            row("c", CellValue::Int(1)),
        ]);
        assert!(matches!(index.apply(&more, true), Applied::Deferred));
        assert!(index.install(task.run()), "outdated");
        let task = index.task(s, false);
        assert!(!index.install(task.run()));
        assert_eq!(names(&index), ["a", "b", "c"]);
        assert_eq!(index.position(&row("c", CellValue::Missing).key), Some(2));
    }
}
