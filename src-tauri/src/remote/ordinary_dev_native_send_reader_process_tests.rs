// P0-1 · 普通 dev 的**逐动作 reader scope** 真子进程证据（lib 内测试）。
//
// 计划：`docs/engineering/plans/2026-12-10-codex-ordinary-dev-native-send.md` Task 5R。
//
// 与集成目标的差别：`windows_process::StartupScope`、`ReaderCall::with_startup`
// 等都是 `pub(crate)`，集成测试桥接不到；本模块在 **lib 内**（`cfg(test)`）直接
// 使用真实 `ProcessReaderClient` + 临时 SQLite 夹具，因此仍然**不靠脚本 reader**。
//
// 何时会红：把 `run_reader_typed_with_scope` 退回只读全局槽（`startup_scope()`）
// 后，普通路径拿不到 scope ⇒ 真子进程以 `InvalidThread/Request` 拒绝 ⇒ 正例红。

#![cfg(all(windows, debug_assertions))]

use crate::remote::codex_native_queue_reader::protocol::{self, ReaderSuccess, RootsArgs};
use crate::remote::codex_native_queue_reader::reader_client::{
    ProcessReaderClient, ReaderCall, ReaderClient, ReaderOperation,
};
use crate::remote::codex_native_queue_reader::windows_process::StartupScope;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, OnceLock};

const THREAD: &str = "01a17628-1111-7def-8123-000000000001";

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

type CallResult = Result<ReaderSuccess, String>;

/// 真子进程预算：固定 2500ms 在高负载机器上可能不够（同进程跑完整套时实测
/// 2778ms）。本门禁要证明的是「scope 真的进了子进程」而不是机器速度，因此
/// 用显式放宽预算；生产路径仍用固定预算常量。
const TEST_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

fn call(client: &Arc<ProcessReaderClient>, call: ReaderCall) -> CallResult {
    match client.run_once_with_budget_for_test(&call, TEST_BUDGET) {
        Ok(outcome) => {
            if outcome.result.op() != call.operation.op() {
                return Err("reader_result_op_mismatch".into());
            }
            Ok(outcome.result)
        }
        Err(error) => Err(format!("{error:?}")),
    }
}

fn resolve(
    client: &Arc<ProcessReaderClient>,
    data_root: &str,
    codex_home: &str,
    thread: &str,
    scope: Option<StartupScope>,
) -> CallResult {
    let roots = RootsArgs {
        roots: protocol::Roots {
            data_root: data_root.to_string(),
            codex_home: codex_home.to_string(),
        },
    };
    let mut reader_call =
        ReaderCall::new(thread.to_string(), ReaderOperation::ResolveApprovedA(roots));
    if let Some(scope) = scope {
        reader_call = reader_call.with_startup(scope);
    }
    call(client, reader_call)
}

/// 真实子进程可执行文件（libtest harness 与 bin 同目录时由 harness 名推断不可靠，
/// 因此用与 `native_queue_reader_process` 相同的方式：`current_exe` 的兄弟 bin）。
fn reader_bin() -> std::path::PathBuf {
    // lib 单测进程的运行目录是 build-script 的 out 目录，不能据此推导 target。
    // 串行包装器固定使用 `src-tauri/target/win-native-queue-candidate`，这里按
    // 仓库相对路径定位真实 bin；缺失即明确报错（要求先构建 bin）。
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut candidates = Vec::new();
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(
            std::path::PathBuf::from(target)
                .join("x86_64-pc-windows-msvc")
                .join("debug")
                .join("tuvis.exe"),
        );
    }
    candidates.push(
        manifest_dir
            .join("target")
            .join("win-native-queue-candidate")
            .join("x86_64-pc-windows-msvc")
            .join("debug")
            .join("tuvis.exe"),
    );
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!(
                "reader 宿主必须已构建：先运行 `cargo build --features hook-listener,windows-codex-ordinary-native-dev --bin tuvis`"
            )
        })
}

