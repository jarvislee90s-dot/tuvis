//! 安装密钥注册表测试契约。尚未接入模块树：注册表实现提供适配器后，
//! 在其测试模块中以 `mod` 引入本文件并调用 `install_key_registry_contract!(Adapter)`。
//! 适配器必须调用真实生产接口；不得在适配器中实现注册表逻辑。

use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use crate::remote::pairing::DeviceStore;
use rusqlite::Connection;

/// 每个方法的 SQL 和错误类型由实际实现适配。测试只检查公开行为。
/// `prepare` 创建测试所需 schema，不能预先创建安装密钥哨兵。
/// `seed_binding` / `binding` 只用于直接构造和读取测试夹具，不得调用凭据服务。
/// `publish` 必须将检查绑定和发布哨兵作为一个原子操作。
/// `read_key` 区分不存在 (`Ok(None)`) 与 SQLite 错误 (`Err`)。
pub(super) trait RegistryAdapter: Send + Sync + 'static {
    type Error: std::fmt::Debug;

    fn prepare(store: &DeviceStore);
    fn seed_binding(store: &DeviceStore, id: &str, payload: &[u8]);
    fn binding(store: &DeviceStore, id: &str) -> Vec<u8>;
    fn publish(store: &DeviceStore, candidate: &str) -> Result<Publish, Self::Error>;
    fn read_key(store: &DeviceStore) -> Result<Option<String>, Self::Error>;
    /// 使后续注册表读取确定性地产生 SQLite 错误，例如删除注册表表。
    fn break_registry_read(store: &DeviceStore);
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Publish {
    Won,
    Existing(String),
    RefusedExistingBindings,
}

fn store(conn: Connection) -> DeviceStore {
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    DeviceStore::Owned(Arc::new(Mutex::new(conn)))
}

fn memory_store<A: RegistryAdapter>() -> DeviceStore {
    let store = store(Connection::open_in_memory().unwrap());
    A::prepare(&store);
    store
}

pub(super) fn competing_connections_have_one_winner<A: RegistryAdapter>() {
    // 独立连接指向同一个临时文件，而非克隆同一 DeviceStore 的互斥锁。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.sqlite");
    let first = store(Connection::open(&path).unwrap());
    A::prepare(&first);
    let second = store(Connection::open(&path).unwrap());
    let barrier = Arc::new(Barrier::new(2));
    let run = |store: DeviceStore, candidate: &'static str, barrier: Arc<Barrier>| {
        std::thread::spawn(move || {
            barrier.wait();
            A::publish(&store, candidate).unwrap()
        })
    };
    let a = run(
        first.clone(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        barrier.clone(),
    );
    let b = run(
        second,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        barrier,
    );
    let results = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(results.iter().filter(|r| **r == Publish::Won).count(), 1);
    let key = A::read_key(&first).unwrap().expect("赢家必须持久化 key_id");
    assert!(
        key == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            || key == "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    let loser = results
        .iter()
        .find_map(|r| match r {
            Publish::Existing(existing) => Some(existing),
            _ => None,
        })
        .expect("另一连接必须观察已有 key_id");
    assert_eq!(loser, &key);
}

pub(super) fn existing_binding_refuses_initialization<A: RegistryAdapter>(payload: &[u8]) {
    let store = memory_store::<A>();
    A::seed_binding(&store, "binding", payload);
    assert_eq!(
        A::publish(
            &store,
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
        )
        .unwrap(),
        Publish::RefusedExistingBindings
    );
    assert_eq!(A::read_key(&store).unwrap(), None);
    assert_eq!(A::binding(&store, "binding"), payload);
}

pub(super) fn legacy_v1_binding_is_unchanged<A: RegistryAdapter>() {
    let store = memory_store::<A>();
    let legacy = br#"{ "version": 1, "opaque": "legacy" }"#;
    A::seed_binding(&store, "legacy", legacy);
    // 无论旧格式是否允许初始化，初始化不得迁移、删除或改写旧数据。
    let _ = A::publish(
        &store,
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    );
    assert_eq!(A::binding(&store, "legacy"), legacy);
}

pub(super) fn database_failure_is_not_missing_key<A: RegistryAdapter>() {
    let store = memory_store::<A>();
    assert_eq!(A::read_key(&store).unwrap(), None);
    A::break_registry_read(&store);
    assert!(A::read_key(&store).is_err(), "SQLite 错误不能转换为缺键");
    assert!(
        A::publish(
            &store,
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
        )
        .is_err(),
        "数据库错误不能触发初始化"
    );
}

/// 在实际实现的测试模块调用；确保各行为作为独立测试运行。
macro_rules! install_key_registry_contract {
    ($adapter:ty) => {
        #[test]
        fn independent_connections_publish_exactly_one_key() {
            install_key_registry_contract_tests::competing_connections_have_one_winner::<$adapter>();
        }
        #[test]
        fn v2_binding_without_sentinel_refuses_initialization() {
            install_key_registry_contract_tests::existing_binding_refuses_initialization::<$adapter>(br#"{"version":2,"opaque":"v2"}"#);
        }
        #[test]
        fn unknown_binding_without_sentinel_refuses_initialization() {
            install_key_registry_contract_tests::existing_binding_refuses_initialization::<$adapter>(b"unknown-format\0\xff");
        }
        #[test]
        fn v1_binding_remains_byte_identical() {
            install_key_registry_contract_tests::legacy_v1_binding_is_unchanged::<$adapter>();
        }
        #[test]
        fn sqlite_error_is_not_treated_as_missing_key() {
            install_key_registry_contract_tests::database_failure_is_not_missing_key::<$adapter>();
        }
    };
}
pub(super) use install_key_registry_contract;
