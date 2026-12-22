use super::*;

#[tokio::test]
async fn agy_p4_t19_view() {
    let h = Harness::new();
    let first = h.call(VIEW, None, 200).await;
    assert!(first["viewId"].is_string());
    let refreshed = h.call(VIEW, None, 200).await;
    assert_ne!(first["binding"], refreshed["binding"]);
    assert_eq!(first["viewId"], refreshed["viewId"]);
    let mut second = h.fixture().target.lock().unwrap().clone();
    second.peer.view.pid = 18;
    h.fixture().extra_views.lock().unwrap().insert(18, second);
    assert_ne!(
        first["viewId"],
        h.call(&VIEW.replace(SID, SID2), None, 200).await["viewId"]
    );
    *h.fixture().queue.lock().unwrap() = true;
    let queued = h.call(VIEW, None, 200).await;
    assert_eq!(first["viewId"], queued["outbox"]["viewId"]);
    assert_eq!(first["viewId"], queued["viewId"]);
    let other = paired_cookie(&h.state, "p4-other");
    assert_ne!(
        first["viewId"],
        check(&h.app, VIEW, Some(&other), None, 200).await["viewId"]
    );
    h.fixture().target.lock().unwrap().peer.service.born += 1;
    assert_ne!(first["viewId"], h.call(VIEW, None, 200).await["viewId"]);
    h.enabled.store(false, Ordering::Release);
    assert!(h.call(VIEW, None, 200).await.get("viewId").is_none());
}

const UPLOAD: &str = "/m/api/v1/session-attachment?agent_type=antigravity&interaction_route=antigravity_cli&session_id=agy:cli:100:17:a&expected_host_id=test-host-stable&name=%E4%B8%AD%20a.txt";
#[tokio::test]
async fn agy_p4_t19_upload() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    assert_eq!(v["allowed"], json!(["send", "attach"]));
    let first = upload(&h, &v, "first", 200).await;
    let other = upload(&h, &v, "second", 200).await;
    assert_ne!(first["objectId"], other["objectId"]);
    assert_eq!(first["viewId"], v["viewId"]);
    assert_ne!(first["path"], other["path"]);
    let path = std::path::Path::new(first["path"].as_str().unwrap());
    assert_eq!(path.file_name().unwrap(), "中 a.txt");
    assert_eq!(std::fs::read(path).unwrap(), b"first");
    assert_eq!(h.count(), 0);
}
async fn upload(h: &Harness, v: &Value, body: &str, status: u16) -> Value {
    let mut req = req_raw("POST", UPLOAD, Some(&h.cookie), Some(body));
    req.headers_mut().insert(
        "x-antigravity-expected-binding",
        v["binding"].as_str().unwrap().parse().unwrap(),
    );
    let r = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), status);
    assert_eq!(r.headers()["cache-control"], "no-store");
    serde_json::from_str(&body_string(r).await).unwrap_or(Value::Null)
}

#[tokio::test]
async fn agy_p4_t19_revoked() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    h.fixture().attach.store(false, Ordering::Release);
    upload(&h, &v, "blocked", 403).await;
    let denied = h.call(VIEW, None, 200).await;
    h.fixture().attach.store(true, Ordering::Release);
    upload(&h, &denied, "blocked", 403).await;
    assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
    let rt = h.rt.clone();
    *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |_| rt.close()));
    upload(&h, &v, "closed", 409).await;
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("SELECT count(*) FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
}

#[cfg(unix)]
#[tokio::test]
async fn agy_p4_t19_replaced() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let (tx, rx) = std::sync::mpsc::channel();
    *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |path| {
        std::fs::remove_file(path).unwrap();
        std::fs::write(path, "user").unwrap();
        tx.send(path.to_owned()).unwrap();
    }));
    upload(&h, &v, "user", 409).await;
    assert_eq!(std::fs::read(rx.try_recv().unwrap()).unwrap(), b"user");
}

#[tokio::test]
async fn agy_p4_t19_limit_and_stream() {
    use crate::remote::attachments::MAX_ATTACHMENT_BYTES as MAX;
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let ok = upload(&h, &v, &"a".repeat(MAX), 200).await;
    assert_eq!(ok["size"], MAX);
    for (declared, expected_reads, status) in
        [(Some(MAX + 1), 0, 413), (None, 2, 413), (Some(3), 1, 400)]
    {
        let mut req = req_raw("POST", UPLOAD, Some(&h.cookie), None);
        req.headers_mut().insert(
            "x-antigravity-expected-binding",
            v["binding"].as_str().unwrap().parse().unwrap(),
        );
        if let Some(len) = declared {
            req.headers_mut().insert("content-length", len.into());
        }
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polled = reads.clone();
        let sizes = if status == 400 {
            vec![1]
        } else {
            vec![MAX, 1, 1]
        };
        *req.body_mut() =
            Body::from_stream(futures::stream::iter(sizes.into_iter().map(move |n| {
                polled.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0; n]))
            })));
        let r = h.app.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), status);
        assert_eq!(reads.load(Ordering::SeqCst), expected_reads);
    }
    assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn agy_p4_t19_reject_before_body() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    for path in [
        UPLOAD.replace("agy:cli", "agy:app"),
        UPLOAD.replace("agy:cli", "agy:history"),
        format!("{UPLOAD}&path=bad"),
        format!("{UPLOAD}&agent_type=claude"),
        UPLOAD.replace("agent_type", "agentType"),
        UPLOAD.replace("antigravity_cli", "opencode_native"),
        UPLOAD.into(),
    ] {
        let mut req = req_raw("POST", &path, Some(&h.cookie), None);
        req.headers_mut().append(
            "x-antigravity-expected-binding",
            v["binding"].as_str().unwrap().parse().unwrap(),
        );
        if path == UPLOAD {
            req.headers_mut()
                .append("x-antigravity-expected-binding", "other".parse().unwrap());
        }
        *req.body_mut() = Body::from_stream(futures::stream::once(async {
            panic!("unauthorized upload polled");
            #[allow(unreachable_code)]
            Ok::<_, std::io::Error>(axum::body::Bytes::new())
        }));
        assert!(h
            .app
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_client_error());
    }
    assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn agy_p4_t19_object_ownership() {
    use crate::database::dao::antigravity_control as dao;
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let file = upload(&h, &v, "owned", 200).await;
    let id = file["objectId"].as_str().unwrap().to_owned();
    let mut data = send_from(&v);
    data["objectIds"] = json!([id]);
    h.fixture().attach.store(false, Ordering::Release);
    h.call(POST, Some(&data.to_string()), 403).await;
    assert_eq!(h.count(), 0);
    h.state.store.with(|c| {
        let (device, scope, stamp, expires): (String, String, String, i64) = c
            .query_row(
                "SELECT device,scope,view_stamp,expires_ms FROM agy_uploads WHERE object_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        let claim = |action: &str, view: &str, now: i64, commit: bool| -> rusqlite::Result<()> {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let row = dao::NewAction {
                device: device.clone(),
                device_name: String::new(),
                host: TEST_HOST_ID.into(),
                action: action.into(),
                session: SID.into(),
                scope: scope.clone(),
                view: stamp.clone(),
                kind: "send".into(),
                fingerprint: dao::digest("test", &[action]),
                phase: "queued".into(),
                created_ms: now,
            };
            assert_eq!(dao::reserve_tx(&tx, &row)?, dao::Reservation::Fresh);
            dao::claim_uploads_tx(&tx, &row, view, std::slice::from_ref(&id), now)?;
            dao::enqueue(
                &tx,
                &row,
                &json!({"text":"test","objectIds":[id]}).to_string(),
            )?;
            if commit {
                tx.commit()?
            }
            Ok(())
        };
        assert!(claim("expired", &stamp, expires, true).is_err());
        assert!(claim("wrong", "wrong", expires - 1, true).is_err());
        claim("rollback", &stamp, expires - 1, false).unwrap();
        claim("owner", &stamp, expires - 1, true).unwrap();
        assert!(claim("second", &stamp, expires - 1, true).is_err());
        assert_eq!(
            c.query_row("SELECT owner_action FROM agy_uploads", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "owner"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_outbox", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    });
}

#[cfg(unix)]
#[tokio::test]
async fn agy_p4_t19_root_and_rollback() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let root = h.fixture().target.lock().unwrap().peer.cwd.clone();
    let moved = root.with_extension("moved");
    let original = root.clone();
    let dest = moved.clone();
    *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |path| {
        let rel = path.strip_prefix(&original).unwrap();
        std::fs::rename(&original, &dest).unwrap();
        std::fs::create_dir_all(original.join(rel).parent().unwrap()).unwrap();
        std::fs::write(original.join(rel), "foreign").unwrap();
    }));
    upload(&h, &v, "test", 409).await;
    let locate = |project: &std::path::Path| {
        std::fs::read_dir(project.join(".tuvis-attachments"))
            .unwrap()
            .flatten()
            .find(|e| e.file_name() != ".staging")
            .unwrap()
            .path()
            .join("中 a.txt")
    };
    assert!(!locate(&moved).exists());
    assert_eq!(std::fs::read(locate(&root)).unwrap(), b"foreign");
    std::fs::remove_dir_all(moved).unwrap();
}

