//! 普通形态 Codex 原生发消息「写能力」本机证据与契约形状的行为级 RED/GREEN。
//!
//! 覆盖（2026-12-13 代码审查确认缺陷的红灯证明）：
//! * 证据文件多指纹共存 / 撤销作用域 / 仅旧指纹缺失的解析语义；
//! * 队列存储契约只读打开的重解析点拒绝与 `-shm` 伴随文件不新增；
//! * `parse_queue_usage` 的参数排序、可选段与选项说明要求；
//! * 生产观测契约与黄金向量契约的字段形状必须逐项一致。
//!
//! 纪律：全部纯函数或 `tempfile` 隔离临时目录；不读真实 `%LOCALAPPDATA%`、
//! 不启动真实 Codex/reader 进程。
//!
//! **假设 API（RED 阶段适配层）**：生产签名目标为
//! `evidence::parse_evidence_for(json: &str, current_fingerprint: &str) -> EvidenceLoad`
//! （协调者已确认倾向此形态）；本文件下方的同名适配函数在主代理实现该签名后
//! 应改为直接转发 `evidence::parse_evidence_for(...)` 并删除适配层。

#![cfg(all(windows, debug_assertions))]

use crate::remote::ordinary_dev_native_send::capability as cap;
use crate::remote::ordinary_dev_native_send::evidence::{self, EvidenceLoad};
use crate::remote::ordinary_dev_native_send::probe;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// 旧契约指纹（契约演进前的 F）。
const OLD_FINGERPRINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// 当前契约指纹（契约演进后的 F，本组用例的「当前 F」）。
const CURRENT_FINGERPRINT: &str =
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// 直接转发到运行端的 `(operation, current F)` 检索入口。
fn parse_evidence_for(json: &str, current_fingerprint: &str) -> EvidenceLoad {
    evidence::parse_evidence_for(json, current_fingerprint)
}

/// 一条结构完整的可用记录（`revoked` 由调用方指定，其余事实全成立）。
fn usable_record_json(fingerprint: &str, revoked: bool) -> serde_json::Value {
    serde_json::json!({
        "operation": "enqueue_loaded_idle_text",
        "scope": evidence::REQUIRED_SCOPE,
        "ruleVersion": cap::CONTRACT_RULE_VERSION,
        "observedAt": "2026-12-13T00:00:00Z",
        "fingerprint": fingerprint,
        "argvHash": "c".repeat(64),
        "storageHash": "d".repeat(64),
        "formalHash": "e".repeat(64),
        "revoked": revoked,
        "attemptCount": 1,
        "receiptMatched": true,
        "sameGeneration": true,
        "exactUserCount": 1,
        "sameTurnReply": true,
        "taskComplete": true,
        "inflightAfter": 0,
        "verdict": "verified",
    })
}

/// 证据文件 JSON 文本（`schemaVersion` 与生产常量一致）。
fn evidence_file_json(records: Vec<serde_json::Value>) -> String {
    serde_json::json!({
        "schemaVersion": evidence::EVIDENCE_SCHEMA_VERSION,
        "records": records,
    })
    .to_string()
}

/// 在 `codex_home` 下建与黄金向量同形的 `queue_1.sqlite`（带主键、两条成功迁移）。
fn build_queue_db(codex_home: &Path, wal: bool) -> PathBuf {
    std::fs::create_dir_all(codex_home).expect("临时 codex_home 必须能创建");
    let db_path = codex_home.join("queue_1.sqlite");
    let conn = rusqlite::Connection::open(&db_path).expect("临时 queue_1.sqlite 必须能打开");
    if wal {
        conn.execute_batch("PRAGMA journal_mode=WAL;")
            .expect("临时库必须能切到 WAL 模式");
    }
    conn.execute_batch(
        "CREATE TABLE _sqlx_migrations (\
            version INTEGER NOT NULL PRIMARY KEY, \
            description TEXT NOT NULL, \
            success INTEGER NOT NULL, \
            checksum BLOB\
        );\
        CREATE TABLE queued_items (\
            id TEXT NOT NULL PRIMARY KEY, \
            thread_id TEXT NOT NULL, \
            payload_json TEXT NOT NULL, \
            queue_order INTEGER NOT NULL, \
            created_at_ms INTEGER NOT NULL, \
            updated_at_ms INTEGER NOT NULL\
        );\
        CREATE TABLE queued_thread_revisions (\
            revision INTEGER NOT NULL PRIMARY KEY, \
            thread_id TEXT NOT NULL\
        );\
        INSERT INTO _sqlx_migrations (version, description, success, checksum) VALUES \
            (1, 'create queued items', 1, NULL), \
            (2, 'create queued thread revisions', 1, NULL);",
    )
    .expect("临时 queue_1.sqlite 建表与迁移必须成功");
    drop(conn);
    db_path
}