/// 正例：**真实子进程**用显式 scope 成功 Resolve 并读回本卡正文。
#[test]
fn ordinary_reader_scope_reaches_child_process() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = fixture.roots.data_root.clone();
    let codex_home = fixture.roots.codex_home.clone();
    let bin = reader_bin();
    assert!(bin.is_file(), "reader 宿主必须已构建: {}", bin.display());
    let client =
        Arc::new(ProcessReaderClient::with_executable_for_tests(&bin).expect("真实 reader 端口"));
    let scope = StartupScope::new(THREAD, &data_root, &codex_home).expect("scope 形状合法");

    let resolved = resolve(
        &client,
        &data_root,
        &codex_home,
        THREAD,
        Some(scope.clone()),
    )
    .expect("显式 scope 下真实子进程必须 Resolve 成功");
    let ReaderSuccess::ResolveApprovedA(expected) = resolved else {
        panic!("Resolve 必须返回期望描述");
    };
    assert_eq!(expected.session_meta.id, THREAD);
    assert_eq!(expected.roots.data_root, data_root);
    assert_eq!(expected.roots.codex_home, codex_home);

    let read = call(
        &client,
        ReaderCall::new(
            THREAD.to_string(),
            ReaderOperation::ReadMessagesA {
                expected,
                limit: 10,
            },
        )
        .with_startup(scope),
    )
    .expect("真实子进程必须读回正文");
    let ReaderSuccess::ReadMessagesA(page) = read else {
        panic!("ReadMessagesA 必须返回正文页");
    };
    assert!(!page.messages.is_empty(), "必须读回本卡正文（不得是空页）");
}

/// 反例：**缺 scope** ⇒ 真子进程在首个资料访问前拒绝。
#[test]
fn ordinary_reader_without_scope_is_rejected_before_opening_anything() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = fixture.roots.data_root.clone();
    let codex_home = fixture.roots.codex_home.clone();
    let client = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    let error =
        resolve(&client, &data_root, &codex_home, THREAD, None).expect_err("缺 scope 必须被拒");
    assert!(
        error.contains("InvalidThread") && error.contains("Request"),
        "必须是首个资料访问前的 InvalidThread/Request: {error}"
    );
}

/// 反例：**错 scope**（线程不符）同样在首个资料访问前拒绝。
#[test]
fn ordinary_reader_with_wrong_scope_is_rejected_before_opening_anything() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = fixture.roots.data_root.clone();
    let codex_home = fixture.roots.codex_home.clone();
    let client = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    let wrong = StartupScope::new(
        "01a17628-1111-7def-8123-0000000000ff",
        &data_root,
        &codex_home,
    )
    .expect("scope 形状合法");
    let error = resolve(&client, &data_root, &codex_home, THREAD, Some(wrong))
        .expect_err("错 scope 必须被拒");
    assert!(
        error.contains("InvalidThread") && error.contains("Request"),
        "必须是首个资料访问前的 InvalidThread/Request: {error}"
    );
}

/// A/B 两个真实请求**通过同步屏障实际重叠**（不是顺序执行）。
#[test]
fn ordinary_reader_two_parallel_requests_actually_overlap() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = fixture.roots.data_root.clone();
    let codex_home = fixture.roots.codex_home.clone();
    let client = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    let scope = StartupScope::new(THREAD, &data_root, &codex_home).expect("scope 形状合法");

    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let client = client.clone();
        let barrier = barrier.clone();
        let started = started.clone();
        let data_root = data_root.clone();
        let codex_home = codex_home.clone();
        let scope = scope.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            started.fetch_add(1, Ordering::SeqCst);
            resolve(&client, &data_root, &codex_home, THREAD, Some(scope)).is_ok()
        }));
    }
    let results: Vec<bool> = handles
        .into_iter()
        .map(|handle| handle.join().expect("线程不得 panic"))
        .collect();
    assert_eq!(started.load(Ordering::SeqCst), 2, "两个请求必须都越过屏障");
    assert!(
        results.iter().all(|ok| *ok),
        "两个并行真实请求都必须成功（scope 按动作持有，不互相覆盖）"
    );
}

// ============================================================
// P0-1 生产路径用例（经 `*_with_expected_and_scope`，非自造 ReaderCall）
// ============================================================
//
// 与上面四个用例的差别：那四个自造 `ReaderCall`（不覆盖生产函数）；
// 本组调用**生产方法** `resolve_via_reader_unregistered_with_client` →
// `verify_bound_with_expected_and_client` → `read_messages_with_expected_and_scope`，
// 即 `run_reader_typed_with_scope` 的真实调用者。撤掉按动作 scope 传递后，
// 这些方法会退化为读全局槽 → 子进程 `InvalidThread/Request` → 本组变红。

use crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator;

