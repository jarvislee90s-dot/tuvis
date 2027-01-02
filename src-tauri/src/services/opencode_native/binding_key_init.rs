//! 安装级绑定密钥的可注入初始化状态机。
//!
//! 本模块不访问平台存储；注册表及系统存储未完成前不得授予写权限。
// WP-6 正式接线前，macOS（含 debug 与 release 非测试态）尚未消费全部初始化入口。
#![cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyError {
    Missing,
    Corrupt,
    Unavailable,
    CommitUnknown,
    AlreadyExists,
    NotPristine,
    Mismatch,
}

/// 密钥不实现 Clone/Copy，离开作用域时清零。
pub(super) struct SecretMaterial {
    key_id: String,
    key: Zeroizing<[u8; 32]>,
}
impl SecretMaterial {
    /// 转交零化密钥本体；调用方负责最小化持有范围。
    /// Windows 仅在 release 凭据库路径消费；macOS 在 release（真实钥匙串）与
    /// debug/test（进程内隔离存储）均经 `binding_key_macos::load_or_create` 消费。
    #[cfg(any(all(windows, not(debug_assertions)), target_os = "macos"))]
    #[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))] // R2-WP3 接线 macOS 凭据指纹计算
    pub(super) fn into_key(self) -> Zeroizing<[u8; 32]> {
        self.key
    }
    #[cfg(test)]
    pub(super) fn key_id_for_test(&self) -> &str {
        &self.key_id
    }
    #[cfg(test)]
    pub(super) fn key_matches_for_test(&self, expected: &[u8; 32]) -> bool {
        bool::from(self.key.as_ref().ct_eq(expected))
    }
}
impl std::fmt::Debug for SecretMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretMaterial")
            .field("key_id", &self.key_id)
            .field("key", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PublishedRecord {
    pub(super) key_id: String,
    pub(super) vault_namespace: String,
}
pub(super) struct RegistryState {
    pub(super) install_scope: String,
    pub(super) published: Option<PublishedRecord>,
    pub(super) has_bound_rows: bool,
}
pub(super) enum PublishOutcome {
    Won,
    Lost(PublishedRecord),
    NotPristine,
}

/// 只能在确认候选后签发的单次发布证明。
pub(super) struct PublishProof {
    install_scope: String,
    vault_namespace: String,
    key_id: String,
}
impl PublishProof {
    pub(super) fn install_scope(&self) -> &str {
        &self.install_scope
    }
    pub(super) fn vault_namespace(&self) -> &str {
        &self.vault_namespace
    }
    pub(super) fn key_id(&self) -> &str {
        &self.key_id
    }
    #[cfg(test)]
    pub(super) fn for_registry_test(scope: &str, namespace: &str, id: &str) -> Self {
        Self {
            install_scope: scope.to_owned(),
            vault_namespace: namespace.to_owned(),
            key_id: id.to_owned(),
        }
    }
}

/// `create` 成功意味着条目已持久、跨进程可见且不可覆盖；不得并发清理待发布条目。
pub(super) trait BindingKeyStore {
    fn namespace(&self) -> &str;
    fn read(&self, key_id: &str) -> Result<Option<Zeroizing<[u8; 32]>>, KeyError>;
    fn create(&self, key_id: &str, key: &[u8; 32]) -> Result<(), KeyError>;
}
/// 检查绑定行与发布证明必须在同一个跨进程原子事务中完成。
pub(super) trait BindingKeyRegistry {
    fn inspect(&self) -> Result<RegistryState, KeyError>;
    fn publish_if_pristine(&self, proof: PublishProof) -> Result<PublishOutcome, KeyError>;
}
/// 只能由 prepare 创建，绑定原存储、安装作用域和命名空间。
pub(super) struct PreparedCandidate<'a, V: BindingKeyStore, R: BindingKeyRegistry> {
    vault: &'a V,
    registry: &'a R,
    install_scope: String,
    namespace: String,
    material: SecretMaterial,
}

fn key_commitment(scope: &str, namespace: &str, key: &[u8; 32]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"tuvis-opencode-binding-key-id-v2\0");
    for field in [scope.as_bytes(), namespace.as_bytes()] {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field);
    }
    hash.update(key);
    let mut id = String::with_capacity(64);
    use std::fmt::Write;
    for byte in hash.finalize() {
        let _ = write!(id, "{byte:02x}");
    }
    id
}
fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn read_verified(
    vault: &impl BindingKeyStore,
    scope: &str,
    record: &PublishedRecord,
) -> Result<SecretMaterial, KeyError> {
    if !valid_id(scope) || !valid_id(&record.key_id) || record.vault_namespace.is_empty() {
        return Err(KeyError::Corrupt);
    }
    if record.vault_namespace != vault.namespace() {
        return Err(KeyError::Mismatch);
    }
    let key = vault.read(&record.key_id)?.ok_or(KeyError::Missing)?;
    if key.iter().all(|byte| *byte == 0)
        || key_commitment(scope, vault.namespace(), &key) != record.key_id
    {
        return Err(KeyError::Mismatch);
    }
    Ok(SecretMaterial {
        key_id: record.key_id.clone(),
        key,
    })
}

