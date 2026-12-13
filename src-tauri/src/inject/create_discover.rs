//! 物化发现（C6，spec §4 第 5 步）：首句注入后轮询各工具的会话落盘，产出**候选
//! session id 列表**交调用方用确认戳（`confirm::stamp_of` + confirm_probe 缝）终判。
//! 只做「目录 stat/mtime 预过滤 + 最小身份读取」——扫描预算契约精神：不打开未过
//! 滤的文件（codex 首行读取是 mtime 预过滤后的单行读）。
//!
//! 入参一律**显式 base 路径**（tempdir 可测，零接触真实家目录）；真实家目录的
//! per-tool root 推导收在 [`create_store_root`]（生产装配闭包消费）。
//!
//! 各工具口径（均取 monitor 层现成解析 conventions，勿另立第二份）：
//! - claude：`<root>/projects/<项目 slug>/<sid>.jsonl`，slug = `path_codec::convert_path_to_dir_name`
//!   （claude_parser 同款，目录名大小写不敏感比较），sid = 文件名 stem；
//! - codex：`<root>/sessions/<Y>/<M>/<D>/rollout-*.jsonl` **今日目录**内 mtime>since，
//!   首行 JSON 的 `payload.cwd` 与目标目录归一匹配才取（rollout 在信任处置时即创建，
//!   只看 mtime 会假阳——cwd 匹配是第二道；confirm stamp 是最终判据），sid = `payload.id`；
//! - kimi：`session_index.jsonl` 条目 workDir 归一匹配 + wire.jsonl mtime>since
//!   （kimi_parser 现成口径。计划原文「`<root>/sessions/` 下 `wd_*` 目录」实况：
//!   `wd_*` 会话目录**实存**但并非索引正源——正源是 `session_index.jsonl`（workDir
//!   指向 wd_* 目录，sessionDir 越界信任边界复刻 resolve_session_dir）；本函数照
//!   索引正源定位，超窗/无索引条目自然漏配 → materialize_timeout 兜底，彼时会话
//!   实际可能已上板、仅 done 回执缺失——用户在看板可见，不丢数据）；
//! - opencode（P4 红线）：**拷 `opencode.db`+`-wal`+`-shm` 三件套到临时目录再查副本**
//!   （写入进 WAL，主库 mtime 不动——探测首轮 120s 全 miss 的教训）；session 表
//!   `directory` 归一匹配 + `time_updated` > since。
//!
//! 返回候选**最新在前**（调用方逐个 confirm，命中即收口）。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::monitor::cwd::{cwd_equivalent, normalize_cwd_for_match};

/// 每工具数据根（由用户家目录推导；与 monitor 各解析器的 home 拼接同款）：
/// - claude → `~/.claude`（discover 内再拼 `projects`）；
/// - codex → `~/.codex`（再拼 `sessions`）；
/// - kimi → kimi 数据根 home（`KIMI_CODE_HOME` 显式设置时以其为准，sessions 缺失
///   即整体不可用不回落——`kimi_parser::resolve_data_root` 同款规则）；
/// - opencode → `~/.local/share/opencode`（再拼 `opencode.db`）。
///
/// 白名单外工具 → None。
pub fn create_store_root(tool: &str, home: &Path) -> Option<PathBuf> {
    match tool {
        "claude" => Some(home.join(".claude")),
        "codex" => Some(home.join(".codex")),
        "kimi" => crate::monitor::kimi_parser::resolve_data_root(
            std::env::var("KIMI_CODE_HOME").ok().as_deref(),
            home,
        )
        .map(|r| r.home),
        "opencode" => Some(home.join(".local").join("share").join("opencode")),
        _ => None,
    }
}

/// 物化发现主入口：返回「> since 且落在 dir 下」的候选 session id（最新在前）。
/// `store_root` = [`create_store_root`] 的产物（该工具的数据根，非家目录本身）。
/// 未知工具 / 根不存在 → 空表（调用方继续轮询至预算耗尽，不报错）。
pub fn discover_new_session(
    tool: &str,
    store_root: &Path,
    since: SystemTime,
    dir: &str,
) -> Vec<String> {
    match tool {
        "claude" => discover_claude(store_root, since, dir),
        "codex" => discover_codex(store_root, since, dir),
        "kimi" => discover_kimi(store_root, since, dir),
        "opencode" => discover_opencode(store_root, since, dir),
        _ => Vec::new(),
    }
}

/// **C05 / R08**：起窗前既有会话 id 快照（用于物化归属的基线排除）。
///
/// ## 完整性契约（C-7，2026-12-04 返修）
///
/// 基线只回答一个问题：**起窗前该 (tool, dir) 下已存在哪些会话**。回答错成
/// 「空集」会让同目录旧会话被误认成本次物化结果 → 写错 `done(旧 sid)`。因此基线
/// 扫描与运行期物化发现采用**不同的错误策略**：
///
/// - 运行期 [`discover_new_session`]：容错（读不到的子项跳过，下一轮再试——确认戳
///   是最终判据，漏一轮不产生假阳）；
/// - 基线（本函数）：**严格**。「真正不存在」与「读失败/坏行/部分扫描」必须分别
///   返回；任何无法证明完整的情形一律 `Err(reason)`，调用方零起窗、零处置键、
///   零正文（`api.rs::run_create_pipeline` 的 fail-closed 分支）。
///
/// 路径/匹配规则与四个 `discover_*` 同源（monitor 层 conventions，仍是单一约定；
/// 两处改动须同步）：
/// - claude：`projects` 目录 + slug 子目录必须完整可枚举；
/// - codex：`sessions` 与今日目录必须完整可枚举，每个 rollout 首行必须可读可解析；
/// - kimi：`session_index.jsonl` 必须可读，非空行必须全部可解析；
/// - opencode：`opencode.db` 三件套必须可拷贝，库必须可打开、schema 可判读、
///   全表行必须可读（坏行不再被丢弃）。
///
/// 返回语义：
/// - 数据根/工具专用目录/库**确实不存在**（新装工具、当日无会话、无索引）→
///   `Ok(empty)`：这是可证明的空基线，不是错误；
/// - 根存在但读不出来、子目录不可枚举、索引坏行、库打不开/查询失败/坏行 →
///   `Err(reason)`，调用方必须 fail-closed。
pub fn snapshot_existing_session_ids(
    tool: &str,
    store_root: &Path,
    dir: &str,
) -> Result<std::collections::HashSet<String>, String> {
    match root_probe(store_root)? {
        // 数据根不存在 = 该工具尚未产生任何会话（可证明的空基线）。
        RootProbe::Absent => return Ok(std::collections::HashSet::new()),
        RootProbe::Readable => {}
    }
    match tool {
        "claude" => baseline_claude(store_root, dir),
        "codex" => baseline_codex(store_root, dir),
        "kimi" => baseline_kimi(store_root, dir),
        "opencode" => baseline_opencode(store_root, dir),
        // 白名单外工具没有可判读的数据根：无法证明基线为空 → fail-closed。
        _ => Err(format!("baseline_tool_unsupported: {tool}")),
    }
}

