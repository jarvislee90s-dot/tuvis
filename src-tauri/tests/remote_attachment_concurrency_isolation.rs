//! 远程附件并发隔离回归（2026-12-01）。
//!
//! 本文件只补测试，**不修改生产实现**；以下三条是当前实现的预期红灯（缺口证据）：
//!
//! 1. `remote::attachments::ensure_git_exclude` 是「pending 读 → 再读 → 整文件写」的
//!    非原子 read-modify-write。`std::fs::write` 先截断再写，并发调用时一个线程可能
//!    在另一线程截断窗口内读到空/半截内容，随后把「半截内容 + 自己的一行」写回，
//!    导致临时 git 项目原有的 `.git/info/exclude` 行丢失。
//! 2. `remote::attachments::append_index_entry` 同样是「读整个索引 → push → 整文件写」
//!    的非原子 read-modify-write；并发追加时后写者覆盖先写者，索引条目丢失。
//! 3. `remote::attachments::write_attachment` 先 `create_new` 建空文件再 `write_all`；
//!    写失败（如超过 RLIMIT_FSIZE）时直接 `?` 返回，已创建的部分文件留在附件目录。
//!
//! 隔离纪律：
//! - 全部路径来自 `tempfile::TempDir`；不读写 `HOME` / `~/.tuvis`，不触碰真实用户目录；
//! - 「临时 git 项目」用手工 `.git/info` 骨架（生产函数只依赖 `.git` 目录存在），
//!   不调用 `git` 二进制，不触碰任何真实仓库；
//! - 写失败注入使用 Unix `RLIMIT_FSIZE`（`sh -c 'trap "" 25; ulimit -f 1; exec ...'`
//!   重新执行当前测试二进制），只影响子进程；仅 macOS/Linux 编译。
//!
//! 并发窗口只能从外部用真实并发 + 多轮 seed 放大，不能像测试专用停点那样保证每次
//! 调度都命中（生产侧没有可注入的停顿点，本任务也禁止为测试改生产）；但断言是对
//! 最终落盘状态的全量核对，修复后不会因调度顺序反向变红——即「坏实现可能偶尔
//! 漏报，好实现必然稳定绿」，不是测试自身 flake。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use multi_agents_manager_lib::remote::attachments::{
    append_index_entry, ensure_git_exclude, index_path, read_index, AttachmentIndexEntry,
    GIT_EXCLUDE_LINE,
};
// 写失败注入只在 macOS/Linux 编译；Windows 无等价可靠注入点，避免未使用导入告警。
#[cfg(any(target_os = "macos", target_os = "linux"))]
use multi_agents_manager_lib::remote::attachments::{attachment_dir, write_attachment};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;

/// 每轮并发进入 `ensure_git_exclude` 的线程数：远大于物理核数，放大截断/读窗口重叠。
const EXCLUDE_WRITERS: usize = 40;
/// 轮数：每轮重置 seed，任一轮丢失既有行即失败。
const EXCLUDE_ROUNDS: usize = 6;
/// 既有 exclude 行数：约 1.2MB 文本，让单次「读 → 写」窗口足够宽，便于并发重叠。
const EXCLUDE_SEED_LINES: usize = 24_000;
/// 并发追加索引的线程数。
const INDEX_WRITERS: usize = 32;
/// 预置索引条目数：让每次读-改-写都处理一份非空索引，同时验证旧条目不被并发覆盖。
const INDEX_SEED_ENTRIES: usize = 64;

/// 构造一个最小临时 git 项目骨架并写入既有 exclude 内容，返回每行原文。
///
/// 手工建 `.git/info` 而非 `git init`：被测函数只检查 `.git` 是否为目录，手工骨架
/// 避免测试依赖外部 git 二进制，也保证不接触任何真实仓库。
fn seed_git_exclude(project: &Path) -> Vec<String> {
    let info = project.join(".git").join("info");
    fs::create_dir_all(&info).expect("创建临时 .git/info 失败");
    let mut lines = Vec::with_capacity(EXCLUDE_SEED_LINES);
    let mut content = String::with_capacity(EXCLUDE_SEED_LINES * 48);
    for i in 0..EXCLUDE_SEED_LINES {
        // 行内容唯一，便于最后逐行核对「不丢、不重复」。
        let line = format!("seed-exclude-{i:05}-{}", "p".repeat(24));
        content.push_str(&line);
        content.push('\n');
        lines.push(line);
    }
    fs::write(info.join("exclude"), content).expect("写入 seed exclude 失败");
    lines
}

fn index_entry(session: &str, ts: i64) -> AttachmentIndexEntry {
    AttachmentIndexEntry {
        project: "/tmp/tuvis-concurrency-isolation-project".into(),
        session: session.into(),
        tool: "claude".into(),
        name: format!("{session}.png"),
        path: format!("/tmp/tuvis-concurrency-isolation-project/.tuvis-attachments/{session}.png"),
        size: 7,
        ts,
    }
}

