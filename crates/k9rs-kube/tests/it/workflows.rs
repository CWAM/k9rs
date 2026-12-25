//! Copy, debug and create against the fake API server.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use k9rs_core::Gvr;
use k9rs_fakeapi::{FakeApi, Options};
use k9rs_kube::ops::copy::{CopyError, PodTarget, download, upload};
use k9rs_kube::ops::create::{KindTarget, apply_manifest};
use k9rs_kube::ops::debug::{DebugProfile, DebugSpec, add_debug_container, wait_running};

const POD: &str = "web-7d9f8b6c5-abcde";
const FS: &str = "default/web-7d9f8b6c5-abcde/nginx";

async fn start() -> (FakeApi, kube::Client) {
    let (_, api) = FakeApi::start(Options::default()).await.expect("fake");
    let config = kube::Config::new(api.url().parse().expect("url"));
    let client = kube::Client::try_from(config).expect("client");
    (api, client)
}

fn target() -> PodTarget {
    PodTarget {
        ns: "default".into(),
        pod: POD.into(),
        container: "nginx".into(),
    }
}

#[tokio::test]
async fn files_go_up_and_down() {
    let (api, client) = start().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("sub")).expect("dirs");
    std::fs::write(src.join("sub/big"), vec![9; 200_000]).expect("write");
    let count = Arc::new(AtomicU64::new(0));
    let sent = upload(&client, &target(), &src, "/tmp", count.clone())
        .await
        .expect("upload");
    assert_eq!((sent.files, sent.bytes), (1, 200_000));
    assert_eq!(count.load(Ordering::Relaxed), 200_000);
    assert_eq!(
        api.file(FS, "/tmp/src/sub/big").map(|f| f.len()),
        Some(200_000)
    );

    let back = tmp.path().join("back");
    let got = download(&client, &target(), "/tmp/src", &back, Arc::default())
        .await
        .expect("download");
    assert_eq!(got.bytes, 200_000);
    assert_eq!(
        std::fs::read(back.join("sub/big")).expect("read"),
        vec![9; 200_000]
    );

    let missing = download(&client, &target(), "/nope", &back, Arc::default()).await;
    assert!(matches!(missing, Err(CopyError::Remote(m)) if m.contains("No such file")));
    api.remove_tar(FS);
    let none = download(&client, &target(), "/tmp/src", &back, Arc::default()).await;
    assert!(matches!(none, Err(CopyError::NoTar(_))), "{none:?}");
    let none = upload(&client, &target(), &src, "/tmp/x", Arc::default()).await;
    assert!(matches!(none, Err(CopyError::NoTar(_))), "{none:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_go_both_ways_as_symlinks() {
    let (api, client) = start().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    std::fs::create_dir(&src).expect("dir");
    std::fs::write(src.join("f"), "data").expect("write");
    std::os::unix::fs::symlink("f", src.join("l")).expect("link");
    let up = upload(&client, &target(), &src, "/tmp/up", Arc::default())
        .await
        .expect("upload");
    assert_eq!((up.files, up.links), (1, 1));
    assert_eq!(api.link(FS, "/tmp/up/l").as_deref(), Some("f"));

    api.put_link(FS, "/tmp/up/etc", "/etc");
    let back = tmp.path().join("back");
    let down = download(&client, &target(), "/tmp/up", &back, Arc::default())
        .await
        .expect("download");
    assert_eq!((down.files, down.links), (1, 1));
    assert_eq!(down.skipped, ["up/etc"]);
    let link = std::fs::read_link(back.join("l")).expect("a link");
    assert_eq!(link, std::path::Path::new("f"));
}

#[tokio::test]
async fn a_cancelled_upload_leaves_the_old_file_and_no_temporary_one() {
    let (api, client) = start().await;
    api.put_file(FS, "/tmp/big", "old");
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("big");
    std::fs::write(&src, vec![7; 32 << 20]).expect("write");
    let count = Arc::new(AtomicU64::new(0));
    {
        let (client, target) = (client.clone(), target());
        let upload = upload(&client, &target, &src, "/tmp/big", count.clone());
        tokio::pin!(upload);
        loop {
            tokio::select! {
                r = &mut upload => panic!("finished before the cancel: {r:?}"),
                () = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
            if count.load(Ordering::Relaxed) > 1 << 20 {
                break;
            }
        }
    }
    let requests = |what: &str| {
        api.stream_requests()
            .iter()
            .filter(|r| r.contains(what))
            .count()
    };
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests("command=rm") < 2 || api.files(FS) != ["/tmp/big"] {
        assert!(tokio::time::Instant::now() < end, "{:?}", api.files(FS));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(api.file(FS, "/tmp/big").as_deref(), Some(&b"old"[..]));

    upload_again(&client, &src).await;
    assert_eq!(api.file(FS, "/tmp/big").map(|f| f.len()), Some(32 << 20));
    assert_eq!(api.files(FS), ["/tmp/big"]);
}

async fn upload_again(client: &kube::Client, src: &std::path::Path) {
    upload(client, &target(), src, "/tmp/big", Arc::default())
        .await
        .expect("upload");
}

#[tokio::test]
async fn a_debug_container_is_added_and_runs() {
    let (api, client) = start().await;
    let spec = DebugSpec {
        image: "busybox:1.37".into(),
        target: Some("nginx".into()),
        profile: DebugProfile::Netadmin,
    };
    let name = add_debug_container(&client, "default", POD, &spec)
        .await
        .expect("add");
    wait_running(&client, "default", POD, &name, Duration::from_secs(5))
        .await
        .expect("running");
    let (_, pods) = api.store().list("", "pods", Some("default"));
    let pod = pods
        .iter()
        .find(|p| p["metadata"]["name"] == POD)
        .expect("pod");
    let added = &pod["spec"]["ephemeralContainers"][0];
    assert_eq!(added["name"], name.as_str());
    assert_eq!(
        added["securityContext"]["capabilities"]["add"][0],
        "NET_ADMIN"
    );
}

#[tokio::test]
async fn a_multi_document_manifest_is_applied() {
    let (api, client) = start().await;
    let text = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: one\n---\n\
                apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: two\n";
    let resolve = |_: &str, _: &str| {
        Some(KindTarget {
            gvr: Gvr::core("v1", "configmaps"),
            namespaced: true,
        })
    };
    let done = apply_manifest(&client, text, "default", resolve)
        .await
        .expect("apply");
    assert_eq!(done.len(), 2);
    let (_, maps) = api.store().list("", "configmaps", Some("default"));
    for name in ["one", "two"] {
        assert!(maps.iter().any(|m| m["metadata"]["name"] == name), "{name}");
    }
    let none = apply_manifest(&client, text, "default", |_, _| None).await;
    assert!(none.is_err());
}
