use multi_agents_manager_lib::remote::codex_native_queue_reader::protocol::{
    Expected, FileId, LocatedObject, MaybeAbsentObject, Nullable, Roots, SessionMetaExpectation,
};
use rusqlite::{params, Connection};
use serde_json::json;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
};

pub const THREAD: &str = "01a17628-1111-7def-8123-000000000001";
pub struct Fixture {
    pub _temp: tempfile::TempDir,
    pub roots: Roots,
    pub state: PathBuf,
    pub history: PathBuf,
    pub rollout: PathBuf,
}
pub struct WalFixture {
    pub fixture: Fixture,
    pub state_writer: Connection,
    pub history_writer: Connection,
    state_baseline: Vec<u8>,
    history_baseline: Vec<u8>,
}

impl WalFixture {
    pub fn new() -> Self {
        let fixture = Fixture::new();
        let state_writer = Connection::open(&fixture.state).unwrap();
        let history_writer = Connection::open(&fixture.history).unwrap();
        state_writer.execute_batch("DELETE FROM threads;").unwrap();
        history_writer
            .execute_batch("DELETE FROM thread_turns; DELETE FROM thread_items;")
            .unwrap();
        for db in [&state_writer, &history_writer] {
            let mode: String = db
                .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;")
                .unwrap();
        }
        let state_baseline = std::fs::read(&fixture.state).unwrap();
        let history_baseline = std::fs::read(&fixture.history).unwrap();
        state_writer
            .execute(
                "INSERT INTO threads VALUES(?1,'app',0,?2)",
                params![THREAD, text(&fixture.rollout)],
            )
            .unwrap();
        history_writer.execute_batch("BEGIN").unwrap();
        history_writer.execute("INSERT INTO thread_turns(thread_id,turn_id,rollout_ordinal,status) VALUES(?1,'turn-a',1,'completed')", [THREAD]).unwrap();
        history_writer.execute("INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) VALUES(?1,'turn-a','u1',1,0,?2,'userMessage')", params![THREAD,json!({"content":[{"type":"text","text":"HISTORY_USER_SENTINEL"}]}).to_string()]).unwrap();
        history_writer.execute("INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) VALUES(?1,'turn-a','a1',2,0,?2,'agentMessage')", params![THREAD,json!({"text":"HISTORY_ASSISTANT_SENTINEL"}).to_string()]).unwrap();
        history_writer.execute_batch("COMMIT").unwrap();
        let result = Self {
            fixture,
            state_writer,
            history_writer,
            state_baseline,
            history_baseline,
        };
        result.assert_wal_only();
        result
    }

    pub fn assert_wal_only(&self) {
        for (path, baseline) in [
            (&self.fixture.state, &self.state_baseline),
            (&self.fixture.history, &self.history_baseline),
        ] {
            assert_eq!(&std::fs::read(path).unwrap(), baseline, "主库在提交后变化");
            assert!(
                std::fs::metadata(format!("{}-wal", path.display()))
                    .unwrap()
                    .len()
                    > 32
            );
            assert!(std::fs::metadata(format!("{}-shm", path.display()))
                .unwrap()
                .is_file());
        }
    }
}

/// 静止形态夹具：主库头为 WAL 模式（18/19 = 2/2），`-wal` 存在且**为零字节**、
/// `-shm` 在场（Codex 空闲时的真实形态）。
///
/// 与 `WalFixture` 相反：`WalFixture` 让数据**只**留在未 checkpoint 的 WAL 里
/// （活跃形态）；本夹具让数据**全部**写回主库、WAL 截零。
#[allow(dead_code)]
pub struct StaticWalFixture {
    /// 先于 `inner` 声明：Rust 按声明顺序析构，连接必须先关闭，SQLite 才能
    /// 清理同名伴随文件，之后 `inner._temp` 才删除临时目录。
    state_holder: Option<Connection>,
    history_holder: Option<Connection>,
    pub inner: Fixture,
}

#[allow(dead_code)]
impl StaticWalFixture {
    /// 正例形态：两库都由**活连接**持有真实的零长 WAL 与 SQLite 写出的 SHM。
    ///
    /// 不用 `std::mem::forget` 泄漏连接：连接作为字段持有，连接存活期间
    /// `-wal`/`-shm` 名字才是稳定的。
    pub fn new() -> Self {
        let fixture = Fixture::new();
        let state_holder = init_static_wal(&fixture.state);
        let history_holder = init_static_wal(&fixture.history);
        let result = Self {
            state_holder: Some(state_holder),
            history_holder: Some(history_holder),
            inner: fixture,
        };
        result.assert_static();
        result
    }