/// 行为：并发 `ensure_git_exclude` 时，临时 git 项目既有的 `.git/info/exclude` 行
/// 必须全部保留（且不重复），生产常量行最终恰好出现一次。
///
/// 当前实现红灯：`fs::write` 的截断窗口会被并发读命中，随后整文件回写覆盖既有内容。
#[test]
fn concurrent_ensure_git_exclude_preserves_preexisting_exclude_lines() {
    let project = tempfile::tempdir().expect("创建临时项目目录失败");
    let project = project.path().to_path_buf();
    let exclude = project.join(".git").join("info").join("exclude");
    // 不在第一轮就 panic：把每一轮的结果都收集完，优先报「既有行丢失」，让红灯
    // 直接指向本用例声明的契约；幂等性异常单独汇总。
    let mut content_failures = Vec::new();
    let mut idempotency_failures = Vec::new();

    for round in 0..EXCLUDE_ROUNDS {
        let seed_lines = seed_git_exclude(&project);
        let barrier = Arc::new(Barrier::new(EXCLUDE_WRITERS));
        let mut handles = Vec::with_capacity(EXCLUDE_WRITERS);
        for _ in 0..EXCLUDE_WRITERS {
            let project = project.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                ensure_git_exclude(&project, GIT_EXCLUDE_LINE);
            }));
        }
        for handle in handles {
            handle.join().expect("ensure_git_exclude 并发线程 panic");
        }

        let content = fs::read_to_string(&exclude)
            .unwrap_or_else(|e| panic!("第 {round} 轮读取 exclude 失败: {e}"));
        let mut line_counts: HashMap<&str, usize> = HashMap::new();
        for line in content.lines() {
            *line_counts.entry(line).or_insert(0) += 1;
        }

        let broken: Vec<&String> = seed_lines
            .iter()
            .filter(|line| line_counts.get(line.as_str()).copied().unwrap_or(0) != 1)
            .collect();
        if !broken.is_empty() {
            content_failures.push(format!(
                "第 {round} 轮：{} 条既有 exclude 行丢失/重复，例如 {:?}；最终文件 {} 行，前 8 行: {:?}",
                broken.len(),
                &broken[..broken.len().min(4)],
                content.lines().count(),
                content.lines().take(8).collect::<Vec<_>>()
            ));
        }
        let production_line_count = line_counts.get(GIT_EXCLUDE_LINE).copied().unwrap_or(0);
        if production_line_count != 1 {
            idempotency_failures.push(format!(
                "第 {round} 轮：生产排除行出现 {production_line_count} 次（应为 1）；\
                 最终文件 {} 行，前 8 行: {:?}",
                content.lines().count(),
                content.lines().take(8).collect::<Vec<_>>()
            ));
        }
    }

    assert!(
        content_failures.is_empty(),
        "并发 ensure_git_exclude 破坏了既有 exclude 内容：\n{}",
        content_failures.join("\n")
    );
    assert!(
        idempotency_failures.is_empty(),
        "并发 ensure_git_exclude 未保持幂等（生产排除行应恰好一次）：\n{}",
        idempotency_failures.join("\n")
    );
}

