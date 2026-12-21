//! Secret decoding (`x` on a secret, k9s parity).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

/// Is `gvr` (core) secrets?
pub fn is_secret(gvr: &k9rs_core::Gvr) -> bool {
    gvr.is_core() && gvr.resource == "secrets"
}

/// Decode one base64 secret value: UTF-8 text, or a `<binary N bytes>` marker.
pub fn decode_value(b64: &str) -> String {
    match STANDARD.decode(b64.trim()) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => format!("<binary {} bytes>", e.as_bytes().len()),
        },
        Err(_) => format!("<invalid base64: {b64}>"),
    }
}

/// A copy of the secret with every `data` value decoded. `stringData` (write-only
/// in the API) and everything else stay as they are.
pub fn decode(secret: &Value) -> Value {
    let mut out = secret.clone();
    if let Some(data) = out.get_mut("data").and_then(Value::as_object_mut) {
        for v in data.values_mut() {
            if let Some(s) = v.as_str() {
                *v = Value::String(decode_value(s));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_text_binary_and_garbage() {
        assert_eq!(decode_value("aHVudGVyMg=="), "hunter2");
        assert_eq!(decode_value("/wA="), "<binary 2 bytes>");
        assert!(decode_value("!!!").starts_with("<invalid base64"));
    }

    #[test]
    fn decode_only_touches_data() {
        let s = json!({"metadata": {"name": "db"}, "type": "Opaque",
            "data": {"password": "aHVudGVyMg==", "n": "MQ=="},
            "stringData": {"x": "aHVudGVyMg=="}});
        let d = decode(&s);
        assert_eq!(d["data"]["password"], "hunter2");
        assert_eq!(d["data"]["n"], "1");
        assert_eq!(d["stringData"]["x"], "aHVudGVyMg==");
        assert_eq!(d["metadata"]["name"], "db");
        assert_eq!(s["data"]["password"], "aHVudGVyMg==", "input untouched");
    }
}
