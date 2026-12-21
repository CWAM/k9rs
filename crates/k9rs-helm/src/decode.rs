//! Lazy payload decoding and the decode cache.

use std::cell::Cell;
use std::io::Read;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use indexmap::IndexMap;
use serde_json::Value;
use thiserror::Error;

use crate::index::ReleaseMeta;
use crate::release::Release;

/// Upper bound for a decompressed payload (guards against gzip bombs).
const MAX_DECODED: u64 = 128 * 1024 * 1024;

thread_local! {
    static DECODES: Cell<usize> = const { Cell::new(0) };
}

/// Number of payload decodes performed on the current thread (test aid:
/// asserts that index building never decodes).
pub fn decode_count() -> usize {
    DECODES.with(Cell::get)
}

/// Why a release payload could not be decoded.
#[derive(Debug, Error)]
pub enum DecodeError {
    /// No `data.release` field.
    #[error("object has no data.release payload")]
    Missing,
    /// Not valid base64.
    #[error("invalid base64 payload: {0}")]
    Base64(#[from] base64::DecodeError),
    /// gzip stream is corrupt or too large.
    #[error("invalid gzip payload: {0}")]
    Gzip(std::io::Error),
    /// JSON did not parse.
    #[error("invalid release JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Decode a Helm release Secret or `ConfigMap`.
///
/// Secret `data.release` is base64 (Kubernetes) of base64 (Helm) of gzip(JSON);
/// `ConfigMap` `data.release` is base64 (Helm) of gzip(JSON). Like Helm's
/// `decodeRelease`, gzip is detected by its magic header (`1f 8b`) and an
/// uncompressed JSON payload is accepted. Base64 layers are peeled until
/// neither gzip nor JSON is found (at most two).
pub fn decode_release(obj: &Value) -> Result<Release, DecodeError> {
    DECODES.with(|c| c.set(c.get() + 1));
    let raw = obj
        .pointer("/data/release")
        .or_else(|| obj.pointer("/stringData/release"))
        .and_then(Value::as_str)
        .ok_or(DecodeError::Missing)?;

    let mut bytes = STANDARD.decode(raw.trim())?;
    for _ in 0..2 {
        if is_gzip(&bytes) || bytes.first() == Some(&b'{') {
            break;
        }
        bytes = STANDARD.decode(trim_ascii(&bytes))?;
    }
    if is_gzip(&bytes) {
        let mut out = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .take(MAX_DECODED)
            .read_to_end(&mut out)
            .map_err(DecodeError::Gzip)?;
        bytes = out;
    }
    let mut rel: Release = serde_json::from_slice(&bytes)?;
    if rel.namespace.is_empty()
        && let Some(ns) = obj.pointer("/metadata/namespace").and_then(Value::as_str)
    {
        ns.clone_into(&mut rel.namespace);
    }
    Ok(rel)
}

fn is_gzip(b: &[u8]) -> bool {
    b.starts_with(&[0x1f, 0x8b])
}

fn trim_ascii(b: &[u8]) -> &[u8] {
    b.trim_ascii()
}

type CacheKey = (String, String, String);

/// Bounded memo of decoded releases, keyed by
/// `(namespace, object name, resourceVersion)`. A new resourceVersion is a new
/// key, so stale entries are never served; old ones age out FIFO.
#[derive(Debug)]
pub struct DecodeCache {
    cap: usize,
    map: IndexMap<CacheKey, Arc<Release>>,
}

impl DecodeCache {
    /// Cache holding at most `capacity` releases (min 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            cap: capacity.max(1),
            map: IndexMap::new(),
        }
    }

    fn key(m: &ReleaseMeta) -> CacheKey {
        (
            m.id.namespace.clone(),
            m.object_name.clone(),
            m.resource_version.clone(),
        )
    }

    /// Cached release for this revision, if already decoded.
    pub fn get(&self, m: &ReleaseMeta) -> Option<Arc<Release>> {
        self.map.get(&Self::key(m)).cloned()
    }

    /// Return the cached release or decode `obj` (the full object for `m`) and
    /// remember it. Decode errors are not cached.
    pub fn get_or_decode(
        &mut self,
        m: &ReleaseMeta,
        obj: &Value,
    ) -> Result<Arc<Release>, DecodeError> {
        let key = Self::key(m);
        if let Some(r) = self.map.get(&key) {
            return Ok(Arc::clone(r));
        }
        let rel = Arc::new(decode_release(obj)?);
        while self.map.len() >= self.cap {
            self.map.shift_remove_index(0);
        }
        self.map.insert(key, Arc::clone(&rel));
        Ok(rel)
    }

    /// Number of cached releases.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// `true` when empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}