/// 目录内文件名集合（读前后对比伴随文件用）。
fn dir_file_names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .expect("临时目录必须可列")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// 多 F 共存不判损坏：新旧两条可用记录在场时，当前 F 必须取到 `Usable`。
#[test]
fn ordinary_dev_native_send_evidence_parse_accepts_old_and_new_fingerprint_coexisting() {
    let json = evidence_file_json(vec![
        usable_record_json(OLD_FINGERPRINT, false),
        usable_record_json(CURRENT_FINGERPRINT, false),
    ]);

    let load = parse_evidence_for(&json, CURRENT_FINGERPRINT);

    match &load {
        EvidenceLoad::Usable(semantic) => assert_eq!(
            semantic.fingerprint, CURRENT_FINGERPRINT,
            "多 F 共存时必须按当前 F 返回其可用记录（指纹须等于当前 F），实际指纹: {}",
            semantic.fingerprint
        ),
        other => panic!(
            "多 F 共存（旧 F + 当前 F 各一条可用记录）不得判损坏/撤销，必须按当前 F 返回 Usable，实际: {other:?}"
        ),
    }
}

/// 撤销只作用于同 `(operation, F)`：旧 F 被撤销不得连带撤销当前 F 的可用记录。
#[test]
fn ordinary_dev_native_send_evidence_parse_revocation_only_affects_same_operation_and_fingerprint()
{
    let json = evidence_file_json(vec![
        usable_record_json(OLD_FINGERPRINT, false),
        usable_record_json(OLD_FINGERPRINT, true),
        usable_record_json(CURRENT_FINGERPRINT, false),
    ]);

    // 当前 F：必须仍能取到可用记录（旧 F 的撤销不得整份生效）。
    // 旧 F：期望独立的「已撤销」不可用状态——假设 API 引入 `EvidenceLoad::Revoked`
    // 变体后，此处改为 `matches!(old_load, EvidenceLoad::Revoked)`（见最终报告）；
    // RED 阶段以现行不可用细码 `evidence_revoked` 钉住，靠前的当前 F 断言先行变红。
    let current_load = parse_evidence_for(&json, CURRENT_FINGERPRINT);
    match &current_load {
        EvidenceLoad::Usable(semantic) => assert_eq!(
            semantic.fingerprint, CURRENT_FINGERPRINT,
            "旧 F 记录被撤销时当前 F 仍须返回 Usable（撤销只作用于同 (operation, F)），实际指纹: {}",
            semantic.fingerprint
        ),
        other => panic!(
            "旧 F 的撤销不得连带当前 F：对当前 F 检索必须返回 Usable，实际: {other:?}"
        ),
    }
    let old_load = parse_evidence_for(&json, OLD_FINGERPRINT);
    assert!(
        matches!(old_load, EvidenceLoad::Unusable("evidence_revoked")),
        "对已被撤销的旧 F 检索必须返回表示「已撤销」的不可用状态，实际: {old_load:?}"
    );
}

/// 只有旧 F 时为缺失而非损坏：文件里没有当前 F 的任何记录，对当前 F 检索须 `Absent`。
#[test]
fn ordinary_dev_native_send_evidence_parse_only_old_fingerprint_is_absent_not_corrupted() {
    let json = evidence_file_json(vec![usable_record_json(OLD_FINGERPRINT, false)]);

    let load = parse_evidence_for(&json, CURRENT_FINGERPRINT);

    assert!(
        matches!(load, EvidenceLoad::Absent),
        "只有旧 F 记录（无当前 F）时对当前 F 检索必须返回 Absent（走待取证），不得当作当前 F 可用或损坏，实际: {load:?}"
    );
}

