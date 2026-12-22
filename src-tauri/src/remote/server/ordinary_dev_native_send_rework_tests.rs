//! 普通 Windows dev 返工（2026-12-13）· 行为级 RED/GREEN。
//!
//! 覆盖：单趟采集内核（原语替身驱动真实内核）、探测缓存与单飞、已批准 CLI
//! 对象贯穿执行边界、async 热路径去阻塞。夹具与 HTTP 辅助函数复用父模块。
//!
//! 纪律：不启动真实进程、不读真实用户目录；只经原语替身与替身执行边界计数。

#![allow(clippy::too_many_arguments)]

use super::*;
use crate::remote::ordinary_dev_native_send::capability as cap;
use crate::remote::ordinary_dev_native_send::probe;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

// ============================================================
// FakePrimitives：操作系统原语替身（驱动真实采集内核，只替换最底层原语）
// ============================================================

const OFFICIAL_FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";
const FAKE_PACKAGE_FULL: &str = "OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn cli_path_for(root: &Path) -> PathBuf {
    root.join("app").join("resources").join("codex.exe")
}

fn stamp_for(file_index: u64, len: u64) -> cap::CliObjectStamp {
    cap::CliObjectStamp {
        volume_serial: 111,
        file_index,
        len,
        modified: 333,
    }
}

#[derive(Clone)]
struct HostSpec {
    family: String,
    full_name: String,
    pid: u32,
    created: u64,
}

impl HostSpec {
    fn generation(&self) -> String {
        format!("{}:{}:{}", self.full_name, self.pid, self.created)
    }
}

struct FakeState {
    primary: HostSpec,
    second: Option<HostSpec>,
    install_root: PathBuf,
    cli_bytes: Vec<u8>,
    cli_stamp: cap::CliObjectStamp,
    observe_delay_ms: u64,
    run_delay_ms: u64,
    // 按调用序号（从 1 计）的 run_cli 延迟覆盖：未设置的调用沿用 run_delay_ms。
    run_delay_for_call: std::collections::HashMap<usize, u64>,
    run_call_count: usize,
    digest_fail: bool,
    restamp_override: Option<cap::CliObjectStamp>,
    version_none: bool,
    observe_calls: usize,
    install_root_calls: usize,
    open_calls: usize,
    read_attempts: usize,
    digest_bytes: u64,
    restamp_calls: usize,
    storage_reads: usize,
    storage_delay_ms: u64,
    // 主库 / WAL 的身份戳信号（None = 取不到信号）。
    storage_stamp: Option<cap::CliObjectStamp>,
    wal_stamp: Option<cap::CliObjectStamp>,
    // 受控持有：失败开关 + 计数 + 在位句柄数 + 已持有对象记录。
    hold_fail: bool,
    hold_calls: usize,
    held_outstanding: usize,
    hold_log: Vec<(PathBuf, cap::CliObjectStamp)>,
    run_log: Vec<Vec<String>>,
    stamp_at_log: Vec<PathBuf>,
}

struct FakeReader {
    cursor: Cursor<Vec<u8>>,
    shared: Arc<Mutex<FakeState>>,
    fail: bool,
}

impl Read for FakeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.read_attempts += 1;
        }
        if self.fail {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "synthetic digest read failure",
            ));
        }
        let read = self.cursor.read(buf)?;
        if read > 0 {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.digest_bytes += read as u64;
        }
        Ok(read)
    }
}

impl probe::CliObjectReader for FakeReader {
    fn restamp(&self) -> Option<cap::CliObjectStamp> {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.restamp_calls += 1;
        Some(state.restamp_override.unwrap_or(state.cli_stamp))
    }
}

/// 受控持有句柄的替身：持有期间「在位」计数 +1，丢弃（Drop）时 -1；
/// 同一句柄的 restamp 返回当前 CLI 身份戳（持有不读内容，读即 EOF）。
#[allow(dead_code)]
struct HeldFakeReader {
    shared: Arc<Mutex<FakeState>>,
}

impl std::io::Read for HeldFakeReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl probe::CliObjectReader for HeldFakeReader {
    fn restamp(&self) -> Option<cap::CliObjectStamp> {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.restamp_calls += 1;
        Some(state.cli_stamp)
    }
}

impl Drop for HeldFakeReader {
    fn drop(&mut self) {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.held_outstanding = state.held_outstanding.saturating_sub(1);
    }
}

struct FakePrimitives {
    state: Arc<Mutex<FakeState>>,
}

