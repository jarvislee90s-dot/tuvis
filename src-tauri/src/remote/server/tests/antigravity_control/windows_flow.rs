//! 补充验证。测试 Router 使用合成端点，文件库、HTTP、防重和恢复走实际实现。
use super::*;
use crate::database::{
    connection::configure_managed_connection, dao::antigravity_control as ledger,
};
use crate::services::antigravity_cli_setup as setup;
use rusqlite::Connection;
use std::{path::PathBuf, time::Duration};

fn shadow() -> PathBuf {
    let root = PathBuf::from(std::env::var_os("TUVIS_P4_ROOT").unwrap())
        .canonicalize()
        .unwrap();
    let home = root.join("home").canonicalize().unwrap();
    assert_eq!(home.parent(), Some(root.as_path()));
    for key in ["HOME", "TUVIS_HOME", "USERPROFILE"] {
        assert_eq!(
            PathBuf::from(std::env::var_os(key).unwrap())
                .canonicalize()
                .unwrap(),
            home
        );
    }
    #[cfg(windows)]
    assert_ne!(dirs::home_dir().unwrap().canonicalize().unwrap(), home);
    assert_eq!(
        std::env::temp_dir().canonicalize().unwrap(),
        root.join("tmp").canonicalize().unwrap()
    );
    home
}

struct Loopback {
    origin: String,
    client: reqwest::Client,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Loopback {
    async fn start(app: axum::Router) -> Self {
        use axum::{
            extract::Request,
            middleware::{from_fn, Next},
            response::IntoResponse,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let token = format!("{:032x}", rand::random::<u128>());
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-shadow", token.parse().unwrap());
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let app = app.layer(from_fn(move |req: Request, next: Next| {
            let allowed = req
                .headers()
                .get("x-shadow")
                .is_some_and(|t| t.as_bytes() == token.as_bytes())
                && matches!(
                    req.uri().path_and_query().map(|p| p.as_str()),
                    Some(VIEW | POST | GET | "/m/api/v1/antigravity/confirm")
                );
            async move {
                if !allowed {
                    return axum::http::StatusCode::NOT_FOUND.into_response();
                }
                next.run(req).await
            }
        }));
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            origin,
            client,
            task,
        }
    }
    async fn call(&self, cookie: &str, path: &str, body: Option<&Value>, code: u16) -> Value {
        let url = format!("{}{path}", self.origin);
        let req = if let Some(body) = body {
            self.client.post(url).json(body)
        } else {
            self.client.get(url)
        };
        let response = req.header("cookie", cookie).send().await.unwrap();
        assert_eq!(response.status().as_u16(), code, "{path}");
        response.json().await.unwrap_or(Value::Null)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_r6_winflow_11_12_14_loopback_cut() {
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::Builder::new()
        .prefix("winflow-")
        .tempdir_in(shadow())
        .unwrap();
    let path = dir.path().join("flow.db");
    let h = Harness::new();
    let conn = Connection::open(&path).unwrap();
    configure_managed_connection(&conn).unwrap();
    crate::database::schema::init(&conn).unwrap();
    crate::database::migration::migrate(&conn).unwrap();
    assert!(ledger::primary_start(&conn).unwrap());
    ledger::listener_change(&conn, h.rt.epoch, true).unwrap();
    conn.execute("INSERT OR REPLACE INTO agent_tools (id,name,process_name,base_dir,enabled) VALUES ('antigravity','fixture','fixture','',1)",[]).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES('remote.host_id',?1)",
        [TEST_HOST_ID],
    )
    .unwrap();
    let crate::remote::pairing::DeviceStore::Owned(store) = &h.state.store else {
        panic!("isolated store only")
    };
    *store.lock().unwrap() = conn;
    let id = format!("shadow-{:032x}", rand::random::<u128>());
    let a = paired_cookie(&h.state, &id);
    let b = paired_cookie(&h.state, &format!("other-{:032x}", rand::random::<u128>()));
    let key = ledger::device_key(&id);
    h.state.store.with(|c| {
        setup::write_dev_grant(
            c,
            &setup::DevTestGrant {
                device_key: key.clone(),
                host_id: TEST_HOST_ID.into(),
                session_id: SID.into(),
                enabled: true,
                host_wide: false,
                updated_ms: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
        c.execute_batch(
            "CREATE TEMP TABLE winflow_cut(device TEXT PRIMARY KEY,device_row INTEGER NOT NULL)",
        )
        .unwrap();
        assert_eq!(
            c.execute(
                "INSERT INTO temp.winflow_cut SELECT ?1,rowid FROM remote_devices WHERE id=?2",
                rusqlite::params![key, id]
            )
            .unwrap(),
            1
        );
    });
    let http = Loopback::start(h.app.clone()).await;
    let send = send_from(&http.call(&a, VIEW, None, 200).await);
    let mut other = send_from(&http.call(&b, VIEW, None, 200).await);
    other["actionId"] = json!("a2");
    let _ = http.call(&a, POST, Some(&send), 200).await;
    let database = Connection::open(&path).unwrap();
    configure_managed_connection(&database).unwrap();
    let (lease, pid, born, safe) = ledger::client::current(&database)
        .unwrap()
        .expect("post-consume cut must retain original lease");
    assert!(!safe && pid.is_none() && born.is_none());
    assert_eq!(lease.device, key);
    assert_eq!(lease.action, "a1");
    assert_eq!(h.count(), 1);
    let _ = http.call(&a, POST, Some(&send), 200).await;
    let _ = http.call(&b, POST, Some(&other), 409).await;
    let _ = http.call(&b, GET, None, 404).await;
    assert_eq!(h.count(), 1);
    assert!(ledger::primary_start(&database).unwrap());
    let (same, _, _, safe) = ledger::client::current(&database).unwrap().unwrap();
    assert_eq!(same.generation, lease.generation);
    assert!(!safe);
    assert!(!lease.reconcile_owner_exited(&database).unwrap());
    assert!(ledger::client::busy(&database).unwrap());
    // 第二设备的拒绝回执可入账，不能算作另一次派发。
    let rows: (i64, i64, i64) = database.query_row(
        "SELECT count(*),sum(action='a1' AND device=?1 AND phase='unknown'),sum(action='a2' AND device=?2 AND phase='notSent') FROM agy_actions",
        rusqlite::params![key, ledger::device_key(b.trim_start_matches("mam_device="))],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(rows, (2, 1, 1));
}

// 复验独立目标的同一 DAO 步骤。便携测试不声称创建了 Windows 客户端。
#[path = "../../../../r6_windows_flow/ledger.rs"]
mod steps;

#[test]
fn agy_r6_winflow_13_14_lease_cuts() {
    for mode in ["before", "lost"] {
        let dir = tempfile::Builder::new()
            .prefix("winflow-")
            .tempdir_in(shadow())
            .unwrap();
        let path = dir.path().canonicalize().unwrap();
        steps::prepare(&path);
        let c = steps::open(&path);
        let lease = steps::arm(&c);
        if mode == "lost" {
            steps::consume(&c, &lease);
        }
        drop(c);
        let old = steps::recover(&path, mode);
        if mode == "before" {
            steps::check_late(&path, &old);
        }
    }
}