/// 存储契约拒绝重解析点家目录：经符号链接/联接指向真实目录的 `codex_home` 必须读不到契约。
#[test]
fn ordinary_dev_native_send_evidence_storage_contract_rejects_reparse_point_home() {
    let tmp = tempfile::TempDir::new().expect("临时目录必须能创建");
    let real_home = tmp.path().join("real_home");
    let db_path = build_queue_db(&real_home, false);

    // 首选：把 `codex_home` 本身换成指向真实目录的符号链接（Windows 目录符号链接）。
    let linked_home = tmp.path().join("linked_home");
    if std::os::windows::fs::symlink_dir(&real_home, &linked_home).is_ok() {
        assert!(
            probe::read_queue_storage_contract(&linked_home).is_none(),
            "codex_home 为重解析点（符号链接）时必须拒绝读取存储契约，实际: Some（重解析未检查）"
        );
        return;
    }
    // 次选：把 `queue_1.sqlite` 本身做成符号链接。
    let filelink_home = tmp.path().join("filelink_home");
    std::fs::create_dir_all(&filelink_home).expect("文件链接家目录必须能创建");
    let linked_db = filelink_home.join("queue_1.sqlite");
    if std::os::windows::fs::symlink_file(&db_path, &linked_db).is_ok() {
        assert!(
            probe::read_queue_storage_contract(&filelink_home).is_none(),
            "queue_1.sqlite 为重解析点（符号链接）时必须拒绝读取存储契约，实际: Some（重解析未检查）"
        );
        return;
    }
    // 兜底（无法构造链接的权限环境）：源码守卫——重解析检查调用必须早于只读打开。
    let source = std::fs::read_to_string(format!(
        "{}/src/remote/ordinary_dev_native_send/probe.rs",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("必须能读到 probe.rs 源码");
    let start = source
        .find("fn read_queue_storage_contract")
        .expect("probe.rs 必须存在 read_queue_storage_contract");
    let rest = &source[start..];
    let body_end = rest.find("\nfn read_table_contract").unwrap_or(rest.len());
    let body = &rest[..body_end];
    // 只读打开既可以是直接 `open_with_flags`，也可以是走受控只读原语
    // （`open_readonly_guarded_existing`：内部同样只读、且带伴随基线证明）。
    let open_pos = body
        .find("open_with_flags")
        .or_else(|| body.find("open_readonly_guarded_existing"))
        .expect("read_queue_storage_contract 体内必须出现只读打开调用");
    let reparse_pos = body
        .find("path_chain_has_no_reparse")
        .or_else(|| body.find("symlink_metadata"))
        .or_else(|| body.find("REPARSE"))
        .or_else(|| body.find("reparse"));
    assert!(
        reparse_pos.is_some_and(|pos| pos < open_pos),
        "read_queue_storage_contract 必须在打开前做重解析点检查（path_chain_has_no_reparse / symlink_metadata / FILE_ATTRIBUTE_REPARSE_POINT），且早于只读打开"
    );
}

/// 存储契约只读打开不得新增 `-shm` 伴随文件。
#[test]
fn ordinary_dev_native_send_evidence_storage_contract_does_not_create_shm_sidecar() {
    let tmp = tempfile::TempDir::new().expect("临时目录必须能创建");
    let codex_home = tmp.path().join("codex_home");
    build_queue_db(&codex_home, true);

    let before = dir_file_names(&codex_home);
    let _ = probe::read_queue_storage_contract(&codex_home);
    let after = dir_file_names(&codex_home);
    let added: Vec<&String> = after.difference(&before).collect();

    assert!(
        !added.iter().any(|name| name.as_str() == "queue_1.sqlite-shm"),
        "只读契约读取不得新增 queue_1.sqlite-shm 伴随文件，新增文件: {added:?}（读前: {before:?}，读后: {after:?}）"
    );
}

/// `required_params` 按参数名排序：与 `--help` 文本出现顺序无关。
#[test]
fn ordinary_dev_native_send_evidence_parse_queue_usage_sorts_required_params_by_name() {
    let thread_first = "Usage: codex queue --thread <THREAD> --message <TEXT>\n\nOptions:\n  --thread <THREAD>  线程 id\n  --message <TEXT>  消息文本\n";
    let message_first = "Usage: codex queue --message <TEXT> --thread <THREAD>\n\nOptions:\n  --message <TEXT>  消息文本\n  --thread <THREAD>  线程 id\n";

    let first = probe::parse_queue_usage(thread_first).expect("--thread 在前的帮助必须能解析");
    let second = probe::parse_queue_usage(message_first).expect("--message 在前的帮助必须能解析");
    fn names<'a>(contract: &'a cap::ArgvContract) -> Vec<&'a str> {
        contract
            .required_params
            .iter()
            .map(|param| param.name.as_str())
            .collect()
    }

    assert_eq!(
        names(&first),
        names(&second),
        "两段帮助（参数顺序相反）的 required_params 必须顺序一致（按名排序），实际: {:?} vs {:?}",
        names(&first),
        names(&second)
    );
    assert_eq!(
        names(&first),
        vec!["--message", "--thread"],
        "required_params 必须按参数名排序，实际: {:?}",
        names(&first)
    );
}

/// 可选段参数不得进 `required_params`，也不得被当作 `forbidden_params`。
#[test]
fn ordinary_dev_native_send_evidence_parse_queue_usage_ignores_optional_segment_when_checking_forbidden(
) {
    let help = "Usage: codex queue --thread <THREAD> --message <TEXT> [--idle-timeout <SECONDS>]\n\nOptions:\n  --thread <THREAD>  线程 id\n  --message <TEXT>  消息文本\n  --idle-timeout <SECONDS>  空闲超时（可选）\n";

    let contract = probe::parse_queue_usage(help).expect("带可选段的帮助必须能解析");

    assert!(
        !contract
            .required_params
            .iter()
            .any(|param| param.name == "--idle-timeout"),
        "可选段的 --idle-timeout 不得进入 required_params，实际: {:?}",
        contract.required_params
    );
    assert!(
        !contract
            .forbidden_params
            .iter()
            .any(|flag| flag == "--idle-timeout"),
        "可选段参数不得被当作禁止参数，实际 forbidden_params: {:?}",
        contract.forbidden_params
    );
}