impl FakePrimitives {
    fn new() -> Self {
        let bytes: Vec<u8> = b"fake codex cli bytes".to_vec();
        let stamp = stamp_for(222, bytes.len() as u64);
        Self {
            state: Arc::new(Mutex::new(FakeState {
                primary: HostSpec {
                    family: OFFICIAL_FAMILY.into(),
                    full_name: FAKE_PACKAGE_FULL.into(),
                    pid: 4242,
                    created: 987654,
                },
                second: None,
                install_root: PathBuf::from("C:").join("synthetic").join("package"),
                cli_bytes: bytes,
                cli_stamp: stamp,
                observe_delay_ms: 0,
                run_delay_ms: 0,
                run_delay_for_call: std::collections::HashMap::new(),
                run_call_count: 0,
                digest_fail: false,
                restamp_override: None,
                version_none: false,
                observe_calls: 0,
                install_root_calls: 0,
                open_calls: 0,
                read_attempts: 0,
                digest_bytes: 0,
                restamp_calls: 0,
                storage_reads: 0,
                storage_delay_ms: 0,
                // 真实 Windows 上 `queue_1.sqlite` 存在：默认「主库信号可读」，
                // 需要「取不到」负例的用例显式 `set_storage_stamp(None)`。
                storage_stamp: Some(stamp_for(301, 111)),
                wal_stamp: None,
                hold_fail: false,
                hold_calls: 0,
                held_outstanding: 0,
                hold_log: Vec::new(),
                run_log: Vec::new(),
                stamp_at_log: Vec::new(),
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cli_path(&self) -> PathBuf {
        cli_path_for(&self.lock().install_root.clone())
    }

    fn default_generation(&self) -> String {
        self.lock().primary.generation()
    }

    fn current_stamp(&self) -> cap::CliObjectStamp {
        self.lock().cli_stamp
    }

    fn bytes_snapshot(&self) -> Vec<u8> {
        self.lock().cli_bytes.clone()
    }

    fn expected_sha(&self) -> String {
        sha256_hex(&self.bytes_snapshot())
    }

    fn set_primary_family(&self, family: &str) {
        self.lock().primary.family = family.into();
    }

    fn set_second_host(&self, spec: HostSpec) {
        self.lock().second = Some(spec);
    }

    fn set_cli_stamp_and_bytes(&self, bytes: Vec<u8>, stamp: cap::CliObjectStamp) {
        let mut state = self.lock();
        state.cli_bytes = bytes;
        state.cli_stamp = stamp;
    }

    fn set_cli_stamp(&self, stamp: cap::CliObjectStamp) {
        self.lock().cli_stamp = stamp;
    }

    fn set_version_none(&self, value: bool) {
        self.lock().version_none = value;
    }

    fn set_observe_delay(&self, ms: u64) {
        self.lock().observe_delay_ms = ms;
    }

    fn set_run_delay(&self, ms: u64) {
        self.lock().run_delay_ms = ms;
    }

    // 第 n 次（从 1 计）run_cli 调用先睡 ms 毫秒；未设置的调用沿用 run_delay_ms。
    fn set_run_delay_for_call(&self, call: usize, ms: u64) {
        self.lock().run_delay_for_call.insert(call, ms);
    }

    // read_storage_contract 先睡 ms 毫秒（睡时不持替身状态锁）。
    fn set_storage_delay(&self, ms: u64) {
        self.lock().storage_delay_ms = ms;
    }

    // object_stamp_at 对主库 queue_1.sqlite 返回的戳（None = 取不到主库信号）。
    fn set_storage_stamp(&self, stamp: Option<cap::CliObjectStamp>) {
        self.lock().storage_stamp = stamp;
    }

    // object_stamp_at 对 WAL queue_1.sqlite-wal 返回的戳（None = 取不到 WAL 信号）。
    fn set_wal_stamp(&self, stamp: Option<cap::CliObjectStamp>) {
        self.lock().wal_stamp = stamp;
    }

    // 为真时 hold_cli 返回 None（持有失败）。
    fn set_hold_fail(&self, value: bool) {
        self.lock().hold_fail = value;
    }

    fn hold_calls(&self) -> usize {
        self.lock().hold_calls
    }

    fn held_outstanding(&self) -> usize {
        self.lock().held_outstanding
    }

    fn hold_log(&self) -> Vec<(PathBuf, cap::CliObjectStamp)> {
        self.lock().hold_log.clone()
    }

    fn set_digest_fail(&self, value: bool) {
        self.lock().digest_fail = value;
    }

    fn set_restamp_override(&self, value: Option<cap::CliObjectStamp>) {
        self.lock().restamp_override = value;
    }

    fn run_log(&self) -> Vec<Vec<String>> {
        self.lock().run_log.clone()
    }

    fn digest_bytes_total(&self) -> u64 {
        self.lock().digest_bytes
    }

    fn restamp_calls(&self) -> usize {
        self.lock().restamp_calls
    }

    fn observe_calls(&self) -> usize {
        self.lock().observe_calls
    }

    fn read_attempts(&self) -> usize {
        self.lock().read_attempts
    }

    fn open_calls(&self) -> usize {
        self.lock().open_calls
    }

    #[allow(dead_code)]
    fn install_root_calls(&self) -> usize {
        self.lock().install_root_calls
    }

    fn storage_reads(&self) -> usize {
        self.lock().storage_reads
    }

    #[allow(dead_code)]
    fn stamp_at_log(&self) -> Vec<PathBuf> {
        self.lock().stamp_at_log.clone()
    }
}

fn count_runs(log: &[Vec<String>], args: &[&str]) -> usize {
    let wanted: Vec<String> = args.iter().map(|item| (*item).to_string()).collect();
    log.iter()
        .filter(|entry| entry.as_slice() == wanted.as_slice())
        .count()
}

impl probe::OrdinaryHostPrimitives for FakePrimitives {
    fn observe_host(&self) -> probe::HostObservation {
        let (spec, delay, root) = {
            let mut state = self.lock();
            state.observe_calls += 1;
            let spec = if state.observe_calls >= 2 {
                state
                    .second
                    .clone()
                    .unwrap_or_else(|| state.primary.clone())
            } else {
                state.primary.clone()
            };
            (spec, state.observe_delay_ms, state.install_root.clone())
        };
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        probe::HostObservation::Unique(probe::ProbedHost {
            pid: spec.pid,
            image: root.join("app").join("ChatGPT.exe"),
            package_family: spec.family,
            package_full_name: spec.full_name,
            created: spec.created,
        })
    }

    fn install_root(&self, _package_full_name: &str) -> Option<PathBuf> {
        let mut state = self.lock();
        state.install_root_calls += 1;
        Some(state.install_root.clone())
    }

    fn same_file_identity(&self, image: &Path, expected: &Path) -> bool {
        image == expected
    }

    fn open_cli(&self, install_root: &Path) -> Option<probe::OpenedCli> {
        let (bytes, stamp, fail) = {
            let mut state = self.lock();
            state.open_calls += 1;
            if install_root != state.install_root.as_path() {
                return None;
            }
            (state.cli_bytes.clone(), state.cli_stamp, state.digest_fail)
        };
        Some(probe::OpenedCli {
            reader: Box::new(FakeReader {
                cursor: Cursor::new(bytes),
                shared: self.state.clone(),
                fail,
            }),
            path: cli_path_for(install_root),
            stamp,
        })
    }

    fn object_stamp_at(&self, path: &Path) -> Option<cap::CliObjectStamp> {
        let mut state = self.lock();
        state.stamp_at_log.push(path.to_path_buf());
        if path == cli_path_for(&state.install_root.clone()) {
            return Some(state.cli_stamp);
        }
        // 主库与 WAL 靠文件名区分（object_stamp_at 只收到路径）。
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string);
        match file_name.as_deref() {
            Some("queue_1.sqlite") => state.storage_stamp,
            Some("queue_1.sqlite-wal") => state.wal_stamp,
            _ => None,
        }
    }

    fn hold_cli(&self, cli: &cap::ApprovedCli) -> Option<probe::HeldCli> {
        let mut state = self.lock();
        state.hold_calls += 1;
        if state.hold_fail {
            return None;
        }
        // 与批准时不一致（路径或身份戳已漂移）不可持有。
        let expected_path = cli_path_for(&state.install_root.clone());
        if cli.path != expected_path || cli.stamp != state.cli_stamp {
            return None;
        }
        state.held_outstanding += 1;
        state.hold_log.push((cli.path.clone(), cli.stamp));
        Some(probe::HeldCli {
            reader: Box::new(HeldFakeReader {
                shared: self.state.clone(),
            }),
        })
    }

    fn run_cli(&self, _cli: &Path, args: &[&str], _timeout_ms: u64) -> Option<probe::CliRunOutput> {
        let (delay, version_none) = {
            let mut state = self.lock();
            state.run_call_count += 1;
            let delay = state
                .run_delay_for_call
                .get(&state.run_call_count)
                .copied()
                .unwrap_or(state.run_delay_ms);
            state
                .run_log
                .push(args.iter().map(|item| (*item).to_string()).collect());
            (delay, state.version_none)
        };
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        if args.len() == 1 && args[0] == "--version" {
            if version_none {
                return None;
            }
            return Some(probe::CliRunOutput {
                exit_code: 0,
                stdout: "codex-cli 0.177.1".into(),
                stderr: String::new(),
            });
        }
        if args.len() == 2 && args[0] == "queue" && args[1] == "--help" {
            return Some(probe::CliRunOutput {
                exit_code: 0,
                // 真实 `codex queue --help` 除 Usage 行外还有选项说明段；替身必须同形，
                // 否则「要求选项说明」的契约校验会把它判为不可证（夹具失真，不是实现缺陷）。
                stdout: "Usage: codex queue --thread <THREAD> --message <TEXT>

Options:
  --thread <THREAD>    Thread id to enqueue into
  --message <TEXT>     Message text to enqueue"
                    .into(),
                stderr: String::new(),
            });
        }
        Some(probe::CliRunOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "synthetic unexpected argv".into(),
        })
    }

    fn read_storage_contract(&self, _codex_home: &Path) -> Option<cap::StorageContract> {
        let delay = self.lock().storage_delay_ms;
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        self.lock().storage_reads += 1;
        Some(probe::canonical_storage_contract())
    }
}

/// RAII 守卫：装原语替身并复位两个探针预算，析构全部复位（含注入观测槽）。
struct PrimitiveGuard {
    #[allow(dead_code)]
    fake: Arc<FakePrimitives>,
}

impl PrimitiveGuard {
    fn install(fake: Arc<FakePrimitives>) -> Self {
        let primitives: Arc<dyn probe::OrdinaryHostPrimitives> = fake.clone();
        probe::install_test_primitives(Some(primitives));
        probe::set_probe_wait_budget_for_test(0);
        probe::set_probe_backoff_for_test(None);
        Self { fake }
    }
}

impl Drop for PrimitiveGuard {
    fn drop(&mut self) {
        probe::install_test_primitives(None);
        probe::set_probe_wait_budget_for_test(0);
        probe::set_probe_backoff_for_test(None);
        probe::install_test_observation(None);
    }
}

type TestExpected = crate::remote::codex_native_queue_reader::protocol::Expected;
type TestStartup = crate::remote::codex_native_queue_reader::windows_process::StartupScope;

fn observe_now(
    expected: &TestExpected,
    startup: &TestStartup,
    host_generation: &str,
) -> cap::ObservedFacts {
    probe::observe_facts(
        host_generation,
        expected,
        startup,
        None,
        cap::RuntimeFacts::default(),
    )
}

/// 内核模式的按动作绑定：真实绑定完成后清掉注入观测，走原语替身驱动的真实内核。
fn kernel_bound_action() -> (Env, TestExpected, TestStartup) {
    let (env, expected, startup) = capability_snapshot_bound_action();
    probe::install_test_observation(None);
    (env, expected, startup)
}

/// 按「本次实际观测」登记证据：formal 由本次绑定的 Expected 派生，
/// argv/storage 为替身实际返回的 canonical 契约。
fn install_evidence_for_expected(expected: &TestExpected) {
    let argv = probe::canonical_argv_contract();
    let storage = probe::canonical_storage_contract();
    let formal = probe::formal_contract_from_expected(expected)
        .expect("夹具按动作绑定的 Expected 必须派生出 formal 契约");
    let evidence = cap::SemanticEvidence {
        operation: cap::OrdinaryCapability::EnqueueLoadedIdleText
            .as_str()
            .to_string(),
        fingerprint: cap::contract_fingerprint(&argv, &storage, &formal),
        argv_hash: Some(cap::argv_contract_hash(&argv)),
        storage_hash: Some(cap::storage_contract_hash(&storage)),
        formal_hash: Some(cap::formal_contract_hash(&formal)),
        revoked: false,
        rule_version: cap::CONTRACT_RULE_VERSION,
    };
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Usable(evidence),
    ));
}

/// 内核模式整链夹具：清注入观测与注入宿主事实（避免 M1 事实覆盖内核事实），
/// 装原语替身，并按实际观测登记证据。
fn kernel_fixture() -> (Fixture, Arc<FakePrimitives>, PrimitiveGuard) {
    let f = Fixture::new();
    probe::install_test_observation(None);
    nq::install_test_host_facts(None);
    nq::install_test_host_facts_shared(None);
    let fake = Arc::new(FakePrimitives::new());
    let guard = PrimitiveGuard::install(fake.clone());
    let runtime =
        crate::remote::ordinary_dev_native_send::runtime().expect("夹具普通运行态必须已装配");
    let root = f._env.root.path().to_path_buf();
    let codex_home = root.join(".codex");
    let (expected, _startup) = crate::remote::ordinary_dev_native_send::bind_action_target(
        &runtime,
        &root,
        &codex_home,
        THREAD_A,
    )
    .expect("夹具按动作绑定必须成功");
    install_evidence_for_expected(&expected);
    (f, fake, guard)
}

// ============================================================
// K 组：直接驱动采集内核（原语替身）
// ============================================================

/// K1：非官方包族、其余全合法，不得执行任何 CLI、不得读取摘要。
#[test]
fn ordinary_dev_native_send_rework_kernel_family_mismatch_runs_no_cli() {
    let _env = Env::new();
    probe::install_test_observation(None);
    let fake = Arc::new(FakePrimitives::new());
    fake.set_primary_family("Contoso.Fake_zzzz");
    let _guard = PrimitiveGuard::install(fake.clone());

    let result = probe::current_grant(None);
    assert!(
        matches!(&result, Err(probe::GrantRefusal::HostUnproven)),
        "非官方包族必须拒绝授予 HostUnproven，实际: {:?}",
        result.as_ref().map(|grant| grant.host_generation.clone())
    );
    let log = fake.run_log();
    assert!(
        log.is_empty(),
        "包族不符时不得执行任何 CLI，实际日志: {log:?}"
    );
    assert_eq!(
        fake.digest_bytes_total(),
        0,
        "包族不符时不得读取 CLI 摘要，实际累计字节: {}",
        fake.digest_bytes_total()
    );
    assert!(
        fake.observe_calls() >= 1,
        "内核必须实际观测过宿主（observe_calls={}）",
        fake.observe_calls()
    );
    // C5 守卫：包族不符时连受控打开都不许发生（open_calls 必须为 0）。
    assert_eq!(
        fake.open_calls(),
        0,
        "包族不符时不得受控打开 CLI（open_calls 必须为 0），实际: {}",
        fake.open_calls()
    );
}

/// K2：宿主在两趟之间换代（第二趟为非官方包族宿主），不得执行任何 CLI。
#[test]
fn ordinary_dev_native_send_rework_kernel_host_changes_between_passes_runs_no_cli() {
    let _env = Env::new();
    probe::install_test_observation(None);
    let fake = Arc::new(FakePrimitives::new());
    fake.set_second_host(HostSpec {
        family: "Contoso.Fake_zzzz".into(),
        full_name: "Contoso.Fake_1.0.0.0_x64__zzzz".into(),
        pid: 5555,
        created: 111,
    });
    let _guard = PrimitiveGuard::install(fake.clone());

    let result = probe::current_grant(None);
    assert!(
        matches!(&result, Err(probe::GrantRefusal::HostUnproven)),
        "宿主在观测间换成非官方包族必须拒绝授予，实际: {:?}",
        result.as_ref().map(|grant| grant.host_generation.clone())
    );
    let log = fake.run_log();
    assert!(
        log.is_empty(),
        "宿主换代未证时不得执行任何 CLI，实际日志: {log:?}"
    );
}

/// K3：摘要读取立即出错，身份未证且不得执行任何 CLI。
#[test]
fn ordinary_dev_native_send_rework_kernel_digest_read_failure_is_unproven_and_runs_no_cli() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_digest_fail(true);
    let _guard = PrimitiveGuard::install(fake.clone());

    let facts = observe_now(&expected, &startup, &fake.default_generation());
    assert!(
        !facts.host.cli_identity_proven,
        "摘要读取失败后 cli_identity_proven 必须为 false，实际: {:?}",
        facts.host
    );
    assert_eq!(
        facts.host.cli_sha256, None,
        "摘要读取失败后 cli_sha256 必须为 None，实际: {:?}",
        facts.host.cli_sha256
    );
    assert!(
        facts.argv.is_none(),
        "摘要读取失败后 argv 必须未证（None），实际: {:?}",
        facts.argv
    );
    let log = fake.run_log();
    assert!(
        log.is_empty(),
        "摘要读取失败后不得执行任何 CLI，实际日志: {log:?}"
    );
    assert!(
        fake.read_attempts() >= 1,
        "内核必须实际尝试过从持有句柄读取摘要（read_attempts={}），否则失败结论为空转",
        fake.read_attempts()
    );
}

/// K4：摘要读完后 restamp 身份不符，身份未证且不得执行任何 CLI。
#[test]
fn ordinary_dev_native_send_rework_kernel_restamp_mismatch_is_unproven_and_runs_no_cli() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let mut drifted = fake.current_stamp();
    drifted.file_index += 999;
    fake.set_restamp_override(Some(drifted));
    let _guard = PrimitiveGuard::install(fake.clone());

    let facts = observe_now(&expected, &startup, &fake.default_generation());
    assert!(
        !facts.host.cli_identity_proven,
        "restamp 不符后 cli_identity_proven 必须为 false，实际: {:?}",
        facts.host
    );
    assert_eq!(
        facts.host.cli_sha256, None,
        "restamp 不符后 cli_sha256 必须为 None，实际: {:?}",
        facts.host.cli_sha256
    );
    assert!(
        facts.argv.is_none(),
        "restamp 不符后 argv 必须未证（None），实际: {:?}",
        facts.argv
    );
    let log = fake.run_log();
    assert!(
        log.is_empty(),
        "restamp 不符后不得执行任何 CLI，实际日志: {log:?}"
    );
    assert!(
        fake.restamp_calls() >= 1,
        "内核必须在摘要读完后于同一句柄复核身份戳（restamp_calls={}）",
        fake.restamp_calls()
    );
}

/// K5：合法替身冷探测恰好执行 --version 与 queue --help 各一次（同包不重复）。
#[test]
fn ordinary_dev_native_send_rework_kernel_cold_probe_runs_version_and_help_exactly_once() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());

    let facts = observe_now(&expected, &startup, &fake.default_generation());
    let log = fake.run_log();
    assert_eq!(
        log,
        vec![
            vec!["--version".to_string()],
            vec!["queue".to_string(), "--help".to_string()],
        ],
        "冷探测必须依次恰好执行 --version、queue --help 各一次，实际日志: {log:?}"
    );
    assert_eq!(
        facts.host.cli_version.as_deref(),
        Some("0.177.1"),
        "cli_version 必须来自 --version 实测，实际: {:?}",
        facts.host.cli_version
    );
    assert_eq!(
        facts.host.cli_sha256.as_deref(),
        Some(fake.expected_sha().as_str()),
        "cli_sha256 必须等于替身 CLI 字节现算摘要，实际: {:?}",
        facts.host.cli_sha256
    );
    let argv = facts.argv.as_ref().expect("argv 契约必须已证，实际: None");
    assert_eq!(
        cap::argv_contract_hash(argv),
        cap::argv_contract_hash(&probe::canonical_argv_contract()),
        "观测 argv 契约必须等于规范契约（哈希比对）"
    );
    let storage = facts
        .storage
        .as_ref()
        .expect("storage 契约必须已证，实际: None");
    assert_eq!(
        cap::storage_contract_hash(storage),
        cap::storage_contract_hash(&probe::canonical_storage_contract()),
        "观测 storage 契约必须等于替身返回的规范契约（哈希比对）"
    );
}

