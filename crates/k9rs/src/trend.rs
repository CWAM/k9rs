//! The pod table's CPU sparkline (`k9rs.sparklines`): the last few metrics
//! polls of every pod, drawn as one text column after `CPU`.

use std::collections::HashMap;
use std::sync::Arc;

use k9rs_core::{CellValue, ColumnSpec, Row};
use k9rs_resources::{MetricsSet, pod_usage};

use crate::live::StoreKey;

/// Name of the column.
pub const COLUMN: &str = "CPU-TREND";
/// Polls kept, and cells the sparkline is wide.
const WIDTH: usize = 8;

/// The column and the samples behind it. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Trend {
    at: usize,
    samples: Arc<HashMap<StoreKey, Vec<f64>>>,
}

impl Trend {
    /// Add the column after `CPU`; `None` when there is no such column.
    pub fn add(cols: &mut Vec<ColumnSpec>) -> Option<Self> {
        let at = cols.iter().position(|c| c.name == "CPU")? + 1;
        cols.insert(at, ColumnSpec::text(COLUMN));
        Some(Self {
            at,
            samples: Arc::default(),
        })
    }

    /// Where the column is.
    pub fn at(&self) -> usize {
        self.at
    }

    /// Where a cell at `i` without this column is with it.
    pub fn shifted(&self, i: usize) -> usize {
        i + usize::from(i >= self.at)
    }

    /// Take one poll. Pods the poll does not know are forgotten.
    pub fn record<'a>(&mut self, pods: impl Iterator<Item = &'a StoreKey>, metrics: &MetricsSet) {
        let old = Arc::make_mut(&mut self.samples);
        let mut new = HashMap::with_capacity(old.len());
        for key in pods {
            let (object, _) = pod_usage(key.0.clone(), &key.1, std::iter::empty());
            let Some(sample) = metrics.sample(&object) else {
                continue;
            };
            let mut values = old.remove(key).unwrap_or_default();
            values.push(sample.cpu.as_f64());
            values.drain(..values.len().saturating_sub(WIDTH));
            new.insert(key.clone(), values);
        }
        *old = new;
    }

    /// The cell of one pod.
    pub fn cell(&self, key: &StoreKey) -> CellValue {
        self.samples.get(key).map_or(CellValue::Missing, |values| {
            CellValue::Text(k9rs_tui::charts::sparkline(values, WIDTH, None))
        })
    }

    /// Insert the cell into a row that does not have it yet.
    pub fn fill(&self, row: &mut Row) {
        let cell = self.cell(&(row.key.namespace.clone(), row.key.name.clone()));
        row.cells.insert(self.at.min(row.cells.len()), cell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polls_accumulate_and_vanished_pods_are_forgotten() {
        let mut cols = vec![ColumnSpec::text("NAME"), ColumnSpec::text("CPU")];
        let mut trend = Trend::add(&mut cols).expect("CPU column");
        assert_eq!((cols[2].name.as_str(), trend.at()), (COLUMN, 2));
        let key: StoreKey = (Some("ns".into()), "a".into());
        let poll = |cpu: &str| {
            let mut set = MetricsSet::new();
            let (object, containers) = pod_usage(Some("ns".into()), "a", [("c", cpu, "1Mi")]);
            set.insert_pod_containers(object, containers);
            set
        };
        for cpu in ["1m", "8m"] {
            trend.record(std::iter::once(&key), &poll(cpu));
        }
        let CellValue::Text(text) = trend.cell(&key) else {
            panic!("no sparkline");
        };
        assert!(
            text.ends_with('█') && text.chars().count() == WIDTH,
            "{text:?}"
        );
        trend.record(std::iter::empty(), &poll("1m"));
        assert_eq!(trend.cell(&key), CellValue::Missing);
    }
}