/// **生产基线入口**（`CreateTaskHub::production` 的唯一实现）：
/// home → 工具数据根（[`create_store_root`]）→ 严格快照。
///
/// 抽成具名函数是为了让门禁能用**隔离 home** 走真实生产入口（含 root 推导），
/// 而不是只给 Hub 注入一个假 `Err`——后者证明不了「生产基线会把坏库/坏子目录
/// 判成不可证明」。
pub fn snapshot_existing_session_ids_for_home(
    tool: &str,
    home: &Path,
    dir: &str,
) -> Result<std::collections::HashSet<String>, String> {
    if !crate::inject::create::CREATE_TOOLS.contains(&tool) {
        return Err(format!("baseline_tool_unsupported: {tool}"));
    }
    match create_store_root(tool, home) {
        Some(root) => snapshot_existing_session_ids(tool, &root, dir),
        // 白名单内但数据根不可用 = 该工具从未产生会话（kimi 无 sessions 目录）：
        // 可证明的空基线。
        None => Ok(std::collections::HashSet::new()),
    }
}

/// 数据根三态探测：**不存在**（可证明空基线）vs 可读目录 vs 读失败（Err）。
///
/// `Path::exists()` 会把权限错误吞成 `false`（→ 假空基线），故用 `try_exists`；
/// 存在时还必须证明整个目录条目流可枚举（中途出错同样是「部分扫描」）。
enum RootProbe {
    Absent,
    Readable,
}

fn root_probe(store_root: &Path) -> Result<RootProbe, String> {
    match store_root.try_exists() {
        Ok(false) => Ok(RootProbe::Absent),
        Ok(true) => {
            let entries = std::fs::read_dir(store_root)
                .map_err(|error| format!("baseline_root_unreadable: {error}"))?;
            for entry in entries {
                entry.map_err(|error| format!("baseline_root_partial: {error}"))?;
            }
            Ok(RootProbe::Readable)
        }
        Err(error) => Err(format!("baseline_root_unreadable: {error}")),
    }
}

/// 完整枚举一个目录：打开失败或迭代中途出错都算「读取失败」（不得留下部分列表
/// 冒充全集）。`label` 进错误串，便于现场判读是哪一层不可读。
fn read_dir_complete(path: &Path, label: &str) -> Result<Vec<std::fs::DirEntry>, String> {
    let entries = std::fs::read_dir(path)
        .map_err(|error| format!("baseline_{label}_unreadable: {}: {error}", path.display()))?;
    let mut out = Vec::new();
    for entry in entries {
        out.push(
            entry.map_err(|error| {
                format!("baseline_{label}_partial: {}: {error}", path.display())
            })?,
        );
    }
    Ok(out)
}

/// claude 基线：`projects/<slug>/<sid>.jsonl` 全量（含大小写变体）。
fn baseline_claude(root: &Path, dir: &str) -> Result<std::collections::HashSet<String>, String> {
    let want = normalize_cwd_for_match(dir);
    if want.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let projects = root.join("projects");
    match projects.try_exists() {
        Ok(false) => return Ok(std::collections::HashSet::new()),
        Ok(true) => {}
        Err(error) => return Err(format!("baseline_projects_unreadable: {error}")),
    }
    let slug = crate::monitor::path_codec::convert_path_to_dir_name(&want).to_lowercase();
    let mut out = std::collections::HashSet::new();
    for entry in read_dir_complete(&projects, "projects")? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.to_lowercase() != slug {
            continue;
        }
        let path = entry.path();
        // slug 目录存在但不是目录（损坏/异常形态）= 无法证明该目录下没有会话。
        if !entry
            .file_type()
            .map_err(|error| format!("baseline_project_type: {error}"))?
            .is_dir()
        {
            return Err(format!(
                "baseline_project_not_directory: {}",
                path.display()
            ));
        }
        for file in read_dir_complete(&path, "project_sessions")? {
            let file_path = file.path();
            let is_session_jsonl = file_path.extension().map(|e| e == "jsonl").unwrap_or(false)
                && !crate::monitor::jsonl::is_subagent_file(&file_path);
            if !is_session_jsonl {
                continue;
            }
            // 文件名就是基线 id；但读不到 metadata（权限/并发删除）时无法确认
            // 这个 id 对应的仍是既有会话 → 不可证明完整。
            std::fs::metadata(&file_path).map_err(|error| {
                format!(
                    "baseline_project_session_unreadable: {}: {error}",
                    file_path.display()
                )
            })?;
            if let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) {
                out.insert(stem.to_string());
            }
        }
    }
    Ok(out)
}

/// codex 基线：今日目录内每个 rollout 的首行身份（id + cwd）。
///
/// 首行读不到/解析不了 = 无法判断该文件是否属于目标目录 → `Err`（坏行不能吞）。
fn baseline_codex(root: &Path, dir: &str) -> Result<std::collections::HashSet<String>, String> {
    let sessions = root.join("sessions");
    match sessions.try_exists() {
        Ok(false) => return Ok(std::collections::HashSet::new()),
        Ok(true) => {}
        Err(error) => return Err(format!("baseline_sessions_unreadable: {error}")),
    }
    // sessions 根必须完整可枚举（部分扫描不可证明）。
    let _ = read_dir_complete(&sessions, "sessions")?;
    let day_dir = codex_day_dir(&sessions);
    match day_dir.try_exists() {
        Ok(false) => return Ok(std::collections::HashSet::new()),
        Ok(true) => {}
        Err(error) => return Err(format!("baseline_codex_day_unreadable: {error}")),
    }
    let mut out = std::collections::HashSet::new();
    for entry in read_dir_complete(&day_dir, "codex_day")? {
        let path = entry.path();
        if !is_rollout_path(&path) {
            continue;
        }
        std::fs::metadata(&path).map_err(|error| {
            format!(
                "baseline_codex_rollout_unreadable: {}: {error}",
                path.display()
            )
        })?;
        let line = baseline_first_line(&path)?;
        let value: serde_json::Value = serde_json::from_str(&line).map_err(|error| {
            format!(
                "baseline_codex_rollout_corrupt: {}: {error}",
                path.display()
            )
        })?;
        let payload = value.get("payload").ok_or_else(|| {
            format!(
                "baseline_codex_rollout_corrupt: {}: missing payload on first line",
                path.display()
            )
        })?;
        let cwd = payload
            .get("cwd")
            .and_then(|x| x.as_str())
            .unwrap_or_default();
        if !cwd_equivalent(cwd, dir) {
            continue;
        }
        let id = payload
            .get("id")
            .and_then(|x| x.as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                format!(
                    "baseline_codex_rollout_corrupt: {}: rollout for target dir missing id",
                    path.display()
                )
            })?;
        out.insert(id.to_string());
    }
    Ok(out)
}

/// rollout 首行（严格版）：打开/读取/空文件都回 Err。
fn baseline_first_line(path: &Path) -> Result<String, String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).map_err(|error| {
        format!(
            "baseline_codex_rollout_unreadable: {}: {error}",
            path.display()
        )
    })?;
    let mut lines = std::io::BufReader::new(file).lines();
    match lines.next() {
        Some(Ok(line)) => Ok(line),
        Some(Err(error)) => Err(format!(
            "baseline_codex_rollout_unreadable: {}: {error}",
            path.display()
        )),
        None => Err(format!(
            "baseline_codex_rollout_corrupt: {}: empty file",
            path.display()
        )),
    }
}