/// K6：热命中不重跑探针、不重读摘要，两次摘要一致。
#[test]
fn ordinary_dev_native_send_rework_kernel_hot_hit_same_install_generation_runs_no_cli_no_digest() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    let cli_len = fake.bytes_snapshot().len() as u64;

    let first = observe_now(&expected, &startup, &generation);
    let second = observe_now(&expected, &startup, &generation);

    let log = fake.run_log();
    assert_eq!(
        log.len(),
        2,
        "热命中后 run_cli 日志仍应只有冷探测的 2 条，实际: {log:?}"
    );
    assert_eq!(
        fake.digest_bytes_total(),
        cli_len,
        "热命中不得重读摘要（累计字节必须仍为 CLI 长度 {cli_len}），实际: {}",
        fake.digest_bytes_total()
    );
    assert_eq!(
        first.host.cli_sha256, second.host.cli_sha256,
        "两次观测摘要必须一致，实际 first={:?} second={:?}",
        first.host.cli_sha256, second.host.cli_sha256
    );
    assert_eq!(
        second.host.cli_sha256.as_deref(),
        Some(fake.expected_sha().as_str()),
        "热命中摘要必须等于替身字节现算摘要，实际: {:?}",
        second.host.cli_sha256
    );
}

/// K7：安装代际变化（CLI 身份戳与字节内容都换）恰好重探一次。
#[test]
fn ordinary_dev_native_send_rework_kernel_install_generation_change_reprobes_once() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    let first_len = fake.bytes_snapshot().len() as u64;

    let _first = observe_now(&expected, &startup, &generation);
    let _hot = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.run_log().len(),
        2,
        "换代前热命中日志必须仍为 2 条，实际: {:?}",
        fake.run_log()
    );

    let new_bytes: Vec<u8> = b"fake codex cli bytes v2".to_vec();
    let new_stamp = stamp_for(223, new_bytes.len() as u64);
    fake.set_cli_stamp_and_bytes(new_bytes.clone(), new_stamp);

    let reprobed = observe_now(&expected, &startup, &generation);
    let log = fake.run_log();
    assert_eq!(
        log.len(),
        4,
        "换代后必须恰好新增 --version 与 queue --help 各一条（共 4 条），实际: {log:?}"
    );
    assert_eq!(
        log[2],
        vec!["--version".to_string()],
        "换代后第 3 条必须是 --version，实际日志: {log:?}"
    );
    assert_eq!(
        log[3],
        vec!["queue".to_string(), "--help".to_string()],
        "换代后第 4 条必须是 queue --help，实际日志: {log:?}"
    );
    assert_eq!(
        reprobed.host.cli_sha256.as_deref(),
        Some(sha256_hex(&new_bytes).as_str()),
        "换代后摘要必须变为新内容摘要，实际: {:?}",
        reprobed.host.cli_sha256
    );
    assert_eq!(
        fake.digest_bytes_total(),
        first_len + new_bytes.len() as u64,
        "换代重探必须只再读一遍新字节，实际累计: {}",
        fake.digest_bytes_total()
    );
}

/// K8：传入与实测不符的宿主代际，保守拒绝且不跑 CLI。
#[test]
fn ordinary_dev_native_send_rework_kernel_host_generation_mismatch_is_conservative_and_runs_no_cli()
{
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());

    let facts = observe_now(
        &expected,
        &startup,
        "definitely-not-the-measured-generation",
    );
    assert!(
        !facts.host.unique_host,
        "宿主代际不符时 unique_host 必须为 false（保守拒绝），实际: {:?}",
        facts.host
    );
    assert!(
        facts.argv.is_none(),
        "宿主代际不符时 argv 必须未证（None），实际: {:?}",
        facts.argv
    );
    let log = fake.run_log();
    assert!(
        log.is_empty(),
        "宿主代际不符时不得执行任何 CLI，实际日志: {log:?}"
    );
    assert!(
        fake.observe_calls() >= 1,
        "内核必须实际观测过宿主才能判定代际不符（observe_calls={}），否则拒绝结论为空转",
        fake.observe_calls()
    );
}

/// K9：4 线程同时冷探测同一合法替身，只探一次，全部返回相同摘要。
#[test]
fn ordinary_dev_native_send_rework_kernel_concurrent_cold_requests_probe_once() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_run_delay(80);
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    let expected_sha = fake.expected_sha();

    let results: Vec<Option<String>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let expected_ref = &expected;
            let startup_ref = &startup;
            let generation_ref = &generation;
            handles.push(scope.spawn(move || {
                observe_now(expected_ref, startup_ref, generation_ref)
                    .host
                    .cli_sha256
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("观测线程不得 panic"))
            .collect()
    });

    for (index, sha) in results.iter().enumerate() {
        assert_eq!(
            sha.as_deref(),
            Some(expected_sha.as_str()),
            "并发观测第 {index} 个线程必须返回相同摘要（期望 {expected_sha}），实际: {sha:?}"
        );
    }
    let log = fake.run_log();
    assert_eq!(
        count_runs(&log, &["--version"]),
        1,
        "并发冷探测 --version 必须恰好执行 1 次（单飞），实际日志: {log:?}"
    );
    assert_eq!(
        count_runs(&log, &["queue", "--help"]),
        1,
        "并发冷探测 queue --help 必须恰好执行 1 次（单飞），实际日志: {log:?}"
    );
}

/// K10：探针失败后退避期内不再执行，退避期后恢复正常执行并得完整事实。
#[test]
fn ordinary_dev_native_send_rework_kernel_probe_failure_backs_off_then_recovers() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_version_none(true);
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    probe::set_probe_backoff_for_test(Some(300));

    let first = observe_now(&expected, &startup, &generation);
    assert!(
        first.argv.is_none(),
        "版本探针超时（run_cli 返回 None）后 argv 必须未证，实际: {:?}",
        first.argv
    );
    assert_eq!(
        first.host.cli_version, None,
        "版本探针超时后 cli_version 必须为 None，实际: {:?}",
        first.host.cli_version
    );
    let log_after_first = fake.run_log();

    let second = observe_now(&expected, &startup, &generation);
    assert!(
        second.argv.is_none(),
        "退避期内的观测仍必须未证，实际: {:?}",
        second.argv
    );
    assert_eq!(
        fake.run_log(),
        log_after_first,
        "退避期内第二次观测不得新增 CLI 执行（期望日志不变: {log_after_first:?}），实际: {:?}",
        fake.run_log()
    );

    fake.set_version_none(false);
    std::thread::sleep(Duration::from_millis(500));
    let third = observe_now(&expected, &startup, &generation);
    assert!(
        third.argv.is_some(),
        "退避期后恢复正常的观测必须得到 argv 契约，实际: {:?}",
        third.argv
    );
    assert_eq!(
        third.host.cli_version.as_deref(),
        Some("0.177.1"),
        "退避期后 cli_version 必须恢复实测值，实际: {:?}",
        third.host.cli_version
    );
    assert_eq!(
        third.host.cli_sha256.as_deref(),
        Some(fake.expected_sha().as_str()),
        "退避期后摘要必须等于替身字节现算摘要，实际: {:?}",
        third.host.cli_sha256
    );
}

/// K11：超预算的在飞探针迟到结果按代际丢弃，不得覆盖更新的探针结果。
#[test]
fn ordinary_dev_native_send_rework_kernel_stale_probe_result_is_discarded_by_generation() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_run_delay(1500);
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    probe::set_probe_wait_budget_for_test(400);

    let old_bytes = fake.bytes_snapshot();
    let new_bytes: Vec<u8> = b"fake codex cli bytes new".to_vec();
    let new_stamp = stamp_for(224, new_bytes.len() as u64);
    let new_sha = sha256_hex(&new_bytes);

    std::thread::scope(|scope| {
        let expected_ref = &expected;
        let startup_ref = &startup;
        let generation_ref = &generation;
        let stale_handle = scope.spawn(move || {
            observe_now(expected_ref, startup_ref, generation_ref)
                .host
                .cli_sha256
        });

        std::thread::sleep(Duration::from_millis(600));
        fake.set_run_delay(0);
        fake.set_cli_stamp_and_bytes(new_bytes.clone(), new_stamp);

        let fresh = observe_now(&expected, &startup, &generation);
        assert_eq!(
            fresh.host.cli_sha256.as_deref(),
            Some(new_sha.as_str()),
            "超预算后主线程新探针必须得到新内容摘要，实际: {:?}",
            fresh.host.cli_sha256
        );
        let log_after_fresh = fake.run_log();

        let _late = stale_handle.join().expect("迟到探针线程不得 panic");
        let after_stale = observe_now(&expected, &startup, &generation);
        assert_eq!(
            fake.run_log(),
            log_after_fresh,
            "迟到结果丢弃后再次观测必须热命中（日志不变: {log_after_fresh:?}），实际: {:?}",
            fake.run_log()
        );
        assert_eq!(
            after_stale.host.cli_sha256.as_deref(),
            Some(new_sha.as_str()),
            "迟到结果不得覆盖新摘要（期望新摘要 {new_sha}，旧内容摘要 {}），实际: {:?}",
            sha256_hex(&old_bytes),
            after_stale.host.cli_sha256
        );
    });
}

/// K12：临发复核已批准 CLI 对象，同路径对象变更（身份戳漂移）必须检出。
#[test]
fn ordinary_dev_native_send_rework_kernel_recheck_detects_same_path_object_change() {
    let _env = Env::new();
    probe::install_test_observation(None);
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    let original_stamp = fake.current_stamp();

    let grant = probe::current_grant(None).expect("合法替身必须能取到宿主授予");
    assert!(
        probe::recheck_approved_cli(&grant.approved_cli),
        "未变更时临发复核已批准 CLI 对象必须通过（true）"
    );

    let mut drifted = original_stamp;
    drifted.file_index += 777;
    fake.set_cli_stamp(drifted);
    assert!(
        !probe::recheck_approved_cli(&grant.approved_cli),
        "同路径 CLI 对象身份戳漂移后临发复核必须拒绝（false），对象: {:?}",
        grant.approved_cli
    );

    fake.set_cli_stamp(original_stamp);
    assert!(
        probe::recheck_approved_cli(&grant.approved_cli),
        "身份戳恢复后临发复核必须重新通过（true），对象: {:?}",
        grant.approved_cli
    );
}

/// K13：快照携带已批准 CLI 对象（路径/身份戳/摘要），身份戳漂移可检出。
#[test]
fn ordinary_dev_native_send_rework_kernel_snapshot_carries_approved_cli_and_detects_stamp_drift() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    install_evidence_for_expected(&expected);

    let grant = probe::current_grant(None).expect("合法替身必须能取到宿主授予");
    let snapshot = match crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &grant.host_generation,
        &expected,
        &startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    ) {
        Ok(snapshot) => snapshot,
        Err(code) => {
            panic!("合法替身下能力门必须放行并返回快照（携带已批准 CLI 对象），实际 Err({code:?})")
        }
    };

    assert_eq!(
        snapshot.approved_cli.path,
        fake.cli_path(),
        "快照已批准 CLI 路径必须等于替身的受控 CLI 路径，实际: {:?}",
        snapshot.approved_cli.path
    );
    assert_eq!(
        snapshot.approved_cli.stamp,
        fake.current_stamp(),
        "快照已批准 CLI 身份戳必须等于替身身份戳（不得为全 0），实际: {:?}",
        snapshot.approved_cli.stamp
    );
    assert_eq!(
        snapshot.approved_cli.sha256,
        fake.expected_sha(),
        "快照已批准 CLI 摘要必须等于替身字节现算摘要，实际: {:?}",
        snapshot.approved_cli.sha256
    );

    let mut drifted = snapshot.clone();
    drifted.approved_cli.stamp.file_index += 1;
    assert!(
        !drifted.same_facts_as(&snapshot),
        "仅已批准 CLI 身份戳漂移的快照克隆必须被 same_facts_as 判为不同事实"
    );
    assert!(
        !snapshot.same_facts_as(&drifted),
        "same_facts_as 对身份戳漂移必须双向判为不同事实"
    );
}

