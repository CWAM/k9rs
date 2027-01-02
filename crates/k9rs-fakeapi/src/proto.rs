//! Reading the access reviews client-go sends in protobuf.
//!
//! client-go (and so k9s) posts `SelfSubjectAccessReview`s and
//! `SelfSubjectRulesReview`s as `application/vnd.kubernetes.protobuf`. The fake
//! answers in JSON, which client-go reads by the response's content type; only
//! the request body needs decoding. This reads just the fields the fake uses.

use serde_json::{Value, json};

/// The prefix of a Kubernetes protobuf body, before its `runtime.Unknown` envelope.
const MAGIC: &[u8] = b"k8s\0";

/// One varint, advancing `b`.
fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..10 {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// The length-delimited fields of one message, as (field number, bytes).
/// Other wire types are skipped.
fn fields(mut b: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let key = varint(&mut b)?;
        match key & 7 {
            0 => {
                varint(&mut b)?;
            }
            1 => b = b.get(8..)?,
            2 => {
                let n = usize::try_from(varint(&mut b)?).ok()?;
                out.push((key >> 3, b.get(..n)?));
                b = b.get(n..)?;
            }
            5 => b = b.get(4..)?,
            _ => return None,
        }
    }
    Some(out)
}

/// Field `n` of a message.
fn field(b: &[u8], n: u64) -> Option<&[u8]> {
    fields(b)?
        .into_iter()
        .find(|(f, _)| *f == n)
        .map(|(_, v)| v)
}

/// Field `n` of a message as text.
fn text(b: &[u8], n: u64) -> Option<&str> {
    std::str::from_utf8(field(b, n)?).ok()
}

/// A `SelfSubjectAccessReview` or `SelfSubjectRulesReview` in protobuf, as the JSON
/// fields the fake reads (`spec.resourceAttributes` or `spec.namespace`).
pub(crate) fn access_review(body: &[u8], rules_review: bool) -> Option<Value> {
    // runtime.Unknown { typeMeta = 1, raw = 2, ... }; the review's spec is field 2.
    let spec = field(field(body.strip_prefix(MAGIC)?, 2)?, 2)?;
    if rules_review {
        // SelfSubjectRulesReviewSpec { namespace = 1 }
        return Some(json!({"spec": {"namespace": text(spec, 1)}}));
    }
    // SelfSubjectAccessReviewSpec { resourceAttributes = 1 }: ResourceAttributes
    // { namespace = 1, verb = 2, group = 3, version = 4, resource = 5,
    //   subresource = 6, name = 7 }.
    let attrs = field(spec, 1).unwrap_or_default();
    let names = [
        "namespace",
        "verb",
        "group",
        "version",
        "resource",
        "subresource",
        "name",
    ];
    let mut out = serde_json::Map::new();
    for (n, name) in (1..).zip(names) {
        if let Some(v) = text(attrs, n) {
            out.insert(name.into(), json!(v));
        }
    }
    Some(json!({"spec": {"resourceAttributes": out}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A length-delimited field.
    fn ld(n: u8, bytes: &[u8]) -> Vec<u8> {
        let mut v = vec![(n << 3) | 2, u8::try_from(bytes.len()).expect("short")];
        v.extend_from_slice(bytes);
        v
    }

    fn envelope(spec: &[u8]) -> Vec<u8> {
        let review = [ld(1, b""), ld(2, spec)].concat();
        let unknown = [ld(1, b"typemeta"), ld(2, &review), vec![0x18, 0x01]].concat();
        [MAGIC, &unknown].concat()
    }

    #[test]
    fn reads_resource_attributes() {
        let attrs = [ld(2, b"list"), ld(4, b"v1"), ld(5, b"pods")].concat();
        let body = envelope(&ld(1, &attrs));
        assert_eq!(
            access_review(&body, false),
            Some(json!({"spec": {"resourceAttributes":
                {"verb": "list", "version": "v1", "resource": "pods"}}}))
        );
    }

    #[test]
    fn reads_the_rules_review_namespace() {
        let body = envelope(&ld(1, b"kube-system"));
        assert_eq!(
            access_review(&body, true),
            Some(json!({"spec": {"namespace": "kube-system"}}))
        );
    }

    #[test]
    fn rejects_what_is_not_protobuf() {
        assert_eq!(access_review(b"{\"spec\":{}}", false), None);
        assert_eq!(access_review(b"k8s\0\x0a\x7f", false), None);
    }
}
