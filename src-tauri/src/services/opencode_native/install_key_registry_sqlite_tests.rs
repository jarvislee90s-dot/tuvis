//! SQLite 注册表契约适配器；由 opencode_native 的测试模块树接入。
//! 只构造临时 SQLite，不访问平台凭据存储或用户数据目录。

#[path = "install_key_registry_contract_tests.rs"]
mod install_key_registry_contract_tests;

use super::binding_key_init::{BindingKeyRegistry, KeyError, PublishOutcome, PublishProof};
use super::install_key_registry::SqliteBindingKeyRegistry;
use crate::remote::pairing::DeviceStore;
use install_key_registry_contract_tests::{
    install_key_registry_contract, Publish, RegistryAdapter,
};
use rusqlite::params;

const SETTING_KEY: &str = "test.opencode.installation_key_id";
const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NAMESPACE: &str = "test-vault";

struct Adapter;

impl RegistryAdapter for Adapter {
    type Error = KeyError;

    fn prepare(store: &DeviceStore) {
        store
            .with(|conn| {
                conn.execute_batch(
                    "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE opencode_native_actions (
                 action_id TEXT PRIMARY KEY,
                 windows_send_binding TEXT
             );",
                )
            })
            .unwrap();
        SqliteBindingKeyRegistry::new(store.clone())
            .bootstrap(SCOPE)
            .unwrap();
    }

    fn seed_binding(store: &DeviceStore, id: &str, payload: &[u8]) {
        store
            .with(|conn| {
                conn.execute(
                    "INSERT INTO opencode_native_actions (action_id, windows_send_binding)
             VALUES (?1, CAST(?2 AS TEXT))",
                    params![id, payload],
                )
            })
            .unwrap();
    }

    fn binding(store: &DeviceStore, id: &str) -> Vec<u8> {
        store.with(|conn| conn.query_row(
            "SELECT CAST(windows_send_binding AS BLOB) FROM opencode_native_actions WHERE action_id = ?1",
            [id],
            |row| row.get(0),
        )).unwrap()
    }

    fn publish(store: &DeviceStore, candidate: &str) -> Result<Publish, KeyError> {
        let mut registry = SqliteBindingKeyRegistry::new(store.clone());
        registry
            .publish_if_pristine(PublishProof::for_registry_test(SCOPE, NAMESPACE, candidate))
            .map(|outcome| match outcome {
                PublishOutcome::Won => Publish::Won,
                PublishOutcome::Lost(record) => Publish::Existing(record.key_id),
                PublishOutcome::NotPristine => Publish::RefusedExistingBindings,
            })
    }

    fn read_key(store: &DeviceStore) -> Result<Option<String>, KeyError> {
        SqliteBindingKeyRegistry::new(store.clone())
            .inspect()
            .map(|state| state.published.map(|record| record.key_id))
    }

    fn break_registry_read(store: &DeviceStore) {
        store
            .with(|conn| conn.execute_batch("DROP TABLE opencode_install_key_registry"))
            .unwrap();
    }
}

install_key_registry_contract!(Adapter);

fn empty_store() -> DeviceStore {
    let store = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    store.with(|conn| conn.execute_batch(
        "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE opencode_native_actions (action_id TEXT PRIMARY KEY, windows_send_binding TEXT);"
    )).unwrap();
    store
}

#[test]
fn bootstrap_persists_scope_across_registry_instances() {
    let store = empty_store();
    SqliteBindingKeyRegistry::new(store.clone())
        .bootstrap(SCOPE)
        .unwrap();
    let state = SqliteBindingKeyRegistry::new(store).inspect().unwrap();
    assert_eq!(state.install_scope, SCOPE);
    assert!(state.published.is_none());
}