/// C1：能力门内部恰一次采集（证明 C1：当前门内两次独立采集）。
#[test]
fn ordinary_dev_native_send_rework_kernel_gate_is_single_collection() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    install_evidence_for_expected(&expected);

    let grant = probe::current_grant(None).expect("合法替身必须能取到宿主授予");
    let before = fake.open_calls();
    let result = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &grant.host_generation,
        &expected,
        &startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    );
    assert!(
        result.is_ok(),
        "合法替身下能力门必须放行，实际: {:?}",
        result.as_ref().err()
    );
    assert_eq!(
        fake.open_calls() - before,
        1,
        "能力门内部必须恰一次采集（open_cli 增量应为 1），实际增量: {}（before={before}，after={}）",
        fake.open_calls() - before,
        fake.open_calls()
    );
}

/// I1：探针超预算被新一代接管后，旧代不得写缓存、不得向自身请求返回可用授予
/// （证明 I1：当前旧代先跑完仍写缓存并返回 Ok 授予）。
///
/// 时序（构造要点）：接管必须发生在旧代**最后一次**代际复核之后（旧代已进入
/// queue --help），且旧代必须先于新代跑完。若接管发生在旧代 --version 期间，
/// 现有代码已能在两条声明之间停手并返回 Err——那不是本缺陷的路径。
/// 调用序号固定：1=旧代 --version(300ms)，2=旧代 --help(1500ms)，
/// 3=新代 --version(2500ms)，4=新代 --help(无延迟)。
#[test]
fn ordinary_dev_native_send_rework_kernel_superseded_probe_neither_commits_nor_authorizes() {
    let _env = Env::new();
    probe::install_test_observation(None);
    let fake = Arc::new(FakePrimitives::new());
    fake.set_run_delay_for_call(1, 300);
    fake.set_run_delay_for_call(2, 1500);
    fake.set_run_delay_for_call(3, 2500);
    let _guard = PrimitiveGuard::install(fake.clone());
    probe::set_probe_wait_budget_for_test(400);

    let new_bytes: Vec<u8> = b"fake codex cli bytes superseding".to_vec();
    let new_stamp = stamp_for(225, new_bytes.len() as u64);
    let new_sha = sha256_hex(&new_bytes);

    std::thread::scope(|scope| {
        let stale_handle =
            scope.spawn(|| probe::current_grant(None).map(|grant| grant.approved_cli.sha256));

        std::thread::sleep(Duration::from_millis(600));
        fake.set_cli_stamp_and_bytes(new_bytes.clone(), new_stamp);

        // 主线程接管（旧探针已超 400ms 预算）：约 2.6s 后返回新摘要。
        let fresh = probe::current_grant(None);
        let stale_result = stale_handle.join().expect("旧代探针线程不得 panic");

        assert!(
            stale_result.is_err(),
            "已被新一代接管的过期探针不得向自身请求返回可用授予（必须 Err），实际: {:?}",
            stale_result
        );
        let fresh_sha = fresh
            .map(|grant| grant.approved_cli.sha256)
            .expect("接管的新代探针必须返回可用授予");
        assert_eq!(
            fresh_sha, new_sha,
            "接管的新代摘要必须等于新字节摘要 {new_sha}，实际: {fresh_sha}"
        );

        let log_after_fresh = fake.run_log();
        let third = probe::current_grant(None)
            .map(|grant| grant.approved_cli.sha256)
            .expect("接管后再次取授予必须仍是新摘要");
        assert_eq!(
            third, new_sha,
            "迟到旧代不得覆盖缓存（期望新摘要 {new_sha}），实际: {third}"
        );
        assert_eq!(
            fake.run_log(),
            log_after_fresh,
            "接管后再次观测必须热命中（日志不变: {log_after_fresh:?}），实际: {:?}",
            fake.run_log()
        );
        let log = fake.run_log();
        assert_eq!(
            count_runs(&log, &["--version"]),
            2,
            "旧代与新代各执行 --version 一次（共 2 条），实际日志: {log:?}"
        );
        assert_eq!(
            count_runs(&log, &["queue", "--help"]),
            2,
            "旧代接管前已进入的 --help 与新代 --help 各一次（共 2 条；旧代已启动的声明无法收回），实际日志: {log:?}"
        );
    });
}

/// I2：存储契约读取不得在全局探针锁内执行。
///
/// 构造要点：先做一次正常观测把安装代际探明（此后都是热命中，不再跑冷探针），
/// 再把**存储读取**变慢，然后并发：慢线程做一次需要重读存储的观测，后来者只取
/// 授予（`codex_home = None`，根本不读存储）。若存储读取占着全局探针锁，后来者
/// 会被挡住一个慢读时长；不占则可立即返回。
#[test]
fn ordinary_dev_native_send_rework_kernel_storage_read_does_not_hold_probe_lock() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_storage_stamp(Some(stamp_for(301, 999)));
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();

    // 预热：冷探针一次，安装代际进入缓存（此后的观测都是热命中）。
    let _warm = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.storage_reads(),
        1,
        "预热观测必须读一次存储契约，实际: {}",
        fake.storage_reads()
    );

    // 让下一次存储读取变慢，并换掉信号强制缓存失效 ⇒ 慢线程会真的重读。
    fake.set_storage_delay(400);
    fake.set_wal_stamp(Some(stamp_for(302, 777)));

    std::thread::scope(|scope| {
        let expected_ref = &expected;
        let startup_ref = &startup;
        let generation_ref = &generation;
        let slow_handle =
            scope.spawn(move || observe_now(expected_ref, startup_ref, generation_ref));

        std::thread::sleep(Duration::from_millis(100));
        let start = std::time::Instant::now();
        let grant = probe::current_grant(None);
        let elapsed = start.elapsed();
        let _slow_facts = slow_handle.join().expect("慢存储读取线程不得 panic");

        assert!(
            grant.is_ok(),
            "后来者的授予采集必须成功，实际: {:?}",
            grant.as_ref().err()
        );
        assert_eq!(
            fake.storage_reads(),
            2,
            "慢线程必须真的做过那次存储重读（storage_reads 应为 2），实际: {}",
            fake.storage_reads()
        );
        assert!(
            elapsed < Duration::from_millis(250),
            "存储读取不得占用全局探针锁（后来者耗时 {}ms，应 <250ms）",
            elapsed.as_millis()
        );
    });
}

/// I3：存储缓存键必须同时跟踪主库与 WAL 信号；主库信号取不到时不得读、不得缓存
/// 为已证（证明 I3：当前只看主库戳、取不到仍读并返回 Some）。
#[test]
fn ordinary_dev_native_send_rework_kernel_storage_cache_tracks_main_and_wal_signals() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_storage_stamp(Some(stamp_for(301, 111)));
    fake.set_wal_stamp(Some(stamp_for(302, 222)));
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();

    let first = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.storage_reads(),
        1,
        "首次观测必须恰读一次存储契约，实际: {}",
        fake.storage_reads()
    );
    let storage = first
        .storage
        .as_ref()
        .expect("首次观测 storage 必须已证（Some），实际: None");
    assert_eq!(
        cap::storage_contract_hash(storage),
        cap::storage_contract_hash(&probe::canonical_storage_contract()),
        "观测 storage 契约必须等于替身返回的规范契约（哈希比对）"
    );
    let argv = first
        .argv
        .as_ref()
        .expect("首次观测 argv 必须已证（Some），实际: None");
    assert_eq!(
        cap::argv_contract_hash(argv),
        cap::argv_contract_hash(&probe::canonical_argv_contract()),
        "观测 argv 契约必须等于规范契约（哈希比对）"
    );

    let _second = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.storage_reads(),
        1,
        "信号不变时再次观测不得重读存储契约，实际: {}",
        fake.storage_reads()
    );

    // 只改 WAL 戳（主库戳不变）：缓存必须失效并重读。
    fake.set_wal_stamp(Some(stamp_for(303, 333)));
    let _third = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.storage_reads(),
        2,
        "仅 WAL 信号变化也必须使存储缓存失效并重读（期望 storage_reads=2），实际: {}",
        fake.storage_reads()
    );

    // 主库信号取不到：不得读、不得返回已证存储契约。
    let reads_before = fake.storage_reads();
    fake.set_storage_stamp(None);
    let fourth = observe_now(&expected, &startup, &generation);
    assert!(
        fourth.storage.is_none(),
        "主库信号取不到时 storage 必须为 None（未证），实际: {:?}",
        fourth.storage
    );
    assert_eq!(
        fake.storage_reads(),
        reads_before,
        "主库信号取不到时不得读取存储契约（期望仍为 {reads_before}），实际: {}",
        fake.storage_reads()
    );
}

/// I1 配套：等待在飞探针的后来者醒来后必须重新核对宿主（证明当前带着等待前的
/// 旧宿主事实返回）。构造：后来者在宿主变更**前**进入等待、变更发生在等待期间。
#[test]
fn ordinary_dev_native_send_rework_kernel_waiter_revalidates_host_after_wakeup() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    fake.set_run_delay(800);
    let _guard = PrimitiveGuard::install(fake.clone());
    probe::set_probe_wait_budget_for_test(3000);
    let generation = fake.default_generation();

    std::thread::scope(|scope| {
        let expected_ref = &expected;
        let startup_ref = &startup;
        let generation_ref = &generation;
        let leader_handle =
            scope.spawn(move || observe_now(expected_ref, startup_ref, generation_ref));

        // 后来者：先以当时的合法宿主进入等待（其廉价前置在变更前成功）。
        std::thread::sleep(Duration::from_millis(100));
        let waiter_handle =
            scope.spawn(move || observe_now(expected_ref, startup_ref, generation_ref));

        // 等待期间宿主换成非官方包族宿主（后来者醒来后不得沿用旧事实）。
        std::thread::sleep(Duration::from_millis(200));
        fake.set_second_host(HostSpec {
            family: "Contoso.Fake_zzzz".into(),
            full_name: "Contoso.Fake_1.0.0.0_x64__zzzz".into(),
            pid: 5555,
            created: 111,
        });

        let waiter_facts = waiter_handle.join().expect("等待者线程不得 panic");
        let _leader_facts = leader_handle.join().expect("领跑探针线程不得 panic");

        assert!(
            !waiter_facts.host.unique_host,
            "醒来后宿主已变为非官方包族时 unique_host 必须为 false（不得沿用等待前旧事实），实际: {:?}",
            waiter_facts.host
        );
        assert!(
            waiter_facts.argv.is_none(),
            "醒来后宿主已变时 argv 必须未证（None），实际: {:?}",
            waiter_facts.argv
        );
        let log = fake.run_log();
        assert!(
            count_runs(&log, &["--version"]) <= 1,
            "后来者自己不得再起探针（--version 至多 1 条），实际日志: {log:?}"
        );
    });
}

/// C5：cheap_pass 函数体内官方包族检查必须早于任何 CLI 受控打开
/// （不得用整文件 find——那会命中 import 行）。
#[test]
fn ordinary_dev_native_send_rework_source_family_check_precedes_any_cli_use() {
    let source = read_source("src/remote/ordinary_dev_native_send/probe.rs");
    let start = source
        .find("fn cheap_pass(")
        .expect("probe.rs 必须存在 cheap_pass 函数");
    let rest = &source[start..];
    // 兼容 CRLF（Windows 源文件行尾）：单独成行右花括号为 "\n}\r\n" 或 "\n}\n"。
    let end = rest
        .find("\n}\r\n")
        .or_else(|| rest.find("\n}\n"))
        .expect("cheap_pass 函数体必须以单独成行的右花括号结束");
    let body = &rest[..end];
    let family_pos = body
        .find("OFFICIAL_PACKAGE_FAMILY")
        .expect("cheap_pass 体内必须出现 OFFICIAL_PACKAGE_FAMILY 检查");
    let open_pos = body
        .find(".open_cli(")
        .expect("cheap_pass 体内必须出现 .open_cli( 受控打开");
    assert!(
        family_pos < open_pos,
        "cheap_pass 体内官方包族检查位置（{family_pos}）必须早于 CLI 受控打开位置（{open_pos}）"
    );
}

// ============================================================
// F 组：经真实 router 的整链（内核模式）
// ============================================================

/// 只替换最底层执行边界的记录替身（F7）：记录 exec_queue 收到的 CLI 路径；
/// 注入替身时额外记录执行瞬间已批准 CLI 对象的持有在位数（供 C2 断言）。
struct RecordingExecutor {
    calls: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<PathBuf>>>,
    fake: Option<Arc<FakePrimitives>>,
    held_log: Arc<Mutex<Vec<usize>>>,
}