/// 缺选项说明段时帮助不足以证明契约：只有 `Usage:` 行必须返回 `None`。
#[test]
fn ordinary_dev_native_send_evidence_parse_queue_usage_requires_option_descriptions() {
    let help = "Usage: codex queue --thread <THREAD> --message <TEXT>\n";

    let contract = probe::parse_queue_usage(help);

    assert!(
        contract.is_none(),
        "无选项说明段的帮助不得证明 argv 契约（必须要求 --thread/--message 的选项说明），实际: {contract:?}"
    );
}

/// clap `--help` 长格式（如 `codex-cli 0.178.0-alpha.5`）：选项与占位独占一行，
/// 说明文字在下一行缩进输出时，也必须能解析出与黄金向量一致的 argv 契约；
/// 但若下一行是另一选项或空行，仍不得误判为已声明。
#[test]
fn ordinary_dev_native_send_evidence_parse_queue_usage_accepts_clap_indented_descriptions() {
    let clap_long_help = "\
Queue a message for an existing session

Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>

Options:
      --thread <THREAD>
          Session UUID or exact session name

      --enable <FEATURE>
          Enable a feature (repeatable)

      --message <TEXT>
          Message text to queue

      --resume
          After queueing, try to resume the thread
";
    let contract = probe::parse_queue_usage(clap_long_help)
        .expect("clap 长格式换行选项说明必须能通过 parse_queue_usage");
    assert_eq!(contract, probe::canonical_argv_contract());

    let missing_desc_next_line_is_flag = "\
Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>

Options:
      --thread <THREAD>
      --message <TEXT>
          Message text to queue
";
    assert!(
        probe::parse_queue_usage(missing_desc_next_line_is_flag).is_none(),
        "下一行是另一选项而非说明文字时不得误判为已声明"
    );
}