/// kimi 基线：`session_index.jsonl` 全部非空行必须可解析；匹配目标目录的条目
/// 逐个核对 wire 是否在场（在 → 收 id；确认不存在 → 陈旧条目；其余读错误 → Err）。
fn baseline_kimi(root: &Path, dir: &str) -> Result<std::collections::HashSet<String>, String> {
    let data = kimi_data_root(root);
    match data.sessions.try_exists() {
        Ok(false) => return Ok(std::collections::HashSet::new()),
        Ok(true) => {}
        Err(error) => return Err(format!("baseline_sessions_unreadable: {error}")),
    }
    // sessions 根必须完整可枚举（部分扫描不可证明）。
    let _ = read_dir_complete(&data.sessions, "sessions")?;
    let want = normalize_cwd_for_match(dir);
    if want.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let index_path = data.home.join("session_index.jsonl");
    let content = match std::fs::read_to_string(&index_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // 索引不存在 = 尚无任何 Kimi 会话（可证明空基线）。
            return Ok(std::collections::HashSet::new());
        }
        Err(error) => {
            return Err(format!(
                "baseline_index_unreadable: {}: {error}",
                index_path.display()
            ))
        }
    };
    let mut out = std::collections::HashSet::new();
    for (line_no, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        // 坏行不能吞：一行解析失败就说明索引可能缺项，基线不可证明完整。
        let entry: crate::monitor::kimi_parser::KimiIndexEntry = serde_json::from_str(line)
            .map_err(|error| format!("baseline_index_corrupt: line {}: {error}", line_no + 1))?;
        if !cwd_equivalent(&entry.work_dir, dir) {
            continue;
        }
        let session_dir =
            crate::monitor::kimi_parser::resolve_session_dir(&data, &entry.session_dir);
        if !session_dir.starts_with(&data.sessions) {
            // 越界/逃逸的索引项：只有确认目标目录已不存在时才按陈旧条目跳过；
            // 其余形态无法判断该 id 是否属于本目录 → fail-closed。
            if session_dir.try_exists().unwrap_or(false) {
                return Err(format!(
                    "baseline_index_out_of_bounds: line {}",
                    line_no + 1
                ));
            }
            continue;
        }
        let wire = session_dir.join("agents").join("main").join("wire.jsonl");
        match std::fs::metadata(&wire) {
            Ok(_) => {
                out.insert(entry.session_id.clone());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // 索引陈旧条目（会话目录已删）：对应会话不存在，不影响完整性。
            }
            Err(error) => {
                return Err(format!(
                    "baseline_kimi_wire_unreadable: {}: {error}",
                    wire.display()
                ))
            }
        }
    }
    Ok(out)
}

/// opencode 基线：三件套拷贝后对副本做**严格**全表扫描（坏行/查询错误不再丢弃）。
fn baseline_opencode(root: &Path, dir: &str) -> Result<std::collections::HashSet<String>, String> {
    let db = root.join("opencode.db");
    match db.try_exists() {
        Ok(false) => return Ok(std::collections::HashSet::new()),
        Ok(true) => {}
        Err(error) => return Err(format!("baseline_db_unreadable: {error}")),
    }
    let copy_dir = std::env::temp_dir().join(oc_copy_dir_name());
    std::fs::create_dir_all(&copy_dir)
        .map_err(|error| format!("baseline_db_copy_failed: {error}"))?;
    let copy_db = copy_dir.join("opencode.db");
    let copied = (|| -> Result<(), String> {
        for ext in ["", "-wal", "-shm"] {
            let src = PathBuf::from(format!("{}{ext}", db.display()));
            match src.try_exists() {
                Ok(true) => {
                    let dst = PathBuf::from(format!("{}{ext}", copy_db.display()));
                    std::fs::copy(&src, &dst)
                        .map_err(|error| format!("baseline_db_copy_failed: {error}"))?;
                }
                Ok(false) => {}
                Err(error) => return Err(format!("baseline_db_unreadable: {error}")),
            }
        }
        Ok(())
    })();
    let out = copied.and_then(|()| query_opencode_copy_strict(&copy_db, 0, dir));
    // best-effort 清理（失败不碍事——只读副本，系统临时目录最终回收）
    let _ = std::fs::remove_dir_all(&copy_dir);
    let ids = out?;
    Ok(ids.into_iter().collect())
}

/// 严格副本查询：表探测/取行/逐列读取任一失败都回 Err（不把坏行当不存在）。
fn query_opencode_copy_strict(
    copy_db: &Path,
    since_ms: i64,
    dir: &str,
) -> Result<Vec<String>, String> {
    use rusqlite::OptionalExtension as _;
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(copy_db)
        .ok_or_else(|| format!("baseline_db_open_failed: {}", copy_db.display()))?;
    let table_exists = |name: &str| -> Result<bool, String> {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
            [name],
            |_| Ok(()),
        )
        .optional()
        .map(|hit| hit.is_some())
        .map_err(|error| format!("baseline_db_schema_query_failed: {error}"))
    };
    let table = if table_exists("session_v2")? {
        "session_v2"
    } else if table_exists("session")? {
        "session"
    } else {
        // 两个已知表都不在 = 不是可判读的 opencode 库（坏库/空壳）：不可证明空基线。
        return Err("baseline_db_schema_unknown".to_string());
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, directory, time_updated FROM {table} ORDER BY time_updated DESC"
        ))
        .map_err(|error| format!("baseline_db_query_failed: {error}"))?;
    let mut rows = stmt
        .query([])
        .map_err(|error| format!("baseline_db_query_failed: {error}"))?;
    let mut out: Vec<(i64, String)> = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| format!("baseline_db_query_failed: {error}"))?
    {
        let id: String = row
            .get(0)
            .map_err(|error| format!("baseline_db_row_unreadable: {error}"))?;
        let directory: String = row
            .get(1)
            .map_err(|error| format!("baseline_db_row_unreadable: {error}"))?;
        let updated: i64 = row
            .get(2)
            .map_err(|error| format!("baseline_db_row_unreadable: {error}"))?;
        if updated > since_ms && cwd_equivalent(&directory, dir) {
            out.push((updated, id));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    Ok(out.into_iter().map(|(_, id)| id).collect())
}

/// mtime 读取（不存在/读不到 → None）
fn mtime_of(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// codex 当日会话目录（按本地日期分桶；容错发现与严格基线**同源**推导）。
fn codex_day_dir(sessions_root: &Path) -> PathBuf {
    sessions_root.join(chrono::Local::now().format("%Y/%m/%d").to_string())
}

/// rollout 命名判据（codex_parser::is_rollout_file 同款语义；发现与基线同源）。
fn is_rollout_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with("rollout") && n.ends_with(".jsonl"))
        .unwrap_or(false)
}

/// opencode 副本临时目录名（pid + 纳秒 + 进程内序号；进程退出残留由系统临时目录回收）。
fn oc_copy_dir_name() -> String {
    oc_copy_dir_name_at(SystemTime::now())
}

