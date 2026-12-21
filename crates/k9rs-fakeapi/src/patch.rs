//! JSON merge patch (RFC 7386) and a small JSON patch (RFC 6902) implementation.

use serde_json::Value;

use crate::store::ApiError;

/// RFC 7386 merge patch. Also used for strategic-merge and server-side-apply bodies
/// (lists are replaced wholesale).
pub fn merge(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(p) => {
            if !target.is_object() {
                *target = Value::Object(serde_json::Map::new());
            }
            if let Some(t) = target.as_object_mut() {
                for (k, v) in p {
                    if v.is_null() {
                        t.remove(k);
                    } else {
                        merge(t.entry(k.clone()).or_insert(Value::Null), v);
                    }
                }
            }
        }
        other => *target = other.clone(),
    }
}

/// Apply `add` / `replace` / `remove` / `test` operations of an RFC 6902 patch.
pub fn json_patch(target: &mut Value, ops: &Value) -> Result<(), ApiError> {
    let ops = ops
        .as_array()
        .ok_or_else(|| ApiError::bad_request("json patch must be an array"))?;
    for op in ops {
        let path = op["path"].as_str().unwrap_or("");
        let kind = op["op"].as_str().unwrap_or("");
        match kind {
            "add" | "replace" => put(target, path, op["value"].clone(), kind == "add")?,
            "remove" => remove(target, path)?,
            "test" => {
                if target.pointer(path) != Some(&op["value"]) {
                    return Err(ApiError::bad_request(format!("test failed at {path}")));
                }
            }
            other => return Err(ApiError::bad_request(format!("unsupported op {other}"))),
        }
    }
    Ok(())
}

fn split(path: &str) -> Result<(&str, String), ApiError> {
    let i = path
        .rfind('/')
        .ok_or_else(|| ApiError::bad_request("bad json pointer"))?;
    Ok((
        &path[..i],
        path[i + 1..].replace("~1", "/").replace("~0", "~"),
    ))
}

fn put(target: &mut Value, path: &str, value: Value, insert: bool) -> Result<(), ApiError> {
    if path.is_empty() {
        *target = value;
        return Ok(());
    }
    let (parent, last) = split(path)?;
    let p = target
        .pointer_mut(parent)
        .ok_or_else(|| ApiError::bad_request(format!("no such path {parent}")))?;
    match p {
        Value::Object(m) => {
            m.insert(last, value);
        }
        Value::Array(a) => {
            if last == "-" {
                a.push(value);
            } else {
                let i: usize = last
                    .parse()
                    .map_err(|_| ApiError::bad_request("bad array index"))?;
                if insert && i <= a.len() {
                    a.insert(i, value);
                } else if i < a.len() {
                    a[i] = value;
                } else {
                    return Err(ApiError::bad_request("index out of range"));
                }
            }
        }
        _ => return Err(ApiError::bad_request("parent is not a container")),
    }
    Ok(())
}

fn remove(target: &mut Value, path: &str) -> Result<(), ApiError> {
    let (parent, last) = split(path)?;
    match target.pointer_mut(parent) {
        Some(Value::Object(m)) => m
            .remove(&last)
            .map(|_| ())
            .ok_or_else(|| ApiError::bad_request(format!("no such path {path}"))),
        Some(Value::Array(a)) => {
            let i: usize = last
                .parse()
                .map_err(|_| ApiError::bad_request("bad array index"))?;
            if i < a.len() {
                a.remove(i);
                Ok(())
            } else {
                Err(ApiError::bad_request("index out of range"))
            }
        }
        _ => Err(ApiError::bad_request(format!("no such path {path}"))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn merge_semantics() {
        let mut t = json!({"a": {"b": 1, "c": 2}, "l": [1]});
        merge(&mut t, &json!({"a": {"b": null, "d": 3}, "l": [2, 3]}));
        assert_eq!(t, json!({"a": {"c": 2, "d": 3}, "l": [2, 3]}));
    }

    #[test]
    fn json_patch_ops() {
        let mut t = json!({"spec": {"replicas": 1, "l": ["a"]}});
        json_patch(
            &mut t,
            &json!([
                {"op": "replace", "path": "/spec/replicas", "value": 3},
                {"op": "add", "path": "/spec/l/-", "value": "b"},
                {"op": "remove", "path": "/spec/l/0"},
            ]),
        )
        .unwrap();
        assert_eq!(t, json!({"spec": {"replicas": 3, "l": ["b"]}}));
    }
}