/// 生产观测与黄金向量的契约形状逐项一致（存储主键顺序、正式记录列序/originators 等）。
#[test]
fn ordinary_dev_native_send_evidence_canonical_and_observed_contract_shapes_match() {
    let mut diffs: Vec<String> = Vec::new();

    // —— 存储契约：真实临时 SQLite 现读 vs 黄金向量 ——
    let tmp = tempfile::TempDir::new().expect("临时目录必须能创建");
    let codex_home = tmp.path().join("codex_home");
    build_queue_db(&codex_home, false);
    let observed = probe::read_queue_storage_contract(&codex_home)
        .expect("按黄金向量建的临时库必须能读出存储契约");
    let canonical = probe::canonical_storage_contract();
    if observed.migrations.len() != canonical.migrations.len() {
        diffs.push(format!(
            "storage.migrations 长度不同（观测 {} vs 黄金 {})",
            observed.migrations.len(),
            canonical.migrations.len()
        ));
    }
    for (index, (got, want)) in observed
        .migrations
        .iter()
        .zip(canonical.migrations.iter())
        .enumerate()
    {
        if got.version != want.version
            || got.description != want.description
            || got.checksum != want.checksum
        {
            diffs.push(format!(
                "storage.migrations[{index}] 不同（观测 version={} description={:?} checksum={:?}，黄金 version={} description={:?} checksum={:?}）",
                got.version, got.description, got.checksum, want.version, want.description,
                want.checksum
            ));
        }
    }
    if observed.tables.len() != canonical.tables.len() {
        diffs.push(format!(
            "storage.tables 长度不同（观测 {} vs 黄金 {}）",
            observed.tables.len(),
            canonical.tables.len()
        ));
    }
    for (got_table, want_table) in observed.tables.iter().zip(canonical.tables.iter()) {
        if got_table.name != want_table.name {
            diffs.push(format!(
                "storage.tables 表名不同（观测 {} vs 黄金 {}）",
                got_table.name, want_table.name
            ));
            continue;
        }
        if got_table.columns.len() != want_table.columns.len() {
            diffs.push(format!(
                "storage.tables[{}] 列数不同（观测 {} vs 黄金 {}）",
                got_table.name,
                got_table.columns.len(),
                want_table.columns.len()
            ));
            continue;
        }
        for (got, want) in got_table.columns.iter().zip(want_table.columns.iter()) {
            if got.name != want.name
                || got.column_type != want.column_type
                || got.not_null != want.not_null
                || got.primary_key != want.primary_key
                || got.default_value != want.default_value
                || got.primary_key_order != want.primary_key_order
            {
                diffs.push(format!(
                    "storage.tables[{}] 列 {} 形状不同（观测 type={} notNull={} pk={} default={:?} pkOrder={:?}，黄金 type={} notNull={} pk={} default={:?} pkOrder={:?}）",
                    got_table.name,
                    got.name,
                    got.column_type,
                    got.not_null,
                    got.primary_key,
                    got.default_value,
                    got.primary_key_order,
                    want.column_type,
                    want.not_null,
                    want.primary_key,
                    want.default_value,
                    want.primary_key_order
                ));
            }
        }
    }
    let observed_storage_hash = cap::storage_contract_hash(&observed);
    let canonical_storage_hash = cap::storage_contract_hash(&canonical);
    if observed_storage_hash != canonical_storage_hash {
        diffs.push(format!(
            "storage 整体摘要不同（观测 {observed_storage_hash} vs 黄金 {canonical_storage_hash}）"
        ));
    }

    // —— 正式记录契约：由合法 Expected 派生 vs 黄金向量 ——
    use crate::remote::codex_native_queue_reader::protocol::{
        Expected, FileId, LocatedObject, MaybeAbsentObject, Nullable, Roots, SessionMetaExpectation,
    };
    let expected = Expected {
        roots: Roots {
            data_root: "C:/synthetic/data".into(),
            codex_home: "C:/synthetic/codex".into(),
        },
        root_id: FileId {
            volume: 1,
            index: 1,
        },
        state: LocatedObject {
            path: "C:/synthetic/state.sqlite".into(),
            file_id: FileId {
                volume: 1,
                index: 2,
            },
        },
        history: MaybeAbsentObject {
            path: "C:/synthetic/history.sqlite".into(),
            file_id: Nullable(Some(FileId {
                volume: 1,
                index: 3,
            })),
        },
        rollout: LocatedObject {
            path: "C:/synthetic/rollout.jsonl".into(),
            file_id: FileId {
                volume: 1,
                index: 4,
            },
        },
        source: "app".into(),
        originator: crate::remote::codex_native_queue_reader::protocol::ORIGINATOR_CODEX_DESKTOP
            .into(),
        session_meta: SessionMetaExpectation {
            id: "synthetic-session".into(),
            source: Nullable(Some("app".into())),
        },
    };
    let derived = probe::formal_contract_from_expected(&expected)
        .expect("合法 Expected 必须派生出正式记录契约");
    let canonical_formal = probe::canonical_formal_contract();
    if derived.state_columns != canonical_formal.state_columns {
        diffs.push(format!(
            "formal.state_columns 不同（派生 {:?} vs 黄金 {:?}）",
            derived.state_columns, canonical_formal.state_columns
        ));
    }
    if derived.history_columns != canonical_formal.history_columns {
        diffs.push(format!(
            "formal.history_columns 不同（派生 {:?} vs 黄金 {:?}）",
            derived.history_columns, canonical_formal.history_columns
        ));
    }
    if derived.rollout_event_shapes != canonical_formal.rollout_event_shapes {
        diffs.push(format!(
            "formal.rollout_event_shapes 不同（派生 {:?} vs 黄金 {:?}）",
            derived.rollout_event_shapes, canonical_formal.rollout_event_shapes
        ));
    }
    if derived.source_allowlist != canonical_formal.source_allowlist {
        diffs.push(format!(
            "formal.source_allowlist 不同（派生 {:?} vs 黄金 {:?}）",
            derived.source_allowlist, canonical_formal.source_allowlist
        ));
    }
    if derived.originators != canonical_formal.originators {
        diffs.push(format!(
            "formal.originators 不同（派生 {:?} vs 黄金 {:?}）",
            derived.originators, canonical_formal.originators
        ));
    }
    if derived.user_record_rule != canonical_formal.user_record_rule {
        diffs.push(format!(
            "formal.user_record_rule 不同（派生 {:?} vs 黄金 {:?}）",
            derived.user_record_rule, canonical_formal.user_record_rule
        ));
    }
    if derived.completion_rule != canonical_formal.completion_rule {
        diffs.push(format!(
            "formal.completion_rule 不同（派生 {:?} vs 黄金 {:?}）",
            derived.completion_rule, canonical_formal.completion_rule
        ));
    }
    if derived.parser_rule_version != canonical_formal.parser_rule_version {
        diffs.push(format!(
            "formal.parser_rule_version 不同（派生 {} vs 黄金 {}）",
            derived.parser_rule_version, canonical_formal.parser_rule_version
        ));
    }
    let derived_formal_hash = cap::formal_contract_hash(&derived);
    let canonical_formal_hash = cap::formal_contract_hash(&canonical_formal);
    if derived_formal_hash != canonical_formal_hash {
        diffs.push(format!(
            "formal 整体摘要不同（派生 {derived_formal_hash} vs 黄金 {canonical_formal_hash}）"
        ));
    }

    assert!(
        diffs.is_empty(),
        "生产观测契约必须与黄金向量逐项同形（字段/顺序/规则串），差异 {} 项：{}",
        diffs.len(),
        diffs.join("；")
    );
}