fn oc_copy_dir_name_at(now: SystemTime) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{OC_COPY_PREFIX}{}-{}-{}",
        std::process::id(),
        now.duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// kimi 数据根（store_root 即 home；容错发现与严格基线**同源**构造）。
fn kimi_data_root(root: &Path) -> crate::monitor::kimi_parser::KimiDataRoot {
    crate::monitor::kimi_parser::KimiDataRoot {
        home: root.to_path_buf(),
        sessions: root.join("sessions"),
    }
}

// ---- claude：projects/<slug>/<sid>.jsonl ----

fn discover_claude(root: &Path, since: SystemTime, dir: &str) -> Vec<String> {
    let projects = root.join("projects");
    // claude_parser 同款：归一 cwd → 目录名 → 小写比较（Claude 保留用户敲入的盘符大小写，
    // 盘上可能同时存在 E--xxx 与 e--xxx 两种目录形态）
    let want = normalize_cwd_for_match(dir);
    if want.is_empty() {
        return Vec::new();
    }
    let slug = crate::monitor::path_codec::convert_path_to_dir_name(&want).to_lowercase();
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return Vec::new();
    };
    let mut out: Vec<(SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.to_lowercase() != slug {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&p) else {
            continue;
        };
        for f in files.flatten() {
            let fp = f.path();
            let is_session_jsonl = fp.extension().map(|e| e == "jsonl").unwrap_or(false)
                && !crate::monitor::jsonl::is_subagent_file(&fp);
            if !is_session_jsonl {
                continue;
            }
            let Some(mt) = mtime_of(&fp) else { continue };
            if mt <= since {
                continue;
            }
            if let Some(stem) = fp.file_stem().and_then(|s| s.to_str()) {
                out.push((mt, stem.to_string()));
            }
        }
    }
    // 最新在前（同刻并列按名字稳定序，HashMap 时代无此问题——read_dir 序不定必须排）
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|(_, id)| id).collect()
}

// ---- codex：sessions/<Y>/<M>/<D>/rollout-*.jsonl 今日目录，首行 cwd 匹配 ----

