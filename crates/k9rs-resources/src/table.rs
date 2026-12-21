//! Minimal serde types for the server-side `meta.k8s.io/v1 Table` (kube-rs has none).
//!
//! Request one with `Accept: application/json;as=Table;g=meta.k8s.io;v=v1` and feed
//! it to [`Descriptor::from_table_columns`](crate::Descriptor::from_table_columns).

use serde::Deserialize;
use serde_json::Value;

/// `meta.k8s.io/v1 Table`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerTable {
    /// Column definitions.
    #[serde(default)]
    pub column_definitions: Vec<ServerColumn>,
    /// Rows.
    #[serde(default)]
    pub rows: Vec<ServerRow>,
}

/// `TableColumnDefinition`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ServerColumn {
    /// Column header, e.g. `Name`.
    #[serde(default)]
    pub name: String,
    /// OpenAPI type: `string`, `integer`, `date`, `boolean`, `number`.
    #[serde(default, rename = "type")]
    pub kind: String,
    /// OpenAPI format, e.g. `name`.
    #[serde(default)]
    pub format: String,
    /// Help text.
    #[serde(default)]
    pub description: String,
    /// `0` = always shown; `>0` = only in wide output.
    #[serde(default)]
    pub priority: i32,
}

/// `TableRow`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ServerRow {
    /// One cell per column definition.
    #[serde(default)]
    pub cells: Vec<Value>,
    /// The object (full, or `PartialObjectMetadata` depending on `includeObject`).
    #[serde(default)]
    pub object: Value,
}