// ============================================================
// 阶段 A · Task 3 验收锚点（计划 `2026-12-14-codex-desktop-native-control-plan.md`）
//
// 语义与上方既有用例重叠，按计划点名名称与**更严格**的能力门口径落位：
// 只读三项（QueueArgv/QueueStorage/FormalRecords）不受历史 F 证据影响，
// 写能力（EnqueueLoadedIdleText）才按当前 F 的证据状态给细码。
// ============================================================

/// 构造一份**完整合法**的观测事实（宿主/argv/存储/正式记录），供能力门断言。
fn task3_facts() -> cap::ObservedFacts {
    cap::ObservedFacts {
        host: cap::HostFacts {
            unique_host: true,
            package_full_name: Some("OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0".into()),
            package_family_name: Some(cap::OFFICIAL_PACKAGE_FAMILY.into()),
            cli_in_package: true,
            cli_identity_proven: true,
            host_alive_and_appx_verified: true,
            cli_version: Some("0.177.4".into()),
            cli_sha256: Some("c".repeat(64)),
        },
        argv: Some(probe::canonical_argv_contract()),
        storage: Some(probe::canonical_storage_contract()),
        formal: Some(probe::canonical_formal_contract()),
        runtime: cap::RuntimeFacts {
            idle: true,
            watermark_complete: true,
        },
    }
}

/// Task 3-1：多 `F` 共存 + 单条撤销的作用域；且当前观测为 F2 而只有 F1 证据时，
/// 只读三项保持 allowed，仅写能力报 `write_evidence_pending`。
#[test]
fn ordinary_dev_native_send_capability_multi_f_and_scoped_revoke() {
    let facts = task3_facts();
    let current_f = cap::snapshot_fingerprint_of(&facts).expect("完整观测必须算出 F");
    let other_f = "d".repeat(64);
    assert_ne!(current_f, other_f);

    // ① 证据文件同时含 (op, F1, revoked=true) 与 (op, F2, revoked=false)。
    let json = evidence_file_json(vec![
        usable_record_json(&other_f, true),
        usable_record_json(&current_f, false),
    ]);
    let usable = parse_evidence_for(&json, &current_f);
    assert!(
        matches!(&usable, EvidenceLoad::Usable(record) if record.fingerprint == current_f),
        "F2 有未撤销记录时必须返回 Usable(F2)，实际: {usable:?}"
    );
    let write = cap::evaluate_one(
        cap::OrdinaryCapability::EnqueueLoadedIdleText,
        &facts,
        match &usable {
            EvidenceLoad::Usable(record) => Some(record),
            _ => None,
        },
    );
    assert!(write.allowed, "F2 有效证据下写能力必须放行: {write:?}");

    // ② 查询 F1（已撤销）必须返回 Unusable("evidence_revoked")。
    let revoked = parse_evidence_for(&json, &other_f);
    assert!(
        matches!(revoked, EvidenceLoad::Unusable("evidence_revoked")),
        "F1 被单条撤销后检索 F1 必须返回 evidence_revoked，实际: {revoked:?}"
    );

    // ③ 仅含有效 F1 而当前观测为 F2 ⇒ Absent；写能力报 write_evidence_pending，
    //    但只读三项保持 allowed（历史证据不得把当前观测合法的契约判坏）。
    let only_other = evidence_file_json(vec![usable_record_json(&other_f, false)]);
    let absent = parse_evidence_for(&only_other, &current_f);
    assert!(
        matches!(absent, EvidenceLoad::Absent),
        "只有别的 F 的有效记录时对当前 F 检索必须 Absent，实际: {absent:?}"
    );
    for capability in [
        cap::OrdinaryCapability::QueueArgv,
        cap::OrdinaryCapability::QueueStorage,
        cap::OrdinaryCapability::FormalRecords,
    ] {
        let conclusion = cap::evaluate_one(capability, &facts, None);
        assert!(
            conclusion.allowed,
            "{capability:?} 只按当前观测判定，历史 F 缺失不得判坏: {conclusion:?}"
        );
    }
    let pending = cap::evaluate_one(cap::OrdinaryCapability::EnqueueLoadedIdleText, &facts, None);
    assert!(
        !pending.allowed,
        "无当前 F 证据时写能力必须拒绝: {pending:?}"
    );
    assert_eq!(
        pending.diagnostic_code,
        Some("write_evidence_pending"),
        "无证据必须报 write_evidence_pending: {pending:?}"
    );
}