impl RecordingExecutor {
    fn with_fake(fake: Arc<FakePrimitives>) -> (Self, Arc<Mutex<Vec<usize>>>) {
        let held_log = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                paths: Arc::new(Mutex::new(Vec::new())),
                fake: Some(fake),
                held_log: held_log.clone(),
            },
            held_log,
        )
    }
}

impl nq::NativeQueueCliExecutor for RecordingExecutor {
    fn exec_queue(
        &self,
        cli: &Path,
        thread: &str,
        text: &str,
        timeout: u64,
    ) -> nq::NativeQueueCliOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cli.to_path_buf());
        if let Some(fake) = &self.fake {
            self.held_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(fake.held_outstanding());
        }
        nq::record_cli_exec();
        assert_eq!(thread, THREAD_A, "记录执行边界必须收到已证明的原线程");
        assert_eq!(
            text, "synthetic ordinary dev",
            "记录执行边界必须收到合成正文"
        );
        assert_eq!(timeout, 10_000, "执行预算沿用既有 10s");
        nq::NativeQueueCliOutcome::Exited {
            code: 0,
            queue_id: Some("qmsg_rework_1".into()),
        }
    }
}

/// F1：GET 恰探一次并签票，同票 POST 恰执行一次，POST 后仍是热命中。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_get_then_post_probes_once_and_executes_once() {
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let cli_len = fake.bytes_snapshot().len() as u64;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "普通 GET 必须通过鉴权: {view}");
    assert_eq!(view["injectable"], true, "内核模式 GET 必须可发: {view}");
    assert!(view["actionTicket"].is_string(), "GET 必须签真票: {view}");
    assert!(
        view["hostGenerationDigest"].is_string(),
        "GET 必须带宿主代际摘要: {view}"
    );
    assert!(
        view["pairingScope"].is_string(),
        "GET 必须带配对范围: {view}"
    );
    let log_after_get = fake.run_log();
    assert_eq!(
        log_after_get,
        vec![
            vec!["--version".to_string()],
            vec!["queue".to_string(), "--help".to_string()],
        ],
        "GET 必须恰好冷探一次（--version 与 queue --help 各一条），实际日志: {log_after_get:?}"
    );
    assert_eq!(
        fake.digest_bytes_total(),
        cli_len,
        "GET 必须只读一遍 CLI 摘要（累计字节应为 {cli_len}），实际: {}",
        fake.digest_bytes_total()
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "GET 不得调用执行边界");
    assert_eq!(nq::cli_exec_count(), 0, "GET 不得产生 CLI 执行");

    let (action_id, ticket) = issue_fields(&view);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "同票 POST 必须恰好入队一次: {body}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "POST 必须恰到达执行边界一次"
    );
    assert_eq!(nq::cli_exec_count(), 1, "唯一执行调用计数必须为 1");
    assert_eq!(
        fake.run_log(),
        log_after_get,
        "POST 之后不得新增探针执行（热命中），期望日志: {log_after_get:?}，实际: {:?}",
        fake.run_log()
    );
    assert_eq!(
        fake.digest_bytes_total(),
        cli_len,
        "POST 之后不得重读摘要（累计字节应为 {cli_len}），实际: {}",
        fake.digest_bytes_total()
    );
}

/// F2：最后一道能力复核之后、执行之前同路径对象被替换，零派发并报对象已变。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_same_path_object_change_after_last_gate_zero_exec(
) {
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let hook_fake = fake.clone();
    delivery::install_test_before_freeze_hook(Some(Box::new(move || {
        let new_bytes: Vec<u8> = b"replaced codex cli bytes".to_vec();
        hook_fake
            .set_cli_stamp_and_bytes(new_bytes.clone(), stamp_for(999, new_bytes.len() as u64));
    })));

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "对象被替换后必须零派发: {status} {body}"
    );
    assert_eq!(nq::cli_exec_count(), 0, "对象被替换后不得执行 CLI: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_unknown",
        "对象被替换的临发拒绝必须是 unknown 投影: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_cli_object_changed",
        "对象被替换拒绝码必须为 nq_cli_object_changed: {body}"
    );
}

/// F3：POST 前同路径对象已漂移，未证拒绝（409），零派发，账本动作数不变。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_cli_object_drift_before_post_conflict_zero_exec()
{
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let actions_before = f.action_count();
    let new_bytes: Vec<u8> = b"drifted codex cli bytes".to_vec();
    fake.set_cli_stamp_and_bytes(new_bytes.clone(), stamp_for(888, new_bytes.len() as u64));

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "POST 前对象漂移必须 409 拒绝: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_package_cli_unverified",
        "POST 前对象漂移拒绝码必须为 nq_package_cli_unverified: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "对象漂移后必须零派发");
    assert_eq!(nq::cli_exec_count(), 0, "对象漂移后不得执行 CLI");
    assert_eq!(
        f.action_count(),
        actions_before,
        "对象漂移拒绝不得登记新动作（账本动作行数不变，期望 {actions_before}）"
    );
}

struct TickRecorder {
    stamps: Arc<Mutex<Vec<tokio::time::Instant>>>,
    handle: tokio::task::JoinHandle<()>,
}

fn start_tick_recorder() -> TickRecorder {
    let stamps = Arc::new(Mutex::new(Vec::new()));
    let recorder = stamps.clone();
    let handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(tokio::time::Instant::now());
        }
    });
    TickRecorder { stamps, handle }
}

fn tick_stats(
    recorder: &TickRecorder,
    start: tokio::time::Instant,
    end: tokio::time::Instant,
) -> (usize, Duration) {
    let stamps = recorder.stamps.lock().unwrap_or_else(|e| e.into_inner());
    let mut points: Vec<tokio::time::Instant> = vec![start];
    let mut count = 0usize;
    for stamp in stamps.iter() {
        if *stamp >= start && *stamp <= end {
            points.push(*stamp);
            count += 1;
        }
    }
    points.push(end);
    let mut max_gap = Duration::ZERO;
    for pair in points.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        if gap > max_gap {
            max_gap = gap;
        }
    }
    (count, max_gap)
}

/// F4：GET 热路径不得在 async 工作线程上同步阻塞采集宿主。
#[tokio::test(flavor = "current_thread")]
async fn ordinary_dev_native_send_rework_flow_get_does_not_block_async_worker() {
    let (f, fake, _guard) = kernel_fixture();
    fake.set_observe_delay(300);
    let (jar, _device_id) = pair(&f.app).await;

    let recorder = start_tick_recorder();
    let start = tokio::time::Instant::now();
    let (status, view) = get_info(&f, &jar).await;
    let end = tokio::time::Instant::now();
    recorder.handle.abort();
    let (ticks, max_gap) = tick_stats(&recorder, start, end);

    assert!(
        max_gap < Duration::from_millis(100),
        "GET 期间 async 工作线程不得出现同步采集停滞（最大停滞 {}ms，期望 <100ms；期间 tick 次数 {ticks}）: {view}",
        max_gap.as_millis()
    );
    assert!(
        ticks >= 10,
        "GET 期间 ticker 必须持续推进至少 10 次，实际 {ticks} 次（最大停滞 {}ms）: {view}",
        max_gap.as_millis()
    );
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
}

/// F5（I5 改写）：POST 热路径不得在 async 工作线程上同步阻塞，且 POST 必须
/// 完整经过冻结事务到达执行边界（不再是「注入取票 + 减速替身」的两阶段）。
/// GET 与 POST 用同一个内核替身取票；POST 前再给替身加采集延迟，测整链停滞。
#[tokio::test(flavor = "current_thread")]
async fn ordinary_dev_native_send_rework_flow_post_does_not_block_async_worker() {
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "取票 GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    fake.set_observe_delay(300);
    // 冻结事务门 1 的 reader 延迟只打第一次 VerifyWatermarkA（隔离门 1，
    // 门 2 不变慢）：POST 的 async 停滞必须同时覆盖采集与冻结两段同步等待。
    let verify_calls = Arc::new(AtomicUsize::new(0));
    let proxy: Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient> =
        Arc::new(DelayFirstVerifyWatermarkReader {
            inner: Arc::new(BoundFixtureReader),
            verify_calls,
        });
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        proxy,
    ));

    let recorder = start_tick_recorder();
    let start = tokio::time::Instant::now();
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    let end = tokio::time::Instant::now();
    recorder.handle.abort();
    let (ticks, max_gap) = tick_stats(&recorder, start, end);

    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "POST 必须完整经过冻结事务并恰好入队一次: {body}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "POST 必须恰到达执行边界一次（证明完整经过冻结事务）"
    );
    assert!(
        max_gap < Duration::from_millis(100),
        "POST 期间 async 工作线程不得出现同步采集停滞（最大停滞 {}ms，期望 <100ms；期间 tick 次数 {ticks}）: {body}",
        max_gap.as_millis()
    );
    assert!(
        ticks >= 10,
        "POST 期间 ticker 必须持续推进至少 10 次，实际 {ticks} 次（最大停滞 {}ms）: {body}",
        max_gap.as_millis()
    );
}

/// F6：显式 codexRoute=desktop_native_queue 的 GET 在普通运行态已装配时
/// 必须走普通入口视图（after_refresh + hostGenerationDigest），偏好关闭时
/// 如实拒绝。注：处理器只认 session_id 查询参数，故 URL 用 session_id。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_explicit_native_route_get_uses_ordinary_entry() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;

    let uri = format!(
        "/m/api/v1/session-send-info?session_id={THREAD_A}&codexRoute=desktop_native_queue"
    );
    let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
    assert_eq!(status, StatusCode::OK, "显式路由 GET 必须通过鉴权: {view}");
    assert_eq!(
        view["injectable"], true,
        "显式路由 GET 必须走普通入口可发视图: {view}"
    );
    assert_eq!(
        view["visibility"], "after_refresh",
        "显式路由 GET 必须是普通入口视图（after_refresh，不得是编排投影 realtime）: {view}"
    );
    assert!(
        view["hostGenerationDigest"].is_string(),
        "显式路由 GET 必须是普通入口视图（带 hostGenerationDigest）: {view}"
    );

    f.set_native_preference("false");
    let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["injectable"], false,
        "原生偏好关闭后显式路由 GET 必须不可发: {view}"
    );
    assert_eq!(
        view["reasonCode"], "codex_windows_text_routes_disabled",
        "原生偏好关闭拒绝码必须为 codex_windows_text_routes_disabled: {view}"
    );
}

/// F7：执行边界只接收能力门已批准的 CLI 对象路径。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_executor_receives_approved_cli_path() {
    let (f, fake, _guard) = kernel_fixture();
    let calls = Arc::new(AtomicUsize::new(0));
    let paths = Arc::new(Mutex::new(Vec::new()));
    delivery::install_test_cli_executor(Some(Arc::new(RecordingExecutor {
        calls: calls.clone(),
        paths: paths.clone(),
        fake: None,
        held_log: Arc::new(Mutex::new(Vec::new())),
    })));
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "同票 POST 必须恰好入队一次: {body}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "记录执行边界必须恰被调用一次"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "不得绕过记录执行边界调用其它执行替身"
    );
    let recorded = paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        recorded,
        vec![fake.cli_path()],
        "执行边界必须只接收已批准 CLI 对象路径 {:?}，实际收到: {recorded:?}",
        fake.cli_path()
    );
}

/// C1：整链恰 2 次采集/阶段（证明 C1：GET 当前 3 次、POST 冻结前累计 9 次）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_single_collection_per_stage() {
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    assert_eq!(
        fake.open_calls(),
        2,
        "GET 必须恰 2 次受控打开（1 次授予采集 + 能力门内 1 次采集），实际: {}",
        fake.open_calls()
    );
    let (action_id, ticket) = issue_fields(&view);

    let sampled_at_freeze = Arc::new(AtomicUsize::new(0));
    let hook_fake = fake.clone();
    let hook_sampled = sampled_at_freeze.clone();
    delivery::install_test_before_freeze_hook(Some(Box::new(move || {
        hook_sampled.store(hook_fake.open_calls(), Ordering::SeqCst);
    })));

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "同票 POST 必须恰好入队一次: {body}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "POST 必须恰到达执行边界一次"
    );
    assert_eq!(
        sampled_at_freeze.load(Ordering::SeqCst),
        4,
        "冻结前钩子处累计受控打开必须恰 4 次（GET 2 + POST 冻结前 2），实际: {}",
        sampled_at_freeze.load(Ordering::SeqCst)
    );
    assert_eq!(
        fake.open_calls(),
        4,
        "全程受控打开必须恰 4 次，实际: {}",
        fake.open_calls()
    );
}