/// 生产路径：按动作 scope 经 `resolve_via_reader_unregistered_with_client` 绑定，
/// 再用 `read_messages_with_expected_and_scope` 读回**本卡**正文。
///
/// 同时断言三个全局面**保持为空**：
/// * 全局 startup scope 槽；
/// * 全局 `Expected` 槽；
/// * M1 运行态（`established()`）。
#[test]
fn ordinary_reader_production_path_keeps_global_slots_empty() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = std::path::PathBuf::from(&fixture.roots.data_root);
    let codex_home = std::path::PathBuf::from(&fixture.roots.codex_home);
    let client: Arc<dyn ReaderClient> = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    // 前置：三个全局面在用例开始时为空。
    crate::remote::codex_native_queue_identity::reset_ordinary_fixture_busy();
    assert!(
        crate::remote::codex_native_queue_identity::startup_scope_slot_is_empty_for_test(),
        "用例开始前全局 startup scope 必须为空"
    );
    assert!(
        crate::remote::codex_native_queue_identity::reader_expected_slot_is_empty_for_test(),
        "用例开始前全局 Expected 必须为空"
    );
    assert!(
        crate::remote::codex_native_queue_identity::m1_runtime_absent_for_test(),
        "用例开始前 M1 运行态必须缺席"
    );

    // 生产方法一：按动作 scope 解析（**不写**全局槽）。
    let scope = StartupScope::new(THREAD, &fixture.roots.data_root, &fixture.roots.codex_home)
        .expect("scope 形状合法");
    let (locator, expected) =
        NativeQueueAppThreadLocator::resolve_via_reader_unregistered_with_client(
            &data_root,
            &codex_home,
            THREAD,
            Some(client.clone()),
            Some(scope.clone()),
        )
        .expect("生产路径 Resolve 必须成功（scope 按动作下传）");
    assert_eq!(expected.session_meta.id, THREAD);

    // 生产方法二：按动作 scope + Expected 做绑定复核。
    locator
        .verify_bound_with_expected_and_client(&expected, Some(client.clone()), Some(scope.clone()))
        .expect("生产路径 VerifyBound 必须成功");

    // 生产方法三：按动作 scope + Expected 读正文（真子进程）。
    let page = locator
        .read_messages_with_expected_and_scope(&client, &expected, 10, Some(scope))
        .expect("生产路径 ReadMessagesA 必须成功");
    let text = format!("{page:?}");
    assert!(
        text.contains("ORDINARY_SCOPE_SENTINEL"),
        "必须读回本卡正文哨兵: {text}"
    );

    // 后置：三个全局面仍为空（生产按动作路径绝不写全局槽）。
    assert!(
        crate::remote::codex_native_queue_identity::startup_scope_slot_is_empty_for_test(),
        "生产按动作路径不得写全局 startup scope"
    );
    assert!(
        crate::remote::codex_native_queue_identity::reader_expected_slot_is_empty_for_test(),
        "生产按动作路径不得写全局 Expected"
    );
    assert!(
        crate::remote::codex_native_queue_identity::m1_runtime_absent_for_test(),
        "生产按动作路径不得建立 M1 运行态"
    );
}

