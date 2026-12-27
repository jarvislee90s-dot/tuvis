//! Shared fixtures for WP3 backend tests. Uses only in-memory SQLite and synthetic tempdir JSONL.
#![allow(dead_code)]

use crate::database::dao::antigravity_control as ledger;
use crate::database::schema;
use crate::monitor::antigravity::transcript;
use crate::services::antigravity_control::receipt;
use crate::session::ProcessForm;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const ROOT: &str = "root-r4-wp3";
pub const HOST: &str = "host-r4-wp3";

pub fn scope_digest() -> String {
    ledger::digest("scope", &[HOST, "cli", "ws", "svc", ROOT])
}

pub fn view_digest() -> String {
    ledger::digest("view", &["win-1", "turn-1"])
}

pub fn body_digest(body: &str) -> String {
    ledger::digest("dev-body", &[body])
}

pub fn open_db() -> Connection {
    let c = Connection::open_in_memory().expect("open in-memory sqlite");
    schema::init(&c).expect("init schema");
    c
}

pub struct ActionFixture {
    pub conn: Connection,
    pub dir: tempfile::TempDir,
    pub path: PathBuf,
    pub scope: String,
    pub view: String,
    pub device: String,
    pub action: String,
    pub body: String,
}

impl ActionFixture {
    pub fn new(baseline_rows: &[Value], body: &str) -> Self {
        let conn = open_db();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("brain").join(ROOT).join(transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let baseline = render_lines(baseline_rows, false);
        std::fs::write(&path, &baseline).unwrap();

        let device = ledger::device_key("wp3-test-cookie");
        let scope = scope_digest();
        let view = view_digest();
        // 单飞表按设备、主机和动作在进程内共享，独立内存库不能复用同一动作键。
        static NEXT_ACTION: AtomicUsize = AtomicUsize::new(1);
        let action = format!("act-wp3-{}", NEXT_ACTION.fetch_add(1, Ordering::Relaxed));
        let key = (device.as_str(), HOST, action.as_str());
        let new_action = ledger::NewAction {
            device: device.clone(),
            device_name: "wp3-phone".into(),
            host: HOST.into(),
            action: action.clone(),
            session: "agy:cli:1:123:root-r4-wp3".into(),
            scope: scope.clone(),
            view: view.clone(),
            kind: "send".into(),
            fingerprint: ledger::digest("request", &[&action]),
            phase: "reserved".into(),
            created_ms: 1_700_000_000_000,
        };
        assert_eq!(
            ledger::reserve(&conn, &new_action).unwrap(),
            ledger::Reservation::Fresh
        );
        let t = receipt::Target {
            dir: dir.path(),
            root: ROOT,
            form: ProcessForm::Cli,
            scope: &scope,
            view: &view,
        };
        assert!(
            receipt::begin_if(&conn, key, &t, true, |_| Ok(true)).unwrap(),
            "begin_if must freeze watermark on valid baseline"
        );
        // begin_if already moved reserved -> dispatching (with awaitingSubmit marker).
        assert_eq!(ledger::phase(&conn, key).unwrap(), "dispatching");
        assert_eq!(receipt::readable_phase(&conn, key).unwrap(), "checking");
        ledger::record_dev_body(&conn, key, &body_digest(body)).unwrap();
        Self {
            conn,
            dir,
            path,
            scope,
            view,
            device,
            action,
            body: body.to_string(),
        }
    }

    pub fn key(&self) -> (&str, &str, &str) {
        (&self.device, HOST, &self.action)
    }

    pub fn target(&self) -> receipt::Target<'_> {
        receipt::Target {
            dir: self.dir.path(),
            root: ROOT,
            form: ProcessForm::Cli,
            scope: &self.scope,
            view: &self.view,
        }
    }

    pub fn digest(&self) -> String {
        body_digest(&self.body)
    }

    pub fn write_rows(&self, rows: &[Value]) {
        std::fs::write(&self.path, render_lines(rows, false)).unwrap();
    }

    pub fn write_rows_raw(&self, bytes: &[u8]) {
        std::fs::write(&self.path, bytes).unwrap();
    }

    pub fn append_bytes(&self, bytes: &[u8]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .unwrap();
        f.write_all(bytes).unwrap();
        f.sync_all().unwrap();
    }

    pub fn raw_phase(&self) -> String {
        ledger::phase(&self.conn, self.key()).unwrap()
    }

    pub fn reason(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT reason FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                self.key(),
                |r| r.get(0),
            )
            .unwrap()
    }

    pub fn native_ref(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT native_ref FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
                self.key(),
                |r| r.get(0),
            )
            .unwrap()
    }
}

pub fn render_lines(rows: &[Value], crlf: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for r in rows {
        out.extend_from_slice(&serde_json::to_vec(r).unwrap());
        out.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
    }
    out
}

pub fn user_row(step: u64, id: &str, content: &str) -> Value {
    json!({
        "step_index": step,
        "message_id": id,
        "type": "USER_INPUT",
        "status": "DONE",
        "conversation_id": ROOT,
        "execution_form": "cli",
        "content": content,
        "created_at": "2026-12-25T01:00:00Z"
    })
}

pub fn path_for(dir: &Path) -> PathBuf {
    dir.join("brain").join(ROOT).join(transcript::LOG)
}

/// Read `dispatch.rs` source for structural wiring checks.
pub fn dispatch_source() -> &'static str {
    include_str!("../remote/antigravity_control/dispatch.rs")
}

pub fn transport_source() -> &'static str {
    include_str!("../services/antigravity_control/transport.rs")
}
