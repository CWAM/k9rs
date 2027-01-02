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

use k9rs_core::{CellValue, Delta, Health, ObjectKey, Row, Timestamp};
use k9rs_filter::FilterSpec;

/// Deltas naming more rows than this are recomputed instead of moved one by one.
const BULK: usize = 500;
/// Smallest table filtered on several threads.
const PARALLEL_MIN: usize = 8_000;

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
    /// Keep only rows that are not healthy (k9s `ctrl-z`).
    pub faults_only: bool,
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
            faults_only: false,
            now: Timestamp::UNIX_EPOCH,
        }
    }
}

/// Write the displayed text of `row` (cells joined with single spaces), which
/// is what filters match, into `out`.
fn row_text(out: &mut String, row: &Row, now: Timestamp) {
    out.clear();
    for c in &row.cells {
        if !out.is_empty() {
            out.push(' ');
        }
        c.write_display(out, now);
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
        if self.faults_only && !matches!(row.health, Health::Warn | Health::Error) {
            return None;
        }
        if self.filter.is_empty() {
            return Some(0);
        }
        row_text(buf, row, self.now);
        self.filter.rank_row(buf, &row.labels)
    }

    /// Whether every row shown with `self` is among those shown with
    /// `previous`, so that only those need to be looked at.
    fn narrows(&self, previous: &Self) -> bool {
        (self.column, self.desc, self.hidden_status, self.faults_only)
            == (
                previous.column,
                previous.desc,
                previous.hidden_status,
                previous.faults_only,
            )
            && self
                .filter
                .narrows(&previous.filter)
                // Ages change with the clock, and may start to match.
                .is_some_and(|word| self.now == previous.now || never_in_an_age(word))
    }

    /// The rows of `items` that pass, in the same order. Large tables are split
    /// over the cores: at 50 000 rows a keystroke costs over 100 ms on one.
    fn shown<T: Sync>(&self, items: &[T], row: impl Fn(&T) -> &Arc<Row> + Sync) -> Shown {
        let part = |items: &[T]| {
            let mut buf = String::new();
            items
                .iter()
                .map(&row)
                .filter_map(|r| self.score(&mut buf, r).map(|s| (s, Arc::clone(r))))
                .collect::<Shown>()
        };
        let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        if threads < 2 || items.len() < PARALLEL_MIN || self.is_trivial() {
            return part(items);
        }
        std::thread::scope(|s| {
            let parts: Vec<_> = items
                .chunks(items.len().div_ceil(threads))
                .map(|items| s.spawn(move || part(items)))
                .collect();
            let mut shown = Vec::new();
            for p in parts {
                match p.join() {
                    Ok(p) => shown.extend(p),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            shown
        })
    }

    /// Every row passes: there is nothing worth a thread.
    fn is_trivial(&self) -> bool {
        self.filter.is_empty() && self.hidden_status.is_none() && !self.faults_only
    }

    fn cmp(&self, a: &Row, b: &Row) -> Ordering {
        a.sort_cmp(b, self.column, self.desc)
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

/// Can `word` never match inside an age, whatever the time? A word without a
/// space lies within one cell, and an age (also `<unknown>` and `<invalid>`) is
/// spelled with these characters only.
fn never_in_an_age(word: &str) -> bool {
    let age = |c: char| "0123456789smhdy<unknown><invalid>".contains(c.to_ascii_lowercase());
    // ASCII, because `ſ` matches `s` when case is ignored.
    !word.contains(' ') && word.chars().any(|c| c.is_ascii() && !age(c))
}

/// A recomputation, runnable on any thread.
pub(crate) struct Task {
    rows: Arc<Rows>,
    sorted: bool,
    spec: Spec,
    /// The shown rows to filter instead of `rows` (see [`Spec::narrows`]).
    within: Option<Arc<Shown>>,
}

/// `rows` as a table sorted on `column` shows them under `filter`: the rows
/// that match, in display order (a fuzzy filter ranks the best first). Ages are
/// matched as of `now`. For output without a UI.
#[must_use]
pub fn ordered_rows(
    rows: Vec<Row>,
    column: usize,
    desc: bool,
    filter: FilterSpec,
    now: Timestamp,
) -> Vec<Arc<Row>> {
    let spec = Spec {
        column,
        desc,
        filter,
        now,
        ..Spec::default()
    };
    let task = Task {
        rows: Arc::new(rows.into_iter().map(Arc::new).collect()),
        sorted: false,
        spec,
        within: None,
    };
    task.run()
        .shown
        .iter()
        .map(|(_, r)| Arc::clone(r))
        .collect()
}

/// The result of a [`Task`].
pub(crate) struct Computed {
    sorted: Arc<Rows>,
    shown: Arc<Shown>,
    spec: Spec,
}

impl Task {
    pub fn run(self) -> Computed {
        let Self {
            mut rows,
            sorted,
            spec,
            within,
        } = self;
        if !sorted {
            Arc::make_mut(&mut rows).sort_unstable_by(|a, b| spec.cmp(a, b));
        }
        let mut shown = match within {
            Some(within) => spec.shown(&within, |(_, r)| r),
            None => spec.shown(&rows, |r| r),
        };
        if spec.filter.ranks_by_score() {
            // Stable: the sort order breaks ties.
            shown.sort_by_key(|h| Reverse(h.0));
        }
        Computed {
            sorted: rows,
            shown: Arc::new(shown),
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
    /// Shared with a running task, and copied if it changes meanwhile.
    sorted: Arc<Rows>,
    shown: Arc<Shown>,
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
        let within = (!self.behind && spec.narrows(&self.spec)).then(|| Arc::clone(&self.shown));
        let rows = if sorted {
            Arc::clone(&self.sorted)
        } else {
            Arc::new(self.rows.values().cloned().collect())
        };
        self.touched.clear();
        self.outdated = false;
        if !background {
            self.behind = false;
        }
        Task {
            rows,
            sorted,
            spec,
            within,
        }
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
                    self.rows.insert(r.key.clone(), Arc::clone(r));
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
                    let new = Arc::clone(r);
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
                Arc::make_mut(&mut self.sorted)[i] = Arc::clone(n);
            }
            (from, new) => {
                let sorted = Arc::make_mut(&mut self.sorted);
                if let Some(i) = from {
                    sorted.remove(i);
                }
                if let Some(n) = new {
                    let i = to(sorted, n);
                    sorted.insert(i, Arc::clone(n));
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
                Arc::make_mut(&mut self.shown)[i] = (s, Arc::clone(n));
            }
            // A hidden row that stays hidden must not copy a shared list.
            (None, None) => {}
            (from, new) => {
                let shown = Arc::make_mut(&mut self.shown);
                if let Some(i) = from {
                    shown.remove(i);
                }
                if let Some((s, n)) = new {
                    let i = shown
                        .binary_search_by(|e| spec.cmp_shown(s, n, e))
                        .unwrap_or_else(|i| i);
                    shown.insert(i, (s, Arc::clone(n)));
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
            labels: k9rs_core::Labels::default(),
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
        index.apply(&Delta::reset(rows), false);
        let task = index.task(s, false);
        index.install(task.run());
        assert_eq!(names(&index), ["a"]);
        for (value, shown) in [("Completed", 0), ("Running", 1)] {
            index.apply(&Delta::upsert([status("a", value)]), false);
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
            faults_only: false,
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
            index.apply(&Delta::reset(initial), false);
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
                    Delta::upsert([row])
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
        index.apply(&Delta::reset([row("b", CellValue::Int(1))]), false);
        let task = index.task(s.clone(), true);
        let more = Delta::upsert(vec![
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
    fn run(index: &mut Index, s: &Spec) {
        let task = index.task(s.clone(), false);
        index.install(task.run());
    }

    /// Typing, deleting and data arriving while a narrowing task runs: always
    /// what a fresh computation shows.
    #[test]
    fn narrowed_results_match_a_full_recomputation() {
        let typed = [
            "", "r", "ru", "run", "ru", "rur", "run", "B", "B1", "B", "a", "ab", "a|b", "a", "~a",
            "~a1", "a1", "!a1", "!a12", "Err", "Er", "",
        ];
        let mut seed = 11;
        for (column, desc) in [(0, false), (1, true)] {
            let mut index = Index::default();
            let initial: Vec<Row> = (0..150).map(|_| random_row(&mut seed)).collect();
            index.apply(&Delta::reset(initial), false);
            let mut narrowed = 0;
            for (step, filter) in typed.iter().cycle().take(200).enumerate() {
                let s = spec(column, desc, filter);
                let task = index.task(s.clone(), true);
                narrowed += usize::from(task.within.is_some());
                for _ in 0..next(&mut seed) % 4 {
                    let row = random_row(&mut seed);
                    let delta = if next(&mut seed).is_multiple_of(3) {
                        Delta::Delete(vec![row.key])
                    } else {
                        Delta::upsert([row])
                    };
                    index.apply(&delta, true);
                }
                index.install(task.run());
                assert_eq!(names(&index), expected(&index, &s), "step {step} {filter}");
            }
            assert!(narrowed > 20, "{narrowed}");
        }
    }

    /// An age that starts to match as the clock moves must show up.
    #[test]
    fn a_word_that_can_match_an_age_is_not_narrowed_across_a_tick() {
        let at = |secs, filter: &str| Spec {
            now: Timestamp::from_second(secs).expect("time"),
            ..spec(0, false, filter)
        };
        let born = CellValue::Timestamp(Timestamp::from_second(100).expect("time"));
        let mut index = Index::default();
        index.apply(&Delta::reset([row("web", born)]), false);
        run(&mut index, &at(150, "3"));
        assert_eq!(index.len(), 0, "50s old");
        assert!(
            index.task(at(150, "3m"), false).within.is_some(),
            "same time"
        );
        assert!(index.task(at(280, "3m"), false).within.is_none());
        assert!(index.task(at(280, "web 3"), false).within.is_none());
        run(&mut index, &at(280, "3m"));
        assert_eq!(names(&index), ["web"]);
        run(&mut index, &at(280, "we"));
        assert!(index.task(at(400, "web"), false).within.is_some(), "no age");
        for (word, never) in [("web", true), ("10.", true), ("15", false), ("2d4h", false)] {
            assert_eq!(never_in_an_age(word), never, "{word}");
        }
        for word in ["unknown", "<invalid>", "ſ", "a b"] {
            assert!(!never_in_an_age(word), "{word}");
        }
    }

    /// `cargo test --release -p k9rs-tui --lib filter_latency -- --ignored --nocapture`:
    /// what one keystroke of a filter costs on a pods table.
    #[test]
    #[ignore = "benchmark"]
    fn filter_latency() {
        let now: Timestamp = "2026-01-01T12:00:00Z".parse().expect("time");
        for n in [10_000, 20_000, 50_000, 100_000] {
            let rows: Rows = (0..n).map(|i| Arc::new(pod_row(i, now))).collect();
            let mut index = Index::default();
            index.apply(&Delta::Reset(rows), false);
            let spec = Spec {
                now,
                ..Spec::default()
            };
            let done = index.task(spec.clone(), false).run();
            index.install(done);
            for filter in ["synthetic-04", "-f synth04"] {
                let spec = Spec {
                    filter: FilterSpec::compile(filter),
                    ..spec.clone()
                };
                let mut times: Vec<f64> = (0..7)
                    .map(|_| {
                        // From the whole table: nothing to narrow.
                        let all = index.task(
                            Spec {
                                now,
                                ..Spec::default()
                            },
                            false,
                        );
                        index.install(all.run());
                        let start = std::time::Instant::now();
                        let done = index.task(spec.clone(), false).run();
                        index.install(done);
                        start.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                println!(
                    "rows={n} filter={filter:?} shown={} median={:.1}ms max={:.1}ms",
                    index.len(),
                    times[3],
                    times[6]
                );
            }
            // One more character typed after a word that left a tenth.
            let typed = |f| Spec {
                filter: FilterSpec::compile(f),
                ..spec.clone()
            };
            let mut times: Vec<f64> = (0..7)
                .map(|_| {
                    run(&mut index, &typed("synthetic-0"));
                    let start = std::time::Instant::now();
                    run(&mut index, &typed("synthetic-04"));
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "rows={n} \"synthetic-04\" typed after \"synthetic-0\" median={:.1}ms max={:.1}ms",
                times[3], times[6]
            );
        }
    }

    fn pod_row(i: usize, now: Timestamp) -> Row {
        let q = |s: &str| k9rs_core::Quantity::parse(s).expect("quantity");
        let text = |s: String| CellValue::Text(s);
        Row {
            key: ObjectKey::new(
                Gvr::pods(),
                Some(format!("load-{}", i % 10)),
                format!("synthetic-{i:05}"),
            ),
            cells: vec![
                text(format!("load-{}", i % 10)),
                text(format!("synthetic-{i:05}")),
                text("1/1".into()),
                text("Running".into()),
                CellValue::Int(0),
                CellValue::Cpu(q("12m")),
                CellValue::Memory(q("64Mi")),
                CellValue::Percent(12.0),
                CellValue::Percent(50.0),
                text(format!("10.244.{}.{}", i % 250, i % 200)),
                text(format!("node-{}", i % 100)),
                CellValue::Timestamp(now - std::time::Duration::from_secs(i as u64)),
            ],
            health: Health::Ok,
            labels: k9rs_core::Labels::default(),
        }
    }
}