/// 生产路径 + **A/B 两张卡**：同步屏障确认两个请求实际重叠，
/// 且各自读回**本卡**哨兵（不串线）。
///
/// 这是「按动作 scope、无全局槽」的核心证据：两张卡各自带自己的 scope 同时读，
/// 若退回全局槽就会互相覆盖 → 至少一方读到错误卡或被拒 → 本用例变红。
#[test]
fn ordinary_reader_production_path_two_cards_overlap_with_own_sentinels() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = std::path::PathBuf::from(&fixture.roots.data_root);
    let codex_home = std::path::PathBuf::from(&fixture.roots.codex_home);
    let thread_b = fixture.thread_b.clone();
    let client: Arc<dyn ReaderClient> = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );

    // 两卡各自的按动作 scope（同根、不同线程）。
    let scope_a = StartupScope::new(THREAD, &fixture.roots.data_root, &fixture.roots.codex_home)
        .expect("scope A 合法");
    let scope_b = StartupScope::new(
        &thread_b,
        &fixture.roots.data_root,
        &fixture.roots.codex_home,
    )
    .expect("scope B 合法");

    // 屏障 2 方：两个线程都就绪后同时出发（真重叠）。
    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for (thread, scope) in [(THREAD.to_string(), scope_a), (thread_b.clone(), scope_b)] {
        let client = client.clone();
        let barrier = barrier.clone();
        let started = started.clone();
        let data_root = data_root.clone();
        let codex_home = codex_home.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            started.fetch_add(1, Ordering::SeqCst);
            // 生产路径：Resolve → VerifyBound → ReadMessages，全部按动作 scope。
            let (locator, expected) =
                NativeQueueAppThreadLocator::resolve_via_reader_unregistered_with_client(
                    &data_root,
                    &codex_home,
                    &thread,
                    Some(client.clone()),
                    Some(scope.clone()),
                )
                .ok()?;
            locator
                .verify_bound_with_expected_and_client(
                    &expected,
                    Some(client.clone()),
                    Some(scope.clone()),
                )
                .ok()?;
            let page = locator
                .read_messages_with_expected_and_scope(&client, &expected, 10, Some(scope))
                .ok()?;
            Some((thread, format!("{page:?}")))
        }));
    }
    let results: Vec<(String, String)> = handles
        .into_iter()
        .filter_map(|handle| handle.join().expect("线程不得 panic"))
        .collect();
    assert_eq!(started.load(Ordering::SeqCst), 2, "两个请求必须都越过屏障");
    assert_eq!(results.len(), 2, "两张卡都必须成功（不得有一方被拒）");
    // 各自读回**本卡**哨兵：A 读 A 的，B 读 B 的，不得串线。
    for (thread, text) in &results {
        if thread == THREAD {
            assert!(
                text.contains("ORDINARY_SCOPE_SENTINEL")
                    && !text.contains("ORDINARY_SCOPE_SENTINEL_B"),
                "A 卡必须只读回 A 的哨兵: {text}"
            );
        } else {
            assert!(
                text.contains("ORDINARY_SCOPE_SENTINEL_B"),
                "B 卡必须只读回 B 的哨兵: {text}"
            );
        }
    }
    // 并发后全局面仍为空。
    assert!(
        crate::remote::codex_native_queue_identity::startup_scope_slot_is_empty_for_test(),
        "两卡并发后不得留下全局 startup scope"
    );
    assert!(
        crate::remote::codex_native_queue_identity::reader_expected_slot_is_empty_for_test(),
        "两卡并发后不得留下全局 Expected"
    );
}

// ============================================================
// Task 2 · 原始根穿透真实子进程（P0-1 / P2-2）
// 依据：2026-12-12 修复计划 Task 2 Step 1。
// ============================================================

/// 生产路径原始根正例：夹具的**原始** `data_root` 文本（不额外 canonicalize）
/// 经 `resolve_via_reader_unregistered_with_client` →
/// `verify_bound_with_expected_and_client` → `read_messages_with_expected_and_scope`
/// 读回哨兵，且 `Expected.roots.data_root` 与原始文本逐字一致。
#[test]
fn ordinary_reader_process_production_path_raw_root_verbatim() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root_raw = fixture.roots.data_root.clone();
    let codex_home_raw = fixture.roots.codex_home.clone();
    assert!(
        !data_root_raw.contains(r"\\?\"),
        "夹具原始根不应自带 verbatim 前缀（本例测原文穿透）: {data_root_raw}"
    );
    let data_root = std::path::PathBuf::from(&data_root_raw);
    let codex_home = std::path::PathBuf::from(&codex_home_raw);
    let client: Arc<dyn ReaderClient> = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    let scope =
        StartupScope::new(THREAD, &data_root_raw, &codex_home_raw).expect("原始根 scope 形状合法");

    let (locator, expected) =
        NativeQueueAppThreadLocator::resolve_via_reader_unregistered_with_client(
            &data_root,
            &codex_home,
            THREAD,
            Some(client.clone()),
            Some(scope.clone()),
        )
        .expect("原始根生产路径 Resolve 必须成功");
    assert_eq!(
        expected.roots.data_root, data_root_raw,
        "Expected.roots.data_root 必须与原始文本逐字一致（禁止 trim/canonicalize）"
    );
    assert_eq!(expected.roots.codex_home, codex_home_raw);

    locator
        .verify_bound_with_expected_and_client(&expected, Some(client.clone()), Some(scope.clone()))
        .expect("原始根生产路径 VerifyBound 必须成功");
    let page = locator
        .read_messages_with_expected_and_scope(&client, &expected, 10, Some(scope))
        .expect("原始根生产路径 ReadMessagesA 必须成功");
    assert!(
        format!("{page:?}").contains("ORDINARY_SCOPE_SENTINEL"),
        "原始根必须读回哨兵: {page:?}"
    );
}