/// Task 3-3：无 `-shm` 的 `queue_1.sqlite`（WAL 模式）经探测后**不创建** `-shm`；
/// 重解析点路径直接返回 `None`。
#[test]
fn ordinary_dev_native_send_capability_storage_probe_rejects_reparse_and_creates_no_shm() {
    // ① WAL 模式且无 -shm ⇒ 拒绝探测，且目录文件集合不变。
    let home = tempfile::tempdir().expect("临时目录");
    build_queue_db(home.path(), true);
    // 删除 -shm 模拟「Codex 未在写」的静止 WAL。
    let shm = home.path().join("queue_1.sqlite-shm");
    let _ = std::fs::remove_file(&shm);
    let before = dir_file_names(home.path());
    assert!(
        probe::read_queue_storage_contract(home.path()).is_none(),
        "WAL 且缺 -shm 时必须拒绝探测（不得让 SQLite 创建伴随文件）"
    );
    let after = dir_file_names(home.path());
    assert_eq!(before, after, "探测不得新增任何文件（尤其 -shm）");
    assert!(!shm.exists(), "探测后仍不得存在 -shm");

    // ② 重解析点（符号链接）路径 ⇒ 直接 None，且零文件变化。
    //
    // 创建目录符号链接需要管理员或开发者模式；无权限时**不伪装通过**，只跳过
    // 该子断言并显式打印，WAL/-shm 主断言（①）仍然是必过项。
    let target = tempfile::tempdir().expect("目标目录");
    build_queue_db(target.path(), false);
    let link_parent = tempfile::tempdir().expect("链接父目录");
    let link = link_parent.path().join("codex_home_link");
    match std::os::windows::fs::symlink_dir(target.path(), &link) {
        Ok(()) => {
            assert!(
                probe::read_queue_storage_contract(&link).is_none(),
                "重解析点路径必须直接返回 None（不穿透读取）"
            );
        }
        Err(error) => {
            eprintln!(
                "跳过重解析点子断言（本会话无创建目录符号链接权限: {error}）；\
                 ① 的 WAL/-shm 主断言仍已执行"
            );
        }
    }
}

/// Task 3-4：生产观测契约、表结构契约、正式记录契约与 canonical 黄金向量
/// **逐字一致**（F 的唯一来源）。
///
/// 三项契约都必须走**生产观测路径**（不是 canonical 自比自）：
/// * argv：`parse_queue_usage` 解析真实帮助文本；
/// * storage：`read_queue_storage_contract` 读真实临时 `queue_1.sqlite`；
/// * formal：`formal_contract_from_expected` 由真实绑定的 `Expected` 派生。
#[test]
fn ordinary_dev_native_send_capability_live_shapes_match_golden_vector() {
    // ---- ① argv：`--thread` 在前（与黄金向量相反）+ 可选段 `[--profile <P>]` ----
    let help = "Usage: codex.exe queue [--profile <PROFILE>] --thread <THREAD> --message <TEXT>
                
                Options:
                  --thread <THREAD>  thread id
                  --message <TEXT>  message text
                  --profile <PROFILE>  profile name
";
    let parsed = probe::parse_queue_usage(help)
        .expect("乱序 + 可选段的合法帮助必须解析成功（可选段不得误杀）");
    assert_eq!(
        parsed,
        probe::canonical_argv_contract(),
        "生产 parse_queue_usage 产物必须与 canonical argv 黄金向量逐字一致（实际: {parsed:?}）"
    );

    // ---- ② storage：读真实临时 queue_1.sqlite，与 canonical 逐字一致 ----
    let home = tempfile::tempdir().expect("临时目录");
    build_queue_db(home.path(), false);
    let observed_storage = probe::read_queue_storage_contract(home.path())
        .expect("真实临时 queue_1.sqlite 必须能读出存储契约");
    assert_eq!(
        observed_storage,
        probe::canonical_storage_contract(),
        "真实观测的存储契约必须与 canonical 黄金向量逐字一致（读取侧: {observed_storage:?}）"
    );

    // ---- ③ formal：由真实绑定的 Expected 派生，与 canonical 逐字一致 ----
    // 复用本模块可用的真实绑定夹具（rework 模块的 kernel 夹具不可跨模块，这里
    // 直接用 `Expected` 的构造器从 canonical 形状重建一份等价对象）。
    let expected = task3_expected();
    let observed_formal = probe::formal_contract_from_expected(&expected)
        .expect("合法 Expected 必须能派生出正式记录契约");
    assert_eq!(
        observed_formal,
        probe::canonical_formal_contract(),
        "由真实 Expected 派生的正式记录契约必须与 canonical 逐字一致"
    );

    // ---- ④ 三项真实观测的整体 F 必须与 canonical 的 F 相同 ----
    assert_eq!(
        cap::contract_fingerprint(&parsed, &observed_storage, &observed_formal),
        cap::contract_fingerprint(
            &probe::canonical_argv_contract(),
            &probe::canonical_storage_contract(),
            &probe::canonical_formal_contract()
        ),
        "同一组（生产观测）契约必须算出与黄金向量相同的 F"
    );
    // 分项摘要同样必须一致（证据按分项摘要登记）。
    assert_eq!(
        cap::argv_contract_hash(&parsed),
        cap::argv_contract_hash(&probe::canonical_argv_contract()),
        "argv 分项摘要必须一致"
    );
    assert_eq!(
        cap::storage_contract_hash(&observed_storage),
        cap::storage_contract_hash(&probe::canonical_storage_contract()),
        "storage 分项摘要必须一致"
    );
    assert_eq!(
        cap::formal_contract_hash(&observed_formal),
        cap::formal_contract_hash(&probe::canonical_formal_contract()),
        "formal 分项摘要必须一致"
    );
}