#[tokio::test]
async fn agy_p4_t19_audit_rollback() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    h.state.store.with(|c|c.execute_batch("CREATE TRIGGER discard_upload BEFORE INSERT ON write_audit BEGIN SELECT RAISE(IGNORE); END;").unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    *h.fixture().before_issue.lock().unwrap() =
        Some(Box::new(move |path| tx.send(path.to_owned()).unwrap()));
    upload(&h, &v, "rollback", 503).await;
    assert!(!rx.try_recv().unwrap().exists());
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("SELECT count(*) FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
}

#[tokio::test]
async fn agy_p4_t19_two_conversations() {
    let h = Harness::with_upload();
    let first = h.call(VIEW, None, 200).await;
    let a = upload(&h, &first, "a", 200).await;
    let sid = "agy:cli:100:17:b";
    let root = h.fixture().target.lock().unwrap().peer.cwd.clone();
    let transcript = root.join("brain/b").join(transcript::LOG);
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        transcript,
        "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"other\"}\n",
    )
    .unwrap();
    *h.current_sid.lock().unwrap() = sid.into();
    h.fixture().target.lock().unwrap().peer.root = "b".into();
    upload(&h, &first, "stale", 409).await;
    let second = h.call(&VIEW.replace(SID, sid), None, 200).await;
    let mut req = req_raw(
        "POST",
        &UPLOAD.replace(SID, sid),
        Some(&h.cookie),
        Some("b"),
    );
    req.headers_mut().insert(
        "x-antigravity-expected-binding",
        second["binding"].as_str().unwrap().parse().unwrap(),
    );
    let r = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), 200);
    let b: Value = serde_json::from_str(&body_string(r).await).unwrap();
    let folder = |v: &Value| {
        let path = std::path::Path::new(v["path"].as_str().unwrap());
        assert_eq!(
            path.parent().unwrap().parent().unwrap(),
            root.join(".tuvis-attachments")
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            if v == &a { b"a" } else { b"b" }
        );
        path.parent().unwrap().to_owned()
    };
    assert_ne!(folder(&a), folder(&b));
    assert_ne!(first["viewId"], second["viewId"]);
    assert_eq!(
        h.state.store.with(|c| c
            .query_row(
                "SELECT count(DISTINCT scope) FROM agy_uploads WHERE state='ready'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap()),
        2
    );
    assert_eq!(h.count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn agy_p4_t19_git_exclude() {
    let h = Harness::with_upload();
    let dir = h.fixture().target.lock().unwrap().peer.cwd.join(".git");
    std::fs::create_dir_all(dir.join("info")).unwrap();
    std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let v = h.call(VIEW, None, 200).await;
    for _ in 0..2 {
        assert!(upload(&h, &v, "private", 200)
            .await
            .get("excludeWarning")
            .is_none());
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("info/exclude")).unwrap(),
        ".tuvis-attachments/\n"
    );
}

fn bound_request(h: &Harness, v: &Value) -> axum::http::Request<Body> {
    let mut req = req_raw("POST", UPLOAD, Some(&h.cookie), Some("bytes"));
    req.headers_mut().insert(
        "x-antigravity-expected-binding",
        v["binding"].as_str().unwrap().parse().unwrap(),
    );
    req
}
#[tokio::test]
async fn agy_p4_t19_f1_nested_protected() {
    for staging in [true, false] {
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        let mut target = h.fixture().target.lock().unwrap().clone();
        target.host = TEST_HOST_ID.into();
        let scope = transport::binding(&target, "", &[], false).0;
        use sha2::{Digest, Sha256};
        let key: String = Sha256::digest(scope.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let protected = target.peer.cwd.join(".tuvis-attachments").join(if staging {
            ".staging".into()
        } else {
            format!("agy-{key}")
        });
        std::fs::create_dir_all(&protected).unwrap();
        let app = router_with_runtime(
            h.state.clone(),
            Arc::new(move || Ok(vec![protected.clone()])),
            h.rt.clone(),
        );
        let mut req = bound_request(&h, &v);
        *req.body_mut() = Body::from_stream(futures::stream::once(async {
            panic!("protected directory must be rejected before poll");
            #[allow(unreachable_code)]
            Ok::<_, std::io::Error>(axum::body::Bytes::new())
        }));
        assert_eq!(app.oneshot(req).await.unwrap().status(), 403);
        assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
    }
}

#[tokio::test]
async fn agy_p4_t19_f1_stop_stream() {
    use futures::StreamExt;
    for mode in 0..3 {
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        let mut req = bound_request(&h, &v);
        let rt = h.rt.clone();
        let st = h.state.clone();
        let token = v["binding"].as_str().unwrap().to_owned();
        *req.body_mut() = Body::from_stream(
            futures::stream::once(async move {
                match mode {
                    0 => rt.close(),
                    1 => rt.expire_for_test(&token),
                    _ => {
                        st.store
                            .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
                    }
                }
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"x"))
            })
            .chain(futures::stream::once(async {
                panic!("polled next chunk after revocation");
                #[allow(unreachable_code)]
                Ok::<_, std::io::Error>(axum::body::Bytes::new())
            })),
        );
        assert!(h
            .app
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_client_error());
        assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
    }
}

#[tokio::test]
async fn agy_p4_t19_f1_busy_snapshot() {
    use crate::remote::pairing::DeviceStore;
    use std::time::{Duration, Instant};
    let h = Harness::with_upload();
    let path = h._dir.path().join("file.db");
    h.state.store.with(|c| {
        c.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap()
    });
    let DeviceStore::Owned(lock) = &h.state.store else {
        panic!()
    };
    let conn = rusqlite::Connection::open(&path).unwrap();
    crate::database::connection::configure_managed_connection(&conn).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    *lock.lock().unwrap() = conn;
    let v = h.call(VIEW, None, 200).await;
    let (tx, rx) = std::sync::mpsc::channel();
    *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |file| {
        let other = rusqlite::Connection::open(path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let file = file.to_owned();
        tx.send(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            if file.exists() {
                std::fs::write(file, b"other").unwrap();
            }
            other.execute_batch("ROLLBACK").unwrap();
        }))
        .unwrap();
    }));
    let now = Instant::now();
    let response = h.app.clone().oneshot(bound_request(&h, &v)).await.unwrap();
    let elapsed = now.elapsed();
    rx.recv().unwrap().join().unwrap();
    eprintln!("writer contention elapsed {elapsed:?}");
    assert_eq!(response.status(), 503);
    assert!(elapsed < Duration::from_millis(650));
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        )
    });
}

