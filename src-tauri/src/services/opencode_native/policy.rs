//! OpenCode 远程会话写入只走原生；旧策略类型保留给原客户端受控拒绝。
use super::NativeError;
use crate::{remote::pairing::DeviceStore, session::AgentType};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

pub const POLICY_KEY: &str = "remote.opencode_interaction_policy";
const REMOTE_ENABLED_KEY: &str = "remote.opencode_enabled";
pub const LEGACY_DISABLED: &str = "OC_LEGACY_DISABLED";
pub const REMOTE_DISABLED: &str = "OC_REMOTE_DISABLED";

pub(crate) fn remote_enabled_setting(store: &DeviceStore) -> rusqlite::Result<Option<bool>> {
    store.with(|conn| {
        crate::database::dao::settings::try_get_setting_conn(conn, REMOTE_ENABLED_KEY)
            .map(|value| value.map(|value| value == "true"))
    })
}

pub(crate) fn remote_enabled_conn(store: &DeviceStore, conn: &rusqlite::Connection) -> bool {
    match crate::database::dao::settings::try_get_setting_conn(conn, REMOTE_ENABLED_KEY) {
        Ok(Some(value)) => value == "true",
        // 独立内存/影子监听沿用自己的测试或嵌入配置，不读取桌面用户的设置。
        Ok(None) => matches!(store, DeviceStore::Owned(_)),
        Err(_) => false,
    }
}

pub(crate) fn remote_enabled(store: &DeviceStore) -> bool {
    store.with(|conn| remote_enabled_conn(store, conn))
}

pub(crate) fn remote_disabled() -> NativeError {
    NativeError::new(REMOTE_DISABLED, "OpenCode remote control is off")
}

