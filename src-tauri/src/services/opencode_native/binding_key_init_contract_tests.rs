//! 安装级密钥初始化契约，使用内存替身，不访问系统保险箱。
//! SecretMaterial 测试接口约定：key_id_for_test()、key_matches_for_test(&[u8; 32])。

use super::binding_key_init::{
    self as init, BindingKeyRegistry, BindingKeyStore, KeyError, PublishOutcome, PublishProof,
    PublishedRecord, RegistryState,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use zeroize::Zeroizing;

#[derive(Default)]
struct VaultState {
    values: BTreeMap<String, [u8; 32]>,
    corrupt: BTreeSet<String>,
    unavailable: bool,
    fail_reads: bool,
    writes: Vec<String>,
}
struct MemoryVault {
    namespace: &'static str,
    state: Mutex<VaultState>,
}
impl Default for MemoryVault {
    fn default() -> Self {
        Self::new("debug")
    }
}
impl MemoryVault {
    fn new(namespace: &'static str) -> Self {
        Self {
            namespace,
            state: Mutex::new(VaultState::default()),
        }
    }
}
impl BindingKeyStore for MemoryVault {
    fn namespace(&self) -> &str {
        self.namespace
    }
    fn read(&self, id: &str) -> Result<Option<Zeroizing<[u8; 32]>>, KeyError> {
        let state = self.state.lock().unwrap();
        if state.unavailable || state.fail_reads {
            return Err(KeyError::Unavailable);
        }
        if state.corrupt.contains(id) {
            return Err(KeyError::Corrupt);
        }
        Ok(state.values.get(id).copied().map(Zeroizing::new))
    }
    fn create(&self, id: &str, key: &[u8; 32]) -> Result<(), KeyError> {
        let mut state = self.state.lock().unwrap();
        if state.unavailable {
            return Err(KeyError::Unavailable);
        }
        if state.values.contains_key(id) || state.corrupt.contains(id) {
            return Err(KeyError::AlreadyExists);
        }
        state.values.insert(id.into(), *key);
        state.writes.push(id.into());
        Ok(())
    }
}
struct RegistryData {
    install_scope: String,
    published: Option<PublishedRecord>,
    has_bound_rows: bool,
    v1_rows: Vec<String>,
    unavailable: bool,
    publish_calls: usize,
    inspect_calls: usize,
    inspections_at_publish: usize,
    lose_publish_receipt: bool,
    unknown_without_commit: bool,
    fail_inspect_after_publish: bool,
}
impl Default for RegistryData {
    fn default() -> Self {
        Self {
            install_scope: "a".repeat(64),
            published: None,
            has_bound_rows: false,
            v1_rows: vec![],
            unavailable: false,
            publish_calls: 0,
            inspect_calls: 0,
            inspections_at_publish: 0,
            lose_publish_receipt: false,
            unknown_without_commit: false,
            fail_inspect_after_publish: false,
        }
    }
}

#[derive(Default)]
struct MemoryRegistry {
    state: Mutex<RegistryData>,
}

impl MemoryRegistry {
    fn new(data: RegistryData) -> Self {
        Self {
            state: Mutex::new(data),
        }
    }
}

fn record(id: impl Into<String>) -> PublishedRecord {
    PublishedRecord {
        key_id: id.into(),
        vault_namespace: "debug".into(),
    }
}

impl BindingKeyRegistry for MemoryRegistry {
    fn inspect(&self) -> Result<RegistryState, KeyError> {
        let mut state = self.state.lock().unwrap();
        state.inspect_calls += 1;
        if state.unavailable || (state.fail_inspect_after_publish && state.published.is_some()) {
            return Err(KeyError::Unavailable);
        }
        Ok(RegistryState {
            install_scope: state.install_scope.clone(),
            published: state.published.clone(),
            has_bound_rows: state.has_bound_rows,
        })
    }
    fn publish_if_pristine(&self, proof: PublishProof) -> Result<PublishOutcome, KeyError> {
        let mut state = self.state.lock().unwrap();
        if proof.install_scope() != state.install_scope {
            return Err(KeyError::Mismatch);
        }
        state.publish_calls += 1;
        state.inspections_at_publish = state.inspect_calls;
        if state.unavailable {
            return Err(KeyError::Unavailable);
        }
        if let Some(record) = &state.published {
            return Ok(PublishOutcome::Lost(record.clone()));
        }
        if state.has_bound_rows {
            return Ok(PublishOutcome::NotPristine);
        }
        if state.unknown_without_commit {
            return Err(KeyError::CommitUnknown);
        }
        state.published = Some(PublishedRecord {
            key_id: proof.key_id().into(),
            vault_namespace: proof.vault_namespace().into(),
        });
        if state.lose_publish_receipt {
            return Err(KeyError::CommitUnknown);
        }
        Ok(PublishOutcome::Won)
    }
}

#[test]
fn concurrent_creators_read_the_immutable_winner() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let a = init::prepare_candidate(&vault, &registry, [1; 32]).unwrap();
    let b = init::prepare_candidate(&vault, &registry, [2; 32]).unwrap();
    let winner = init::publish_candidate(a).unwrap();
    let loser = init::publish_candidate(b).unwrap();
    assert!(winner.key_matches_for_test(&[1; 32]));
    assert!(loser.key_matches_for_test(&[1; 32]));
    assert_eq!(winner.key_id_for_test(), loser.key_id_for_test());
    assert_eq!(
        registry
            .state
            .lock()
            .unwrap()
            .published
            .as_ref()
            .map(|record| record.key_id.as_str()),
        Some(winner.key_id_for_test())
    );
    assert_eq!(vault.state.lock().unwrap().writes.len(), 2);
}