    /// 负例形态：state 库为零长 WAL 且 **SHM 缺席**；history 库保持正例形态。
    ///
    /// 顺序要点：先让 state 连接正常关闭（SQLite 会删除伴随文件），再手工
    /// 独占新建 0 字节 `-wal`，不创建 `-shm`。
    pub fn new_without_shm() -> Self {
        let fixture = Fixture::new();
        let history_holder = init_static_wal(&fixture.history);
        drop(init_static_wal(&fixture.state));
        create_empty_wal(&fixture.state);
        let result = Self {
            state_holder: None,
            history_holder: Some(history_holder),
            inner: fixture,
        };
        result.assert_static_without_state_shm();
        result
    }

    /// 断言两库都是「主库头 2/2 + 零长 WAL + SHM 在场 + journal 缺席」。
    pub fn assert_static(&self) {
        assert_db_shape(&self.inner.state, true);
        assert_db_shape(&self.inner.history, true);
    }

    /// 断言 state 库 SHM 缺席、history 库仍是完整静止形态。
    pub fn assert_static_without_state_shm(&self) {
        assert_db_shape(&self.inner.state, false);
        assert_db_shape(&self.inner.history, true);
    }

    /// 在静止形态的 history 库里，按文件序把**一条超大 `item_json` 行**插到
    /// 两条文本哨兵之间，然后重新把数据写回主库、WAL 截零（维持静止形态）。
    ///
    /// `item_type` 决定这是正例（`imageGeneration`，不产出正文、不应拖垮整页）
    /// 还是反例（`agentMessage`，属可投影正文，超限必须整页拒绝）。
    pub fn insert_oversized_row_between_sentinels(&self, item_type: &str, payload_bytes: usize) {
        // 已有的两条文本行来自 `Fixture::new()`，这里把它们的顺序拉开：
        // 先删掉原 agentMessage 行，改成「文本(u0) → 超大行 → 文本(a9)」。
        let db = Connection::open(&self.inner.history).unwrap();
        db.execute(
            "DELETE FROM thread_items WHERE thread_id = ?1 AND item_id = 'a1'",
            [THREAD],
        )
        .unwrap();
        let big = "x".repeat(payload_bytes);
        db.execute(
            "INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) \
             VALUES(?1,'turn-a','big',2,0,?2,?3)",
            params![THREAD, big, item_type],
        )
        .unwrap();
        db.execute(
            "INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) \
             VALUES(?1,'turn-a','a9',3,0,?2,'agentMessage')",
            params![
                THREAD,
                json!({"text": "HISTORY_AFTER_BIG_SENTINEL"}).to_string()
            ],
        )
        .unwrap();
        // 重新写回主库并截零 WAL，保持「主库头 2/2 + 零长 WAL」的静止形态。
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(db);
    }

    /// 断言 state 库的 `-shm` 仍未出现（负例在子进程退出后再查一次）。
    pub fn assert_state_shm_absent(&self) {
        assert_absent(&sidecar(&self.inner.state, "-shm"), "state -shm");
    }
}

/// 把库切到 WAL 模式、关闭自动 checkpoint，并把已有数据完整写回主库。
/// 返回的连接必须继续存活（或显式 drop）以控制伴随文件的生命周期。
fn init_static_wal(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal", "fixture must run in WAL mode");
    db.execute_batch("PRAGMA wal_autocheckpoint=0;").unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    db
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 只创建 0 字节 `-wal`，不创建 `-shm`。独占新建：文件已存在即失败。
fn create_empty_wal(path: &Path) {
    let wal = sidecar(path, "-wal");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&wal)
        .unwrap_or_else(|error| panic!("create empty -wal {}: {error}", wal.display()));
}

/// 主库头 18/19 必须是 2/2；WAL 必须是普通文件且恰为 0 字节；journal 必须缺席。
/// `expect_shm` 决定 SHM 是「必须在场」还是「必须缺席」。
fn assert_db_shape(path: &Path, expect_shm: bool) {
    use std::io::Read;
    let mut header = [0u8; 100];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .unwrap_or_else(|error| panic!("read header {}: {error}", path.display()));
    assert_eq!(
        (header[18], header[19]),
        (2, 2),
        "{} must be a WAL-mode main db",
        path.display()
    );

    let wal = sidecar(path, "-wal");
    let wal_meta = std::fs::metadata(&wal)
        .unwrap_or_else(|error| panic!("stat -wal {}: {error}", wal.display()));
    assert!(wal_meta.is_file(), "-wal must be a file: {}", wal.display());
    assert_eq!(
        wal_meta.len(),
        0,
        "-wal must be zero length: {}",
        wal.display()
    );

    assert_absent(&sidecar(path, "-journal"), "journal");
    if expect_shm {
        let shm = sidecar(path, "-shm");
        let shm_meta = std::fs::metadata(&shm)
            .unwrap_or_else(|error| panic!("stat -shm {}: {error}", shm.display()));
        assert!(shm_meta.is_file(), "-shm must be a file: {}", shm.display());
    } else {
        assert_absent(&sidecar(path, "-shm"), "shm");
    }
}