/// 反向证据：以 `data_root` 的规范父目录（canonicalize 结果）顶替原始根去
/// Resolve，reader 必须在首个文件访问前以 `InvalidRoots` 拒绝
/// （子进程启动范围仍是原始根，请求根与批准范围逐字不符）。
#[test]
fn ordinary_reader_process_canonical_parent_substitution_rejected_invalid_roots() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root_raw = fixture.roots.data_root.clone();
    let codex_home_raw = fixture.roots.codex_home.clone();
    let client = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    let scope_raw =
        StartupScope::new(THREAD, &data_root_raw, &codex_home_raw).expect("原始根 scope 形状合法");

    let canonical_parent = std::fs::canonicalize(
        std::path::PathBuf::from(&data_root_raw)
            .parent()
            .expect("夹具 data_root 必须有父目录")
            .to_path_buf(),
    )
    .expect("夹具 data_root 父目录必须可 canonicalize");
    let canonical_text = canonical_parent.to_string_lossy().into_owned();
    assert_ne!(
        canonical_text, data_root_raw,
        "规范父目录必须与原始根不同文本（否则本例无区分度）"
    );

    let error = resolve(
        &client,
        &canonical_text,
        &codex_home_raw,
        THREAD,
        Some(scope_raw),
    )
    .expect_err("规范父目录顶替原始根必须被拒");
    assert!(
        error.contains("InvalidRoots"),
        "必须在首个文件访问前以 InvalidRoots 拒绝: {error}"
    );
}