#[test]
fn key_id_is_lowercase_domain_separated_sha256_commitment() {
    use sha2::{Digest, Sha256};
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [3; 32]).unwrap();
    let secret = init::publish_candidate(prepared).unwrap();
    let id = secret.key_id_for_test();
    assert_eq!(id.len(), 64);
    assert!(id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    let mut hash = Sha256::new();
    hash.update(b"tuvis-opencode-binding-key-id-v2\0");
    hash.update((registry.state.lock().unwrap().install_scope.len() as u64).to_le_bytes());
    hash.update(registry.state.lock().unwrap().install_scope.as_bytes());
    hash.update((vault.namespace().len() as u64).to_le_bytes());
    hash.update(vault.namespace().as_bytes());
    hash.update([3; 32]);
    let expected: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(id, expected);
    let state = registry.state.lock().unwrap();
    let published = state.published.as_ref().unwrap();
    assert_eq!(published.key_id, id);
    assert_eq!(published.vault_namespace, "debug");
    drop(state);
    assert_eq!(
        id,
        init::open_existing(&vault, &registry)
            .unwrap()
            .key_id_for_test()
    );
}

#[test]
fn debug_and_release_namespaces_do_not_recognize_each_others_commitments() {
    let debug = MemoryVault::new("debug");
    let release = MemoryVault::new("release");
    let a = MemoryRegistry::default();
    let b = MemoryRegistry::default();
    let pa = init::prepare_candidate(&debug, &a, [4; 32]).unwrap();
    let pb = init::prepare_candidate(&release, &b, [4; 32]).unwrap();
    let sa = init::publish_candidate(pa).unwrap();
    let sb = init::publish_candidate(pb).unwrap();
    assert_ne!(sa.key_id_for_test(), sb.key_id_for_test());
    // 即便复制条目至另一个命名空间，也必须重新核验承诺。
    release
        .state
        .lock()
        .unwrap()
        .values
        .insert(sa.key_id_for_test().into(), [4; 32]);
    assert!(init::open_existing(&release, &a).is_err());
    debug
        .state
        .lock()
        .unwrap()
        .values
        .insert(sb.key_id_for_test().into(), [4; 32]);
    assert!(init::open_existing(&debug, &b).is_err());
}