/// C2：冻结后持有已批准 CLI 对象失败 ⇒ 零执行、unknown + nq_cli_object_changed
/// （证明 C2：当前根本不调 hold_cli，持有失败开关无人读，执行照常发生）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_hold_failure_after_freeze_zero_exec_unknown() {
    let (f, fake, _guard) = kernel_fixture();
    let (executor, _held_log) = RecordingExecutor::with_fake(fake.clone());
    let exec_calls = executor.calls.clone();
    delivery::install_test_cli_executor(Some(Arc::new(executor)));
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    fake.set_hold_fail(true);
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;

    assert_eq!(
        exec_calls.load(Ordering::SeqCst),
        0,
        "持有失败必须零执行（执行边界不得被调）: {status} {body}"
    );
    assert_eq!(nq::cli_exec_count(), 0, "持有失败不得产生 CLI 执行: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_unknown",
        "持有失败必须投影为 unknown: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_cli_object_changed",
        "持有失败拒绝码必须为 nq_cli_object_changed: {body}"
    );
    assert_eq!(
        fake.hold_calls(),
        1,
        "冻结后必须恰尝试持有一次已批准 CLI 对象，实际: {}",
        fake.hold_calls()
    );
    let phase: Option<String> = Connection::open(&f.path)
        .unwrap()
        .query_row(
            "SELECT phase FROM codex_native_queue_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    assert_eq!(
        phase.as_deref(),
        Some("unknown"),
        "持有失败后账本动作阶段必须为 unknown，实际: {phase:?}"
    );
    assert_eq!(
        repair_task4_outstanding(&f, &action_id),
        1,
        "持有失败收敛 unknown 后屏障必须仍在（compat_outstanding=1）"
    );
}

/// C2：已批准 CLI 对象必须自冻结后一直持有到进程创建完成（执行期间在位为 1、
/// 返回后释放为 0；证明 C2：当前临发只看一眼身份戳便释放，hold_calls 为 0）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_holds_approved_cli_through_process_creation() {
    let (f, fake, _guard) = kernel_fixture();
    let (executor, held_log) = RecordingExecutor::with_fake(fake.clone());
    let exec_calls = executor.calls.clone();
    delivery::install_test_cli_executor(Some(Arc::new(executor)));
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "同票 POST 必须恰好入队一次: {body}"
    );
    assert_eq!(
        exec_calls.load(Ordering::SeqCst),
        1,
        "记录执行边界必须恰被调用一次"
    );
    assert_eq!(
        fake.hold_calls(),
        1,
        "冻结后必须恰持有一次已批准 CLI 对象，实际: {}",
        fake.hold_calls()
    );
    assert_eq!(
        fake.hold_log(),
        vec![(fake.cli_path(), fake.current_stamp())],
        "持有对象必须就是能力门批准的那个（路径+身份戳），实际: {:?}",
        fake.hold_log()
    );
    let held_at_exec = held_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        held_at_exec,
        vec![1],
        "进程创建瞬间持有句柄必须在位（held_outstanding 应记录恰为 [1]），实际: {held_at_exec:?}"
    );
    assert_eq!(
        fake.held_outstanding(),
        0,
        "POST 返回后持有句柄必须已释放（held_outstanding 应为 0），实际: {}",
        fake.held_outstanding()
    );
}

/// 只延迟第一次 VerifyWatermarkA 的 reader 代理（隔离冻结事务内的门 1；
/// 门 2 在测试构建内联执行，不得被一同变慢）。
struct DelayFirstVerifyWatermarkReader {
    inner: Arc<BoundFixtureReader>,
    verify_calls: Arc<AtomicUsize>,
}

impl crate::remote::codex_native_queue_reader::reader_client::ReaderClient
    for DelayFirstVerifyWatermarkReader
{
    fn run_once(
        &self,
        call: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        crate::remote::codex_native_queue_reader::reader_client::ReaderOutcome,
        crate::remote::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if matches!(call.operation, ReaderOperation::VerifyWatermarkA { .. }) {
            let nth = self.verify_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if nth == 1 {
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        self.inner.run_once(call)
    }
}

/// C3：冻结事务内的门 1 不得在 async 工作线程上同步等待 reader
/// （证明 C3：当前门 1 在 async 线程上同步等，停滞 ≥400ms）。
#[tokio::test(flavor = "current_thread")]
async fn ordinary_dev_native_send_rework_flow_post_freeze_gate_does_not_block_async_worker() {
    let (f, _fake, _guard) = kernel_fixture();
    let verify_calls = Arc::new(AtomicUsize::new(0));
    let proxy: Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient> =
        Arc::new(DelayFirstVerifyWatermarkReader {
            inner: Arc::new(BoundFixtureReader),
            verify_calls: verify_calls.clone(),
        });
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        proxy,
    ));
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 取票必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let recorder = start_tick_recorder();
    let start = tokio::time::Instant::now();
    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    let end = tokio::time::Instant::now();
    recorder.handle.abort();
    let (ticks, max_gap) = tick_stats(&recorder, start, end);

    assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
    assert_eq!(
        body["status"], "desktop_native_queue_queued",
        "同票 POST 必须恰好入队一次（证明确实经过冻结与执行）: {body}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        1,
        "POST 必须恰到达执行边界一次"
    );
    assert!(
        verify_calls.load(Ordering::SeqCst) >= 2,
        "代理必须看到至少两次 VerifyWatermarkA（门 1 + 门 2），实际: {}",
        verify_calls.load(Ordering::SeqCst)
    );
    assert!(
        max_gap < Duration::from_millis(100),
        "冻结事务门 1 期间 async 工作线程不得出现同步停滞（最大停滞 {}ms，期望 <100ms；期间 tick 次数 {ticks}）: {body}",
        max_gap.as_millis()
    );
    assert!(
        ticks >= 10,
        "POST 期间 ticker 必须持续推进至少 10 次，实际 {ticks} 次（最大停滞 {}ms）: {body}",
        max_gap.as_millis()
    );
}

/// C4：无路由 GET 不得在 async 线程上同步调用会话源
/// （证明 C4：当前无路由分支在 async 线程同步调 fresh_session_source，停滞 ≥400ms）。
#[tokio::test(flavor = "current_thread")]
async fn ordinary_dev_native_send_rework_flow_get_session_source_does_not_block_async_worker() {
    let (mut f, _fake, _guard) = kernel_fixture();
    // 会话同 Fixture::new：A 与 B 均为 App 形态。
    let a_session = session();
    let mut b_session = session();
    b_session.id = THREAD_B.into();
    let sessions = vec![a_session, b_session];
    // 用父模块 state() 重建 RemoteState，再把 fresh_session_source 换成慢闭包
    //（不修改旧夹具本体；store 与原夹具同一连接）。
    let base_state = state(&f.store, sessions.clone());
    let mut remote_state = Arc::try_unwrap(base_state)
        .unwrap_or_else(|_| panic!("新构造的 RemoteState 尚无其它引用，必须能取出所有权"));
    let slow_sessions = sessions.clone();
    remote_state.fresh_session_snapshot = Box::new(move |_| {
        std::thread::sleep(Duration::from_millis(400));
        crate::session::SessionsResponse {
            sessions: slow_sessions.clone(),
            total_count: slow_sessions.len(),
            waiting_count: 0,
        }
        .into()
    });
    f.app = crate::remote::server::router(Arc::new(remote_state));

    let (jar, _device_id) = pair(&f.app).await;

    let recorder = start_tick_recorder();
    let start = tokio::time::Instant::now();
    let (status, view) = get_info(&f, &jar).await;
    let end = tokio::time::Instant::now();
    recorder.handle.abort();
    let (ticks, max_gap) = tick_stats(&recorder, start, end);

    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    assert!(
        max_gap < Duration::from_millis(100),
        "GET 期间 async 工作线程不得同步调用会话源（最大停滞 {}ms，期望 <100ms；期间 tick 次数 {ticks}）: {view}",
        max_gap.as_millis()
    );
    assert!(
        ticks >= 10,
        "GET 期间 ticker 必须持续推进至少 10 次，实际 {ticks} 次（最大停滞 {}ms）: {view}",
        max_gap.as_millis()
    );
}

/// M1：POST 初次核验失败（冷探针必失败）必须映射 nq_package_cli_unverified
/// （证明 M1：当前所有初次核验失败都映射成 nq_host_generation_changed）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_post_probe_failure_is_package_cli_unverified() {
    let (f, fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;

    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let actions_before = f.action_count();
    let new_bytes: Vec<u8> = b"unverifiable codex cli bytes".to_vec();
    fake.set_cli_stamp_and_bytes(new_bytes.clone(), stamp_for(888, new_bytes.len() as u64));
    fake.set_version_none(true);

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "探针未证的 POST 必须 409 拒绝: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_package_cli_unverified",
        "探针失败拒绝码必须为 nq_package_cli_unverified: {body}"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0, "探针未证后必须零派发");
    assert_eq!(nq::cli_exec_count(), 0, "探针未证后不得执行 CLI");
    assert_eq!(
        f.action_count(),
        actions_before,
        "探针未证拒绝不得登记新动作（账本动作行数不变，期望 {actions_before}）"
    );
}

/// I4：显式路由 GET 带 instanceId（哪怕空值）必须拒绝（判据是参数存在；
/// 证明 I4：当前显式分支不查 instanceId，返回普通入口可发视图）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_explicit_native_route_with_instance_id_is_refused() {
    let f = Fixture::new();
    let (jar, _device_id) = pair(&f.app).await;

    let uri = format!(
        "/m/api/v1/session-send-info?session_id={THREAD_A}&codexRoute=desktop_native_queue&instanceId="
    );
    let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
    assert_eq!(
        view["injectable"], false,
        "显式路由带 instanceId 参数必须不可发: {status} {view}"
    );
    assert_eq!(
        view["reasonCode"], "codex_send_route_changed",
        "显式路由带 instanceId 拒绝码必须为 codex_send_route_changed: {view}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "被拒绝后不得调用执行边界"
    );
    assert_eq!(nq::cli_exec_count(), 0, "被拒绝后不得产生 CLI 执行");
}

/// I4：显式路由 GET 面对「同 ID 非唯一 Codex App」必须拒绝（证明 I4：
/// 当前走进普通入口资格评估，返回 nq_not_app_session 而非路由已变）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_explicit_native_route_non_unique_app_is_refused() {
    let mut a_cli = session();
    a_cli.form = crate::session::ProcessForm::Cli;
    let mut b_app = session();
    b_app.id = THREAD_B.into();
    let f = Fixture::with_sessions(vec![a_cli, b_app]);
    let (jar, _device_id) = pair(&f.app).await;

    let uri = format!(
        "/m/api/v1/session-send-info?session_id={THREAD_A}&codexRoute=desktop_native_queue"
    );
    let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
    assert_eq!(
        view["injectable"], false,
        "显式路由在非唯一 App 时必须不可发: {status} {view}"
    );
    assert_eq!(
        view["reasonCode"], "codex_send_route_changed",
        "显式路由在非唯一 App 时拒绝码必须为 codex_send_route_changed: {view}"
    );
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "被拒绝后不得调用执行边界"
    );
    assert_eq!(nq::cli_exec_count(), 0, "被拒绝后不得产生 CLI 执行");
}

/// I4 守卫：显式路由 GET 未登录必须被拒、不得拿到可发视图（当前应通过）。
/// 注：真实 router 的 gate 中间层对无设备凭据统一回空体 403（不泄露配对状态），
/// handler 内的 401 分支在该路径上不可达，故以 403 为准（语义不变：必须登录）。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_explicit_native_route_requires_device() {
    let f = Fixture::new();
    let uri = format!(
        "/m/api/v1/session-send-info?session_id={THREAD_A}&codexRoute=desktop_native_queue"
    );
    let (status, view) = request(&f.app, "GET", &uri, "", None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "显式路由 GET 无登录态必须被 gate 以统一空体 403 拒绝: {view}"
    );
    assert_ne!(view["injectable"], true, "无登录态不得拿到可发视图: {view}");
    assert!(
        view["actionTicket"].is_null(),
        "无登录态不得签发 actionTicket: {view}"
    );
}

// ============================================================
// S 组：源码守卫（行为用例的补充）
// ============================================================