/// 行为：并发 `append_index_entry` 到隔离临时 home 时，预置条目与每个线程追加的
/// 唯一条目都必须保留且仅出现一次。
///
/// 当前实现红灯：整文件读-改-写无锁，后写者覆盖先写者；索引文件被截断期间
/// `read_index` 还会把半截 JSON 防御性降级为空数组，进一步放大丢失。
#[test]
fn concurrent_append_index_entry_preserves_every_entry_in_isolated_home() {
    let home = tempfile::tempdir().expect("创建临时 home 失败");
    let home = home.path().to_path_buf();

    // 预置旧条目：并发追加不得把它们当垃圾覆盖掉。
    for i in 0..INDEX_SEED_ENTRIES {
        append_index_entry(
            &home,
            &index_entry(&format!("seed-session-{i:04}"), i as i64),
        );
    }

    let barrier = Arc::new(Barrier::new(INDEX_WRITERS));
    let mut handles = Vec::with_capacity(INDEX_WRITERS);
    for i in 0..INDEX_WRITERS {
        let home = home.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            append_index_entry(
                &home,
                &index_entry(&format!("concurrent-session-{i:04}"), 10_000 + i as i64),
            );
        }));
    }
    for handle in handles {
        handle.join().expect("append_index_entry 并发线程 panic");
    }

    let all = read_index(&home);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for entry in &all {
        *counts.entry(entry.session.clone()).or_insert(0) += 1;
    }
    let expected_total = INDEX_SEED_ENTRIES + INDEX_WRITERS;
    assert_eq!(
        all.len(),
        expected_total,
        "并发追加后索引条目数应为 {expected_total}（预置 {INDEX_SEED_ENTRIES} + 并发 {INDEX_WRITERS}），\
         实际 {}；索引路径 {:?}",
        all.len(),
        index_path(&home)
    );
    for i in 0..INDEX_SEED_ENTRIES {
        let session = format!("seed-session-{i:04}");
        assert_eq!(
            counts.get(&session).copied().unwrap_or(0),
            1,
            "并发追加丢失/重复了预置索引条目 {session:?}；实际条目: {:?}",
            all.iter().map(|e| e.session.as_str()).collect::<Vec<_>>()
        );
    }
    for i in 0..INDEX_WRITERS {
        let session = format!("concurrent-session-{i:04}");
        assert_eq!(
            counts.get(&session).copied().unwrap_or(0),
            1,
            "并发追加丢失/重复了索引条目 {session:?}；实际条目: {:?}",
            all.iter().map(|e| e.session.as_str()).collect::<Vec<_>>()
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod write_failure_cleanup {
    use super::*;

    /// 父进程用来标记「当前是注入子进程」的环境变量。
    const CHILD_ENV: &str = "TUVIS_ATTACHMENT_WRITE_FAIL_CHILD";
    /// 父进程传给子进程的临时项目路径。
    const PROJECT_ENV: &str = "TUVIS_ATTACHMENT_WRITE_FAIL_PROJECT";
    /// 子进程通过全部断言后落下的「确实跑到了」标记；父进程据此区分「子进程通过」
    /// 与「`--exact` 过滤器没命中、libtest 跑 0 个用例也返回成功」。
    const RAN_MARKER: &str = ".write-failure-child-ran";
    /// libtest 的测试名含模块路径，`--exact` 必须用全名，否则会静默跑 0 个用例。
    const TEST_NAME: &str = "write_failure_cleanup::write_failure_removes_partial_attachment_file";
    /// 写入载荷：远大于 `ulimit -f 1` 的 512/1024 字节上限，确保 write 必然 EFBIG。
    const PAYLOAD_BYTES: usize = 64 * 1024;

    /// 行为：`write_all` 失败后，`create_new` 已创建的部分文件必须被清理，不在附件
    /// 目录留下半成品。
    ///
    /// 注入方式：用 `/bin/sh` 给子进程设 `RLIMIT_FSIZE=1`（并忽略 SIGXFSZ，使内核
    /// 以 EFBIG 返回而不是杀进程），再重新执行当前测试二进制跑本用例；限制只作用于
    /// 子进程，父进程与其他并行测试不受影响。仅 macOS/Linux 编译；Windows 无等价
    /// 可靠注入点，本用例不覆盖（见文件头缺口说明）。
    #[test]
    fn write_failure_removes_partial_attachment_file() {
        if std::env::var_os(CHILD_ENV).is_none() {
            let project = tempfile::tempdir().expect("创建临时项目目录失败");
            let exe = std::env::current_exe().expect("获取当前测试二进制路径失败");
            // 25 = SIGXFSZ（macOS 与 Linux 一致）：忽略后超限 write 返回 EFBIG。
            // `--exact` 保证子进程只跑本用例，避免递归进入父分支。
            let output = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(
                    "trap '' 25; ulimit -f 1 || exit 97; \
                     exec \"$0\" --exact \"$1\" --nocapture --test-threads=1",
                )
                .arg(exe)
                .arg(TEST_NAME)
                .env(CHILD_ENV, "1")
                .env(PROJECT_ENV, project.path())
                .output()
                .expect("启动写入失败注入子进程失败");
            assert!(
                output.status.success(),
                "写入失败注入子进程未通过（退出码 {:?}）\n--- child stdout ---\n{}\n--- child stderr ---\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                project.path().join(RAN_MARKER).is_file(),
                "注入子进程未实际执行用例（测试名过滤器未命中，libtest 跑 0 个用例也会成功）"
            );
            return;
        }

        let project = std::env::var_os(PROJECT_ENV).expect("注入子进程缺少临时项目路径");
        let project = PathBuf::from(project);
        let payload = vec![0xAB_u8; PAYLOAD_BYTES];

        let result = write_attachment(&project, "sess_write_fail", "big.bin", &payload);
        assert!(
            result.is_err(),
            "写入失败注入未生效：write_attachment 返回 Ok({:?})",
            result.ok()
        );

        let dir: PathBuf = attachment_dir(&project, "sess_write_fail");
        let leftovers: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .filter(|path| path.is_file())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "write_all 失败后附件目录残留部分文件: {leftovers:#?}"
        );
        // 只在子进程、且清理断言通过后落标记，供父进程确认用例真的执行过。
        fs::write(project.join(RAN_MARKER), b"ok").expect("写入子进程执行标记失败");
    }
}