#[test]
fn existing_empty_registry_table_is_never_seeded() {
    let store = empty_store();
    store
        .with(|conn| {
            conn.execute_batch(
                "CREATE TABLE opencode_install_key_registry (
            singleton INTEGER PRIMARY KEY, install_scope TEXT NOT NULL,
            vault_namespace TEXT, key_id TEXT
        );",
            )
        })
        .unwrap();
    let mut registry = SqliteBindingKeyRegistry::new(store.clone());
    assert!(registry.bootstrap(SCOPE).is_err());
    assert!(registry.inspect().is_err());
    assert!(registry
        .publish_if_pristine(PublishProof::for_registry_test(
            SCOPE,
            NAMESPACE,
            &"b".repeat(64)
        ))
        .is_err());
    let count: i64 = store
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_install_key_registry",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn bootstrap_with_existing_nonlegacy_binding_does_not_seed_scope() {
    let store = empty_store();
    Adapter::seed_binding(&store, "bound", br#"{"version":2}"#);
    let registry = SqliteBindingKeyRegistry::new(store.clone());
    assert!(registry.bootstrap(SCOPE).is_err());
    assert!(registry.inspect().is_err());
    assert_eq!(Adapter::binding(&store, "bound"), br#"{"version":2}"#);
}

#[test]
fn wrong_scope_proof_cannot_publish_to_another_database() {
    let store = empty_store();
    let mut registry = SqliteBindingKeyRegistry::new(store);
    registry.bootstrap(SCOPE).unwrap();
    let proof = PublishProof::for_registry_test(&"b".repeat(64), NAMESPACE, &"c".repeat(64));
    assert!(registry.publish_if_pristine(proof).is_err());
    let state = registry.inspect().unwrap();
    assert_eq!(state.install_scope, SCOPE);
    assert!(state.published.is_none());
}

#[test]
fn published_registry_rejects_update_delete_and_replace() {
    let store = empty_store();
    let mut registry = SqliteBindingKeyRegistry::new(store.clone());
    registry.bootstrap(SCOPE).unwrap();
    let key = "b".repeat(64);
    assert!(matches!(
        registry.publish_if_pristine(PublishProof::for_registry_test(SCOPE, NAMESPACE, &key)),
        Ok(PublishOutcome::Won)
    ));
    store.with(|conn| {
        assert!(conn.execute("UPDATE opencode_install_key_registry SET key_id = ?1", [&"c".repeat(64)]).is_err());
        assert!(conn.execute("UPDATE opencode_install_key_registry SET vault_namespace = 'other'", []).is_err());
        assert!(conn.execute("UPDATE opencode_install_key_registry SET install_scope = ?1", [&"d".repeat(64)]).is_err());
        assert!(conn.execute("DELETE FROM opencode_install_key_registry", []).is_err());
        assert!(conn.execute("INSERT OR REPLACE INTO opencode_install_key_registry (singleton, install_scope, vault_namespace, key_id) VALUES (1, ?1, 'other', ?2)", [SCOPE, &"c".repeat(64)]).is_err());
    });
    let state = registry.inspect().unwrap();
    assert_eq!(state.install_scope, SCOPE);
    let published = state.published.unwrap();
    assert_eq!(published.key_id, key);
    assert_eq!(published.vault_namespace, NAMESPACE);
}

#[test]
fn complete_legacy_v1_binding_allows_publication_and_remains_unchanged() {
    let store = empty_store();
    let legacy = br#"{"version":1,"target":{"runtime":{"serviceId":"service","pid":42,"startedAtMs":100},"sessionId":"session","directory":"test-dir"},"window":{"pid":43,"startedAtMs":101,"boot":null},"window_creation":102,"service_creation":103,"service_address":"127.0.0.1:1234","explicit":true,"location":"test-dir","route_version":1}"#;
    Adapter::seed_binding(&store, "legacy", legacy);
    let mut registry = SqliteBindingKeyRegistry::new(store.clone());
    registry.bootstrap(SCOPE).unwrap();
    assert!(matches!(
        registry.publish_if_pristine(PublishProof::for_registry_test(
            SCOPE,
            NAMESPACE,
            &"b".repeat(64)
        )),
        Ok(PublishOutcome::Won)
    ));
    assert_eq!(Adapter::binding(&store, "legacy"), legacy);
}

#[test]
fn malformed_v1_binding_does_not_permit_initialization() {
    let store = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    Adapter::prepare(&store);
    let malformed = br#"{"version":1}"#;
    Adapter::seed_binding(&store, "malformed", malformed);

    assert_eq!(
        Adapter::publish(&store, &"a".repeat(64)).unwrap(),
        Publish::RefusedExistingBindings
    );
    assert_eq!(Adapter::read_key(&store).unwrap(), None);
    assert_eq!(Adapter::binding(&store, "malformed"), malformed);
}

#[test]
fn malformed_v1_variants_never_allow_publication_or_change_the_binding() {
    for malformed in [
        &br#"{"version":1,"target":null}"#[..],
        &br#"{"version":1,"unknown":true}"#[..],
        &br#"{"version":1,"version":1}"#[..],
        &br#"{"version":1} trailing"#[..],
        &b"{\"version\":1,\"target\":\"\xff\"}"[..],
    ] {
        let store = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        )));
        Adapter::prepare(&store);
        Adapter::seed_binding(&store, "malformed", malformed);
        assert_eq!(
            Adapter::publish(&store, &"a".repeat(64)).unwrap(),
            Publish::RefusedExistingBindings
        );
        assert_eq!(Adapter::read_key(&store).unwrap(), None);
        assert_eq!(Adapter::binding(&store, "malformed"), malformed);
    }
}