#[tokio::test]
async fn agy_p4_t19_f1_stalled_body() {
    use futures::StreamExt;
    use std::time::Duration;
    for mode in 0..3 {
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        let mut req = bound_request(&h, &v);
        let (started, wait) = tokio::sync::oneshot::channel();
        *req.body_mut() = Body::from_stream(
            futures::stream::once(async move {
                started.send(()).unwrap();
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"x"))
            })
            .chain(futures::stream::pending()),
        );
        let response = tokio::spawn(h.app.clone().oneshot(req));
        wait.await.unwrap();
        tokio::time::sleep(Duration::from_millis(35)).await;
        match mode {
            0 => h.rt.close(),
            1 => h.rt.expire_for_test(v["binding"].as_str().unwrap()),
            _ => {
                h.state
                    .store
                    .with(|c| crate::remote::pairing::revoke_device(c, "p4-one").unwrap());
            }
        }
        let r = tokio::time::timeout(Duration::from_secs(2), response)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(r.status().is_client_error());
        assert_eq!(h.fixture().upload_writes.load(Ordering::Acquire), 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn agy_p4_t19_f1_contended_cancel_and_replace() {
    use crate::remote::pairing::DeviceStore;
    use std::time::Duration;
    for mode in 0..3 {
        let h = Harness::with_upload();
        let db = tempfile::tempdir().unwrap();
        let path = db.path().join("contention.db");
        h.state.store.with(|c| {
            c.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
                .unwrap()
        });
        let DeviceStore::Owned(lock) = &h.state.store else {
            panic!()
        };
        let conn = rusqlite::Connection::open(&path).unwrap();
        crate::database::connection::configure_managed_connection(&conn).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        *lock.lock().unwrap() = conn;
        let v = h.call(VIEW, None, 200).await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *h.fixture().before_issue.lock().unwrap() = Some(Box::new(move |file| {
            let other = rusqlite::Connection::open(path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            tx.send((file.to_owned(), other)).unwrap();
            resume.recv_timeout(Duration::from_secs(3)).unwrap();
        }));
        let job = tokio::spawn(h.app.clone().oneshot(bound_request(&h, &v)));
        let (file, other) = rx.await.unwrap();
        let cwd = h.fixture().target.lock().unwrap().peer.cwd.clone();
        let original = db.path().join("original");
        match mode {
            0 => {
                job.abort();
            }
            1 => {
                std::fs::rename(&file, &original).unwrap();
                std::fs::write(&file, "user").unwrap();
            }
            _ => {
                std::fs::rename(&cwd, &original).unwrap();
                std::fs::create_dir(&cwd).unwrap();
            }
        }
        if mode == 0 {
            while !job.is_finished() {
                tokio::task::yield_now().await;
            }
        }
        release.send(()).unwrap();
        if mode != 0 {
            assert!(!job.await.unwrap().unwrap().status().is_success());
        }
        let candidate = if mode == 2 {
            original.join(file.strip_prefix(&cwd).unwrap())
        } else {
            file.clone()
        };
        if mode == 1 {
            assert_eq!(std::fs::read(file).unwrap(), b"user")
        } else {
            for _ in 0..200 {
                if !candidate.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(!candidate.exists());
        }
        other.execute_batch("ROLLBACK").unwrap();
        h.state.store.with(|c| {
            for table in ["agy_uploads", "write_audit"] {
                assert_eq!(
                    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
            }
        });
    }
}

#[tokio::test]
async fn agy_p4_t20_file_only() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample-one", 200).await;
    let mut a = send_from(&v);
    a["text"] = json!("");
    a["objectIds"] = json!([f["objectId"]]);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
    assert_eq!(h.count(), 1);
}

#[tokio::test]
async fn agy_p4_t20_recover_relay() {
    const PADDED_DRAFT: &str = "  原稿 ";
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample-one", 200).await;
    let g = upload(&h, &v, "GIF89asample-two", 200).await;
    let mut a = send_from(&v);
    a["text"] = json!(PADDED_DRAFT);
    a["objectIds"] = json!([g["objectId"], f["objectId"]]);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    a["actionId"] = json!("steal");
    h.call(POST, Some(&a.to_string()), 409).await;
    let v = h.call(VIEW, None, 200).await;
    let edit = item_edit(&v, "takeBack");
    let got = h.call(OUT, Some(&edit), 200).await;
    assert_eq!(got["draft"]["text"], a["text"]);
    assert_eq!(got["draft"]["objectIds"], a["objectIds"]);
    assert_eq!(got["draft"]["files"][0]["isImage"], true);
    assert_eq!(got["draft"]["files"][1]["valid"], true);
    a["actionId"] = json!("again");
    a["binding"] = h.call(VIEW, None, 200).await["binding"].clone();
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "queued"
    );
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    let (_l, w) = h.run_listener();
    h.await_count(1).await;
    h.rt.close();
    w.await.unwrap();
    use sha2::{Digest, Sha256};
    let hashes = ["GIF89asample-two", "sample-one"].map(|s| {
        Sha256::digest(s)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    });
    assert_eq!(h.fixture().received.lock().unwrap()[0], hashes);
}
#[tokio::test]
async fn agy_p4_t20_invalid_file() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in 0..4 {
        let h = Harness::with_upload();
        *h.fixture().queue.lock().unwrap() = true;
        *h.busy.lock().unwrap() = mode >= 2;
        let v = h.call(VIEW, None, 200).await;
        let f = upload(&h, &v, "sample-one", 200).await;
        let path = std::path::PathBuf::from(f["path"].as_str().unwrap());
        let mut a = send_from(&v);
        a["objectIds"] = json!([f["objectId"]]);
        match mode {
            0 => {
                *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
                    std::fs::write(path, "sample-two").unwrap()
                }));
                assert_eq!(
                    h.call(POST, Some(&a.to_string()), 200).await["state"],
                    "notSent"
                );
            }
            1 => {
                *h.fixture().before_guard.lock().unwrap() = Some(Box::new(move || {
                    std::fs::write(path, "sample-two").unwrap()
                }));
                h.call(POST, Some(&a.to_string()), 409).await;
            }
            _ => {
                assert_eq!(
                    h.call(POST, Some(&a.to_string()), 200).await["state"],
                    "queued"
                );
                if mode == 2 {
                    std::fs::remove_file(path).unwrap();
                } else {
                    h.state.store.with(|c| {
                        c.execute("UPDATE agy_uploads SET expires_ms=1", [])
                            .unwrap()
                    });
                }
                *h.busy.lock().unwrap() = false;
                h.complete(0);
                let (_l, w) = h.run_listener();
                h.tick().await;
                let v = h.call(VIEW, None, 200).await;
                let got = h.call(OUT, Some(&item_edit(&v, "takeBack")), 200).await;
                assert_eq!(got["draft"]["files"][0]["valid"], false);
                assert_eq!(got["draft"]["text"], a["text"]);
                h.rt.close();
                w.await.unwrap();
            }
        }
        assert_eq!(h.count(), 0);
    }
}
#[tokio::test]
async fn agy_p4_t20_bytes_and_tag() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample-one", 200).await;
    let mut a = send_from(&v);
    a["text"] = json!("<FiLe path=\"example\">");
    h.call(POST, Some(&a.to_string()), 400).await;
    a["objectIds"] = json!([f["objectId"]]);
    let padding = 32768 - format!("\n<file path=\"{}\">", f["path"].as_str().unwrap()).len();
    a["text"] = json!("a".repeat(padding + 1));
    h.call(POST, Some(&a.to_string()), 400).await;
    a["actionId"] = json!("exact");
    a["text"] = json!("a".repeat(padding));
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
}

#[tokio::test]
async fn agy_p4_t20_actual_read_page_and_preview() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (text, values) in [
        ("图片", vec!["GIF89aone"]),
        ("文档", vec!["doc-two"]),
        ("混合", vec!["doc-three", "GIF89afour"]),
        ("", vec!["GIF89afive", "doc-six"]),
    ] {
        let h = Harness::with_upload();
        let view = h.call(VIEW, None, 200).await;
        let mut action = send_from(&view);
        let mut paths = vec![];
        let mut ids = vec![];
        let mut expected = text.to_string();
        for value in &values {
            let f = upload(&h, &view, value, 200).await;
            let tag = if value.starts_with("GIF89a") {
                "image"
            } else {
                "file"
            };
            let path = f["path"].as_str().unwrap().to_owned();
            if !expected.is_empty() {
                expected.push('\n')
            }
            expected.push_str(&format!("<{tag} path=\"{path}\">"));
            paths.push(path);
            ids.push(f["objectId"].clone());
        }
        action["text"] = json!(text);
        action["objectIds"] = json!(ids);
        assert_eq!(
            h.call(POST, Some(&action.to_string()), 200).await["state"],
            "applied"
        );
        let files = paths
            .iter()
            .zip(&values)
            .map(|(p, v)| (p.as_str(), v.as_bytes()))
            .collect::<Vec<_>>();
        crate::remote::content::antigravity::assert_issued_files(
            &h.fixture().dir,
            &expected,
            &files,
        );
    }
}

#[tokio::test]
async fn agy_p4_t20_f1_send_only() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let v = h.call(VIEW, None, 200).await;
    h.call(POST, Some(&send_from(&v).to_string()), 200).await;
    let after = h.call(VIEW, None, 200).await;
    assert_eq!(after["allowed"], json!([]));
    assert_eq!(after["viewId"], v["viewId"]);
    assert_eq!(h.call(GET, None, 200).await["state"], "applied");
    assert_eq!(h.count(), 1);
}
#[tokio::test]
async fn agy_p4_t20_f1_revoke() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample", 200).await;
    let mut a = send_from(&v);
    a["objectIds"] = json!([f["objectId"]]);
    h.fixture().attach.store(false, Ordering::Release);
    h.call(POST, Some(&a.to_string()), 403).await;
    assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
    h.fixture().attach.store(true, Ordering::Release);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "notSent"
    );
    assert_eq!(h.count(), 0);
    a["actionId"] = json!("new");
    a["objectIds"] = json!([]);
    assert_eq!(
        h.call(POST, Some(&a.to_string()), 200).await["state"],
        "applied"
    );
}
#[tokio::test]
async fn agy_p4_t20_f1_budget() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    for _ in 0..16 {
        upload(&h, &v, "sample", 200).await;
    }
    let next = h.call(VIEW, None, 200).await;
    for _ in 0..4 {
        upload(&h, &next, "sample", 200).await;
    }
    upload(&h, &next, "sample", 429).await;
    assert_eq!(
        h.call(POST, Some(&send_from(&next).to_string()), 200).await["state"],
        "applied"
    );
}
#[tokio::test]
async fn agy_p4_t20_f1_final_file() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample", 200).await;
    let g = upload(&h, &v, "GIF89aother", 200).await;
    let mut a = send_from(&v);
    a["objectIds"] = json!([f["objectId"], g["objectId"]]);
    *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(g["path"].as_str().unwrap(), "changed").unwrap()
    }));
    let r = h.call(POST, Some(&a.to_string()), 200).await;
    assert_eq!(r["state"], "notSent");
    assert_eq!(r["invalidAttachment"], 1);
    assert_eq!(h.call(GET, None, 200).await, r);
    assert_eq!(h.count(), 0);
}
async fn blocked_reads(revoke: bool) {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::with_upload();
    *h.fixture().queue.lock().unwrap() = true;
    *h.busy.lock().unwrap() = true;
    let v = h.call(VIEW, None, 200).await;
    let f = upload(&h, &v, "sample", 200).await;
    let g = upload(&h, &v, "other", 200).await;
    let mut a = send_from(&v);
    a["objectIds"] = json!([f["objectId"], g["objectId"]]);
    h.call(POST, Some(&a.to_string()), 200).await;
    a["actionId"] = json!("second");
    a["objectIds"] = json!([]);
    h.call(POST, Some(&a.to_string()), 200).await;
    if revoke {
        h.fixture().attach.store(false, Ordering::Release)
    } else {
        std::fs::remove_file(g["path"].as_str().unwrap()).unwrap()
    }
    h.fixture().reads.store(0, Ordering::Release);
    *h.busy.lock().unwrap() = false;
    h.complete(0);
    let (_l, w) = h.run_listener();
    h.tick().await;
    h.tick().await;
    h.rt.close();
    w.await.unwrap();
    assert_eq!(h.count(), 0);
    assert_eq!(
        h.fixture().reads.load(Ordering::Acquire),
        if revoke { 0 } else { 2 }
    );
}
#[tokio::test]
async fn agy_p4_t20_f1_blocked() {
    blocked_reads(false).await
}
#[tokio::test]
async fn agy_p4_t20_f1_revoke_reads() {
    blocked_reads(true).await
}

