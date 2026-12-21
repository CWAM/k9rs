//! The decoded Helm release document (subset of Helm's `release.Release`).

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::index::Status;

/// A decoded Helm release revision.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Release {
    /// Release name.
    pub name: String,
    /// Namespace (filled from the storage object when absent in the payload).
    pub namespace: String,
    /// Revision number.
    pub version: i64,
    /// Status, timestamps, notes.
    pub info: Info,
    /// The chart that was installed.
    pub chart: Chart,
    /// User-supplied values (`helm install --set/-f`).
    #[serde(deserialize_with = "null_to_map")]
    pub config: Map<String, Value>,
    /// Rendered manifest (multi-document YAML).
    pub manifest: String,
    /// Hooks.
    pub hooks: Vec<Hook>,
}

/// `release.info`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Info {
    /// Release status.
    #[serde(deserialize_with = "lenient_status")]
    pub status: Status,
    /// First deployed.
    #[serde(deserialize_with = "lenient_ts")]
    pub first_deployed: Option<Timestamp>,
    /// Last deployed.
    #[serde(deserialize_with = "lenient_ts")]
    pub last_deployed: Option<Timestamp>,
    /// Human readable description ("Install complete", …).
    pub description: String,
    /// Rendered NOTES.txt.
    pub notes: String,
}

/// `release.chart`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Chart {
    /// Chart metadata.
    pub metadata: ChartMetadata,
    /// Chart default values (`values.yaml`).
    #[serde(deserialize_with = "null_to_map")]
    pub values: Map<String, Value>,
}

/// `release.chart.metadata` (subset).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ChartMetadata {
    /// Chart name.
    pub name: String,
    /// Chart version.
    pub version: String,
    /// Application version.
    #[serde(rename = "appVersion")]
    pub app_version: String,
}

impl ChartMetadata {
    /// `name-version`, as shown in the CHART column.
    pub fn label(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }
}

/// A Helm hook.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Hook {
    /// Hook resource name.
    pub name: String,
    /// Kubernetes kind.
    pub kind: String,
    /// Template path.
    pub path: String,
    /// Hook manifest.
    pub manifest: String,
    /// Events (`pre-install`, …).
    pub events: Vec<String>,
    /// Weight.
    pub weight: i64,
}

fn null_to_map<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
    Ok(Option::<Map<String, Value>>::deserialize(d)?.unwrap_or_default())
}

fn lenient_status<'de, D: Deserializer<'de>>(d: D) -> Result<Status, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .map(|s| Status::parse(&s))
        .unwrap_or_default())
}

/// Helm writes Go zero times (`0001-01-01T00:00:00Z`) for unset fields; treat
/// those and unparsable values as `None`.
fn lenient_ts<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timestamp>, D::Error> {
    let s = Option::<String>::deserialize(d)?;
    Ok(s.filter(|s| !s.starts_with("0001-01-01"))
        .and_then(|s| s.parse::<Timestamp>().ok()))
}
