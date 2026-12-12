//! 服务端附件同名并发上传回归（exists-then-write 窗口）。
//!
//! 生产入口：`remote::attachments::write_attachment`。当前实现先用 `Path::exists()`
//! 选一个「空闲」文件名，随后 `std::fs::write`（create + truncate）落盘——两步之间
//! 没有原子占位/排他创建。两个并发上传同名文件时，可能都在文件出现前通过 exists
//! 检查、选中同一候选路径，后写者静默覆盖先写者。
//!
//! 本测试用 barrier 让 16 个线程在每一轮同时进入生产入口（真实并发写、真实文件
//! 系统），每轮使用独立 session 子目录，断言：
//! 1. 所有线程返回的落盘路径两两不同；
//! 2. 每个线程读回自己提交的字节（无人被覆盖）；
//! 3. 目录内文件数 = 线程数（无丢失、无多余临时残留）。
//!
//! 当前实现应为红灯（至少一轮出现路径重复/内容丢失）；修复方向是 `create_new`
//! （O_EXCL）占位 + 冲突重试，或串行化同一目录内的「命名 + 落盘」。本文件只测
//! 生产入口的可观察行为，不绑定具体去重命名（`a.txt` / `a (1).txt` / 其他后缀
//! 均可）——修复方案只要能保证「各自落盘、不覆盖」即可转绿。
//!
//! 隔离：tempfile 临时项目根，非 git 项目（`ensure_git_exclude` 整步跳过）、
//! 不读写 HOME/~/.tuvis、不触碰真实用户目录；TempDir Drop 自动回收。
//!
//! 为什么是并发压测而不是确定性打点：生产代码没有测试专用停点，本任务边界也
//! 禁止为测试改生产；窗口只能从外部用真实并发放大。每轮 16 线程（远大于本机
//! 物理核数）× 8 轮，任一轮命中即红；断言本身是确定性的——修复后无论调度如何
//! 都应稳定绿，不存在「修好后偶尔红」的方向性 flake。

use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use multi_agents_manager_lib::remote::attachments::{attachment_dir, write_attachment};

/// 每轮并发上传数：远大于本机物理核数，保证多条调用同时处在 exists 与写盘之间。
const WORKERS: usize = 16;
/// 轮数：每轮使用全新 session 目录，任何一轮失守即失败（跨调度机会）。
const ROUNDS: usize = 8;

/// 行为：同名文件被多个并发上传时，每份内容都落在不同文件里，任何一份都不得被覆盖。
#[test]
fn concurrent_same_name_uploads_keep_each_content_in_a_distinct_file() {
    let project = tempfile::tempdir().expect("创建测试临时项目目录失败");
    let project = project.path().to_path_buf();

    // 线程只启动一次（除首轮外无创建抖动）；start/done 两道 barrier 让每一轮的
    // 16 次写同起同落，且轮与轮之间不重叠。
    let start = Arc::new(Barrier::new(WORKERS));
    let done = Arc::new(Barrier::new(WORKERS));
    let mut handles = Vec::with_capacity(WORKERS);
    for worker in 0..WORKERS {
        let project = project.clone();
        let start = Arc::clone(&start);
        let done = Arc::clone(&done);
        handles.push(thread::spawn(move || {
            let mut written: Vec<(usize, usize, PathBuf, String)> = Vec::with_capacity(ROUNDS);
            for round in 0..ROUNDS {
                start.wait();
                let session_id = format!("sess_race_{round}");
                let content = format!("worker-{worker}-round-{round}-payload");
                let path =
                    write_attachment(&project, &session_id, "same-name.txt", content.as_bytes())
                        .expect("并发附件落盘返回错误");
                written.push((round, worker, path, content));
                done.wait();
            }
            written
        }));
    }

    let mut all = Vec::with_capacity(WORKERS * ROUNDS);
    for handle in handles {
        all.extend(handle.join().expect("上传线程 panic"));
    }

    for round in 0..ROUNDS {
        let items: Vec<(usize, usize, PathBuf, String)> = all
            .iter()
            .filter(|(r, _, _, _)| *r == round)
            .cloned()
            .collect();

        // 1) 路径两两不同：重复路径 = 两条调用在 exists 窗口里选中了同一候选名。
        let paths: Vec<PathBuf> = items.iter().map(|(_, _, p, _)| p.clone()).collect();
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            WORKERS,
            "第 {round} 轮：同名并发上传返回了重复路径（exists-then-write 窗口被命中）\n\
             全部返回路径: {paths:#?}"
        );

        // 2) 每条内容都还在自己的文件里：被覆盖的线程读回来是别人的字节。
        for (_, worker, path, content) in &items {
            let on_disk = std::fs::read(path)
                .unwrap_or_else(|e| panic!("第 {round} 轮：读取落盘文件 {path:?} 失败: {e}"));
            assert_eq!(
                on_disk,
                content.as_bytes(),
                "第 {round} 轮：worker {worker} 的内容被并发同名上传覆盖：{path:?}"
            );
        }

        // 3) 目录内恰好 WORKERS 个文件：既没丢，也没留下临时文件。
        let dir = attachment_dir(&project, &format!("sess_race_{round}"));
        let files = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("第 {round} 轮：读取附件目录 {dir:?} 失败: {e}"))
            .map(|entry| entry.expect("读取目录项失败").path())
            .filter(|path| path.is_file())
            .count();
        assert_eq!(
            files, WORKERS,
            "第 {round} 轮：目录内文件数应等于并发上传数（不丢不覆盖）"
        );
    }
}