/// 构造一份与 canonical 契约同形的 `Expected`（formal 派生用）。
///
/// 只填 `formal_contract_from_expected` 实际读取的字段（source / originator /
/// session_meta），其余用合法占位；本用例不经过任何真实 IO。
fn task3_expected() -> crate::remote::codex_native_queue_reader::protocol::Expected {
    use crate::remote::codex_native_queue_reader::protocol;
    let file_id = protocol::FileId {
        volume: 1,
        index: 2,
    };
    // 本用例只驱动 `formal_contract_from_expected`（只读 source / originator /
    // session_meta），路径字段用正斜杠合成值即可，不做任何真实 IO。
    protocol::Expected {
        roots: protocol::Roots {
            data_root: "C:/synthetic/data".into(),
            codex_home: "C:/synthetic/data/.codex".into(),
        },
        root_id: file_id,
        state: protocol::LocatedObject {
            path: "C:/synthetic/data/.codex/thread_history_1.sqlite".into(),
            file_id,
        },
        history: protocol::MaybeAbsentObject {
            path: "C:/synthetic/data/.codex/thread_history_1.sqlite".into(),
            file_id: protocol::Nullable(Some(file_id)),
        },
        rollout: protocol::LocatedObject {
            path: "C:/synthetic/data/.codex/sessions/rollout.jsonl".into(),
            file_id,
        },
        source: "app".into(),
        originator: protocol::ORIGINATOR_CODEX_DESKTOP.into(),
        session_meta: protocol::SessionMetaExpectation {
            id: "01a17628-1111-7def-8123-000000000001".into(),
            source: protocol::Nullable(Some("app".into())),
        },
    }
}

/// Task 3 导出辅助：`export_observed_contracts_json` 必须输出完整四摘要 + 三项
/// 契约，且其 `fingerprint` 与按契约重算的 F 一致（登记脚本据此校验）。
#[test]
fn ordinary_dev_native_send_export_observed_contracts_json_matches_fingerprint() {
    let facts = task3_facts();
    let json = probe::export_observed_contracts_json(&facts).expect("三项契约齐备的观测必须能导出");
    let view: serde_json::Value = serde_json::from_str(&json).expect("导出必须是合法 JSON");

    // 三项契约与四个摘要字段齐备。
    for key in [
        "argv",
        "storage",
        "formal",
        "argvHash",
        "storageHash",
        "formalHash",
        "fingerprint",
    ] {
        assert!(view.get(key).is_some(), "导出必须含 {key}: {json}");
    }

    // 导出的 F 必须等于用导出的三项契约重算的 F（登记脚本按同一规则校验）。
    let argv: cap::ArgvContract =
        serde_json::from_value(view["argv"].clone()).expect("argv 形状必须可回读");
    let storage: cap::StorageContract =
        serde_json::from_value(view["storage"].clone()).expect("storage 形状必须可回读");
    let formal: cap::FormalContract =
        serde_json::from_value(view["formal"].clone()).expect("formal 形状必须可回读");
    assert_eq!(
        view["fingerprint"].as_str(),
        Some(cap::contract_fingerprint(&argv, &storage, &formal).as_str()),
        "导出的 fingerprint 必须与重算 F 一致"
    );
    assert_eq!(
        view["argvHash"].as_str(),
        Some(cap::argv_contract_hash(&argv).as_str())
    );
    assert_eq!(
        view["storageHash"].as_str(),
        Some(cap::storage_contract_hash(&storage).as_str())
    );
    assert_eq!(
        view["formalHash"].as_str(),
        Some(cap::formal_contract_hash(&formal).as_str())
    );

    // 观测缺任一契约 ⇒ 不导出（不伪造半份）。
    let mut missing = task3_facts();
    missing.argv = None;
    assert!(
        probe::export_observed_contracts_json(&missing).is_none(),
        "契约缺失时不得导出半份契约"
    );
}