/// Task 2 · 真 Store 贯穿 5 步（**真实进程**）：
///
/// 临时真实 `tuvis.db` → `PRAGMA database_list.main` 取**原始**开库路径 →
/// `install_runtime_from_sources` 装配 → 驱动真实 `tuvis.exe` 子进程依次完成
/// `ResolveApprovedA` / `VerifyBoundA` / `ReadBusyA` / `CaptureWatermarkA` /
/// `ReadMessagesA`，断言：哨兵正文读得回来、读者原始根与 Store 主库路径逐字一致、
/// 三个全局槽保持为空（生产按动作路径不写全局）。
#[test]
fn ordinary_reader_real_store_five_step_chain() {
    let _guard = lock();
    let fixture = crate::remote::codex_native_queue_admission_tests::ordinary_static_wal_fixture();
    let data_root = std::path::PathBuf::from(&fixture.roots.data_root);
    let codex_home = std::path::PathBuf::from(&fixture.roots.codex_home);

    // ---- 步骤 0：临时真实 Store 主库路径由 SQLite 自己报告（原始文本）----
    let store_path = std::path::PathBuf::from(&fixture.roots.data_root)
        .join(".tuvis")
        .join("tuvis.db");
    // 临时根下先建 `.tuvis/` 并初始化 schema：这是「真实 Store」的最小完整形态
    // （之后的 `PRAGMA database_list.main` 才会给出真实主库路径）。
    if let Some(parent) = store_path.parent() {
        std::fs::create_dir_all(parent).expect("临时 Store 目录必须能创建");
    }
    let conn = rusqlite::Connection::open(&store_path).expect("临时真实 Store 必须能打开");
    crate::database::schema::init(&conn).expect("临时真实 Store 必须能初始化 schema");
    let main_path: String = {
        let mut statement = conn
            .prepare("PRAGMA database_list")
            .expect("PRAGMA database_list 必须可读");
        // `PRAGMA database_list` 的列序是 `(seq INTEGER, name TEXT, file TEXT)`。
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })
            .expect("database_list 行必须可读");
        let mut main = None;
        for row in rows {
            let (name, path) = row.expect("database_list 行必须完整");
            if name == "main" {
                main = Some(path);
            }
        }
        main.expect("必须能取到 main 库路径")
    };
    assert!(
        !main_path.trim().is_empty(),
        "main 库路径不得为空（否则原始根不可证）"
    );
    let raw_db_path = std::path::PathBuf::from(&main_path);

    // ---- 步骤 1：从可信来源装配普通运行许可（生产同一内核）----
    let runtime = crate::remote::ordinary_dev_native_send::install_runtime_from_sources(
        crate::remote::ordinary_dev_native_send::StartupSources {
            conn: &conn,
            raw_db_path: &raw_db_path,
            codex_home: &codex_home,
        },
    )
    .expect("真实 Store + 原始根必须能装配普通运行许可");
    assert!(
        runtime.reader_data_root.is_dir(),
        "读者原始根必须存在: {:?}",
        runtime.reader_data_root
    );

    // ---- 步骤 2-5：真实子进程依次完成四步 reader 调用 ----
    let client: Arc<dyn ReaderClient> = Arc::new(
        ProcessReaderClient::with_executable_for_tests(reader_bin()).expect("真实 reader 端口"),
    );
    crate::remote::codex_native_queue_identity::reset_ordinary_fixture_busy();
    let scope = StartupScope::new(THREAD, &fixture.roots.data_root, &fixture.roots.codex_home)
        .expect("scope 形状合法");
    let (locator, expected) =
        NativeQueueAppThreadLocator::resolve_via_reader_unregistered_with_client(
            &data_root,
            &codex_home,
            THREAD,
            Some(client.clone()),
            Some(scope.clone()),
        )
        .expect("ResolveApprovedA 必须成功");
    assert_eq!(expected.session_meta.id, THREAD);
    locator
        .verify_bound_with_expected_and_client(&expected, Some(client.clone()), Some(scope.clone()))
        .expect("VerifyBoundA 必须成功");
    let busy = locator
        .read_busy_with_expected_and_scope(&client, &expected, Some(scope.clone()))
        .expect("ReadBusyA 必须成功");
    assert!(
        matches!(
            busy,
            crate::remote::codex_native_queue_identity::NqBusy::Idle
                | crate::remote::codex_native_queue_identity::NqBusy::Busy
                | crate::remote::codex_native_queue_identity::NqBusy::NoEvidence
        ),
        "ReadBusyA 必须给出 typed 三态之一"
    );
    let watermark = locator
        .capture_watermark_with_expected(&client, &expected, Some(scope.clone()))
        .expect("CaptureWatermarkA 必须成功");
    // 水位只需可读且非空（形状由协议层校验；这里证明 CaptureWatermarkA 真的返回了）。
    let watermark_debug = format!("{watermark:?}");
    assert!(
        !watermark_debug.is_empty(),
        "CaptureWatermarkA 必须返回可读水位"
    );
    let page = locator
        .read_messages_with_expected_and_scope(&client, &expected, 10, Some(scope))
        .expect("ReadMessagesA 必须成功");
    let text = format!("{page:?}");
    assert!(
        text.contains("ORDINARY_SCOPE_SENTINEL"),
        "必须读回本卡正文哨兵: {text}"
    );
    // 消息角色契约（Task 1 的端到端验证）：真子进程读回的 DTO 必须按
    // `remote/content.rs` 契约给出 `kind="user"` / `kind="assistant"`，
    // 否则远程卡面无法区分左右气泡。
    // 精确内容比较（`contains` 会同时命中 `..._SENTINEL_B`，无法定位本卡消息）。
    let user = page
        .messages
        .iter()
        .find(|message| message.content == "ORDINARY_SCOPE_SENTINEL")
        .expect("必须能定位本卡用户哨兵消息（精确内容）");
    assert_eq!(user.role, "user", "userMessage 的 role 必须是 user");
    assert_eq!(
        user.kind, "user",
        "userMessage 的 kind 必须是 user（不得是 text）"
    );
    // 助手消息必须存在：夹具确实写入了 `agentMessage`，静默缺失说明读回丢消息。
    let assistant = page
        .messages
        .iter()
        .find(|message| message.content == "ORDINARY_SCOPE_REPLY")
        .expect("必须读回本卡助手回复（夹具已写入 agentMessage）");
    assert_eq!(
        assistant.role, "assistant",
        "agentMessage 的 role 必须是 assistant"
    );
    assert_eq!(
        assistant.kind, "assistant",
        "agentMessage 的 kind 必须是 assistant（不得是 text）"
    );

    // ---- 后置：三个全局面仍为空 ----
    assert!(
        crate::remote::codex_native_queue_identity::startup_scope_slot_is_empty_for_test(),
        "按动作路径不得写全局 startup scope"
    );
    assert!(
        crate::remote::codex_native_queue_identity::reader_expected_slot_is_empty_for_test(),
        "按动作路径不得写全局 Expected"
    );
    assert!(
        crate::remote::codex_native_queue_identity::m1_runtime_absent_for_test(),
        "按动作路径不得建立 M1 运行态"
    );
}