fn read_source(relative: &str) -> String {
    std::fs::read_to_string(format!("{}/{relative}", env!("CARGO_MANIFEST_DIR")))
        .expect("必须能读到被守卫的生产源码")
}

/// S1：probe.rs 不得整文件读 CLI、不得引用 PINNED 钉值。
#[test]
fn ordinary_dev_native_send_rework_source_probe_has_no_whole_file_read_and_no_pins() {
    let source = read_source("src/remote/ordinary_dev_native_send/probe.rs");
    assert!(
        !source.contains("std::fs::read("),
        "probe.rs 不得按路径整文件读取 CLI（std::fs::read），摘要必须只从持有句柄流式读取"
    );
    assert!(
        !source.contains("fs::read("),
        "probe.rs 不得按路径整文件读取 CLI（fs::read），摘要必须只从持有句柄流式读取"
    );
    assert!(
        !source.contains("PINNED_"),
        "probe.rs 不得出现 PINNED_ 钉值常量名（普通采集不得引用 M1 钉值）"
    );
}

/// S2：async 入口不得同步调用宿主代际探测。
#[test]
fn ordinary_dev_native_send_rework_source_no_sync_host_probe_on_async_entry() {
    let api_source = read_source("src/remote/api.rs");
    assert!(
        !api_source.contains("probe_host_generation("),
        "api.rs 的 async 处理函数不得同步调用 probe_host_generation（必须移入阻塞边界）"
    );
    let ordinary_source = read_source("src/remote/ordinary_dev_native_send.rs");
    assert!(
        !ordinary_source.contains("probe_host_generation("),
        "ordinary_dev_native_send.rs 不得保留同步 probe_host_generation 调用面"
    );
}

/// C-3b：冻结事务的实时业务时钟必须真的**推进**。
///
/// 反例（曾经的真实缺陷）：用同一个静态 `Instant` 两次相减，差值恒为 0，时钟
/// 永远停在请求时刻 —— 冻结事务因此感知不到「票据已过期」。这里直接验证时钟
/// 在构造后经过一段真实时间会前进，且推进量不小于经过时长。
#[test]
fn ordinary_dev_native_send_rework_freeze_clock_advances() {
    let base = 1_700_000_000_000i64;
    let clock = crate::remote::codex_native_queue_delivery::advancing_clock(base);

    let first = clock();
    assert!(
        first >= base,
        "时钟读数不得小于基点（base={base}），实际: {first}"
    );

    std::thread::sleep(Duration::from_millis(60));
    let second = clock();
    let advanced = second - first;
    assert!(
        advanced >= 40,
        "冻结时钟必须随真实时间推进（60ms 等待后应至少前进约 40ms），实际前进 {advanced}ms；         恒为 0 说明时钟停摆，会让过期票据通过事务内到期复核"
    );
}

/// C-3b 配套：时钟推进不得小于基点（基点为负/异常时也不得回退）。
#[test]
fn ordinary_dev_native_send_rework_freeze_clock_never_goes_backwards() {
    let clock = crate::remote::codex_native_queue_delivery::advancing_clock(0);
    let a = clock();
    std::thread::sleep(Duration::from_millis(30));
    let b = clock();
    assert!(b >= a, "时钟读数不得回退（a={a} b={b}）");
}

/// 可推进业务时钟的 reader 代理：在**门 1**（第一次 `VerifyWatermarkA`）里推进
/// 共享时钟，模拟「冻结事务执行期间业务时间越过票据到期」。
///
/// 这条用例专门钉住一个曾被审查抓到的缺陷：冻结事务若只拿到「请求时刻 + 单调
/// 流逝」的派生时钟，就观察不到业务时钟自身的跳变，过期票据会继续走到执行。
struct AdvanceClockDuringFreezeGateReader {
    inner: Arc<BoundFixtureReader>,
    verify_calls: Arc<AtomicUsize>,
    clock: Arc<std::sync::atomic::AtomicI64>,
    jump_ms: i64,
}

impl crate::remote::codex_native_queue_reader::reader_client::ReaderClient
    for AdvanceClockDuringFreezeGateReader
{
    fn run_once(
        &self,
        call: &crate::remote::codex_native_queue_reader::reader_client::ReaderCall,
    ) -> Result<
        crate::remote::codex_native_queue_reader::reader_client::ReaderOutcome,
        crate::remote::codex_native_queue_reader::reader_client::ReaderClientError,
    > {
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if matches!(call.operation, ReaderOperation::VerifyWatermarkA { .. }) {
            let nth = self.verify_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if nth == 1 {
                // 门 1：先让事务停在预算内，再让业务时钟越过票据到期。
                std::thread::sleep(Duration::from_millis(120));
                self.clock
                    .fetch_add(self.jump_ms, std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.inner.run_once(call)
    }
}

/// MA-4：普通 POST 的冻结事务必须能观察**业务时钟自身的跳变**。
///
/// 时序：GET 取票 → 门 1 期间把共享业务时钟推过票据 TTL → 冻结事务后续复核
/// 必须看到「票据已过期」。断言：零执行、响应为 `not_sent`（票据封印语义），
/// 且账本动作阶段不是 `queued_waiting`。
#[tokio::test]
async fn ordinary_dev_native_send_rework_flow_freeze_observes_business_clock_jump() {
    let (mut f, _fake, _guard) = kernel_fixture();
    // 用可推进时钟重建 RemoteState（不改旧夹具本体；store 与原夹具同一连接）。
    let a_session = session();
    let mut b_session = session();
    b_session.id = THREAD_B.into();
    let sessions = vec![a_session, b_session];
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(1_700_000_000_000));
    let base_state = state(&f.store, sessions.clone());
    let mut remote_state = Arc::try_unwrap(base_state)
        .unwrap_or_else(|_| panic!("新构造的 RemoteState 尚无其它引用，必须能取出所有权"));
    let clock_for_source = clock.clone();
    remote_state.now_source =
        Arc::new(move || clock_for_source.load(std::sync::atomic::Ordering::SeqCst));
    f.app = crate::remote::server::router(Arc::new(remote_state));

    // 门 1 期间推进时钟：超过 offer/ticket 的 TTL。
    let verify_calls = Arc::new(AtomicUsize::new(0));
    let proxy: Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient> =
        Arc::new(AdvanceClockDuringFreezeGateReader {
            inner: Arc::new(BoundFixtureReader),
            verify_calls: verify_calls.clone(),
            clock: clock.clone(),
            jump_ms: crate::remote::ordinary_dev_native_send::ORDINARY_OFFER_TTL_MS + 60_000,
        });
    crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(Some(
        proxy,
    ));

    let (jar, _device_id) = pair(&f.app).await;
    let (status, view) = get_info(&f, &jar).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["injectable"], true, "GET 取票必须可发: {view}");
    let (action_id, ticket) = issue_fields(&view);

    let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;

    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "票据在冻结期间过期后必须零派发，实际执行 {} 次: {status} {body}",
        f.calls.load(Ordering::SeqCst)
    );
    assert_eq!(
        nq::cli_exec_count(),
        0,
        "票据在冻结期间过期后不得执行 CLI: {body}"
    );
    assert!(
        verify_calls.load(Ordering::SeqCst) >= 1,
        "门 1 必须真的执行过（否则本用例没有覆盖冻结期跳时）"
    );
    assert_eq!(
        body["status"], "desktop_native_queue_not_sent",
        "冻结期间票据过期必须按未发送结案（封印票据），不得落 unknown: {status} {body}"
    );
    assert_eq!(
        body["reasonCode"], "nq_ticket_expired",
        "冻结期间过期的拒绝码必须是 nq_ticket_expired: {body}"
    );
}

// ============================================================
// T2 组：旧 F 证据不得连带关闭只读能力；撤销细码必须透传（2026-12-13 审查缺陷）
// ============================================================

/// T2-10：装一份**旧 F** 的注入证据后，只读/契约三项能力仍须放行（只按当前观测判定），
/// 仅写能力因当前 F 无有效证据而拒绝。
#[test]
fn ordinary_dev_native_send_rework_readonly_capabilities_ignore_stale_evidence() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());

    let mut facts = observe_now(&expected, &startup, &fake.default_generation());
    // 运行态置满（本组验证的是证据维度，不得被夹具默认未空闲掩盖）。
    facts.runtime = cap::RuntimeFacts {
        idle: true,
        watermark_complete: true,
    };
    assert!(
        facts.argv.is_some() && facts.storage.is_some() && facts.formal.is_some(),
        "内核夹具三项观测契约必须齐备，实际 argv={:?} storage={:?} formal={:?}",
        facts.argv.is_some(),
        facts.storage.is_some(),
        facts.formal.is_some()
    );

    // 旧 F 证据：指纹与三项分项摘要全部是「旧值」（与本次观测不一致）。
    let stale = cap::SemanticEvidence {
        operation: cap::OrdinaryCapability::EnqueueLoadedIdleText
            .as_str()
            .to_string(),
        fingerprint: "f".repeat(64),
        argv_hash: Some("0".repeat(64)),
        storage_hash: Some("1".repeat(64)),
        formal_hash: Some("2".repeat(64)),
        revoked: false,
        rule_version: cap::CONTRACT_RULE_VERSION,
    };

    for capability in [
        cap::OrdinaryCapability::QueueArgv,
        cap::OrdinaryCapability::QueueStorage,
        cap::OrdinaryCapability::FormalRecords,
    ] {
        let conclusion = cap::evaluate_one(capability, &facts, Some(&stale));
        assert!(
            conclusion.allowed,
            "只读/契约能力 {} 不得受旧 F 证据影响（只按当前观测判定），实际 reason={:?} diagnostic={:?}",
            capability.as_str(),
            conclusion.reason_code,
            conclusion.diagnostic_code
        );
    }

    let write = cap::evaluate_one(
        cap::OrdinaryCapability::EnqueueLoadedIdleText,
        &facts,
        Some(&stale),
    );
    assert!(
        !write.allowed,
        "写能力必须要求当前 F 的有效证据：旧 F 证据下须拒绝，实际 allowed=true"
    );
}

/// T2-11：证据已撤销时能力门必须透传撤销细码，不得压成一律的「待取证」pending。
///
/// 假设 API（见最终报告）：门返回能区分撤销的细码——现签名为 `&'static str` 时期望
/// 透传 `evidence_revoked`；主代理若引入 `GateRefusal::EvidenceRevoked` 等枚举，
/// 本用例首断言（不等于 pending 码）仍成立，第二断言按新枚举更新。
#[test]
fn ordinary_dev_native_send_rework_gate_preserves_evidence_diagnostics() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    crate::remote::ordinary_dev_native_send::evidence::install_test_evidence(Some(
        crate::remote::ordinary_dev_native_send::evidence::EvidenceLoad::Unusable(
            "evidence_revoked",
        ),
    ));

    let grant = probe::current_grant(None).expect("合法替身必须能取到宿主授予");
    let result = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &grant.host_generation,
        &expected,
        &startup,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    );
    let (reason, diag) = result.expect_err("装入已撤销证据时能力门必须拒绝（Err）");

    assert_eq!(
        reason,
        cap::ORDINARY_WRITE_EVIDENCE_PENDING,
        "证据已撤销时主码应保持待取证主码，实际 ({reason}, {diag})"
    );
    assert!(
        diag.contains("revoked"),
        "能力门细码必须能区分「已撤销」（期望透传 evidence_revoked 类细码），实际 Err(({reason}, {diag}))"
    );
}

// ============================================================
// 阶段 A · Task 2 验收锚点（计划 `2026-12-14-codex-desktop-native-control-plan.md`）
//
// 下列四条用例使用与本模块既有用例**同一批**原语替身与整链夹具，只按计划
// 点名的名称与断言口径落位，作为阶段 A 的验收锚（行为语义与既有
// `rework_kernel_*` / `rework_flow_*` 用例重叠，属刻意冗余的验收锚点）。
// ============================================================

