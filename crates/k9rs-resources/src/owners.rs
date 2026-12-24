//! Which field manager owns each line of an object's YAML, read from
//! `metadata.managedFields` (`fieldsType: FieldsV1`).

use serde_json::Value;

/// One step from an object to a field in it.
#[derive(Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

/// The owner of every line of `lines`, the block-style YAML of `obj` (or of
/// `obj` with fields removed). A line gets the manager whose set contains the
/// field, or an ancestor that is owned as a whole; `name+1` when two share it;
/// an empty string when nobody does, which includes maps and lists that only
/// hold owned fields.
pub fn field_owners<'a>(lines: impl IntoIterator<Item = &'a str>, obj: &Value) -> Vec<String> {
    let managers: Vec<(&str, &Value)> = obj
        .pointer("/metadata/managedFields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m.get("manager")?.as_str()?, m.get("fieldsV1")?)))
        .collect();
    let mut path: Vec<(usize, Seg)> = Vec::new();
    // Indent of the key that opened a block scalar (`|`, `>`).
    let mut block: Option<usize> = None;
    let mut last = String::new();
    lines
        .into_iter()
        .map(|line| {
            let mut rest = line.trim_start_matches(' ');
            let mut col = line.len() - rest.len();
            if let Some(opened) = block {
                if rest.is_empty() || col > opened {
                    return last.clone();
                }
                block = None;
            }
            while rest == "-" || rest.starts_with("- ") {
                let mut index = 0;
                while let Some((at, seg)) = path.last() {
                    match seg {
                        _ if *at > col => {}
                        Seg::Index(n) if *at == col => index = n + 1,
                        _ => break,
                    }
                    path.pop();
                }
                path.push((col, Seg::Index(index)));
                let item = rest[1..].trim_start_matches(' ');
                if item.starts_with(['|', '>']) {
                    block = Some(col);
                }
                col += rest.len() - item.len();
                rest = item;
            }
            if let Some((key, value)) = split_key(rest) {
                while path.last().is_some_and(|(at, _)| *at >= col) {
                    path.pop();
                }
                path.push((col, Seg::Key(key)));
                if value.starts_with(['|', '>']) {
                    block = Some(col);
                }
            }
            last = owner(&managers, obj, &path);
            last.clone()
        })
        .collect()
}

/// `key: value` or `key:` split into the unquoted key and the value.
fn split_key(s: &str) -> Option<(String, &str)> {
    let (key, after) = match s.chars().next()? {
        quote @ ('"' | '\'') => {
            let end = s[1..].find(quote)? + 1;
            (&s[1..end], s[end + 1..].strip_prefix(':')?)
        }
        _ => match s.split_once(": ") {
            Some((k, v)) => (k, v),
            None => (s.strip_suffix(':')?, ""),
        },
    };
    Some((key.to_owned(), after.trim_start()))
}

fn owner(managers: &[(&str, &Value)], obj: &Value, path: &[(usize, Seg)]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for (name, fields) in managers {
        if !names.contains(name) && owns(fields, obj, path) {
            names.push(name);
        }
    }
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first, rest @ ..] => format!("{first}+{}", rest.len()),
    }
}

fn is_leaf(fields: &Value) -> bool {
    fields.as_object().is_some_and(serde_json::Map::is_empty)
}

fn owns(mut fields: &Value, mut value: &Value, path: &[(usize, Seg)]) -> bool {
    if path.is_empty() {
        return false;
    }
    for (depth, (_, seg)) in path.iter().enumerate() {
        // An empty set below the root: the manager owns everything under it.
        if depth > 0 && is_leaf(fields) {
            return true;
        }
        let next = match seg {
            Seg::Key(k) => fields.get(format!("f:{k}")).zip(value.get(k)),
            Seg::Index(i) => value
                .get(i)
                .and_then(|item| Some((item_fields(fields, item, *i)?, item))),
        };
        let Some((f, v)) = next else {
            return false;
        };
        (fields, value) = (f, v);
    }
    is_leaf(fields) || fields.get(".").is_some()
}

/// The set of list item `item`, keyed by `k:{keys}`, `v:value` or `i:index`.
fn item_fields<'a>(fields: &'a Value, item: &Value, index: usize) -> Option<&'a Value> {
    fields.as_object()?.iter().find_map(|(k, set)| {
        let (kind, spec) = k.split_once(':')?;
        let hit = match kind {
            "k" => serde_json::from_str::<serde_json::Map<String, Value>>(spec)
                .is_ok_and(|keys| keys.iter().all(|(k, v)| item.get(k) == Some(v))),
            "v" => serde_json::from_str::<Value>(spec).is_ok_and(|v| v == *item),
            "i" => spec.parse() == Ok(index),
            _ => false,
        };
        hit.then_some(set)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lines_name_the_manager_of_their_field() {
        let obj = json!({
            "metadata": {
                "labels": {"app.kubernetes.io/name": "web"},
                "managedFields": [
                    {"manager": "kubectl", "fieldsType": "FieldsV1", "fieldsV1": {
                        "f:metadata": {"f:labels": {".": {}, "f:app.kubernetes.io/name": {}}},
                        "f:spec": {"f:template": {"f:containers": {
                            "k:{\"name\":\"app\"}": {".": {}, "f:image": {}, "f:name": {},
                                                     "f:args": {}},
                        }}, "f:script": {}, "f:finalizers": {"v:\"b\"": {}}},
                    }},
                    {"manager": "hpa", "fieldsType": "FieldsV1",
                     "fieldsV1": {"f:spec": {"f:replicas": {}}}},
                    {"manager": "other", "fieldsType": "FieldsV1", "fieldsV1": {
                        "f:spec": {"f:template": {"f:containers": {
                            "k:{\"name\":\"app\"}": {"f:image": {}}}}}}},
                ],
            },
            "spec": {
                "replicas": 2,
                "finalizers": ["a", "b"],
                "script": "one\ntwo: three\n",
                "template": {"containers": [
                    {"name": "sidecar", "image": "s"},
                    {"name": "app", "image": "a", "args": ["-v", "x"]},
                ]},
            },
        });
        let mut shown = obj.clone();
        shown["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("managedFields");
        let yaml = serde_saphyr::to_string(&shown).unwrap();
        let owners = field_owners(yaml.lines(), &obj);
        let owned: Vec<(&str, &str)> = yaml
            .lines()
            .zip(&owners)
            .map(|(l, o)| (l.trim(), o.as_str()))
            .collect();
        let of = |line: &str| {
            owned
                .iter()
                .find(|(l, _)| *l == line)
                .unwrap_or_else(|| panic!("no line {line:?} in:\n{yaml}"))
                .1
        };
        assert_eq!(of("metadata:"), "");
        assert_eq!(of("labels:"), "kubectl");
        assert_eq!(of("app.kubernetes.io/name: web"), "kubectl");
        assert_eq!(of("replicas: 2"), "hpa");
        assert_eq!(of("- a"), "");
        assert_eq!(of("- b"), "kubectl");
        assert_eq!(of("two: three"), "kubectl");
        assert_eq!(of("- image: s"), "");
        assert_eq!(of("image: a"), "kubectl+1");
        // Atomic list: its items belong to whoever owns the list.
        assert_eq!(of("- -v"), "kubectl");
    }
}