pub(super) fn prepare_candidate<'a, V: BindingKeyStore, R: BindingKeyRegistry>(
    vault: &'a V,
    registry: &'a R,
    key: [u8; 32],
) -> Result<PreparedCandidate<'a, V, R>, KeyError> {
    let key = Zeroizing::new(key);
    if key.iter().all(|byte| *byte == 0) {
        return Err(KeyError::Corrupt);
    }
    let state = registry.inspect()?;
    if !valid_id(&state.install_scope) {
        return Err(KeyError::Corrupt);
    }
    if state.published.is_some() || state.has_bound_rows {
        return Err(KeyError::NotPristine);
    }
    let namespace = vault.namespace().to_owned();
    if namespace.is_empty() {
        return Err(KeyError::Corrupt);
    }
    let record = PublishedRecord {
        key_id: key_commitment(&state.install_scope, &namespace, &key),
        vault_namespace: namespace.clone(),
    };
    vault.create(&record.key_id, &key)?;
    let stored = read_verified(vault, &state.install_scope, &record)?;
    if !bool::from(stored.key.ct_eq(&key[..])) || vault.namespace() != namespace {
        return Err(KeyError::Mismatch);
    }
    Ok(PreparedCandidate {
        vault,
        registry,
        install_scope: state.install_scope,
        namespace,
        material: stored,
    })
}

pub(super) fn open_existing(
    vault: &impl BindingKeyStore,
    registry: &impl BindingKeyRegistry,
) -> Result<SecretMaterial, KeyError> {
    let state = registry.inspect()?;
    if !valid_id(&state.install_scope) {
        return Err(KeyError::Corrupt);
    }
    let record = match state.published {
        Some(record) => record,
        None if state.has_bound_rows => return Err(KeyError::NotPristine),
        None => return Err(KeyError::Missing),
    };
    read_verified(vault, &state.install_scope, &record)
}

pub(super) fn publish_candidate<V: BindingKeyStore, R: BindingKeyRegistry>(
    prepared: PreparedCandidate<'_, V, R>,
) -> Result<SecretMaterial, KeyError> {
    if prepared.vault.namespace() != prepared.namespace {
        return Err(KeyError::Mismatch);
    }
    let registry = prepared.registry;
    let state = registry.inspect()?;
    if state.install_scope != prepared.install_scope {
        return Err(KeyError::Mismatch);
    }
    let record = PublishedRecord {
        key_id: prepared.material.key_id.clone(),
        vault_namespace: prepared.namespace.clone(),
    };
    let stored = read_verified(prepared.vault, &prepared.install_scope, &record)?;
    if !bool::from(stored.key.ct_eq(&prepared.material.key[..])) {
        return Err(KeyError::Mismatch);
    }
    let proof = PublishProof {
        install_scope: prepared.install_scope.clone(),
        vault_namespace: prepared.namespace.clone(),
        key_id: prepared.material.key_id.clone(),
    };
    let outcome = match registry.publish_if_pristine(proof) {
        Ok(outcome) => outcome,
        Err(KeyError::CommitUnknown) => {
            let state = registry.inspect().map_err(|_| KeyError::CommitUnknown)?;
            if state.install_scope != prepared.install_scope {
                return Err(KeyError::Mismatch);
            }
            return match state.published {
                Some(record) => read_verified(prepared.vault, &state.install_scope, &record),
                None if state.has_bound_rows => Err(KeyError::NotPristine),
                None => Err(KeyError::CommitUnknown),
            };
        }
        Err(error) => return Err(error),
    };
    match outcome {
        PublishOutcome::Won => {
            let winner = open_existing(prepared.vault, registry)?;
            if winner.key_id != prepared.material.key_id
                || !bool::from(winner.key.ct_eq(&prepared.material.key[..]))
            {
                return Err(KeyError::Mismatch);
            }
            Ok(winner)
        }
        PublishOutcome::Lost(record) => {
            let state = registry.inspect()?;
            if state.install_scope != prepared.install_scope
                || state.published.as_ref() != Some(&record)
            {
                return Err(KeyError::Mismatch);
            }
            read_verified(prepared.vault, &state.install_scope, &record)
        }
        PublishOutcome::NotPristine => Err(KeyError::NotPristine),
    }
}