#[tokio::test]
async fn agy_p4_t28_selected_attachment_stays_with_source() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for path in ["native", "afterStop"] {
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        let file = upload(&h, &v, "selected", 200).await;
        *h.fixture().queue.lock().unwrap() = true;
        h.stop_request().await;
        let v = h.call(VIEW, None, 200).await;
        let mut a = send_from(&v);
        a["objectIds"] = json!([file["objectId"]]);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
        *h.fixture().stop.native.lock().unwrap() = path == "native";
        *h.fixture().stop.after_stop.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"jump","kind":"steer","turn":v["turn"],"path":path,"revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][0]["itemId"]});
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
        assert_eq!(h.fixture().received.lock().unwrap().len(), 1);
        h.state.store.with(|c| {
            assert!(c
                .query_row(
                    "SELECT owner_action='a1' AND state!='ready' FROM agy_uploads",
                    [],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap())
        });
        if path == "native" {
            *h.busy.lock().unwrap() = false;
            h.complete(0);
            let v = h.call(VIEW, None, 200).await;
            assert_eq!(v["outbox"]["waiting"], false, "{v}");
            assert!(v["allowed"].as_array().unwrap().contains(&json!("send")));
        }
    }
}

#[tokio::test]
async fn agy_p4_t28_r1_read_boundary() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in [
        "native", "revoke", "expire", "replace", "latePath", "lateFile",
    ] {
        let path = if mode == "native" {
            "native"
        } else {
            "afterStop"
        };
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        let file = upload(&h, &v, "selected", 200).await;
        *h.fixture().queue.lock().unwrap() = true;
        h.stop_request().await;
        let v = h.call(VIEW, None, 200).await;
        let mut a = send_from(&v);
        a["objectIds"] = json!([file["objectId"]]);
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "queued"
        );
        *h.fixture().stop.native.lock().unwrap() = path == "native";
        *h.fixture().stop.after_stop.lock().unwrap() = true;
        let v = h.call(VIEW, None, 200).await;
        let a = json!({"expectedHostId":TEST_HOST_ID,"sessionId":SID,"binding":v["binding"],"actionId":"jump","kind":"steer","turn":v["turn"],"path":path,"revision":v["outbox"]["revision"],"itemId":v["outbox"]["items"][0]["itemId"]});
        let rt = h.rt.clone();
        let token = v["binding"].as_str().unwrap().to_string();
        let hook = move || {
            let f = rt.fixture.as_ref().unwrap();
            match mode {
                "expire" => rt.expire_decision_for_test(&token),
                "latePath" => *f.stop.native.lock().unwrap() = true,
                "replace" | "lateFile" => {
                    std::fs::write(file["path"].as_str().unwrap(), "changed").unwrap()
                }
                _ => f.attach.store(false, Ordering::Release),
            }
        };
        let late = matches!(mode, "expire" | "latePath" | "lateFile");
        if late {
            *h.fixture().stop.delivery_read.lock().unwrap() = Some(Box::new(hook))
        } else {
            *h.fixture().stop.after_read.lock().unwrap() = Some(Box::new(hook))
        }
        let r = h.call(POST, Some(&a.to_string()), 200).await;
        assert_eq!(r["state"], "notSent", "{mode} {r}");
        assert_eq!(
            h.fixture().stop.stopped.lock().unwrap().len(),
            usize::from(late)
        );
        assert!(h.fixture().stop.guided.lock().unwrap().is_empty());
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t29_listener_retirement() {
    let h = Harness::with_upload();
    let (listener, worker) = h.run_listener();
    let v = h.call(VIEW, None, 200).await;
    let first = upload(&h, &v, "orphan", 200).await;
    h.enqueue_busy().await;
    drop(listener);
    worker.await.unwrap();
    h.state.store.with(|c| {
        assert!(c
            .query_row("SELECT paused FROM agy_lanes", [], |r| r.get::<_, bool>(0))
            .unwrap());
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM agy_uploads WHERE state='ready' AND expires_ms>0",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    });
    assert_eq!(
        std::fs::read(first["path"].as_str().unwrap()).unwrap(),
        b"orphan"
    );
}

#[tokio::test]
async fn agy_p4_t29_single_and_all_revocation() {
    for all in [false, true] {
        let h = Harness::with_upload();
        let v = h.call(VIEW, None, 200).await;
        upload(&h, &v, "orphan", 200).await;
        h.enqueue_busy().await;
        h.state.store.with(|c| {
            let id = c
                .query_row("SELECT id FROM remote_devices LIMIT 1", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap();
            if all {
                crate::remote::revoke_agy_devices(c, None).unwrap();
            } else {
                crate::remote::revoke_agy_devices(c, Some(&id)).unwrap();
            }
            assert!(c
                .query_row("SELECT paused FROM agy_lanes", [], |r| r.get::<_, bool>(0))
                .unwrap());
            assert_eq!(
                c.query_row("SELECT expires_ms FROM agy_uploads", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        });
    }
}

#[tokio::test]
async fn agy_p4_t29_tool_cycle() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "orphan", 200).await;
    h.enqueue_busy().await;
    h.state.store.with(|c| {
        for enabled in [false, true] {
            crate::database::dao::agent_tool::set_tool_enabled_conn(c, "antigravity", enabled);
        }
        assert!(c
            .query_row("SELECT paused FROM agy_lanes", [], |r| r.get::<_, bool>(0))
            .unwrap());
        assert_eq!(
            c.query_row("SELECT expires_ms FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    });
}

#[tokio::test]
async fn agy_p4_t29_listener_without_provider() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "orphan", 200).await;
    h.paused_head().await;
    h.idle_proof();
    let page = h.call(VIEW, None, 200).await;
    h.call(OUT, Some(&relay_edit(&page, "confirmed", "resume")), 200)
        .await;
    let listener = crate::remote::antigravity_control::runtime::Listener(Arc::new(Runtime::new()));
    assert!(listener.start(h.state.clone()).is_none());
    let app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), listener.0.clone());
    // 无原生提供者且合成窗口在操作系统上不存在，不能凭测试 SID 获得资格。
    let mut a = send_from(&v);
    a["actionId"] = json!("no-provider");
    let body = a.to_string();
    let negative = check(&app, POST, Some(&h.cookie), Some(&body), 403).await;
    assert_eq!(negative["error"], "antigravity_read_only");
    drop(listener);
    h.rt.close();
    h.state.store.with(|c| {
        assert!(c
            .query_row("SELECT paused FROM agy_lanes", [], |r| r.get::<_, bool>(0))
            .unwrap());
        assert_eq!(
            c.query_row("SELECT expires_ms FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    });
}

#[tokio::test]
async fn agy_p4_t29_host_disable_retires_tickets() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let (listener, worker) = h.run_listener();
    let body = h.action().await;
    h.enabled.store(false, Ordering::Release);
    assert!(h.call(VIEW, None, 200).await.get("binding").is_none());
    h.enabled.store(true, Ordering::Release);
    let response = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(&body.to_string()),
        ))
        .await
        .unwrap();
    assert_eq!(h.count(), 0);
    assert!(matches!(response.status().as_u16(), 403 | 409));
    drop(listener);
    worker.await.unwrap();
}

#[tokio::test]
async fn agy_p4_t29_check_scope() {
    let h = Harness::new();
    let a = h.call(VIEW, None, 200).await;
    let scope = a["checkScope"].as_str().unwrap();
    assert_eq!(scope.len(), 64);
    assert!(scope.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(a["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
    let cookie = paired_cookie(&h.state, "another");
    assert_ne!(
        a["checkScope"],
        check(&h.app, VIEW, Some(&cookie), None, 200).await["checkScope"]
    );
    h.state.store.with(|c| {
        c.execute(
            "UPDATE remote_devices SET first_paired_at=first_paired_at-1 WHERE id='p4-one'",
            [],
        )
        .unwrap()
    });
    assert_ne!(a["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
}

#[test]
fn agy_p4_t29_startup_is_not_handover() {
    let store = crate::remote::pairing::DeviceStore::memory();
    store.with(|c| {
        use crate::database::dao::antigravity_control as ledger;
        c.execute_batch("INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms)
            VALUES('d','h','reserved','s','scope','stop','fp','reserved',1),
            ('d','h','inflight','s','scope','stop','fp','dispatching',1),
            ('d','h','accepted','s','scope','stop','fp','accepted',1);
            INSERT INTO agy_turn_epoch VALUES('h','scope',17);
            INSERT INTO agy_steer VALUES('d','h','accepted','a',1,'afterStop','ready',1);").unwrap();
        let phase = |action:&str| ledger::phase(c,("d","h",action)).unwrap();
        ledger::listener_change(c,1,true).unwrap();
        ledger::listener_change(c,2,true).unwrap();
        assert_eq!(phase("reserved"),"reserved");
        assert_eq!(phase("inflight"),"dispatching");
        assert_eq!(phase("accepted"),"accepted");
        assert_eq!(c.query_row("SELECT stage FROM agy_steer",[],|r|r.get::<_,String>(0)).unwrap(),"held");
        assert!(ledger::primary_start(c).unwrap());
        assert!(ledger::primary_start(c).unwrap());
        assert_eq!(phase("reserved"),"notSent");
        assert_eq!(phase("inflight"),"unknown");
        assert_eq!(phase("accepted"),"unknown");
        assert!(!ledger::owns_listener(c,2).unwrap());
        assert_eq!(c.query_row("SELECT generation FROM agy_turn_epoch",[],|r|r.get::<_,i64>(0)).unwrap(),17);
    });
}

#[tokio::test]
async fn agy_p4_t29_r1_original_receipt_after_handover() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for delayed in [false, true] {
        let mut h = Harness::new();
        let (l, w) = h.run_listener();
        h.fixture().delayed.store(delayed, Ordering::Release);
        let a = h.action().await;
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            if delayed { "unknown" } else { "applied" }
        );
        *h.fixture().queue.lock().unwrap() = true;
        let mut b = send_from(&h.call(VIEW, None, 200).await);
        b["actionId"] = json!("b");
        b["queueOnly"] = json!(true);
        assert_eq!(
            h.call(POST, Some(&b.to_string()), 200).await["state"],
            "queued"
        );
        drop(l);
        w.await.unwrap();
        let links = h.fixture().links.lock().unwrap().clone();
        h.rt = Arc::new(super::pending_tests::shared_runtime(&h));
        h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
        *h.fixture().queue.lock().unwrap() = true;
        let (l, w) = h.run_listener();
        if delayed {
            assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        }
        // 同一模拟原窗沿用原始事件计数，后续记录不能重用第一条的原生序号。
        h.fixture()
            .count
            .store(links.len() as u64, Ordering::Release);
        *h.fixture().links.lock().unwrap() = links;
        assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        h.complete(1);
        h.tick().await;
        assert!(h.state.store.with(|c| c
            .query_row("SELECT waiting_action IS NULL FROM agy_lanes", [], |r| r
                .get::<_, bool>(
                0
            ))
            .unwrap()));
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(v["outbox"]["paused"], true);
        assert_eq!(h.count(), 1);
        h.call(OUT, Some(&relay_edit(&v, "manual", "resume")), 200)
            .await;
        h.await_count(2).await;
        h.tick().await;
        assert_eq!(h.count(), 2);
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t29_r1_same_fingerprint() {
    use crate::remote::pairing;
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "orphan", 200).await;
    let first = h.state.store.with(|c| {
        c.query_row(
            "SELECT first_paired_at FROM remote_devices WHERE id='p4-one'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    });
    h.state
        .store
        .with(|c| pairing::touch_device(c, "p4-one", first + 10));
    assert_eq!(v["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
    h.state.store.with(|c| {
        let new = pairing::NewDevice {
            id: "next".into(),
            name: String::new(),
            ua: "ua-p4-one".into(),
            origin_ip: "ip-p4-one".into(),
            via: String::new(),
            paired_at: first,
        };
        assert_eq!(pairing::persist_device(c, &new).unwrap(), "p4-one");
        assert_eq!(
            c.query_row("SELECT device FROM agy_authorizations", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            crate::database::dao::antigravity_control::device_key("p4-one")
        );
        assert_eq!(
            c.query_row(
                "SELECT first_paired_at FROM remote_devices WHERE id='p4-one'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            first
        );
    });
    assert_ne!(v["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
    h.state.store.with(|c| {
        assert_eq!(
            c.query_row("SELECT expires_ms FROM agy_uploads", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        )
    });
}

#[tokio::test]
async fn agy_p4_t29_r1_no_observation_tool_cycle() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let h = Harness::new();
    let a = h.action().await;
    h.state.store.with(|c| {
        for on in [false, true] {
            crate::database::dao::agent_tool::set_tool_enabled_conn(c, "antigravity", on)
        }
    });
    let _ = h
        .app
        .clone()
        .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
        .await
        .unwrap();
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t29_r1_revoke_survives_cleanup_failure() {
    let h = Harness::with_upload();
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "orphan", 200).await;
    h.state.store.with(|c|{
        c.execute_batch("CREATE TRIGGER stop_expiry BEFORE UPDATE ON agy_uploads BEGIN SELECT RAISE(ABORT,'blocked'); END").unwrap();
        assert_eq!(crate::remote::revoke_agy_devices(c,Some("p4-one")).unwrap(),1);
        assert_eq!(crate::remote::pairing::device_count(c),0);
    });
}

#[tokio::test]
async fn agy_p4_t29_r1_start_busy_and_close() {
    use crate::remote::antigravity_control::runtime::Listener;
    use crate::remote::pairing::DeviceStore;
    for close in [false, true] {
        let h = Harness::new();
        let DeviceStore::Owned(lock) = h.state.store.clone() else {
            panic!()
        };
        let (ready, entered) = tokio::sync::oneshot::channel();
        let other = std::thread::spawn(move || {
            let _hold = lock.lock().unwrap();
            let _ = ready.send(());
            std::thread::sleep(std::time::Duration::from_millis(65));
        });
        entered.await.unwrap();
        let listener = Listener(h.rt.clone());
        let rt = h.rt.clone();
        let (start, ()) = tokio::join!(listener.start_bound(h.state.clone()), async move {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            if close {
                rt.close();
            }
        });
        other.join().unwrap();
        assert_eq!(start.is_ok(), !close);
        drop(listener);
        if let Ok(Some(worker)) = start {
            worker.await.unwrap();
        }
    }
}

#[tokio::test]
async fn agy_p4_t29_r1_delivery_check_only() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for restart in [false, true] {
        let mut h = Harness::new();
        let (_, a) = h.jump_request("afterStop").await;
        h.fixture().delayed.store(true, Ordering::Release);
        let (l, w) = h.run_listener();
        let result = h.call(POST, Some(&a.to_string()), 200).await;
        assert_eq!(result["state"], "unknown");
        assert_eq!(h.count(), 1);
        drop(l);
        w.await.unwrap();
        if restart {
            h.state.store.with(|c| {
                assert!(crate::database::dao::antigravity_control::primary_start(c).unwrap())
            });
        }
        let links = h.fixture().links.lock().unwrap().clone();
        h.rt = Arc::new(super::pending_tests::shared_runtime(&h));
        h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
        *h.fixture().links.lock().unwrap() = links;
        let (l, w) = h.run_listener();
        let born = h.fixture().target.lock().unwrap().peer.service.born;
        h.fixture().target.lock().unwrap().peer.service.born = born + 1;
        assert_eq!(h.call(GET, None, 200).await["state"], "unknown");
        h.fixture().target.lock().unwrap().peer.service.born = born;
        for _ in 0..2 {
            assert_eq!(h.call(GET, None, 200).await["state"], "applied");
        }
        assert_eq!(h.count(), 0);
        assert!(h.fixture().stop.stopped.lock().unwrap().is_empty());
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t29_r1_short_writer_at_start() {
    use crate::remote::antigravity_control::runtime::Listener;
    let h = Harness::new();
    let db = h._dir.path().join("startup.sqlite");
    h.state
        .store
        .with(|c| c.execute("VACUUM INTO ?1", [db.to_str().unwrap()]).unwrap());
    let crate::remote::pairing::DeviceStore::Owned(lock) = &h.state.store else {
        panic!()
    };
    *lock.lock().unwrap() = rusqlite::Connection::open(&db).unwrap();
    let external = rusqlite::Connection::open(&db).unwrap();
    external.execute_batch("BEGIN IMMEDIATE").unwrap();
    let listener = Listener(Arc::new(Runtime::new()));
    let (result, ()) = tokio::join!(listener.start_bound(h.state.clone()), async {
        tokio::time::sleep(std::time::Duration::from_millis(55)).await;
        external.execute_batch("ROLLBACK").unwrap();
    });
    assert!(result.unwrap().is_none());
    assert!(h.state.store.with(
        |c| crate::database::dao::antigravity_control::owns_listener(c, listener.0.epoch).unwrap()
    ));
    drop(listener);
}

fn t29_cycle(state: &RemoteState, on: bool) {
    state.store.with(|c| {
        crate::database::dao::agent_tool::set_tool_enabled_conn(c, "antigravity", on);
        assert_eq!(
            crate::database::dao::agent_tool::get_tool_enabled_checked_conn(c, "antigravity")
                .unwrap(),
            on
        );
    });
}

#[tokio::test]
async fn agy_p4_t29_r2_last_gate() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for relay in [false, true] {
        let h = Harness::new();
        let st = h.state.clone();
        *h.fixture().before_submit.lock().unwrap() = Some(Box::new(move || {
            t29_cycle(&st, false);
            t29_cycle(&st, true);
        }));
        let worker = if relay {
            h.enqueue_busy().await;
            h.complete(0);
            let worker = h.run_listener();
            h.tick().await;
            Some(worker)
        } else {
            let a = h.action().await;
            let _ = h
                .app
                .clone()
                .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
                .await
                .unwrap();
            None
        };
        assert!(h.fixture().before_submit.lock().unwrap().is_none());
        assert_eq!(h.count(), 0);
        assert_eq!(h.call(GET, None, 200).await["state"], "notSent");
        if let Some((l, w)) = worker {
            drop(l);
            w.await.unwrap();
        } else {
            let mut fresh = h.action().await;
            fresh["actionId"] = json!("new");
            assert_eq!(
                h.call(POST, Some(&fresh.to_string()), 200).await["state"],
                "applied"
            );
            assert_eq!(h.count(), 1);
        }
    }
}

#[tokio::test]
async fn agy_p4_t29_r2_prewrite() {
    let h = Harness::with_upload();
    let old = h.call(VIEW, None, 200).await;
    t29_cycle(&h.state, false);
    t29_cycle(&h.state, true);
    upload(&h, &old, "blocked", 409).await;
    assert_eq!(h.rt.upload_writes.load(Ordering::Acquire), 0);
    upload(&h, &h.call(VIEW, None, 200).await, "fresh", 200).await;
    assert_eq!(h.rt.upload_writes.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn agy_p4_t29_r2_waiting_does_not_authorize_head() {
    let _lock = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for mode in ["disabled", "missing", "legacy"] {
        let h = Harness::new();
        let a = h.action().await;
        h.call(POST, Some(&a.to_string()), 200).await;
        *h.fixture().queue.lock().unwrap() = true;
        let mut b = send_from(&h.call(VIEW, None, 200).await);
        b["actionId"] = json!("B");
        b["queueOnly"] = json!(true);
        assert_eq!(
            h.call(POST, Some(&b.to_string()), 200).await["state"],
            "queued"
        );
        match mode {
            "disabled"=>t29_cycle(&h.state,false),
            "missing"=>*h.current_sid.lock().unwrap()="agy:cli:100:17:other".into(),
            _=>h.state.store.with(|c|c.execute_batch("INSERT OR REPLACE INTO agy_relay(host,scope,reason) SELECT host,scope,'targetChanged' FROM agy_lanes").unwrap())
        }
        let (l, w) = h.run_listener();
        h.tick().await;
        if mode == "disabled" {
            t29_cycle(&h.state, true);
        }
        *h.current_sid.lock().unwrap() = SID.into();
        h.tick().await;
        assert!(h.waiting());
        h.complete(1);
        h.tick().await;
        let v = h.call(VIEW, None, 200).await;
        assert_eq!(h.count(), 1);
        assert_eq!(v["outbox"]["canResume"], true, "{mode}");
        h.call(OUT, Some(&relay_edit(&v, "confirm", "resume")), 200)
            .await;
        h.await_count(2).await;
        drop(l);
        w.await.unwrap();
    }
}

#[tokio::test]
async fn agy_p4_t29_r2_no_mixed_grant() {
    let h = Harness::new();
    let v = h.call(VIEW, None, 200).await;
    let state = h.state.clone();
    *h.rt.after_view.lock().unwrap() = Some(Box::new(move || {
        paired_cookie(&state, "p4-one");
    }));
    h.call(VIEW, None, 409).await;
    assert_ne!(v["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
}

#[tokio::test]
async fn agy_p4_t29_r2_real_pair_faults() {
    for fault in ["aux", "rollback", "grant", "main", "read"] {
        let mut h = Harness::with_upload();
        let (mut st, clock) = a3_state(Some("1234"), 10, &[], &[], &[], false);
        Arc::get_mut(&mut st).unwrap().store = h.state.store.clone();
        clock.store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
        let app = router(st);
        let pair = || {
            app.clone().oneshot(pin_post(
                "203.0.113.5:51100",
                Some("localhost"),
                Some("synthetic"),
                r#"{"pin":"1234"}"#,
            ))
        };
        let r = pair().await.unwrap();
        assert_eq!(r.status(), 200);
        let id = cookie_device_id(&r);
        h.cookie = format!("mam_device={id}");
        let v = h.call(VIEW, None, 200).await;
        let obj = upload(&h, &v, "old", 200).await;
        h.state.store.with(|c|c.execute_batch(match fault{
            "aux"=>"CREATE TRIGGER fail BEFORE UPDATE OF expires_ms ON agy_uploads BEGIN SELECT RAISE(ABORT,'blocked'); END",
            "rollback"=>"CREATE TRIGGER fail BEFORE UPDATE OF expires_ms ON agy_uploads BEGIN SELECT RAISE(ROLLBACK,'blocked'); END",
            "grant"=>"CREATE TRIGGER fail BEFORE INSERT ON agy_authorizations BEGIN SELECT RAISE(ABORT,'blocked'); END",
            "main"=>"CREATE TRIGGER fail BEFORE UPDATE OF ua ON remote_devices BEGIN SELECT RAISE(ABORT,'blocked'); END",
            _=>"CREATE TRIGGER fail AFTER UPDATE OF ua ON remote_devices BEGIN DELETE FROM remote_devices WHERE id=NEW.id; END"
        }).unwrap());
        let second = pair().await.unwrap();
        if matches!(fault, "main" | "read") {
            assert!(second.status().is_server_error());
            assert!(!second.headers().contains_key("set-cookie"));
            continue;
        }
        assert_eq!(second.status(), 200);
        assert!(cookie_device_id(&second) == id);
        let host = app
            .clone()
            .oneshot(req_raw("GET", "/m/api/v1/host", Some(&h.cookie), None))
            .await
            .unwrap();
        assert_eq!(host.status(), 200);
        if fault == "grant" {
            h.call(VIEW, None, 503).await;
            h.state.store.with(|c| {
                c.execute_batch("DROP TRIGGER fail").unwrap();
                assert!(crate::database::dao::antigravity_control::primary_start(c).unwrap());
            });
            h.call(VIEW, None, 503).await;
            assert_eq!(pair().await.unwrap().status(), 200);
        }
        let new = h.call(VIEW, None, 200).await;
        assert_ne!(new["checkScope"], v["checkScope"]);
        let mut a = send_from(&new);
        a["objectIds"] = json!([obj["objectId"]]);
        let _ = h
            .app
            .clone()
            .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
            .await
            .unwrap();
        assert_eq!(h.count(), 0);
    }
}

#[tokio::test]
async fn agy_p4_t29_r2_bound_twice() {
    let h = Harness::new();
    let l = crate::remote::antigravity_control::runtime::Listener(Arc::new(Runtime::new()));
    assert!(l.start_bound(h.state.clone()).await.unwrap().is_none());
    assert!(l.start_bound(h.state.clone()).await.unwrap().is_none());
}

#[tokio::test]
async fn agy_p4_t29_r3_one_worker() {
    let h = Harness::new();
    let l = crate::remote::antigravity_control::runtime::Listener(h.rt.clone());
    let crate::remote::pairing::DeviceStore::Owned(db) = &h.state.store else {
        panic!()
    };
    let locked = db.lock().unwrap();
    // 两个装配 future 都先被轮询一次，最后才释放连接。
    let (left, right, ()) = tokio::join!(biased;
        l.start_bound(h.state.clone()), l.start_bound(h.state.clone()), async {drop(locked)}
    );
    let workers: Vec<_> = [left.unwrap(), right.unwrap()]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(workers.len(), 1);
    assert!(l.start_bound(Harness::new().state).await.is_err());
    h.tick().await;
    drop(l);
    for worker in workers {
        worker.await.unwrap();
    }
}

async fn commitment_fault(mode: &str) {
    use crate::{database::dao::antigravity_control as dao, remote::pairing};
    let mut h = Harness::with_upload();
    let (mut state, clock) = a3_state(Some("1234"), 10, &[], &[], &[], false);
    Arc::get_mut(&mut state).unwrap().store = h.state.store.clone();
    let now = chrono::Utc::now().timestamp_millis();
    clock.store(now, Ordering::Release);
    let app = router(state);
    let pair = || {
        app.clone().oneshot(pin_post(
            "203.0.113.8:51001",
            Some("localhost"),
            Some("shadow"),
            r#"{"pin":"1234"}"#,
        ))
    };
    let first = pair().await.unwrap();
    let id = cookie_device_id(&first);
    h.cookie = format!("mam_device={id}");
    let old = h.call(VIEW, None, 200).await;
    let object = upload(&h, &old, "old", 200).await;
    let expired = matches!(mode, "ignored" | "reset");
    h.state.store.with(|c| {
        if expired { pairing::touch_device(c,&id,1); }
        let fault=match mode {
            "ignored"=>"BEFORE UPDATE OF last_seen_at ON remote_devices BEGIN SELECT RAISE(IGNORE); END",
            "reset"=>"AFTER UPDATE OF last_seen_at ON remote_devices WHEN NEW.last_seen_at<>1 BEGIN UPDATE remote_devices SET last_seen_at=1 WHERE id=NEW.id; END",
            "deleted"=>"AFTER INSERT ON agy_authorizations BEGIN DELETE FROM agy_authorizations WHERE device=NEW.device; END",
            "original"=>"AFTER INSERT ON agy_authorizations BEGIN UPDATE agy_authorizations SET original=original+1 WHERE device=NEW.device; END",
            "fallback"=>"AFTER INSERT ON agy_authorizations BEGIN UPDATE agy_authorizations SET grant_id=original WHERE device=NEW.device; END",
            "release"=>"AFTER DELETE ON agy_pair_hold BEGIN DELETE FROM agy_authorizations WHERE device=OLD.device; END",
            "hold"=>"AFTER INSERT ON agy_pair_hold BEGIN DELETE FROM agy_pair_hold WHERE device=NEW.device; END",
            _=>unreachable!()
        };
        c.execute_batch(&format!("CREATE TRIGGER injected {fault}")).unwrap();
    });
    let response = pair().await.unwrap();
    if expired || mode == "hold" {
        assert!(response.status().is_server_error());
        assert!(!response.headers().contains_key("set-cookie"));
        if expired {
            assert!(!h.state.store.with(|c| pairing::device_valid(c, &id, now)));
        }
    } else {
        assert_eq!(response.status(), 200);
        assert!(cookie_device_id(&response) == id);
        h.state.store.with(|c| {
            assert!(pairing::device_valid(c, &id, now));
            assert!(dao::grant(c, &id).is_err());
        });
        h.call(VIEW, None, 503).await;
    }
    h.state.store.with(|c| {
        c.execute_batch("DROP TRIGGER injected").unwrap();
        assert!(dao::primary_start(c).unwrap());
        if !expired && mode != "hold" {
            assert!(dao::grant(c, &id).is_err());
        }
    });
    assert_eq!(pair().await.unwrap().status(), 200);
    let fresh = h.call(VIEW, None, 200).await;
    assert_ne!(fresh["checkScope"], old["checkScope"]);
    let mut a = send_from(&fresh);
    a["objectIds"] = json!([object["objectId"]]);
    let _ = h
        .app
        .clone()
        .oneshot(req_raw("POST", POST, Some(&h.cookie), Some(&a.to_string())))
        .await
        .unwrap();
    assert_eq!(h.count(), 0);
}

macro_rules! commitment_test {
    ($name:ident,$mode:literal) => {
        #[tokio::test]
        async fn $name() {
            commitment_fault($mode).await;
        }
    };
}
commitment_test!(agy_p4_t29_r3_missing, "deleted");
commitment_test!(agy_p4_t29_r3_original, "original");
commitment_test!(agy_p4_t29_r3_fallback, "fallback");
commitment_test!(agy_p4_t29_r3_release, "release");
commitment_test!(agy_p4_t29_r3_hold, "hold");
commitment_test!(agy_p4_t29_r3_ignore, "ignored");
commitment_test!(agy_p4_t29_r3_reset, "reset");

#[test]
fn agy_p4_t29_r3_first_device() {
    use crate::remote::pairing::*;
    for trigger in ["BEFORE INSERT ON remote_devices BEGIN SELECT RAISE(IGNORE); END",
        "AFTER INSERT ON remote_devices BEGIN UPDATE remote_devices SET last_seen_at=0 WHERE id=NEW.id; END"] {
        DeviceStore::memory().with(|c|{
            c.execute_batch(&format!("CREATE TRIGGER injected {trigger}")).unwrap();
            let d=NewDevice{id:"test".into(),name:"test".into(),ua:"ua".into(),origin_ip:"ip".into(),via:"local".into(),paired_at:1234};
            assert!(persist_device(c,&d).is_err());
            assert_eq!(device_count(c),0);
        });
    }
}

fn p7_file(h: &Harness, seed: bool) {
    let path = h._dir.path().join("recovery.sqlite");
    if seed {
        h.state.store.with(|c| {
            c.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
                .unwrap()
        });
    }
    let crate::remote::pairing::DeviceStore::Owned(db) = &h.state.store else {
        panic!()
    };
    let conn = rusqlite::Connection::open(path).unwrap();
    crate::database::connection::configure_managed_connection(&conn).unwrap();
    conn.busy_timeout(std::time::Duration::from_millis(900))
        .unwrap();
    *db.lock().unwrap() = conn;
}

#[tokio::test]
async fn agy_p4_t30_p7_failed_start_is_local() {
    use crate::{
        database::dao::antigravity_control as dao, remote::antigravity_control::runtime::Listener,
    };
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::with_upload();
    p7_file(&h, true);
    let old = h.call(VIEW, None, 200).await;
    upload(&h, &old, "pending", 200).await;
    h.state.store.with(|c|c.execute_batch("INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms)
        VALUES('d','h','pending','s','scope','stop','fp','reserved',1);
        CREATE TRIGGER refuse BEFORE UPDATE OF expires_ms ON agy_uploads BEGIN SELECT RAISE(ABORT,'injected'); END").unwrap());
    for _ in 0..2 {
        p7_file(&h, false);
        let result = h.state.store.with(dao::primary_start);
        let l = Listener(Arc::new(super::pending_tests::shared_runtime(&h)));
        assert!(l.start_bound(h.state.clone()).await.is_err());
        assert!(!result.unwrap());
        let peer = rusqlite::Connection::open(h._dir.path().join("recovery.sqlite")).unwrap();
        assert!(!dao::control_ready(&peer, false).unwrap());
        assert_eq!(
            dao::phase(&peer, ("d", "h", "pending")).unwrap(),
            "reserved"
        );
        assert!(!dao::owns_listener(&peer, l.0.epoch).unwrap());
        let request = send_from(&old);
        let r = h
            .app
            .clone()
            .oneshot(req_raw(
                "POST",
                POST,
                Some(&h.cookie),
                Some(&request.to_string()),
            ))
            .await
            .unwrap();
        assert!(matches!(r.status().as_u16(), 409 | 503));
        assert_eq!(h.count(), 0);
        let host = h
            .app
            .clone()
            .oneshot(req_raw("GET", "/m/api/v1/host", Some(&h.cookie), None))
            .await
            .unwrap();
        assert_eq!(host.status(), 200);
    }
    h.state.store.with(|c| {
        c.execute_batch("DROP TRIGGER refuse").unwrap();
        assert!(dao::primary_start(c).unwrap());
        assert_eq!(dao::phase(c, ("d", "h", "pending")).unwrap(), "notSent");
    });
    h.rt = Arc::new(super::pending_tests::shared_runtime(&h));
    h.app = router_with_runtime(h.state.clone(), Arc::new(|| Ok(vec![])), h.rt.clone());
    let l = Listener(h.rt.clone());
    let w = l.start_bound(h.state.clone()).await.unwrap().unwrap();
    h.call(POST, Some(&send_from(&old).to_string()), 409).await;
    let mut a = h.action().await;
    a["actionId"] = json!("new");
    for _ in 0..2 {
        assert_eq!(
            h.call(POST, Some(&a.to_string()), 200).await["state"],
            "applied"
        );
    }
    assert_eq!(h.count(), 1);
    drop(l);
    w.await.unwrap();
}

async fn p7_contended(stage: &'static str) {
    use crate::remote::pairing;
    use std::time::{Duration, Instant};
    let mut h = Harness::with_upload();
    p7_file(&h, true);
    let (mut st, clock) = a3_state(Some("1234"), 10, &[], &[], &[], false);
    Arc::get_mut(&mut st).unwrap().store = h.state.store.clone();
    clock.store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
    let app = router(st);
    let pair = || {
        app.clone().oneshot(pin_post(
            "203.0.113.9:51100",
            Some("localhost"),
            Some("p7"),
            r#"{"pin":"1234"}"#,
        ))
    };
    let first = pair().await.unwrap();
    assert_eq!(first.status(), 200);
    let id = cookie_device_id(&first);
    h.cookie = format!("mam_device={id}");
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "pending", 200).await;
    use crate::remote::language::{manual_language, set_manual_language, UiLanguage};
    h.state
        .store
        .with(|c| set_manual_language(c, &id, UiLanguage::En, 1).unwrap());
    let writer = rusqlite::Connection::open(h._dir.path().join("recovery.sqlite")).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let (done, wait) = std::sync::mpsc::channel();
    let peer = id.clone();
    let polling = Arc::new(std::sync::Mutex::new(None));
    let owner = polling.clone();
    h.state.store.with(|c| {
        pairing::arm_commit_probe(c, stage, move || {
            if stage != "revoke" {
                // 只有一个执行器 worker。提交必须在 Router 的原轮询栈中，同时普通任务仍可运行。
                assert_eq!(*owner.lock().unwrap(), Some(std::thread::current().id()));
                let (ran, seen) = std::sync::mpsc::channel();
                tokio::spawn(async move {
                    ran.send(()).unwrap();
                });
                seen.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            assert_eq!(
                pairing::device_valid(&writer, &peer, chrono::Utc::now().timestamp_millis()),
                stage != "revoke"
            );
            send.send((Instant::now(), std::thread::current().id()))
                .unwrap();
            std::thread::spawn(move || {
                let _ = wait.recv_timeout(Duration::from_secs(3));
                drop(writer);
            });
        })
    });
    if stage == "revoke" {
        assert_eq!(
            h.state
                .store
                .with(|c| crate::remote::revoke_agy_devices(c, Some(&id)))
                .unwrap(),
            1
        );
    } else {
        let request = pair();
        let r = tokio::spawn(async move {
            let mut request = Box::pin(request);
            std::future::poll_fn(|cx| {
                *polling.lock().unwrap() = Some(std::thread::current().id());
                let result = std::future::Future::poll(request.as_mut(), cx);
                *polling.lock().unwrap() = None;
                result
            })
            .await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(r.status(), 200);
        assert!(cookie_device_id(&r) == id);
    }
    let (start, thread) = recv.recv_timeout(Duration::from_secs(1)).unwrap();
    let elapsed = start.elapsed();
    done.send(()).unwrap();
    assert!(elapsed < Duration::from_millis(350), "{stage} {elapsed:?}");
    if stage != "revoke" {
        assert_ne!(thread, std::thread::current().id());
        assert_eq!(h.state.store.with(|c| manual_language(c, &id)), None);
    }
    assert_eq!(
        h.state.store.with(|c| c
            .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
            .unwrap()),
        900
    );
    let r = h
        .app
        .clone()
        .oneshot(req_raw(
            "POST",
            POST,
            Some(&h.cookie),
            Some(&send_from(&v).to_string()),
        ))
        .await
        .unwrap();
    assert!(matches!(r.status().as_u16(), 403 | 409 | 503));
    assert_eq!(h.count(), 0);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn agy_p4_t30_p7_rotate() {
    p7_contended("rotate").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn agy_p4_t30_p7_cleanup() {
    p7_contended("cleanup").await;
}
#[tokio::test]
async fn agy_p4_t30_p7_revoke() {
    p7_contended("revoke").await;
}

#[tokio::test]
async fn agy_p4_t30_p7_barrier_error() {
    use crate::database::dao::antigravity_control as dao;
    let h = Harness::new();
    p7_file(&h, true);
    let peer = rusqlite::Connection::open(h._dir.path().join("recovery.sqlite")).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE").unwrap();
    h.state.store.with(|c| {
        assert!(dao::primary_start(c).is_err());
        assert!(!dao::control_ready(c, false).unwrap());
    });
    peer.execute_batch("ROLLBACK").unwrap();
    h.call(VIEW, None, 503).await;
    assert!(h.state.store.with(dao::primary_start).unwrap());
    assert!(h.call(VIEW, None, 200).await["binding"].is_string());
}

fn p7r2_pair_request() -> axum::http::Request<axum::body::Body> {
    pin_post(
        "203.0.113.8:51100",
        Some("localhost"),
        Some("p7r2"),
        r#"{"pin":"1234"}"#,
    )
}

async fn p7r2_language(mode: &str) {
    use crate::database::dao::antigravity_control as dao;
    use crate::remote::language::{self, UiLanguage};
    let mut h = Harness::with_upload();
    let (mut st, clock) = a3_state(Some("1234"), 10, &[], &[], &[], false);
    Arc::get_mut(&mut st).unwrap().store = h.state.store.clone();
    clock.store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
    let app = router(st);
    let pair = || app.clone().oneshot(p7r2_pair_request());
    let first = pair().await.unwrap();
    let id = cookie_device_id(&first);
    h.cookie = format!("mam_device={id}");
    let v = h.call(VIEW, None, 200).await;
    upload(&h, &v, "sample", 200).await;
    let before = h.state.store.with(|c| {
        language::set_manual_language(c, &id, UiLanguage::En, 1).unwrap();
        c.execute_batch(&format!(
            "CREATE TRIGGER reject_clear BEFORE DELETE ON remote_device_language
            BEGIN SELECT RAISE({mode},'fixture'); END"
        ))
        .unwrap();
        dao::grant(c, &id).unwrap()
    });
    let response = pair().await.unwrap();
    if mode == "ROLLBACK" {
        assert_eq!(response.status(), 503);
        assert!(!response.headers().contains_key("set-cookie"));
    } else {
        assert_eq!(response.status(), 200);
        assert!(cookie_device_id(&response) == id);
    }
    h.state.store.with(|c| {
        assert!(c.is_autocommit());
        assert_eq!(language::manual_language(c, &id), Some(UiLanguage::En));
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_pair_hold", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(dao::grant(c, &id).unwrap() == before, mode == "ROLLBACK");
        assert_eq!(
            c.query_row("SELECT expires_ms>0 FROM agy_uploads", [], |r| r
                .get::<_, bool>(0))
                .unwrap(),
            mode == "ROLLBACK"
        );
        c.execute_batch("DROP TRIGGER reject_clear").unwrap();
    });
    assert_eq!(
        v["checkScope"] == h.call(VIEW, None, 200).await["checkScope"],
        mode == "ROLLBACK"
    );
    assert_eq!(pair().await.unwrap().status(), 200);
    assert_eq!(
        h.state.store.with(|c| language::manual_language(c, &id)),
        None
    );
    assert_ne!(v["checkScope"], h.call(VIEW, None, 200).await["checkScope"]);
    assert_eq!(h.count(), 0);
}

#[tokio::test]
async fn agy_p4_t30_p7r2_language_abort() {
    p7r2_language("ABORT").await;
}

#[tokio::test]
async fn agy_p4_t30_p7r2_language_rollback() {
    p7r2_language("ROLLBACK").await;
}

#[test]
fn agy_p4_t30_p7r2_cancel_before_commit() {
    use crate::{
        database::dao::antigravity_control as dao,
        remote::{
            api,
            language::{self, UiLanguage},
        },
    };
    use std::{future::Future, task::Poll, time::Duration};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (mut st, clock) = a3_state(Some("1234"), 10, &[], &[], &[], false);
        clock.store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        Arc::get_mut(&mut st).unwrap().pin_source = Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            Some("1234".into())
        });
        let first = router(st.clone())
            .oneshot(p7r2_pair_request())
            .await
            .unwrap();
        let id = cookie_device_id(&first);
        let original = st.store.with(|c| dao::grant(c, &id).unwrap());
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let occupied = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(8)).unwrap()
        });
        ready.await.unwrap();
        let mut request = Box::pin(api::pair_pin(
            axum::extract::State(st.clone()),
            axum::extract::ConnectInfo("203.0.113.8:51100".parse().unwrap()),
            p7r2_pair_request().headers().clone(),
            axum::Json(api::PairPinBody {
                pin: "1234".into(),
                name: None,
            }),
        ));
        let polled = std::future::poll_fn(|cx| Poll::Ready(request.as_mut().poll(cx))).await;
        drop(request);
        assert!(!occupied.is_finished());
        let completed = if let Poll::Ready(response) = polled {
            assert_eq!(response.status(), 200);
            assert!(cookie_device_id(&response) == id);
            true
        } else {
            false
        };
        assert_eq!(calls.load(Ordering::SeqCst), 1 + usize::from(completed));
        let baseline = st.store.with(|c| {
            assert_eq!(dao::grant(c, &id).unwrap() != original, completed);
            dao::listener_change(c, 17, true).unwrap();
            dao::listener_change(c, 18, true).unwrap();
            language::set_manual_language(c, &id, UiLanguage::En, 1).unwrap();
            dao::grant(c, &id).unwrap()
        });
        release.send(()).unwrap();
        occupied.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1 + usize::from(completed));
        st.store.with(|c| {
            assert_eq!(dao::grant(c, &id).unwrap(), baseline);
            assert_eq!(language::manual_language(c, &id), Some(UiLanguage::En));
        });
    });
}