pub(crate) fn set_remote_enabled(store: &DeviceStore, enabled: bool) -> rusqlite::Result<()> {
    store.with(|conn| {
        crate::database::dao::settings::try_set_setting_conn(
            conn,
            REMOTE_ENABLED_KEY,
            if enabled { "true" } else { "false" },
        )
    })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenCodeInteractionPolicy {
    NativeOnly,
    LegacyCompatible,
}

pub fn read_policy(_store: &DeviceStore) -> OpenCodeInteractionPolicy {
    // 旧配置此后只作历史数据，不可恢复手机端终端写权。
    OpenCodeInteractionPolicy::NativeOnly
}
pub fn legacy_interaction_allowed(store: &DeviceStore, agent: AgentType) -> bool {
    agent != AgentType::OpenCode
        || read_policy(store) == OpenCodeInteractionPolicy::LegacyCompatible
}

// 旧共享入口仍消费许可形状，但不再有 OpenCode 的可写许可。
pub type Permit = Option<Arc<()>>;
pub fn acquire_legacy(_store: &DeviceStore, agent: AgentType) -> Result<Permit, NativeError> {
    if agent == AgentType::OpenCode {
        Err(legacy_disabled())
    } else {
        Ok(None)
    }
}

pub(crate) fn legacy_disabled() -> NativeError {
    NativeError::new(
        LEGACY_DISABLED,
        "OC_LEGACY_DISABLED: OpenCode 当前仅允许原生交互，旧终端交互已停用",
    )
}

pub fn write_policy(
    _store: &DeviceStore,
    policy: OpenCodeInteractionPolicy,
) -> Result<(), NativeError> {
    match policy {
        OpenCodeInteractionPolicy::NativeOnly => Ok(()),
        OpenCodeInteractionPolicy::LegacyCompatible => Err(legacy_disabled()),
    }
}

/// 共享旧端点的阻塞任务入口。OpenCode 不会再持有旧写许可。
pub(crate) fn spawn_blocking<F, R>(_permit: Permit, f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_policy_defaults_native_only() {
        let store = DeviceStore::memory();
        for value in [None, Some("broken"), Some("true")] {
            store.with(|c| {
                c.execute("DELETE FROM settings WHERE key=?1", [POLICY_KEY]).unwrap();
                if let Some(value) = value { c.execute("INSERT INTO settings(key,value) VALUES (?1,?2)", [POLICY_KEY,value]).unwrap(); }
                c.execute("INSERT OR REPLACE INTO settings(key,value) VALUES ('remote.opencode_native_enabled','false')", []).unwrap();
            });
            assert_eq!(read_policy(&store), OpenCodeInteractionPolicy::NativeOnly);
            assert!(!legacy_interaction_allowed(&store, AgentType::OpenCode));
            for agent in [AgentType::Claude, AgentType::Codex, AgentType::Kimi] {
                assert!(legacy_interaction_allowed(&store, agent));
            }
        }
    }
    #[test]
    fn persisted_legacy_policy_cannot_enable_opencode() {
        let store = DeviceStore::memory();
        store.with(|c| {
            c.execute(
                "INSERT INTO settings(key,value) VALUES (?1,?2)",
                [POLICY_KEY, "legacy_compatible"],
            )
            .unwrap();
        });
        assert_eq!(read_policy(&store), OpenCodeInteractionPolicy::NativeOnly);
        assert!(!legacy_interaction_allowed(&store, AgentType::OpenCode));
        match acquire_legacy(&store, AgentType::OpenCode) {
            Err(err) => assert_eq!(err.code, LEGACY_DISABLED),
            Ok(_) => panic!("不得准入 OpenCode 旧交互"),
        }
        assert_eq!(
            write_policy(&store, OpenCodeInteractionPolicy::LegacyCompatible)
                .unwrap_err()
                .code,
            LEGACY_DISABLED
        );
        write_policy(&store, OpenCodeInteractionPolicy::NativeOnly).unwrap();
        assert_eq!(read_policy(&store), OpenCodeInteractionPolicy::NativeOnly);
        assert_eq!(
            store
                .with(|c| crate::database::dao::settings::get_setting_conn(c, POLICY_KEY))
                .as_deref(),
            Some("legacy_compatible")
        );
    }

    #[test]
    fn opencode_retirement_does_not_gate_other_agents() {
        let store = DeviceStore::memory();
        for agent in [AgentType::Claude, AgentType::Codex, AgentType::Kimi] {
            assert!(legacy_interaction_allowed(&store, agent.clone()));
            assert!(acquire_legacy(&store, agent).unwrap().is_none());
        }
    }

    #[test]
    fn master_switch_cannot_enable_opencode_legacy_permit() {
        let store = DeviceStore::memory();
        for enabled in [false, true, false] {
            set_remote_enabled(&store, enabled).unwrap();
            assert_eq!(
                acquire_legacy(&store, AgentType::OpenCode)
                    .unwrap_err()
                    .code,
                LEGACY_DISABLED
            );
            assert!(acquire_legacy(&store, AgentType::Claude).unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn canceled_other_tool_request_does_not_end_shared_blocking_work() {
        let store = DeviceStore::memory();
        let permit = acquire_legacy(&store, AgentType::Claude).unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let task = spawn_blocking(permit, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            finished_tx.send(()).unwrap();
        });
        started_rx.await.unwrap();
        task.abort();
        assert_eq!(
            acquire_legacy(&store, AgentType::OpenCode)
                .unwrap_err()
                .code,
            LEGACY_DISABLED
        );
        release_tx.send(()).unwrap();
        finished_rx.await.unwrap();
        let _ = task.await;
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    #[test]
    fn old_policy_is_not_reactivated_on_store_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO settings VALUES (?1, 'legacy_compatible')",
            [POLICY_KEY],
        )
        .unwrap();
        drop(conn);
        let reopened = DeviceStore::Owned(Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open(&path).unwrap(),
        )));
        assert_eq!(
            read_policy(&reopened),
            OpenCodeInteractionPolicy::NativeOnly
        );
    }
    #[test]
    fn policy_wire_rejects_unknown_values() {
        for value in ["", "native", "true", "NATIVE_ONLY"] {
            assert!(
                serde_json::from_value::<OpenCodeInteractionPolicy>(serde_json::json!(value))
                    .is_err()
            );
        }
    }
}

// 只发送失效通知，不携带策略、会话或凭据；各订阅仅接收自己数据库的变化。
static POLICY_EVENTS: LazyLock<tokio::sync::broadcast::Sender<usize>> =
    LazyLock::new(|| tokio::sync::broadcast::channel(64).0);
fn store_identity(store: &DeviceStore) -> usize {
    match store {
        DeviceStore::Global => 0,
        DeviceStore::Owned(conn) => Arc::as_ptr(conn) as usize,
    }
}
pub fn subscribe_policy(store: &DeviceStore) -> (usize, tokio::sync::broadcast::Receiver<usize>) {
    (store_identity(store), POLICY_EVENTS.subscribe())
}