#[test]
fn same_key_and_namespace_have_distinct_ids_across_install_scopes() {
    let vault = MemoryVault::default();
    let first = MemoryRegistry::default();
    let second = MemoryRegistry::new(RegistryData {
        install_scope: "b".repeat(64),
        ..Default::default()
    });
    let a = init::prepare_candidate(&vault, &first, [24; 32]).unwrap();
    let b = init::prepare_candidate(&vault, &second, [24; 32]).unwrap();
    let a = init::publish_candidate(a).unwrap();
    let b = init::publish_candidate(b).unwrap();
    assert_ne!(a.key_id_for_test(), b.key_id_for_test());
    assert!(init::open_existing(&vault, &first)
        .unwrap()
        .key_matches_for_test(&[24; 32]));
    assert!(init::open_existing(&vault, &second)
        .unwrap()
        .key_matches_for_test(&[24; 32]));
}

#[test]
fn invalid_install_scopes_do_not_create_candidates() {
    for scope in [
        "",
        "abc",
        "A",
        &"A".repeat(64),
        &"g".repeat(64),
        &"a".repeat(63),
        &"a".repeat(65),
    ] {
        let vault = MemoryVault::default();
        let registry = MemoryRegistry::new(RegistryData {
            install_scope: scope.into(),
            ..Default::default()
        });
        assert!(init::prepare_candidate(&vault, &registry, [25; 32]).is_err());
        assert!(vault.state.lock().unwrap().writes.is_empty());
    }
}

#[test]
fn duplicate_key_never_overwrites_existing_entry() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let _first = init::prepare_candidate(&vault, &registry, [5; 32]).unwrap();
    assert!(matches!(
        init::prepare_candidate(&vault, &registry, [5; 32]),
        Err(KeyError::AlreadyExists)
    ));
    let state = vault.state.lock().unwrap();
    assert_eq!(state.writes.len(), 1);
    assert_eq!(*state.values.values().next().unwrap(), [5; 32]);
}

#[test]
fn missing_published_key_never_rebuilds() {
    let vault = MemoryVault::default();
    let id = "a".repeat(64);
    let registry = MemoryRegistry::new(RegistryData {
        published: Some(record(id.clone())),
        ..Default::default()
    });
    assert!(matches!(
        init::open_existing(&vault, &registry),
        Err(KeyError::Missing)
    ));
    assert!(vault.state.lock().unwrap().writes.is_empty());
    assert_eq!(
        registry
            .state
            .lock()
            .unwrap()
            .published
            .as_ref()
            .map(|record| record.key_id.as_str()),
        Some(id.as_str())
    );
}

#[test]
fn corrupt_published_key_never_rebuilds() {
    let vault = MemoryVault::default();
    let id = "b".repeat(64);
    vault.state.lock().unwrap().corrupt.insert(id.clone());
    let registry = MemoryRegistry::new(RegistryData {
        published: Some(record(id)),
        ..Default::default()
    });
    assert!(matches!(
        init::open_existing(&vault, &registry),
        Err(KeyError::Corrupt)
    ));
    assert!(vault.state.lock().unwrap().writes.is_empty());
}

#[test]
fn invalid_published_id_is_corrupt() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        published: Some(record("not-a-valid-key-id")),
        ..Default::default()
    });
    assert!(matches!(
        init::open_existing(&vault, &registry),
        Err(KeyError::Corrupt)
    ));
    assert!(vault.state.lock().unwrap().writes.is_empty());
}

#[test]
fn cold_read_rejects_replaced_key() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [6; 32]).unwrap();
    init::publish_candidate(prepared).unwrap();
    let id = registry
        .state
        .lock()
        .unwrap()
        .published
        .as_ref()
        .unwrap()
        .key_id
        .clone();
    vault
        .state
        .lock()
        .unwrap()
        .values
        .insert(id.clone(), [7; 32]);
    assert!(init::open_existing(&vault, &registry).is_err());
    assert_eq!(
        registry
            .state
            .lock()
            .unwrap()
            .published
            .as_ref()
            .map(|record| record.key_id.as_str()),
        Some(id.as_str())
    );
    assert_eq!(vault.state.lock().unwrap().writes.len(), 1);
}