fn discover_codex(root: &Path, since: SystemTime, dir: &str) -> Vec<String> {
    let day_dir = codex_day_dir(&root.join("sessions"));
    let Ok(entries) = std::fs::read_dir(&day_dir) else {
        return Vec::new();
    };
    let mut out: Vec<(SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        // rollout 命名判据（codex_parser::is_rollout_file 同款）
        if !is_rollout_path(&p) {
            continue;
        }
        let Some(mt) = mtime_of(&p) else { continue };
        if mt <= since {
            continue;
        }
        // 候选已被 mtime 预过滤（个位数），首行单行读可接受（扫描预算契约口径）
        if let Some(id) = rollout_identity(&p, dir) {
            out.push((mt, id));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|(_, id)| id).collect()
}

/// rollout 首行身份读取：`{"type":"session_meta","payload":{"id":…,"cwd":…}}`。
/// cwd 与目标目录归一匹配才返回 id（codex_parser::session_meta_identity 同款字段名）；
/// 首行读不到 / 无 id / cwd 不匹配 → None。
fn rollout_identity(path: &Path, dir: &str) -> Option<String> {
    let first = crate::monitor::jsonl::read_first_lines(path, 1);
    let line = first.first()?;
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let payload = v.get("payload")?;
    let id = payload.get("id").and_then(|x| x.as_str())?;
    let cwd = payload.get("cwd").and_then(|x| x.as_str()).unwrap_or("");
    if cwd_equivalent(cwd, dir) {
        Some(id.to_string())
    } else {
        None
    }
}

// ---- kimi：session_index.jsonl workDir 匹配 + wire.jsonl mtime ----

fn discover_kimi(root: &Path, since: SystemTime, dir: &str) -> Vec<String> {
    // store_root 即 kimi 数据根 home（create_store_root 的产物）；sessions 必同源
    let data = kimi_data_root(root);
    let want = normalize_cwd_for_match(dir);
    let mut out: Vec<(SystemTime, String)> = Vec::new();
    for e in crate::monitor::kimi_parser::parse_session_index(&data) {
        if !cwd_equivalent(&e.work_dir, dir) || want.is_empty() {
            continue;
        }
        // 索引行 → wire.jsonl mtime（stat_index_entry 的信任边界口径：sessionDir
        // 须落在 sessions 根之下——resolve_session_dir + starts_with 复刻）
        let session_dir = crate::monitor::kimi_parser::resolve_session_dir(&data, &e.session_dir);
        if !session_dir.starts_with(&data.sessions) {
            continue;
        }
        let wire = session_dir.join("agents").join("main").join("wire.jsonl");
        let Some(mt) = mtime_of(&wire) else { continue };
        if mt <= since {
            continue;
        }
        out.push((mt, e.session_id));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|(_, id)| id).collect()
}

// ---- opencode：三件套拷贝 → 副本查询（P4 红线） ----

/// 副本临时目录前缀（std::env::temp_dir 下；进程退出后残留由系统临时目录清理兜底，
/// 正常路径末尾 best-effort 删除）
const OC_COPY_PREFIX: &str = "mam-oc-probe-copy-";

/// 把 opencode 库三件套拷到临时目录（**P4 红线**：主库直连读不到 WAL 未 checkpoint
/// 的新写入）。返回 (临时目录, 副本库路径)；建目录失败 → None。调用方负责
/// [`cleanup_opencode_copy`]。`discover_opencode` 与 [`readback_new_session`] 共用。
fn copy_opencode_bundle(db: &Path) -> Option<(PathBuf, PathBuf)> {
    let copy_dir = std::env::temp_dir().join(oc_copy_dir_name());
    std::fs::create_dir(&copy_dir).ok()?;
    let copy_db = copy_dir.join("opencode.db");
    for ext in ["", "-wal", "-shm"] {
        let src = PathBuf::from(format!("{}{ext}", db.display()));
        if src.exists() {
            let _ = std::fs::copy(&src, PathBuf::from(format!("{}{ext}", copy_db.display())));
        }
    }
    Some((copy_dir, copy_db))
}

fn cleanup_opencode_copy(copy_dir: &Path) {
    // best-effort 清理（失败不碍事——只读副本，系统临时目录最终回收）
    let _ = std::fs::remove_dir_all(copy_dir);
}

fn discover_opencode(root: &Path, since: SystemTime, dir: &str) -> Vec<String> {
    let db = root.join("opencode.db");
    if !db.exists() {
        return Vec::new();
    }
    // P4 红线：主库直接连会读不到 WAL 里未 checkpoint 的新写入（探测首轮 120s 全
    // miss 的教训）——拷 db/-wal/-shm 三件套到临时目录，对副本查询。tempfile 是
    // dev-dep，运行时目录用 std::env::temp_dir + 唯一名（C6 报告登记）。
    let Some((copy_dir, copy_db)) = copy_opencode_bundle(&db) else {
        return Vec::new();
    };
    let out = query_opencode_copy(&copy_db, since, dir);
    cleanup_opencode_copy(&copy_dir);
    out
}

/// **本次新会话的回读证据**（共享新建物化，2026-12-09 规格复审 P1）：对一个**已被
/// 本次窗口原生观察证实**的候选 SID，只读回答两件事：
/// - `session_created_ms`：该会话自身创建时刻（`session_v2.time_created`；v1 库
///   `session` 表若无此列则为 None——**证据缺失保持未知**，不拿 `time_updated`
///   或最早消息时刻冒充）；
/// - `first_user_text_after`：该会话 `user` 消息中 `time_created >= sent_at_ms`
///   的最早一条正文（拼接该消息全部 text 部件）。`sent_at_ms` 必须是**本次真实
///   发包起点**（注入前采样）——查询层按该时间戳过滤，历史旧 `hi` 不会中选。
///
/// 返回 `Err` = 库/表不可读（调用方按未知处理）；`Ok(None)` = 会话行不存在。
/// **只读**：仍走三件套副本（WAL 可见性），不写主库、不建索引。
pub fn readback_new_session(
    tool: &str,
    store_root: &Path,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<NewSessionEvidence>, String> {
    if tool != "opencode" {
        return Ok(None);
    }
    let db = store_root.join("opencode.db");
    if !db.exists() {
        return Err("OPENCODE_DB_MISSING: opencode.db 不存在".to_string());
    }
    let (copy_dir, copy_db) = copy_opencode_bundle(&db)
        .ok_or_else(|| "OPENCODE_DB_COPY_FAIL: 无法创建只读副本".to_string())?;
    let result = readback_opencode_copy(&copy_db, session_id, sent_at_ms);
    cleanup_opencode_copy(&copy_dir);
    result
}

/// 回读证据载荷（见 [`readback_new_session`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionEvidence {
    /// 会话创建时刻（epoch ms；schema 无此列 / 查询失败 = None，保持未知）
    pub session_created_ms: Option<i64>,
    /// `time_created >= sent_at_ms` 的最早一条 user 消息正文；无 = None
    pub first_user_text_after: Option<String>,
}

fn readback_opencode_copy(
    copy_db: &Path,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<NewSessionEvidence>, String> {
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(copy_db)
        .ok_or_else(|| "OPENCODE_DB_UNREADABLE: 副本库不可读".to_string())?;
    if crate::monitor::opencode_parser::schema_is_v2(&conn) {
        readback_v2(&conn, session_id, sent_at_ms)
    } else {
        readback_v1(&conn, session_id, sent_at_ms)
    }
}

/// 列存在性探针（`PRAGMA table_info`；表不存在/查询失败 → false）。
fn table_has_column(conn: &rusqlite::Connection, table: &str, column: &str) -> bool {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    let mut names = rows.flatten();
    names.any(|name| name.eq_ignore_ascii_case(column))
}

/// 2.x：会话创建时刻只认 `session_v2.time_created` 真列（真实 schema 存在此列）。
/// **列缺失 → None（未知）**：绝不用「最早消息时刻」代替——一个从未发过消息的旧
/// 会话没有消息行，MIN 为空或被旧消息抬高都不能证明它是本次新建。消息正文筛选
/// 同样用 `session_message.time_created` 真值作 `>= sent_at_ms` 下界。
fn readback_v2(
    conn: &rusqlite::Connection,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<NewSessionEvidence>, String> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session_v2 WHERE id = ?1)",
            [session_id],
            |row| row.get(0),
        )
        .map_err(|_| "OPENCODE_SESSION_TABLE_FAIL: session_v2 不可查".to_string())?;
    if !exists {
        return Ok(None); // 会话行不存在
    }
    let session_created_ms = if table_has_column(conn, "session_v2", "time_created") {
        conn.query_row(
            "SELECT time_created FROM session_v2 WHERE id = ?1",
            [session_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
    } else {
        None // 无创建列：证据缺失保持未知（不回落 time_updated / 最早消息）
    };
    let first_user_text_after = first_user_v2(conn, session_id, sent_at_ms)?;
    Ok(Some(NewSessionEvidence {
        session_created_ms,
        first_user_text_after,
    }))
}

fn first_user_v2(
    conn: &rusqlite::Connection,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT data FROM session_message \
             WHERE session_id = ?1 AND type = 'user' AND time_created >= ?2 \
             ORDER BY seq ASC LIMIT 1",
        )
        .map_err(|_| "OPENCODE_MESSAGE_TABLE_FAIL: session_message 不可查".to_string())?;
    let mut rows = stmt
        .query(rusqlite::params![session_id, sent_at_ms])
        .map_err(|_| "OPENCODE_QUERY_FAIL: session_message 查询失败".to_string())?;
    let first = rows
        .next()
        .map_err(|_| "OPENCODE_QUERY_FAIL: 读取首条用户消息失败".to_string())?;
    // 首条记录不可读时保持未知，不能拿后续用户消息替代首句。
    Ok(first
        .and_then(|row| row.get::<_, String>(0).ok())
        .and_then(|data| user_text_from_v2_data(&data)))
}

/// 2.x user 消息正文：`data.text`（与 `remote::content` v2 读取同口径）。
fn user_text_from_v2_data(data: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(data).ok()?;
    let text = value.get("text")?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// 1.x：`session` 表通常无 `time_created` 列（实测 schema 只有 time_updated）——
/// 查询失败即「未知」(None)，**不回落 time_updated 冒充创建时刻**。消息正文按
/// `message`(role=user) + `part`(type=text) 拼装，与 `remote::content` v1 同口径；
/// `message.time_created >= sent_at_ms` 作派发边界下界。
fn readback_v1(
    conn: &rusqlite::Connection,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<NewSessionEvidence>, String> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session WHERE id = ?1)",
            [session_id],
            |row| row.get(0),
        )
        .map_err(|_| "OPENCODE_QUERY_FAIL: session 查询失败".to_string())?;
    if !exists {
        return Ok(None);
    }
    // 列存在性探针：无 time_created → None（未知），有则取值。
    let session_created_ms = conn
        .query_row(
            "SELECT time_created FROM session WHERE id = ?1",
            [session_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten();
    let first_user_text_after = first_user_v1(conn, session_id, sent_at_ms)?;
    Ok(Some(NewSessionEvidence {
        session_created_ms,
        first_user_text_after,
    }))
}

fn first_user_v1(
    conn: &rusqlite::Connection,
    session_id: &str,
    sent_at_ms: i64,
) -> Result<Option<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT m.id, m.data, p.data FROM message m LEFT JOIN part p ON p.message_id = m.id \
             WHERE m.session_id = ?1 AND m.time_created >= ?2 \
             ORDER BY m.time_created ASC, m.id ASC, p.time_created ASC, p.id ASC",
        )
        .map_err(|_| "OPENCODE_MESSAGE_TABLE_FAIL: message/part 不可查".to_string())?;
    let mut rows = stmt
        .query(rusqlite::params![session_id, sent_at_ms])
        .map_err(|_| "OPENCODE_QUERY_FAIL: message/part 查询失败".to_string())?;
    let mut first_id: Option<String> = None;
    let mut text = String::new();
    while let Some(row) = rows
        .next()
        .map_err(|_| "OPENCODE_QUERY_FAIL: 读取旧会话消息失败".to_string())?
    {
        let Ok(id) = row.get::<_, String>(0) else {
            return Ok(None);
        };
        if let Some(first) = &first_id {
            if first != &id {
                break;
            }
        } else {
            let Some(message) = row
                .get::<_, String>(1)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            else {
                return Ok(None);
            };
            match message.get("role").and_then(serde_json::Value::as_str) {
                Some("user") => first_id = Some(id),
                Some(_) => continue,
                None => return Ok(None),
            }
        }
        // LEFT JOIN 保留没有 part 的首条消息，不能改用后续记录。
        let Some(part) = row
            .get::<_, Option<String>>(2)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        else {
            return Ok(None);
        };
        match part.get("type").and_then(serde_json::Value::as_str) {
            Some("text") => {
                let Some(fragment) = part.get("text").and_then(serde_json::Value::as_str) else {
                    return Ok(None);
                };
                text.push_str(fragment);
            }
            Some(_) => {}
            None => return Ok(None),
        }
    }
    let trimmed = text.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// 副本查询：会话表 directory 归一匹配 + time_updated > since（毫秒 int）。
///
/// **双 schema 分派（D1 同口径）**：2.x 会话表改名 `session_v2`（`session` 冻结，
/// 新会话只写 `session_v2`——若仍查 `session`，2.x 下 create 物化永远 0 命中）；
/// 表不存在则回落 1.x 旧表名。探测判据与 `monitor::opencode_parser::Schema::detect` 一致。
fn query_opencode_copy(copy_db: &Path, since: SystemTime, dir: &str) -> Vec<String> {
    let Some(conn) = crate::monitor::sqlite::open_readonly_with_timeout(copy_db) else {
        return Vec::new();
    };
    let since_ms = since
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let table = if conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_v2'",
            [],
            |_| Ok(()),
        )
        .is_ok()
    {
        "session_v2"
    } else {
        "session"
    };
    let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT id, directory, time_updated FROM {table} ORDER BY time_updated DESC"
    )) else {
        return Vec::new();
    };
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    });
    let mut out: Vec<(i64, String)> = rows
        .ok()
        .map(|it| {
            it.flatten()
                .filter(|(_, directory, updated)| {
                    *updated > since_ms && cwd_equivalent(directory, dir)
                })
                .map(|(id, _, updated)| (updated, id))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|(_, id)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_copy_names_are_unique_within_one_clock_tick() {
        let now = SystemTime::UNIX_EPOCH;
        assert_ne!(oc_copy_dir_name_at(now), oc_copy_dir_name_at(now));
    }

    /// since 采样与文件落盘之间留出文件系统时间戳分辨率余量（FAT/NTFS 100ns–2s；
    /// 本机 tempdir 分辨率足够，5ms 实测量级安全）
    fn settle() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    // ---- claude ----

    #[test]
    fn claude_finds_new_jsonl_by_slug_and_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".claude");
        let proj =
            root.join("projects")
                .join(crate::monitor::path_codec::convert_path_to_dir_name(
                    &normalize_cwd_for_match(r"E:\work\proj"),
                ));
        std::fs::create_dir_all(&proj).unwrap();
        let old = proj.join("old-session.jsonl");
        std::fs::write(&old, "x\n").unwrap();
        settle();
        let since = SystemTime::now();
        settle();
        let new = proj.join("abc123def456.jsonl");
        std::fs::write(&new, "x\n").unwrap();
        // 子 agent 文件（agent-*.jsonl，jsonl::is_subagent_file 同款命名）与别的项目
        // 目录不入选
        std::fs::write(proj.join("agent-abc123def456.jsonl"), "x\n").unwrap();
        let other =
            root.join("projects")
                .join(crate::monitor::path_codec::convert_path_to_dir_name(
                    &normalize_cwd_for_match(r"E:\other"),
                ));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("zzz.jsonl"), "x\n").unwrap();

        let out = discover_claude(&root, since, r"E:\work\proj");
        assert_eq!(
            out,
            vec!["abc123def456".to_string()],
            "只收新落盘的主会话文件"
        );
        // 全量（since=UNIX 纪元）= 新旧都收，最新在前
        let all = discover_claude(&root, SystemTime::UNIX_EPOCH, r"E:\work\proj");
        assert_eq!(
            all,
            vec!["abc123def456".to_string(), "old-session".to_string()]
        );
    }

    #[test]
    fn claude_slug_match_is_case_insensitive() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".claude");
        // 盘上目录小写盘符形态（claude_parser 实测两种形态并存）
        let proj =
            root.join("projects")
                .join(crate::monitor::path_codec::convert_path_to_dir_name(
                    &normalize_cwd_for_match(r"e:\work\proj"),
                ));
        std::fs::create_dir_all(&proj).unwrap();
        settle();
        let since = SystemTime::now();
        settle();
        std::fs::write(proj.join("sid-1.jsonl"), "x\n").unwrap();
        let out = discover_claude(&root, since, r"E:\WORK\PROJ");
        assert_eq!(out, vec!["sid-1".to_string()]);
    }

    // ---- codex ----

    /// rollout 夹具：今日目录 + 首行 session_meta
    fn codex_rollout(root: &Path, name: &str, id: &str, cwd: &str) -> PathBuf {
        let day = root
            .join("sessions")
            .join(chrono::Local::now().format("%Y/%m/%d").to_string());
        std::fs::create_dir_all(&day).unwrap();
        let p = day.join(name);
        let meta = serde_json::json!({
            "timestamp": "2026-10-02T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": id, "cwd": cwd }
        });
        std::fs::write(&p, format!("{meta}\n")).unwrap();
        p
    }

    #[test]
    fn codex_requires_mtime_and_cwd_match() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".codex");
        let old = codex_rollout(
            &root,
            "rollout-2026-10-01-old.jsonl",
            "sid-old",
            r"E:\work\p",
        );
        settle();
        let since = SystemTime::now();
        settle();
        let hit = codex_rollout(&root, "rollout-2026-10-02-a.jsonl", "sid-new", r"E:\work\p");
        let _ = hit;
        // cwd 不匹配的新 rollout 不入选（第二道判据）
        let _miss = codex_rollout(
            &root,
            "rollout-2026-10-02-b.jsonl",
            "sid-other-dir",
            r"E:\elsewhere",
        );

        let out = discover_codex(&root, since, r"E:\work\p");
        assert_eq!(out, vec!["sid-new".to_string()], "mtime+cwd 双过才收");
        // since 早于全部：old 也收（cwd 匹配），最新在前
        let all = discover_codex(&root, SystemTime::UNIX_EPOCH, r"E:\work\p");
        assert_eq!(all.first().map(String::as_str), Some("sid-new"));
        assert!(
            all.contains(&"sid-old".to_string()),
            "旧 rollout cwd 匹配也收: {all:?}"
        );
        let _ = old;
    }

    // ---- kimi ----

    /// kimi 夹具：session_index.jsonl 一行 + sessions/<dir>/agents/main/wire.jsonl
    fn kimi_fixture(root: &Path, sid: &str, work_dir: &str) {
        let data = crate::monitor::kimi_parser::KimiDataRoot {
            home: root.to_path_buf(),
            sessions: root.join("sessions"),
        };
        let session_dir = data.sessions.join("wd_test").join(sid);
        std::fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        std::fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            "{}\n",
        )
        .unwrap();
        let entry = serde_json::json!({
            "sessionId": sid,
            "sessionDir": format!("wd_test/{sid}"),
            "workDir": work_dir
        });
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.home.join("session_index.jsonl"))
            .unwrap();
        writeln!(f, "{entry}").unwrap();
    }

    #[test]
    fn kimi_finds_by_index_workdir_and_wire_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".kimi-code");
        kimi_fixture(&root, "ks-old", r"E:\work\p");
        settle();
        let since = SystemTime::now();
        settle();
        kimi_fixture(&root, "ks-new", r"E:\work\p");
        kimi_fixture(&root, "ks-other", r"E:\elsewhere");

        let out = discover_kimi(&root, since, r"E:\work\p");
        assert_eq!(out, vec!["ks-new".to_string()]);
        let all = discover_kimi(&root, SystemTime::UNIX_EPOCH, r"E:\work\p");
        assert_eq!(all, vec!["ks-new".to_string(), "ks-old".to_string()]);
    }

    // ---- opencode ----

    /// opencode 夹具：主库（含 WAL 模拟不必——直接建主库+一行；拷贝逻辑吃同一套）。
    /// `v2=false` 建 1.x 旧 `session` 表；`v2=true` 建 2.x `session_v2` 表（D1 定案口径）
    fn opencode_fixture(root: &Path, sid: &str, directory: &str, updated_ms: i64) {
        opencode_fixture_schema(root, sid, directory, updated_ms, false);
    }

    fn opencode_fixture_schema(root: &Path, sid: &str, directory: &str, updated_ms: i64, v2: bool) {
        std::fs::create_dir_all(root).unwrap();
        let db = root.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        let table = if v2 { "session_v2" } else { "session" };
        conn.execute(
            &format!("CREATE TABLE IF NOT EXISTS {table} (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_updated INTEGER)"),
            [],
        )
        .unwrap();
        conn.execute(
            &format!("INSERT INTO {table} (id, project_id, directory, title, time_updated) VALUES (?1,'p1',?2,'t',?3)"),
            rusqlite::params![sid, directory, updated_ms],
        )
        .unwrap();
    }

    #[test]
    fn opencode_copy_probe_finds_by_directory_and_time() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let base = chrono::Utc::now().timestamp_millis();
        opencode_fixture(&root, "oc-old", r"E:\work\p", base - 60_000);
        opencode_fixture(&root, "oc-new", r"E:\work\p", base);
        opencode_fixture(&root, "oc-dir-miss", r"E:\elsewhere", base);
        let since = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_millis((base - 30_000) as u64);

        let out = discover_opencode(&root, since, r"E:\work\p");
        assert_eq!(out, vec!["oc-new".to_string()], "时间窗 + directory 双过");
        // 全量：同目录两行都收，最新在前
        let all = discover_opencode(&root, SystemTime::UNIX_EPOCH, r"E:\work\p");
        assert_eq!(all, vec!["oc-new".to_string(), "oc-old".to_string()]);
        // 归一匹配：Windows 走大小写+分隔符变体；Linux 大小写敏感（normalize 的
        // 平台真源语义），用分隔符/尾斜杠变体——两平台都验「归一后同目录」
        let norm_query = if cfg!(windows) {
            r"e:\WORK\P/"
        } else {
            r"E:/work/p/"
        };
        let norm = discover_opencode(&root, SystemTime::UNIX_EPOCH, norm_query);
        assert_eq!(norm.len(), 2);
    }

    /// 2.x 库（`session_v2`）：仍能按 directory 命中——若查冻结的 `session` 表则 0 命中，
    /// create 物化在 2.x 下会永远超时（D2 修复点）
    #[test]
    fn opencode2_copy_probe_dispatches_to_session_v2() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let base = chrono::Utc::now().timestamp_millis();
        opencode_fixture_schema(&root, "oc2-new", r"E:\work\p", base, true);
        opencode_fixture_schema(&root, "oc2-miss", r"E:\elsewhere", base, true);
        let since = std::time::SystemTime::UNIX_EPOCH;

        let out = discover_opencode(&root, since, r"E:\work\p");
        assert_eq!(
            out,
            vec!["oc2-new".to_string()],
            "2.x 库须走 session_v2（旧表名已冻结 → 0 命中）"
        );
        // 归一匹配同样成立（平台变体选择同上：Linux 大小写敏感）
        let norm_query = if cfg!(windows) {
            r"e:\WORK\P/"
        } else {
            r"E:/work/p/"
        };
        let norm = discover_opencode(&root, since, norm_query);
        assert_eq!(norm.len(), 1);
    }

    /// 混合库（v1 冻结表 + v2 表并存）：走 v2（D1 分派定案，prefer session_v2）
    #[test]
    fn opencode_mixed_db_prefers_v2() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let base = chrono::Utc::now().timestamp_millis();
        // 先建 v1 冻结表并插一条（不该被采）
        opencode_fixture_schema(&root, "legacy", r"E:\work\p", base, false);
        // 再建 v2 表并插新会话
        opencode_fixture_schema(&root, "oc2", r"E:\work\p", base, true);
        let out = discover_opencode(&root, std::time::SystemTime::UNIX_EPOCH, r"E:\work\p");
        assert!(
            out.contains(&"oc2".to_string()),
            "v2 表在场时须走 v2（含新会话）"
        );
    }

    /// 1.x 库（仅旧表）：仍走旧表名，零回归
    #[test]
    fn opencode1_copy_probe_uses_legacy_table() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let base = chrono::Utc::now().timestamp_millis();
        opencode_fixture(&root, "oc1", r"E:\work\p", base);
        let out = discover_opencode(&root, std::time::SystemTime::UNIX_EPOCH, r"E:\work\p");
        assert_eq!(out, vec!["oc1".to_string()], "纯 1.x 库走旧表名");
    }

    // ---- root 推导与白名单 ----

    #[test]
    fn create_store_root_maps_whitelist() {
        let home = Path::new("/home/u");
        assert_eq!(
            create_store_root("claude", home).as_deref(),
            Some(Path::new("/home/u/.claude"))
        );
        assert_eq!(
            create_store_root("codex", home).as_deref(),
            Some(Path::new("/home/u/.codex"))
        );
        assert_eq!(
            create_store_root("opencode", home).as_deref(),
            Some(Path::new("/home/u/.local/share/opencode"))
        );
        // kimi：resolve_data_root 规则同源——sessions 目录**存在**才选定（无 env 注入
        // 时优先 ~/.kimi-code/sessions）；kimi 分支用 tempdir home 驱动（固定假家目录
        // 无 sessions 目录 → 按规则整体不可用返回 None，正是要锁的语义）。
        // env 守卫（C6 评审 M2）：KIMI_CODE_HOME 在场时 create_store_root 走 env
        // 解析——home 参数不参与，两条 home 驱动断言都不成立，并行假红面消除
        let tmp = tempfile::tempdir().unwrap();
        if std::env::var_os("KIMI_CODE_HOME").is_none() {
            assert_eq!(
                create_store_root("kimi", tmp.path()),
                None,
                "无 sessions 目录 → kimi 数据根不可用（resolve_data_root 同规）"
            );
            std::fs::create_dir_all(tmp.path().join(".kimi-code").join("sessions")).unwrap();
            assert_eq!(
                create_store_root("kimi", tmp.path()).as_deref(),
                Some(tmp.path().join(".kimi-code").as_path())
            );
        }
        // 白名单外 → None
        assert_eq!(create_store_root("workbuddy", home), None);
    }

    /// **C05 基线完整性**：store root 存在但不是目录（普通文件充当）时，
    /// `read_dir` 必然失败 → 必须回 Err（调用方 fail-closed），不得伪装成空基线。
    #[test]
    fn snapshot_baseline_root_unreadable_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".claude");
        std::fs::write(&root, b"not a directory").unwrap();
        let err = snapshot_existing_session_ids("claude", &root, "/tmp/proj")
            .expect_err("普通文件充当 store root 必须回 Err");
        assert!(
            err.contains("baseline_root_unreadable"),
            "错误必须带可判读前缀：{err}"
        );
    }

    /// 数据根不存在 = 工具尚未产生任何会话：这是正常空基线，不是读取失败。
    #[test]
    fn snapshot_absent_store_root_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("missing-root");
        let ids = snapshot_existing_session_ids("claude", &root, "/tmp/proj")
            .expect("不存在的数据根是正常空基线");
        assert!(ids.is_empty(), "空基线：{ids:?}");
    }

    /// **C-7 Blocker 回归（可读根 + 不可读子目录）**：claude 根可读，但工具专用的
    /// `projects` 子路径不是可枚举目录（普通文件 = 确定性 ENOTDIR；权限 000 在
    /// root 运行环境不可复现，用同语义的「无法 read_dir」形态）。旧实现只检查根
    /// 目录，子目录读取失败会静默返回空集；严格基线必须回 Err → 调用方 fail-closed。
    #[test]
    fn snapshot_baseline_unreadable_subdir_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".claude");
        std::fs::create_dir_all(&root).unwrap();
        // `projects` 应为目录，这里放普通文件：read_dir 必然失败（子目录不可读等价形态）。
        std::fs::write(root.join("projects"), b"not a directory").unwrap();
        let err = snapshot_existing_session_ids("claude", &root, r"E:\work\p")
            .expect_err("可读根下的不可读子目录不得被吞成空基线");
        assert!(
            err.contains("baseline_projects_unreadable"),
            "错误必须带可判读前缀：{err}"
        );
    }

    /// **C-7 Blocker 回归（坏库）**：opencode 数据根可读、`opencode.db` 在场但不是
    /// 可判读的 SQLite 库 → 严格基线必须回 Err（旧实现拷贝后查询失败 → 空集）。
    #[test]
    fn snapshot_baseline_corrupt_opencode_db_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("opencode.db"), b"this is not a sqlite database").unwrap();
        let err = snapshot_existing_session_ids("opencode", &root, r"E:\work\p")
            .expect_err("损坏的 OpenCode 库必须 fail-closed，不得冒充空基线");
        assert!(err.contains("baseline_db_"), "错误必须带可判读前缀：{err}");
    }

    /// **C-7 Blocker 回归（坏行）**：opencode 库 schema 可判读、但某行关键列为
    /// NULL（读不出来）→ 严格基线必须回 Err（旧实现 `flatten()` 丢弃坏行 → 子集）。
    #[test]
    fn snapshot_baseline_opencode_bad_row_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_updated INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, directory, title, time_updated) VALUES ('oc-bad', 'p', NULL, 't', 1)",
            [],
        )
        .unwrap();
        drop(conn);
        let err = snapshot_existing_session_ids("opencode", &root, r"E:\work\p")
            .expect_err("坏行必须让基线不可证明（不得丢行后当完整子集）");
        assert!(
            err.contains("baseline_db_row_unreadable"),
            "错误必须指出坏行：{err}"
        );
    }

    /// **C-7 Blocker 回归（坏索引）**：kimi sessions 根在场、索引某行不是合法 JSON
    /// → 严格基线必须回 Err（旧实现 `filter_map(...ok())` 静默丢行 → 子集）。
    #[test]
    fn snapshot_baseline_kimi_corrupt_index_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".kimi-code");
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        std::fs::write(root.join("session_index.jsonl"), "{not valid json}\n").unwrap();
        let err = snapshot_existing_session_ids("kimi", &root, r"E:\work\p")
            .expect_err("坏索引行必须 fail-closed");
        assert!(
            err.contains("baseline_index_corrupt"),
            "错误必须指出坏索引行：{err}"
        );
    }

    /// **C-7 Blocker 回归（坏 rollout 首行）**：codex 今日目录里 rollout 首行不可
    /// 解析 → 无法判断它是否属于目标目录 → 严格基线必须回 Err（不得跳过）。
    #[test]
    fn snapshot_baseline_codex_corrupt_rollout_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".codex");
        let day = codex_day_dir(&root.join("sessions"));
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join("rollout-2026-12-04-broken.jsonl"), "{broken}\n").unwrap();
        let err = snapshot_existing_session_ids("codex", &root, r"E:\work\p")
            .expect_err("坏 rollout 首行必须 fail-closed");
        assert!(
            err.contains("baseline_codex_rollout_corrupt"),
            "错误必须指出坏 rollout：{err}"
        );
    }

    /// **C-7 Blocker 回归（白名单外工具）**：没有可判读的数据根 = 不可证明基线
    /// 为空 → Err（旧实现经 `discover_new_session` 静默 `Ok(empty)`）。
    #[test]
    fn snapshot_baseline_unknown_tool_is_err() {
        let tmp = tempfile::tempdir().unwrap();
        let err = snapshot_existing_session_ids("workbuddy", tmp.path(), "/tmp")
            .expect_err("白名单外工具不得冒充空基线");
        assert!(err.contains("baseline_tool_unsupported"), "{err}");
        let err = snapshot_existing_session_ids_for_home("workbuddy", tmp.path(), "/tmp")
            .expect_err("生产入口对白名单外工具同样 fail-closed");
        assert!(err.contains("baseline_tool_unsupported"), "{err}");
    }

    /// 正常库（唯一可证明的「空/全集」）：严格基线必须收全既有会话 id，
    /// 不因 mtime（基线不看 since）或行序丢项。
    #[test]
    fn snapshot_baseline_collects_all_existing_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let base = chrono::Utc::now().timestamp_millis();
        opencode_fixture(&root, "oc-old", r"E:\work\p", base - 60_000);
        opencode_fixture(&root, "oc-new", r"E:\work\p", base);
        opencode_fixture(&root, "oc-other", r"E:\elsewhere", base);
        let ids = snapshot_existing_session_ids("opencode", &root, r"E:\work\p")
            .expect("可判读的库是完整基线");
        assert!(ids.contains("oc-old") && ids.contains("oc-new"), "{ids:?}");
        assert!(!ids.contains("oc-other"), "别的目录不属基线：{ids:?}");
    }

    #[test]
    fn unknown_tool_yields_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            discover_new_session("workbuddy", tmp.path(), SystemTime::now(), "/tmp").is_empty()
        );
    }
}
