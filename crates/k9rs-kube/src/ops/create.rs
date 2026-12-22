//! Creating resources from templates and manifests (k9s asks #2001 / #969).
//!
//! Manifests may hold several YAML documents; each is applied with
//! server-side apply ([`apply_yaml`]).

use k9rs_core::Gvr;
use kube::Client;
use serde_json::Value;

use super::{ApplyOpts, OpError, OpResult, apply_yaml};

/// Replaced by the namespace in templates.
const NS: &str = "{namespace}";

const TEMPLATES: &[(&str, &str)] = &[
    (
        "Deployment",
        "apiVersion: apps/v1
kind: Deployment
metadata:
  name: my-app
  namespace: {namespace}
spec:
  replicas: 1
  selector:
    matchLabels:
      app: my-app
  template:
    metadata:
      labels:
        app: my-app
    spec:
      containers:
        - name: app
          image: nginx:1.27
          ports:
            - containerPort: 80
",
    ),
    (
        "Service",
        "apiVersion: v1
kind: Service
metadata:
  name: my-service
  namespace: {namespace}
spec:
  selector:
    app: my-app
  ports:
    - port: 80
      targetPort: 80
",
    ),
    (
        "ConfigMap",
        "apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: {namespace}
data:
  key: value
",
    ),
    (
        "Secret",
        "apiVersion: v1
kind: Secret
metadata:
  name: my-secret
  namespace: {namespace}
type: Opaque
stringData:
  key: value
",
    ),
    (
        "Job",
        "apiVersion: batch/v1
kind: Job
metadata:
  name: my-job
  namespace: {namespace}
spec:
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: job
          image: busybox:1.37
          command: [\"sh\", \"-c\", \"echo hello\"]
",
    ),
    (
        "CronJob",
        "apiVersion: batch/v1
kind: CronJob
metadata:
  name: my-cronjob
  namespace: {namespace}
spec:
  schedule: \"*/5 * * * *\"
  jobTemplate:
    spec:
      template:
        spec:
          restartPolicy: OnFailure
          containers:
            - name: job
              image: busybox:1.37
              command: [\"date\"]
",
    ),
    (
        "Ingress",
        "apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: my-ingress
  namespace: {namespace}
spec:
  rules:
    - host: example.local
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service:
                name: my-service
                port:
                  number: 80
",
    ),
    (
        "PersistentVolumeClaim",
        "apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: my-claim
  namespace: {namespace}
spec:
  accessModes:
    - ReadWriteOnce
  resources:
    requests:
      storage: 1Gi
",
    ),
    (
        "Namespace",
        "apiVersion: v1
kind: Namespace
metadata:
  name: my-namespace
",
    ),
];

/// The built-in template of `kind`, in `namespace`. `api_version` must match:
/// a custom kind that happens to be called `Service` gets no template.
pub fn template(api_version: &str, kind: &str, namespace: &str) -> Option<String> {
    let header = format!("apiVersion: {api_version}\nkind: {kind}\n");
    TEMPLATES
        .iter()
        .find(|(k, t)| *k == kind && t.starts_with(&header))
        .map(|(_, t)| t.replace(NS, namespace))
}

/// A minimal manifest for a kind without a template.
pub fn skeleton(api_version: &str, kind: &str, namespace: Option<&str>) -> String {
    let ns = namespace.map_or_else(String::new, |n| format!("  namespace: {n}\n"));
    format!(
        "apiVersion: {api_version}\nkind: {kind}\nmetadata:\n  name: my-{}\n{ns}spec: {{}}\n",
        kind.to_lowercase()
    )
}

/// The non-empty documents of a YAML (or JSON) stream.
pub fn split_documents(text: &str) -> Result<Vec<Value>, OpError> {
    let docs: Vec<Value> = serde_saphyr::from_multiple(text)
        .map_err(|e| OpError::Invalid(format!("not valid YAML: {e}")))?;
    let docs: Vec<Value> = docs.into_iter().filter(|d| !d.is_null()).collect();
    if docs.iter().any(|d| !d.is_object()) {
        return Err(OpError::Invalid("every document must be a mapping".into()));
    }
    Ok(docs)
}

/// How a manifest's kind is served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindTarget {
    /// The resource.
    pub gvr: Gvr,
    /// Whether it lives in a namespace.
    pub namespaced: bool,
}

/// Server-side apply every document of `text` in order, stopping at the first
/// failure.
///
/// `resolve` maps `(apiVersion, kind)` to the served resource. Namespaced
/// objects without `metadata.namespace` go to `default_ns`. All documents are
/// checked before anything is sent. `Ok` lists one message per object.
pub async fn apply_manifest(
    client: &Client,
    text: &str,
    default_ns: &str,
    resolve: impl Fn(&str, &str) -> Option<KindTarget>,
) -> Result<Vec<String>, OpError> {
    let docs = split_documents(text)?;
    if docs.is_empty() {
        return Err(OpError::Invalid("the manifest is empty".into()));
    }
    let mut work = Vec::new();
    for (i, mut doc) in docs.into_iter().enumerate() {
        let n = i + 1;
        let field = |p: &str| doc.pointer(p).and_then(Value::as_str).map(str::to_owned);
        let (Some(api_version), Some(kind)) = (field("/apiVersion"), field("/kind")) else {
            return Err(OpError::Invalid(format!(
                "document {n} has no apiVersion or kind"
            )));
        };
        if field("/metadata/name").is_none() {
            return Err(OpError::Invalid(format!(
                "document {n} has no metadata.name"
            )));
        }
        let target = resolve(&api_version, &kind).ok_or_else(|| {
            OpError::Invalid(format!("the cluster does not serve {api_version} {kind}"))
        })?;
        let ns = target
            .namespaced
            .then(|| field("/metadata/namespace").unwrap_or_else(|| default_ns.to_owned()));
        if let Some(ns) = &ns {
            doc["metadata"]["namespace"] = Value::String(ns.clone());
        }
        work.push((target.gvr, ns, doc));
    }
    let mut done = Vec::new();
    for (gvr, ns, doc) in work {
        let res: OpResult = apply_yaml(
            client,
            &gvr,
            ns.as_deref(),
            &doc.to_string(),
            &ApplyOpts::default(),
        )
        .await;
        match res {
            Ok(o) => done.push(o.message),
            Err(e) if done.is_empty() => return Err(e),
            Err(e) => {
                return Err(OpError::Invalid(format!(
                    "{e} ({} earlier object(s) were applied)",
                    done.len()
                )));
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_template_parses_and_takes_the_namespace() {
        for (kind, text) in TEMPLATES {
            let api = text
                .lines()
                .next()
                .unwrap()
                .trim_start_matches("apiVersion: ");
            let t = template(api, kind, "team-a").unwrap();
            let docs = split_documents(&t).unwrap();
            assert_eq!(docs.len(), 1, "{kind}");
            assert_eq!(docs[0]["kind"], *kind);
            if *kind != "Namespace" {
                assert_eq!(docs[0]["metadata"]["namespace"], "team-a", "{kind}");
            }
        }
        assert!(template("example.com/v1", "Service", "x").is_none());
    }

    #[test]
    fn skeleton_and_multi_documents() {
        let s = skeleton("example.com/v1", "Widget", Some("d"));
        assert_eq!(
            split_documents(&s).unwrap()[0]["metadata"]["name"],
            "my-widget"
        );
        assert!(!skeleton("v1", "Node", None).contains("namespace"));
        let docs = split_documents("---\na: 1\n---\n\n---\nb: 2\n").unwrap();
        assert_eq!(docs.len(), 2);
        assert!(split_documents("- 1\n").is_err());
        assert!(split_documents("a: [\n").is_err());
    }
}