#[test]
fn readback_failure_cannot_publish() {
    let vault = MemoryVault::default();
    vault.state.lock().unwrap().fail_reads = true;
    let registry = MemoryRegistry::default();
    assert!(matches!(
        init::prepare_candidate(&vault, &registry, [8; 32]),
        Err(KeyError::Unavailable)
    ));
    assert_eq!(registry.state.lock().unwrap().publish_calls, 0);
    assert!(registry.state.lock().unwrap().published.is_none());
    assert_eq!(vault.state.lock().unwrap().writes.len(), 1);
}

#[test]
fn missing_prepared_entry_is_rejected_before_registry_write() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [9; 32]).unwrap();
    vault.state.lock().unwrap().values.clear();
    assert!(init::publish_candidate(prepared).is_err());
    assert!(registry.state.lock().unwrap().published.is_none());
    assert_eq!(registry.state.lock().unwrap().publish_calls, 0);
}

#[test]
fn changed_prepared_entry_is_rejected_before_registry_write() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [10; 32]).unwrap();
    *vault
        .state
        .lock()
        .unwrap()
        .values
        .values_mut()
        .next()
        .unwrap() = [11; 32];
    assert!(init::publish_candidate(prepared).is_err());
    assert!(registry.state.lock().unwrap().published.is_none());
    assert_eq!(registry.state.lock().unwrap().publish_calls, 0);
}

#[test]
fn existing_sentinel_blocks_new_candidate_even_if_key_is_missing() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        published: Some(record("published")),
        ..Default::default()
    });
    assert!(init::prepare_candidate(&vault, &registry, [12; 32]).is_err());
    assert!(vault.state.lock().unwrap().writes.is_empty());
}

#[test]
fn crash_after_prepare_leaves_orphan_and_retry_publishes_new_key() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let _orphan = init::prepare_candidate(&vault, &registry, [13; 32]).unwrap();
    assert!(registry.state.lock().unwrap().published.is_none());
    let retry = init::prepare_candidate(&vault, &registry, [14; 32]).unwrap();
    assert!(init::publish_candidate(retry)
        .unwrap()
        .key_matches_for_test(&[14; 32]));
    assert_eq!(vault.state.lock().unwrap().values.len(), 2);
}

#[test]
fn existing_v1_rows_remain_frozen_after_initialization() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        v1_rows: vec!["v1:old".into()],
        ..Default::default()
    });
    let prepared = init::prepare_candidate(&vault, &registry, [15; 32]).unwrap();
    init::publish_candidate(prepared).unwrap();
    assert_eq!(registry.state.lock().unwrap().v1_rows, vec!["v1:old"]);
}

#[test]
fn bound_rows_without_sentinel_block_reinitialization() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        has_bound_rows: true,
        ..Default::default()
    });
    assert!(matches!(
        init::open_existing(&vault, &registry),
        Err(KeyError::NotPristine)
    ));
    assert!(matches!(
        init::prepare_candidate(&vault, &registry, [16; 32]),
        Err(KeyError::NotPristine)
    ));
    assert!(vault.state.lock().unwrap().writes.is_empty());
}

#[test]
fn bound_row_added_after_prepare_prevents_publication() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [17; 32]).unwrap();
    registry.state.lock().unwrap().has_bound_rows = true;
    assert!(matches!(
        init::publish_candidate(prepared),
        Err(KeyError::NotPristine)
    ));
    assert!(registry.state.lock().unwrap().published.is_none());
}

#[test]
fn losing_creator_propagates_missing_winner_without_fallback() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [18; 32]).unwrap();
    let id = "c".repeat(64);
    registry.state.lock().unwrap().published = Some(record(id.clone()));
    assert!(matches!(
        init::publish_candidate(prepared),
        Err(KeyError::Missing)
    ));
    assert_eq!(
        registry
            .state
            .lock()
            .unwrap()
            .published
            .as_ref()
            .map(|record| record.key_id.as_str()),
        Some(id.as_str())
    );
    assert_eq!(vault.state.lock().unwrap().writes.len(), 1);
}

#[test]
fn lost_publish_receipt_is_reconciled_without_republication() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        lose_publish_receipt: true,
        ..Default::default()
    });
    let prepared = init::prepare_candidate(&vault, &registry, [19; 32]).unwrap();
    assert!(init::publish_candidate(prepared)
        .unwrap()
        .key_matches_for_test(&[19; 32]));
    assert!(init::open_existing(&vault, &registry)
        .unwrap()
        .key_matches_for_test(&[19; 32]));
    assert_eq!(registry.state.lock().unwrap().publish_calls, 1);
    assert_eq!(vault.state.lock().unwrap().writes.len(), 1);
}