/// 缺席证明：只有 `ErrorKind::NotFound` 才算缺席，访问错误不得当成缺席。
fn assert_absent(path: &Path, label: &str) {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "{label} must be provably absent: {}: {error}",
            path.display()
        ),
        Ok(_) => panic!("{label} must be absent: {}", path.display()),
    }
}

fn id(path: &Path) -> FileId {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .unwrap();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info).unwrap();
    }
    FileId {
        volume: info.dwVolumeSerialNumber,
        index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
    }
}
fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}
impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let home = temp.path().join(".codex");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let rollout = home.join("sessions").join("rollout.jsonl");
        let records = [
            json!({"type":"session_meta","payload":{"id":THREAD,"originator":"Codex Desktop","source":"app"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"ROLLOUT_SENTINEL"}]}}),
        ];
        std::fs::write(
            &rollout,
            records.iter().map(|r| format!("{r}\n")).collect::<String>(),
        )
        .unwrap();
        let state = home.join("state_5.sqlite");
        let db = Connection::open(&state).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,source TEXT,archived INTEGER,rollout_path TEXT NOT NULL)").unwrap();
        db.execute(
            "INSERT INTO threads VALUES(?1,'app',0,?2)",
            params![THREAD, text(&rollout)],
        )
        .unwrap();
        drop(db);
        let history = home.join("thread_history_1.sqlite");
        let db = Connection::open(&history).unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT NOT NULL,turn_id TEXT NOT NULL,rollout_ordinal INTEGER NOT NULL,status TEXT NOT NULL,error_json TEXT,started_at INTEGER,completed_at INTEGER,duration_ms INTEGER); CREATE TABLE thread_items(thread_id TEXT NOT NULL,turn_id TEXT NOT NULL,item_id TEXT NOT NULL,rollout_ordinal INTEGER NOT NULL,created_at_ms INTEGER NOT NULL,item_json TEXT NOT NULL,item_type TEXT NOT NULL DEFAULT '',updated_at_ordinal INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(thread_id,turn_id,item_id));").unwrap();
        db.execute("INSERT INTO thread_turns(thread_id,turn_id,rollout_ordinal,status) VALUES(?1,'turn-a',1,'completed')", [THREAD]).unwrap();
        db.execute("INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) VALUES(?1,'turn-a','u1',1,0,?2,'userMessage')", params![THREAD,json!({"content":[{"type":"text","text":"HISTORY_USER_SENTINEL"}]}).to_string()]).unwrap();
        db.execute("INSERT INTO thread_items(thread_id,turn_id,item_id,rollout_ordinal,created_at_ms,item_json,item_type) VALUES(?1,'turn-a','a1',2,0,?2,'agentMessage')", params![THREAD,json!({"text":"HISTORY_ASSISTANT_SENTINEL"}).to_string()]).unwrap();
        drop(db);
        // 测试入口的**显式启动范围**：只来自夹具配置（批准线程 + 隔离资料根 +
        // 原始 `.codex` 根），绝不从请求帧反推授权；reader 侧在开库前逐字对位。
        multi_agents_manager_lib::remote::codex_native_queue_reader::reader_client::
            set_test_reader_startup_scope(THREAD, &text(&data), &text(&home))
            .expect("fixture startup scope must be well-formed");
        Self {
            _temp: temp,
            roots: Roots {
                data_root: text(&data),
                codex_home: text(&home),
            },
            state,
            history,
            rollout,
        }
    }
    pub fn expected(&self) -> Expected {
        Expected {
            roots: self.roots.clone(),
            root_id: id(Path::new(&self.roots.codex_home)),
            state: LocatedObject {
                path: text(&self.state),
                file_id: id(&self.state),
            },
            history: MaybeAbsentObject {
                path: text(&self.history),
                file_id: Nullable(Some(id(&self.history))),
            },
            rollout: LocatedObject {
                path: text(&self.rollout),
                file_id: id(&self.rollout),
            },
            source: "app".into(),
            originator: "Codex Desktop".into(),
            session_meta: SessionMetaExpectation {
                id: THREAD.into(),
                source: Nullable(Some("app".into())),
            },
        }
    }
}
