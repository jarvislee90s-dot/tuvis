use super::*;

fn valid(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.len() == 8)
        && v["cards"] == 3
        && v["pairs"] == 1
        && v["visiblePair"] == 2
        && v["detailReads"] == 2
        && v["staticOk"].as_u64().is_some_and(|n| n >= 2)
        && v["sse"].as_u64().is_some_and(|n| n > 0)
        && v["wrongOriginOrWrite"] == 0
        && v["errors"] == 0
}

#[test]
fn r3_product_evidence_browser() {
    let ok = json!({"cards":3,"visiblePair":2,"pairs":1,"detailReads":2,"sse":1,"staticOk":2,
    "wrongOriginOrWrite":0,"errors":0});
    assert!(valid(&ok));
    for (key, bad) in [
        ("visiblePair", 1),
        ("cards", 2),
        ("pairs", 2),
        ("detailReads", 1),
        ("sse", 0),
        ("staticOk", 1),
        ("wrongOriginOrWrite", 1),
        ("errors", 1),
    ] {
        let mut v = ok.clone();
        v[key] = json!(bad);
        assert!(!valid(&v), "{key}");
        v.as_object_mut().unwrap().remove(key);
        assert!(!valid(&v), "{key}");
    }
    let mut v = ok;
    v["unexpected"] = json!(true);
    assert!(!valid(&v));
}

// 所有文件仅存于本轮 0700 根。浏览器删除挑战后才能通知撤权，核验旧设备失效后才交回计数。
struct Exchange(PathBuf);
impl Drop for Exchange {
    fn drop(&mut self) {
        for name in [
            ".r3-ui-request",
            ".r3-ui-ready",
            ".r3-ui-response",
            ".r3-ui-result-tmp",
        ] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
    }
}
impl Exchange {
    fn start(port: u16) -> Self {
        use std::{fs, io::Write};
        let root = PathBuf::from(std::env::var_os("R3_LIVE_ROOT").unwrap());
        for name in [
            ".r3-ui-request",
            ".r3-ui-ready",
            ".r3-ui-response",
            ".r3-ui-result-tmp",
        ] {
            assert!(fs::symlink_metadata(root.join(name))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".r3-ui-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .tempfile_in(&root)
            .unwrap();
        let challenge =
            json!({"port":port,"pid":std::process::id(),"count":3,"pin":pin::get_pin().unwrap()});
        temp.write_all(challenge.to_string().as_bytes()).unwrap();
        temp.persist_noclobber(root.join(".r3-ui-request"))
            .ok()
            .expect("publish challenge");
        Self(root)
    }
    async fn wait(&self, name: &str) -> Vec<u8> {
        use std::{
            fs,
            io::Read,
            os::unix::fs::{MetadataExt, OpenOptionsExt},
        };
        let path = self.0.join(name);
        while !path.exists() {
            sleep(Duration::from_millis(100)).await;
        }
        let f = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .unwrap();
        let m = f.metadata().unwrap();
        assert!(
            m.is_file()
                && m.nlink() == 1
                && m.uid() == unsafe { libc::getuid() }
                && m.mode() & 0o077 == 0
        );
        let mut data = vec![];
        f.take(513).read_to_end(&mut data).unwrap();
        assert!(data.len() <= 512);
        data
    }
}

pub(super) async fn exercise(
    listener: &Listener,
    host: &mut Host,
    scene: &mut Scene,
    phone: &Phone,
    mut report: Value,
) -> Value {
    for i in [0, 2] {
        let v = scene.detail(phone, i).await;
        assert!(
            v["admissionEvidence"]["sharedSession"] == true
                && v["attributionTrack"] == "physical_v2"
        );
    }
    let exchange = Exchange::start(listener.port);
    report["browser"] = timeout(Duration::from_secs(65), async {
        assert!(exchange.wait(".r3-ui-ready").await.is_empty());
        assert!(!exchange.0.join(".r3-ui-request").exists());
        scene.check(0);
        assert_eq!(listener.state.store.with(pairing::device_count), 2);
        assert_eq!(crate::remote::remote_revoke_all_devices().ok(), Some(2));
        assert_eq!(listener.state.store.with(pairing::device_count), 0);
        std::fs::remove_file(exchange.0.join(".r3-ui-ready")).unwrap();
        let result: Value = serde_json::from_slice(&exchange.wait(".r3-ui-response").await)
            .ok()
            .expect("browser counts");
        assert!(valid(&result));
        result
    })
    .await
    .expect("browser handoff timeout");
    drop(exchange);
    let frame = host.exchange("revoked");
    assert!(
        frame["phase"] == "revoked"
            && frame["ids"] == json!(scene.ids)
            && frame["messages"] == json!([0, 0])
            && frame["counts"] == json!([0, 0, 0])
            && frame["model"] == 0
    );
    assert!(Process::read(&frame, "service", "serviceCreation") == scene.service);
    for (i, row) in frame["windows"].as_array().unwrap().iter().enumerate() {
        assert!(Process::read(row, "tui", "creation") == scene.members[i].process);
    }
    assert_eq!(frame["windows"].as_array().unwrap().len(), 3);
    scene.check(0);
    report["revoked"] = json!(2);
    report["ownedCollected"] = host.finish_count(4);
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限已审核的独立 Chromium 与三窗只读联验"]
async fn r3_product_lifecycle_browser() {
    assert!(std::env::var("R3_BROWSER_PROOF").as_deref() == Ok("1"));
    Box::pin(run("browser")).await;
}