/// Task 2-1：伪包族命中时，`collect_ordinary_host_and_cli` 的等价内核
/// （`probe::collect`）必须**零 CLI spawn**——包族核对在打开 CLI 之前。
#[test]
fn ordinary_dev_native_send_identity_rejects_unverified_family_zero_cli_spawn() {
    let (_env, _expected, _startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    // 伪包族：`OpenAI.Codex` 前缀相似但不是官方稳定包族。
    fake.set_primary_family("OpenAI.CodexFake_9x9x9x9x9x");
    let generation = fake.default_generation();
    let root = fake.lock().install_root.clone();
    let codex_home = root.join(".codex");

    let collection = probe::collect(&*fake, Some(&codex_home), Some(&generation));

    assert!(
        collection.cli.is_none(),
        "伪包族必须不产出已批准 CLI 对象: {:?}",
        collection.cli
    );
    assert!(
        !collection.host.cli_in_package,
        "伪包族必须不声称 CLI 在包内: {:?}",
        collection.host
    );
    assert_eq!(
        fake.run_log(),
        Vec::<Vec<String>>::new(),
        "包族不符时必须在打开/执行 CLI 之前退场（零 spawn），实际: {:?}",
        fake.run_log()
    );
    assert_eq!(fake.open_calls(), 0, "包族不符时不得打开同包 CLI 句柄");
    assert_eq!(fake.digest_bytes_total(), 0, "包族不符时不得读取 CLI 摘要");
}

/// Task 2-2：能力门批准的对象必须**原样贯穿到执行边界**（同一路径），
/// 且批准后 CLI 对象漂移 ⇒ 执行计数为 0（临发复核拦截）。
#[tokio::test]
async fn ordinary_dev_native_send_approved_cli_flows_to_executor_and_blocks_drift() {
    // 正常路径：执行边界收到的 `cli_path` 与能力门批准的对象完全一致。
    {
        let (f, fake, _guard) = kernel_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let paths = Arc::new(Mutex::new(Vec::new()));
        delivery::install_test_cli_executor(Some(Arc::new(RecordingExecutor {
            calls: calls.clone(),
            paths: paths.clone(),
            fake: None,
            held_log: Arc::new(Mutex::new(Vec::new())),
        })));
        let (jar, _device_id) = pair(&f.app).await;
        let (status, view) = get_info(&f, &jar).await;
        assert_eq!(status, StatusCode::OK, "普通 GET 必须可发: {view}");
        assert_eq!(view["injectable"], true, "{view}");
        let approved_path = fake.cli_path();
        let (action_id, ticket) = issue_fields(&view);
        let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
        assert_eq!(status, StatusCode::OK, "同票 POST 必须被受理: {body}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "必须恰执行一次");
        let recorded = paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            recorded,
            vec![approved_path],
            "执行边界收到的 CLI 路径必须就是能力门批准的对象"
        );
    }

    // 漂移路径：GET 签票后 CLI 对象被替换 ⇒ 执行计数必须为 0。
    {
        let (f, fake, _guard) = kernel_fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        delivery::install_test_cli_executor(Some(Arc::new(RecordingExecutor {
            calls: calls.clone(),
            paths: Arc::new(Mutex::new(Vec::new())),
            fake: None,
            held_log: Arc::new(Mutex::new(Vec::new())),
        })));
        let (jar, _device_id) = pair(&f.app).await;
        let (status, view) = get_info(&f, &jar).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["injectable"], true, "{view}");
        let (action_id, ticket) = issue_fields(&view);

        let new_bytes: Vec<u8> = b"drifted after approval".to_vec();
        fake.set_cli_stamp_and_bytes(new_bytes.clone(), stamp_for(777, new_bytes.len() as u64));

        let (status, body) = post_nq(&f, &jar, &action_id, &ticket, "synthetic ordinary dev").await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "批准对象漂移后必须零执行（实际 {status} {body}）"
        );
        assert_eq!(nq::cli_exec_count(), 0, "漂移后不得产生 CLI 执行: {body}");
    }
}

/// Task 3-2（生产透传）：`EvidenceLoad::Unusable("evidence_revoked")` 与
/// `Unusable("evidence_corrupted")` 必须各自透传到**真实能力门**，不被压成
/// `write_evidence_pending`；`Absent` 才报「待取证」。
///
/// 与既有 `rework_gate_preserves_evidence_diagnostics`（只覆盖 revoked）互补：
/// 本用例三态齐全且断言精确相等。
#[test]
fn ordinary_dev_native_send_capability_preserves_revoked_and_corrupted_diagnostic() {
    use crate::remote::ordinary_dev_native_send::evidence::{self, EvidenceLoad};

    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    let grant = probe::current_grant(None).expect("合法替身必须能取到宿主授予");

    // `Unusable(code)` ⇒ `(ORDINARY_WRITE_EVIDENCE_PENDING, code)`；
    // `Absent`（未登记）⇒ `(ORDINARY_WRITE_EVIDENCE_PENDING, "write_evidence_pending")`。
    for (load, expected_reason, expected_detail) in [
        (
            EvidenceLoad::Unusable("evidence_revoked"),
            crate::remote::ordinary_dev_native_send::capability::ORDINARY_WRITE_EVIDENCE_PENDING,
            "evidence_revoked",
        ),
        (
            EvidenceLoad::Unusable("evidence_corrupted"),
            crate::remote::ordinary_dev_native_send::capability::ORDINARY_WRITE_EVIDENCE_PENDING,
            "evidence_corrupted",
        ),
        (
            EvidenceLoad::Absent,
            crate::remote::ordinary_dev_native_send::capability::ORDINARY_WRITE_EVIDENCE_PENDING,
            "write_evidence_pending",
        ),
    ] {
        evidence::install_test_evidence(Some(load));
        let error = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
            &grant.host_generation,
            &expected,
            &startup,
            crate::remote::codex_native_queue_identity::capture_reader_port(),
        )
        .expect_err("注入不可用/缺失证据后能力门必须拒绝");
        assert_eq!(
            error,
            (expected_reason, expected_detail),
            "证据状态必须原样透传 (reason_code, diagnostic_code)（不得压成一律的待取证码）"
        );
    }
    evidence::install_test_evidence(None);
}

/// Task 2-3：同一 `ProbeCacheKey` 连续评估两次——冷探针只付一次
/// （`--version` + `queue --help` 各恰好一次），热命中零增量、零摘要重读。
#[test]
fn ordinary_dev_native_send_probe_cache_hot_hit_zero_respawn() {
    let (_env, expected, startup) = kernel_bound_action();
    let fake = Arc::new(FakePrimitives::new());
    let _guard = PrimitiveGuard::install(fake.clone());
    let generation = fake.default_generation();
    let cli_len = fake.bytes_snapshot().len() as u64;

    let first = observe_now(&expected, &startup, &generation);
    assert!(first.argv.is_some(), "冷探针必须采到 argv 契约");
    let cold_log = fake.run_log();
    assert_eq!(
        cold_log,
        vec![
            vec!["--version".to_string()],
            vec!["queue".to_string(), "--help".to_string()],
        ],
        "冷探针必须恰好 --version 一次 + queue --help 一次，实际: {cold_log:?}"
    );
    assert_eq!(fake.digest_bytes_total(), cli_len, "冷探针只读一遍摘要");

    // 第二次：同一安装代际 ⇒ 热命中。
    let second = observe_now(&expected, &startup, &generation);
    assert_eq!(
        fake.run_log(),
        cold_log,
        "热命中必须零 CLI 重探，实际: {:?}",
        fake.run_log()
    );
    assert_eq!(
        fake.digest_bytes_total(),
        cli_len,
        "热命中不得重读摘要（累计字节应仍为 {cli_len}）"
    );
    assert_eq!(second.argv, first.argv, "热命中必须复用同一 argv 契约");
    assert_eq!(second.storage, first.storage, "热命中必须复用同一存储契约");
    assert_eq!(
        first.host.cli_sha256, second.host.cli_sha256,
        "热命中必须复用同一 CLI 摘要"
    );
}

/// Task 2-4：普通运行态下显式带 `codexRoute=desktop_native_queue` 的 GET
/// 必须留在普通入口（`send_info_ordinary` 投影），不落入编排投影。
#[tokio::test]
async fn ordinary_dev_native_send_explicit_route_get_stays_in_ordinary_entry() {
    let (f, _fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let uri = format!(
        "/m/api/v1/session-send-info?session_id={THREAD_A}&codexRoute=desktop_native_queue"
    );

    let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
    assert_eq!(status, StatusCode::OK, "显式路由 GET 必须通过鉴权: {view}");
    // 普通入口投影的判别特征：after_refresh 可见性 + 宿主代际摘要 + 配对范围。
    assert_eq!(
        view["visibility"], "after_refresh",
        "显式路由 GET 必须走普通入口（after_refresh），不得是编排投影 realtime: {view}"
    );
    assert!(
        view["hostGenerationDigest"].is_string(),
        "普通入口必须带 hostGenerationDigest: {view}"
    );
    assert!(
        view["pairingScope"].is_string(),
        "普通入口必须带 pairingScope: {view}"
    );
    assert_eq!(
        view["codexWindowsText"]["environment"], "ordinary_native",
        "显式路由 GET 的环境必须由普通入口给出: {view}"
    );
    assert_eq!(view["injectable"], true, "普通入口可发: {view}");
    assert!(
        view["actionTicket"].is_string(),
        "普通入口必须签票（编排投影不签）: {view}"
    );
}

/// 缺陷 2 回归：`evidence_revoked` / `evidence_corrupted` 经 `evaluate_eligibility`
/// 必须保留 `nq_package_cli_unverified` + 精确 `diagnosticCode`，不得被吞成
/// `nq_formal_history_unavailable`。
#[tokio::test]
async fn ordinary_dev_native_send_get_preserves_evidence_revoked_and_corrupted_codes() {
    use crate::remote::ordinary_dev_native_send::evidence::{self, EvidenceLoad};

    let (f, _fake, _guard) = kernel_fixture();
    let (jar, _device_id) = pair(&f.app).await;
    let uri = format!("/m/api/v1/session-send-info?session_id={THREAD_A}");

    for expected_diag in ["evidence_revoked", "evidence_corrupted"] {
        evidence::install_test_evidence(Some(EvidenceLoad::Unusable(expected_diag)));
        let (status, view) = request(&f.app, "GET", &uri, &jar, None).await;
        assert_eq!(status, StatusCode::OK, "拒绝体应返回 200: {view}");
        assert_eq!(view["injectable"], false, "{view}");
        assert_eq!(
            view["reasonCode"],
            nq::NQ_PACKAGE_CLI_UNVERIFIED,
            "证据撤销/损坏不得被吞成 nq_formal_history_unavailable: {view}"
        );
        assert_eq!(
            view["diagnosticCode"], expected_diag,
            "diagnosticCode 必须精确保留 {expected_diag}: {view}"
        );
        assert_eq!(
            view["codexWindowsText"]["diagnosticCode"], expected_diag,
            "codexWindowsText.diagnosticCode 必须精确保留 {expected_diag}: {view}"
        );
    }
    evidence::install_test_evidence(None);
}

/// 缺陷 5 回归：旧契约 `F1` 被撤销时，尚未登记的新契约 `F2` 必须返回
/// `EvidenceLoad::Absent`（`write_evidence_pending`），不得跨 `F` 传染成 `evidence_revoked`。
#[test]
fn ordinary_dev_native_send_evidence_old_f_revoked_does_not_taint_unregistered_new_f() {
    use crate::remote::ordinary_dev_native_send::evidence::{
        self, EvidenceFile, EvidenceLoad, EvidenceRecord,
    };

    let json = serde_json::to_string(&EvidenceFile {
        schema_version: evidence::EVIDENCE_SCHEMA_VERSION,
        records: vec![EvidenceRecord {
            operation: "enqueue_loaded_idle_text".to_string(),
            scope: evidence::REQUIRED_SCOPE.to_string(),
            rule_version: 1,
            observed_at: "2026-12-15T00:00:00Z".to_string(),
            fingerprint: "old-f1".to_string(),
            argv_hash: "a".to_string(),
            storage_hash: "s".to_string(),
            formal_hash: "f".to_string(),
            revoked: true,
            attempt_count: 1,
            receipt_matched: true,
            same_generation: true,
            exact_user_count: 1,
            same_turn_reply: true,
            task_complete: true,
            inflight_after: 0,
            verdict: "verified".to_string(),
            diagnostics: None,
        }],
    })
    .expect("序列化证据夹具");

    assert_eq!(
        evidence::parse_evidence_for(&json, "old-f1"),
        EvidenceLoad::Unusable("evidence_revoked"),
        "同 (operation, F1) 的撤销仍必须生效"
    );
    assert_eq!(
        evidence::parse_evidence_for(&json, "new-f2"),
        EvidenceLoad::Absent,
        "旧 F1 的撤销不得传染给尚未登记的新 F2"
    );
}