#[test]
fn missing_published_row_with_existing_binding_does_not_reinitialize() {
    let store = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    Adapter::prepare(&store);
    Adapter::seed_binding(&store, "bound", br#"{"version":2}"#);
    assert_eq!(
        Adapter::publish(&store, &"a".repeat(64)).unwrap(),
        Publish::RefusedExistingBindings
    );
    assert_eq!(Adapter::read_key(&store).unwrap(), None);
}

#[test]
fn dropped_registry_with_v2_binding_is_not_rebuilt() {
    let store = empty_store();
    let mut registry = SqliteBindingKeyRegistry::new(store.clone());
    registry.bootstrap(SCOPE).unwrap();
    assert!(matches!(
        registry.publish_if_pristine(PublishProof::for_registry_test(
            SCOPE,
            NAMESPACE,
            &"b".repeat(64)
        )),
        Ok(PublishOutcome::Won)
    ));
    let binding = br#"{"version":2,"opaque":"published"}"#;
    Adapter::seed_binding(&store, "bound", binding);
    store
        .with(|conn| conn.execute_batch("DROP TABLE opencode_install_key_registry"))
        .unwrap();

    assert!(registry.bootstrap(SCOPE).is_err());
    assert!(registry.inspect().is_err());
    let exists: bool = store.with(|conn| conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_install_key_registry')",
        [], |row| row.get(0),
    )).unwrap();
    assert!(!exists);
    assert_eq!(Adapter::binding(&store, "bound"), binding);
}

#[test]
fn missing_published_row_is_not_reseeded() {
    let store = empty_store();
    let mut registry = SqliteBindingKeyRegistry::new(store.clone());
    registry.bootstrap(SCOPE).unwrap();
    assert!(matches!(
        registry.publish_if_pristine(PublishProof::for_registry_test(
            SCOPE,
            NAMESPACE,
            &"b".repeat(64)
        )),
        Ok(PublishOutcome::Won)
    ));
    store
        .with(|conn| {
            conn.execute_batch(
                "DROP TRIGGER opencode_install_key_registry_no_delete;
         DELETE FROM opencode_install_key_registry;",
            )
        })
        .unwrap();

    assert!(registry.bootstrap(SCOPE).is_err());
    assert!(registry.inspect().is_err());
    assert!(registry
        .publish_if_pristine(PublishProof::for_registry_test(
            SCOPE,
            NAMESPACE,
            &"c".repeat(64)
        ))
        .is_err());
    let count: i64 = store
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_install_key_registry",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn malformed_binding_prevents_bootstrap_and_is_preserved() {
    let store = empty_store();
    let binding = b"unknown-format\0\xff";
    Adapter::seed_binding(&store, "malformed", binding);
    let registry = SqliteBindingKeyRegistry::new(store.clone());

    assert!(registry.bootstrap(SCOPE).is_err());
    assert!(registry.inspect().is_err());
    let exists: bool = store.with(|conn| conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_install_key_registry')",
        [], |row| row.get(0),
    )).unwrap();
    assert!(!exists);
    assert_eq!(Adapter::binding(&store, "malformed"), binding);
}

#[test]
fn generic_settings_write_cannot_replace_published_key_registry() {
    let store = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    Adapter::prepare(&store);
    let original = "a".repeat(64);
    let replacement = "b".repeat(64);
    assert_eq!(Adapter::publish(&store, &original).unwrap(), Publish::Won);

    store.with(|conn| {
        let _ =
            crate::database::dao::settings::try_set_setting_conn(conn, SETTING_KEY, &replacement);
        crate::database::dao::settings::set_setting_conn(conn, SETTING_KEY, &replacement);
    });
    assert_eq!(
        Adapter::read_key(&store).unwrap().as_deref(),
        Some(original.as_str())
    );
}