#[test]
fn unknown_uncommitted_publication_is_only_inspected_and_candidate_is_retained() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        unknown_without_commit: true,
        ..Default::default()
    });
    let prepared = init::prepare_candidate(&vault, &registry, [23; 32]).unwrap();
    assert!(matches!(
        init::publish_candidate(prepared),
        Err(KeyError::CommitUnknown)
    ));
    {
        let state = registry.state.lock().unwrap();
        assert_eq!(state.inspect_calls - state.inspections_at_publish, 1);
    }
    assert!(registry.state.lock().unwrap().published.is_none());
    assert_eq!(registry.state.lock().unwrap().publish_calls, 1);
    let state = vault.state.lock().unwrap();
    assert_eq!(state.writes.len(), 1);
    assert_eq!(state.values.len(), 1);
    assert_eq!(*state.values.values().next().unwrap(), [23; 32]);
}

#[test]
fn candidate_publishes_only_to_its_original_registry_when_scopes_match() {
    let vault = MemoryVault::default();
    let registry_a = MemoryRegistry::default();
    let registry_b = MemoryRegistry::default();
    assert_eq!(
        registry_a.state.lock().unwrap().install_scope,
        registry_b.state.lock().unwrap().install_scope
    );
    let prepared = init::prepare_candidate(&vault, &registry_a, [21; 32]).unwrap();

    let secret = init::publish_candidate(prepared).unwrap();
    let a = registry_a.state.lock().unwrap();
    let b = registry_b.state.lock().unwrap();
    assert_eq!(
        a.published.as_ref().map(|record| record.key_id.as_str()),
        Some(secret.key_id_for_test())
    );
    assert_eq!(a.publish_calls, 1);
    assert!(b.published.is_none());
    assert_eq!(b.publish_calls, 0);
    assert_eq!(b.inspect_calls, 0);
    assert_eq!(vault.state.lock().unwrap().values.len(), 1);
}

#[test]
fn committed_publication_with_failed_readback_preserves_candidate() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        fail_inspect_after_publish: true,
        ..Default::default()
    });
    let prepared = init::prepare_candidate(&vault, &registry, [22; 32]).unwrap();

    assert!(matches!(
        init::publish_candidate(prepared),
        Err(KeyError::Unavailable)
    ));
    let id = registry
        .state
        .lock()
        .unwrap()
        .published
        .as_ref()
        .expect("发布已提交")
        .key_id
        .clone();
    {
        let state = vault.state.lock().unwrap();
        assert_eq!(state.writes.len(), 1);
        assert_eq!(state.values.len(), 1);
        assert_eq!(state.values.get(&id), Some(&[22; 32]));
    }
    registry.state.lock().unwrap().fail_inspect_after_publish = false;
    assert!(init::open_existing(&vault, &registry)
        .unwrap()
        .key_matches_for_test(&[22; 32]));
    assert_eq!(registry.state.lock().unwrap().publish_calls, 1);
    assert_eq!(vault.state.lock().unwrap().writes.len(), 1);
}

#[test]
fn unavailable_registry_does_not_create_candidate() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::new(RegistryData {
        unavailable: true,
        ..Default::default()
    });
    assert!(matches!(
        init::prepare_candidate(&vault, &registry, [20; 32]),
        Err(KeyError::Unavailable)
    ));
    assert!(vault.state.lock().unwrap().writes.is_empty());
}

#[test]
fn secret_debug_does_not_reveal_key_bytes() {
    let vault = MemoryVault::default();
    let registry = MemoryRegistry::default();
    let prepared = init::prepare_candidate(&vault, &registry, [173; 32]).unwrap();
    let secret = init::publish_candidate(prepared).unwrap();
    let debug = format!("{secret:?}");
    assert!(!debug.contains("173"));
    assert!(!debug.contains(&"ad".repeat(32)));
}
