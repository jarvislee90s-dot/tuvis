//! Windows 安装密钥存储的隔离契约，尚未接入模块树。
//! 适配器实现后在测试模块引入本文件并调用下面的宏；Harness 只能转发到
//! 待测生产适配器，不得自行实现 target、加锁、错误映射或清零逻辑。
//! fake 必须替代所有系统 API 和跨进程锁，不得访问凭据库或用户目录。

use std::sync::{Arc, Barrier};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadResult {
    Found([u8; 32]),
    Missing,
    Unavailable,
    Corrupt,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CreateResult {
    Created,
    AlreadyExists,
    Unavailable,
}

#[derive(Clone, Copy)]
pub(super) enum InjectedRead {
    Missing,
    Denied,
    BlobLength(usize),
}

/// 每个 fixture 独占内存 fake；其克隆共享记录、条目和模拟锁。
/// `targets` 是实际传入凭据 API 的完整 target；`writes` 只计 API 写调用。
/// `released_buffers` 必须由 fake 在适配器清零并释放 API 返回的可写缓冲时
/// 复制真实缓冲内容，禁止由 fixture 预填零或在复制前替适配器清零。
/// 对写入临时缓冲的观察须在适配器结束使用后、释放前进行；不能读取已释放内存。
pub(super) trait Harness: Clone + Send + Sync + 'static {
    fn new(namespace: &'static str) -> Self;
    fn create(&self, id: &str, key: &[u8; 32]) -> CreateResult;
    fn read(&self, id: &str) -> ReadResult;
    fn targets(&self) -> Vec<String>;
    fn writes(&self) -> usize;
    fn fail_lock(&self);
    fn inject_read(&self, result: InjectedRead);
    fn released_buffers(&self) -> Vec<Vec<u8>>;
}

pub(super) fn target_namespaces_and_ids_are_distinct<H: Harness>() {
    let debug = H::new("debug");
    let release = H::new("release");
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    assert_eq!(debug.create(&a, &[1; 32]), CreateResult::Created);
    assert_eq!(debug.create(&b, &[2; 32]), CreateResult::Created);
    assert_eq!(release.create(&a, &[3; 32]), CreateResult::Created);
    let dt = debug.targets();
    let rt = release.targets();
    assert_eq!(dt.len(), 2);
    assert_eq!(rt.len(), 1);
    assert_ne!(dt[0], dt[1]);
    assert_ne!(dt[0], rt[0]);
    assert!(dt[0].contains("debug") && dt[0].contains(&a));
    assert!(dt[1].contains("debug") && dt[1].contains(&b));
    assert!(rt[0].contains("release") && rt[0].contains(&a));
}

pub(super) fn concurrent_create_never_overwrites<H: Harness>() {
    let store = H::new("debug");
    let barrier = Arc::new(Barrier::new(3));
    let launch = |byte, store: H, barrier: Arc<Barrier>| std::thread::spawn(move || {
        barrier.wait();
        (byte, store.create(&"a".repeat(64), &[byte; 32]))
    });
    let a = launch(1, store.clone(), barrier.clone());
    let b = launch(2, store.clone(), barrier.clone());
    barrier.wait();
    let results = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(results.iter().filter(|(_, r)| *r == CreateResult::Created).count(), 1);
    assert_eq!(results.iter().filter(|(_, r)| *r == CreateResult::AlreadyExists).count(), 1);
    let winner = results.iter().find(|(_, r)| *r == CreateResult::Created).unwrap().0;
    assert_eq!(store.read(&"a".repeat(64)), ReadResult::Found([winner; 32]));
    assert_eq!(store.writes(), 1);
}

pub(super) fn lock_failure_performs_no_write<H: Harness>() {
    let store = H::new("debug");
    store.fail_lock();
    assert_eq!(store.create(&"a".repeat(64), &[7; 32]), CreateResult::Unavailable);
    assert_eq!(store.writes(), 0);
}

pub(super) fn missing_read_is_missing<H: Harness>() {
    let store = H::new("debug");
    store.inject_read(InjectedRead::Missing);
    assert_eq!(store.read(&"a".repeat(64)), ReadResult::Missing);
    assert_eq!(store.writes(), 0);
}

pub(super) fn denied_read_is_unavailable<H: Harness>() {
    let store = H::new("debug");
    store.inject_read(InjectedRead::Denied);
    assert_eq!(store.read(&"a".repeat(64)), ReadResult::Unavailable);
    assert_eq!(store.writes(), 0);
}

pub(super) fn malformed_blobs_are_corrupt<H: Harness>() {
    for size in [0, 31, 33] {
        let store = H::new("debug");
        store.inject_read(InjectedRead::BlobLength(size));
        assert_eq!(store.read(&"a".repeat(64)), ReadResult::Corrupt);
        assert_eq!(store.writes(), 0);
    }
}

pub(super) fn read_buffer_is_zeroed_before_release<H: Harness>() {
    let store = H::new("debug");
    assert_eq!(store.create(&"a".repeat(64), &[0x5a; 32]), CreateResult::Created);
    assert_eq!(store.read(&"a".repeat(64)), ReadResult::Found([0x5a; 32]));
    let buffers = store.released_buffers();
    assert!(!buffers.is_empty(), "必须观察到真实缓冲释放");
    assert!(buffers.iter().all(|b| !b.is_empty() && b.iter().all(|x| *x == 0)));
}

pub(super) fn corrupt_read_buffer_is_zeroed_before_release<H: Harness>() {
    let store = H::new("debug");
    store.inject_read(InjectedRead::BlobLength(31));
    assert_eq!(store.read(&"a".repeat(64)), ReadResult::Corrupt);
    let buffers = store.released_buffers();
    assert!(!buffers.is_empty(), "损坏路径也必须释放缓冲");
    assert!(buffers.iter().all(|b| !b.is_empty() && b.iter().all(|x| *x == 0)));
}

macro_rules! windows_credential_store_contract {
    ($harness:ty) => {
        #[test] fn target_includes_namespace_and_key_id() { windows_credential_store_contract_tests::target_namespaces_and_ids_are_distinct::<$harness>(); }
        #[test] fn concurrent_create_does_not_overwrite() { windows_credential_store_contract_tests::concurrent_create_never_overwrites::<$harness>(); }
        #[test] fn lock_failure_does_not_write() { windows_credential_store_contract_tests::lock_failure_performs_no_write::<$harness>(); }
        #[test] fn missing_is_classified() { windows_credential_store_contract_tests::missing_read_is_missing::<$harness>(); }
        #[test] fn denial_is_classified() { windows_credential_store_contract_tests::denied_read_is_unavailable::<$harness>(); }
        #[test] fn malformed_blob_is_classified() { windows_credential_store_contract_tests::malformed_blobs_are_corrupt::<$harness>(); }
        #[test] fn successful_read_clears_buffer() { windows_credential_store_contract_tests::read_buffer_is_zeroed_before_release::<$harness>(); }
        #[test] fn corrupt_read_clears_buffer() { windows_credential_store_contract_tests::corrupt_read_buffer_is_zeroed_before_release::<$harness>(); }
    };
}
pub(super) use windows_credential_store_contract;
