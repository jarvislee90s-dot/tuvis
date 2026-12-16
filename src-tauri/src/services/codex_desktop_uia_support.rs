//! Windows UIA 候选的只读数据源：本地 codex 索引与 rollout。
//!
//! # 为什么独立成模块
//!
//! 判据（[`crate::services::codex_desktop_uia_proof`]）是纯函数，编排
//! （[`crate::remote::codex_uia_send`]）只依赖 trait。真实实现落在这里，
//! 便于：
//!
//! * 让平台差异集中在一处（`#[cfg(windows)]` 只在编排入口出现）；
//! * 把"读索引 / 读 rollout"的健壮性（缺库、缺列、解析失败）单独测；
//! * 明确本模块**只读**：不写库、不改 rollout、不碰桌面。
//!
//! # 关于"完整性"的如实回报
//!
//! [`read_index`] 会如实填 `IndexScanCompleteness`：
//!
//! * 库打不开 / 查询报错 → `query_failed = true`；
//! * 同名记录数超出扫描上限 → `traversal_complete = false`；
//! * 每条记录的 rollout 是否**完整读到底**单独判定（读到 EOF 才算 complete）。
//!
//! 判据据这些字段决定是否放行，因此**不能**在这里"尽量凑一个看起来完整的值"。

use crate::services::codex_desktop_uia_proof::{
    CompetitorReadScope, ContentFingerprint, ContentRole, FormalIndexWatermark, IndexLineage,
    IndexRecord, IndexScanCompleteness, NonBlankDigest, RawFormalGeneration,
    RawFormalWatermarkRead, RawGenerationBracket, RawHistoryIndex, RawHistoryIndexCompleteness,
    RawHistoryMessage, RawHistoryMessageKind, RawHistoryRecord, ReadOnlyIndex, RolloutReadState,
    ThreadFormalLineage,
};
use std::collections::BTreeSet;

/// 同名候选扫描上限。超过则声明"遍历未完成"，让判据拒——绝不截断后声称唯一。
pub const MAX_SAME_TITLE_CANDIDATES: usize = 64;

fn failed_index() -> ReadOnlyIndex {
    ReadOnlyIndex {
        records: Vec::new(),
        completeness: IndexScanCompleteness {
            traversal_complete: false,
            query_failed: true,
            prefiltered: false,
        },
        unreadable_same_title: 0,
        // 读失败时"同名计数"不可信。
        same_title_count_reliable: false,
        // 读失败时竞争范围未知：判据不得凭空清单声称排他。
        competitor_scope: CompetitorReadScope::Unknown,
    }
}

/// 读本地 codex 索引，构造判据需要的 [`ReadOnlyIndex`]。
///
/// 与目标线程无关的全部同名记录都会被纳入（这是"候选是否列全"的语义要求），
/// 只有"读不出来的同名历史"单独计数。
pub fn read_index() -> ReadOnlyIndex {
    read_index_with_lineage().0
}

/// 读索引，并返回与 `records` 平行的正式记录血缘。
///
/// 每条 `rollout_complete` 记录的水位都来自**同一句柄**的同一次
/// [`capture_rollout`]：文件身份、创建代际、完整前缀 SHA-256 与记录数。
/// 生产判据（`prove_target_with_lineage`）必须使用本函数；只返回
/// [`ReadOnlyIndex`] 的旧入口没有代际证据，不能支撑提交后复核。
pub fn read_index_with_lineage() -> (ReadOnlyIndex, IndexLineage) {
    match try_read_index() {
        Ok(pair) => pair,
        Err(_) => (failed_index(), IndexLineage::default()),
    }
}

/// 一次按批准线程名单读取的索引结果。
///
/// **未批准行只读取 `threads` 表元数据**（id/标题/cwd/归档标记）用于排除：
/// 其 rollout 文件从不打开，正文与摘要零读取。真实线程 ID 只在本机内存
/// 状态里用于计数/并集，不进入导出物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedIndexRead {
    pub index: ReadOnlyIndex,
    pub lineage: IndexLineage,
    /// 未批准、因此从未打开 rollout 的候选线程 ID（仅本机内存）。
    out_of_scope_ids: BTreeSet<String>,
}

impl ScopedIndexRead {
    /// 本次读取中无法核实的范围外候选数。
    pub fn unverified_competitor_count(&self) -> u64 {
        self.out_of_scope_ids.len() as u64
    }

    /// 本次读取覆盖的竞争项核实范围（来自索引级 `competitor_scope`）。
    pub fn competitor_scope(&self) -> CompetitorReadScope {
        self.index.competitor_scope
    }
}

/// pre/post 两次读取的范围外候选并集。
///
/// 采集期间出现过又消失的候选同样无法排除，必须按并集计数，不能只看 post。
pub fn scoped_unverified_competitors(pre: &ScopedIndexRead, post: &ScopedIndexRead) -> u64 {
    pre.out_of_scope_ids.union(&post.out_of_scope_ids).count() as u64
}

/// 只读取证入口：先按批准 A/B 过滤索引行，再只对批准 ID 打开 rollout。
///
/// 调用方必须传入 `codex_uia_scope` 的本机批准名单；空名单不会退化成
/// "全读"——所有行都会被当作范围外，无法核实的候选数如实上报。
pub fn read_index_scoped(approved_thread_ids: &[String]) -> ScopedIndexRead {
    match try_read_index_scoped(approved_thread_ids) {
        Ok(read) => read,
        Err(_) => ScopedIndexRead {
            index: failed_index(),
            lineage: IndexLineage::default(),
            out_of_scope_ids: BTreeSet::new(),
        },
    }
}

fn try_read_index() -> Result<(ReadOnlyIndex, IndexLineage), ()> {
    let home = dirs::home_dir().ok_or(())?;
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(
        &home.join(".codex"),
    );
    read_index_from_with_lineage(&roots.state_db)
}

fn try_read_index_scoped(approved_thread_ids: &[String]) -> Result<ScopedIndexRead, ()> {
    let home = dirs::home_dir().ok_or(())?;
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(
        &home.join(".codex"),
    );
    let (index, lineage, out_of_scope_ids) =
        read_index_from_with_lineage_scoped(&roots.state_db, approved_thread_ids, &mut |path| {
            // UIA 血缘用于 W4 短许可：严格形态门。
            capture_rollout_with(path, None, StampPolicy::UiaShortStamp)
        })?;
    Ok(ScopedIndexRead {
        index,
        lineage,
        out_of_scope_ids,
    })
}

/// 只交付索引的旧入口（测试与兼容用）。生产血缘读取走
/// [`read_index_from_with_lineage`]。
#[cfg(test)]
fn read_index_from(state_db: &std::path::Path) -> Result<ReadOnlyIndex, ()> {
    read_index_from_with_lineage(state_db).map(|(index, _)| index)
}

fn read_index_from_with_lineage(
    state_db: &std::path::Path,
) -> Result<(ReadOnlyIndex, IndexLineage), ()> {
    let (index, lineage, _) = read_index_from_with_lineage_inner(state_db, None, &mut |path| {
        // UIA 血缘用于 W4 短许可：严格形态门。
        capture_rollout_with(path, None, StampPolicy::UiaShortStamp)
    })?;
    Ok((index, lineage))
}

/// 按批准名单读取：未批准行只留在元数据里，`open_rollout` 只对批准 ID 调用。
fn read_index_from_with_lineage_scoped(
    state_db: &std::path::Path,
    approved_thread_ids: &[String],
    open_rollout: &mut dyn FnMut(&std::path::Path) -> Result<ExactFormalSnapshot, ()>,
) -> Result<(ReadOnlyIndex, IndexLineage, BTreeSet<String>), ()> {
    read_index_from_with_lineage_inner(state_db, Some(approved_thread_ids), open_rollout)
}

/// 索引读取核心。
///
/// `approved_thread_ids = None`：不限制（既有生产入口）。
/// `Some(ids)`：只有 `ids` 内的行会调用 `open_rollout`；其余行只读取
/// `threads` 表元数据，并进入 `out_of_scope_ids`（用于竞争候选完整性；
/// 空 rollout 路径同样计入，不再漏计）。
fn read_index_from_with_lineage_inner(
    state_db: &std::path::Path,
    approved_thread_ids: Option<&[String]>,
    open_rollout: &mut dyn FnMut(&std::path::Path) -> Result<ExactFormalSnapshot, ()>,
) -> Result<(ReadOnlyIndex, IndexLineage, BTreeSet<String>), ()> {
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(state_db).ok_or(())?;

    // 先确认 threads 表可用（库可能刚被换掉、表还没建）。
    conn.prepare("SELECT id, rollout_path, title, cwd, archived FROM threads LIMIT 0")
        .map_err(|_| ())?;

    let mut stmt = conn
        .prepare(
            "SELECT id, rollout_path, COALESCE(NULLIF(name,''), COALESCE(title,'')), \
             COALESCE(cwd,''), COALESCE(archived,0) FROM threads",
        )
        .or_else(|_| {
            // 老库可能还没有用户重命名列 `name`；退回 `title`。
            conn.prepare(
                "SELECT id, rollout_path, COALESCE(title,''), COALESCE(cwd,''), \
                 COALESCE(archived,0) FROM threads",
            )
        })
        .map_err(|_| ())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(|_| ())?;

    let mut records = Vec::new();
    let mut lineage = Vec::new();
    let mut out_of_scope_ids = BTreeSet::new();
    let mut traversal_complete = true;
    let mut unreadable_same_title = 0usize;
    let mut scanned = 0usize;

    for row in rows {
        let Ok((id, rollout_path, title, cwd, archived)) = row else {
            // 单行读失败：整体索引视为不完整（宁可拒，不猜）。
            traversal_complete = false;
            continue;
        };
        scanned += 1;
        if scanned > MAX_SAME_TITLE_CANDIDATES * 32 {
            // 全表扫描上限：超出即声明未完成。
            traversal_complete = false;
            break;
        }
        // 空标题不能作目标，但可能是当前视图，不能从竞争集合中移除。
        let title_hash =
            NonBlankDigest::of_text(&title).unwrap_or_else(NonBlankDigest::missing_title);
        // 先判定范围，再决定是否打开文件：未批准行绝不进入 rollout 读取。
        let in_scope = approved_thread_ids
            .is_none_or(|approved| approved.iter().any(|approved_id| approved_id == &id));
        let rollout = if in_scope {
            open_rollout(std::path::Path::new(&rollout_path)).ok()
        } else {
            None
        };
        let session_meta_id = rollout
            .as_ref()
            .map(|r| r.watermark.session_meta_id.clone());
        let rollout_complete = rollout.as_ref().is_some_and(|r| r.complete)
            && session_meta_id.as_deref() == Some(id.as_str());
        // 如实申报每条记录的读取状态：判据只认 OpenedComplete，其余一律不可排除。
        let rollout_read_state = if in_scope {
            if rollout_complete {
                RolloutReadState::OpenedComplete
            } else {
                RolloutReadState::OpenedUnreadableOrIncomplete
            }
        } else if rollout_path.trim().is_empty() {
            // 空 rollout_path 没有可竞争的内容，但它同样"从未打开"：必须计入
            // 未核实范围外计数（原有实现只在非空路径时计数，会漏计空路径项）。
            RolloutReadState::EmptyRolloutPath
        } else {
            RolloutReadState::OutOfScopeUnopened
        };
        if !in_scope {
            // 范围外记录一律进入未核实集合：有路径但未打开，或路径为空从未打开。
            out_of_scope_ids.insert(id.clone());
        }
        unreadable_same_title += usize::from(!rollout_complete);
        // 血缘只来自同一次句柄读取的完整快照；不可读/半行记录没有可复核水位。
        if rollout_complete {
            if let Some(captured) = rollout.as_ref() {
                lineage.push(ThreadFormalLineage {
                    thread_id: id.clone(),
                    watermark: formal_index_watermark(&captured.watermark),
                });
            }
        }
        records.push(IndexRecord {
            thread_id: id,
            title_hash,
            cwd,
            archived: archived != 0,
            rollout_complete,
            session_meta_id,
            formal_messages: rollout.map_or_else(Vec::new, |r| r.visible),
            rollout_read_state,
        });
        if records.len() > MAX_SAME_TITLE_CANDIDATES * 32 {
            traversal_complete = false;
            break;
        }
    }

    // 竞争项核实范围：只有遍历完整且不存在未打开/空路径记录时，才能说
    // "非目标记录都打开过"。遍历没走完/读失败时范围未知。
    let unverified_out_of_scope = records
        .iter()
        .filter(|record| {
            matches!(
                record.rollout_read_state,
                RolloutReadState::OutOfScopeUnopened | RolloutReadState::EmptyRolloutPath
            )
        })
        .count() as u64;
    let competitor_scope = if traversal_complete {
        if unverified_out_of_scope == 0 {
            CompetitorReadScope::AllOpenedComplete
        } else {
            CompetitorReadScope::ScopedUnverified {
                unopened_count: unverified_out_of_scope,
            }
        }
    } else {
        CompetitorReadScope::Unknown
    };

    Ok((
        ReadOnlyIndex {
            records,
            completeness: IndexScanCompleteness {
                traversal_complete,
                query_failed: false,
                prefiltered: false,
            },
            unreadable_same_title,
            same_title_count_reliable: traversal_complete,
            competitor_scope,
        },
        IndexLineage::new(lineage),
        out_of_scope_ids,
    ))
}

/// 把索引读出的完整历史转成**脱敏**回放记录（按调用方给的别名）。
///
/// 别名由本机显式映射（A/B → 真实线程），导出的文件只留 alias。正文只保留
/// `sha256_prefix12` 摘要与归一化长度；边界/不可判记录保留语义，不压成普通文本。
/// 代际必须在同一份索引读取里取得（`generation` 由调用方从同一次读取传入）。
pub fn raw_history_record(
    record: &IndexRecord,
    above: &IndexLineage,
    alias: &str,
) -> RawHistoryRecord {
    // 只接受同一读取产出的完整水位；没有水位不能伪造 `record_boundary`。
    let watermark = above
        .get(&record.thread_id)
        .filter(|entry| {
            entry.watermark.is_complete()
                && entry.watermark.session_meta_id == record.thread_id
                && record.session_meta_id.as_deref()
                    == Some(entry.watermark.session_meta_id.as_str())
        })
        .map(|entry| &entry.watermark);
    let prefix_digest = watermark.map(|watermark| {
        use sha2::{Digest, Sha256};
        let bytes = Sha256::digest(watermark.prefix_sha256);
        bytes
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    });
    RawHistoryRecord {
        alias: alias.to_string(),
        messages: record
            .formal_messages
            .iter()
            .map(|fingerprint| RawHistoryMessage {
                role: fingerprint.role,
                digest: fingerprint.text_hash.as_hex(),
                // UIA 侧长度只为诊断；回放不从历史侧声明长度。
                len: None,
                kind: if fingerprint.is_boundary() {
                    RawHistoryMessageKind::Boundary
                } else if fingerprint.is_uncertain() {
                    RawHistoryMessageKind::Uncertain
                } else {
                    RawHistoryMessageKind::Text
                },
            })
            .collect(),
        complete: record.rollout_complete,
        generation: RawFormalGeneration {
            generation_verified: watermark.is_some(),
            record_count: watermark.map_or(0, |watermark| watermark.record_count),
            prefix_digest,
            record_boundary: watermark.is_some(),
        },
    }
}

/// 组装回放历史索引：调用方按 (alias, 真实线程 id) 显式给出本机映射。
/// 只收录映射里出现的线程；真实线程 ID 不外泄到导出物。
///
/// `unverified_out_of_scope` 必须来自 scoped 读取（pre/post 范围外候选并集）：
/// 这些候选的 rollout 从未打开，正文/摘要不可见，因此不能因为"没导出"
/// 就算已排除。只要计数非零，正式矩阵就会按 `CompetitorUnverifiable` 拒绝。
pub fn raw_history_index(
    index: &ReadOnlyIndex,
    above: &IndexLineage,
    aliases: &[(String, String)],
    unverified_out_of_scope: u64,
) -> RawHistoryIndex {
    let mut records: Vec<RawHistoryRecord> = aliases
        .iter()
        .filter_map(|(alias, thread_id)| {
            index
                .records
                .iter()
                .find(|record| &record.thread_id == thread_id)
                .map(|record| raw_history_record(record, above, alias))
        })
        .collect();
    records.sort_by(|a, b| a.alias.cmp(&b.alias));
    records.dedup_by(|a, b| a.alias == b.alias);
    let index_complete = index.completeness.is_complete() && above.is_complete_for(index);
    // 只有在索引本身完整时才敢给出"未核实竞争候选数"；否则按未知（None）。
    let unverified_competitor_count = index_complete.then(|| {
        let alias_unverified = aliases
            .iter()
            .filter(|(alias, _)| {
                records
                    .iter()
                    .find(|record| &record.alias == alias)
                    .is_none_or(|record| {
                        !record.complete
                            || !record.generation.generation_verified
                            || !record.generation.record_boundary
                            || record.generation.record_count == 0
                    })
            })
            .count() as u64;
        alias_unverified.saturating_add(unverified_out_of_scope)
    });
    RawHistoryIndex {
        records,
        unverified_competitor_count,
        index_completeness: if index_complete {
            RawHistoryIndexCompleteness::Complete
        } else {
            RawHistoryIndexCompleteness::Incomplete
        },
        expected_aliases: aliases.iter().map(|(alias, _)| alias.clone()).collect(),
    }
}

/// 单次夹读水位（脱敏）：文件身份、创建代际、完整前缀 SHA-256、记录数、
/// 边界与 `session_meta` 摘要。任一完整性条件不满足返回 `None`。
fn raw_watermark_read(lineage: &IndexLineage, thread_id: &str) -> Option<RawFormalWatermarkRead> {
    let entry = lineage.get(thread_id)?;
    let watermark = &entry.watermark;
    if !watermark.is_complete() || watermark.session_meta_id != thread_id {
        return None;
    }
    Some(RawFormalWatermarkRead {
        file_identity: format!(
            "{:08x}-{:016x}",
            watermark.file_identity.0, watermark.file_identity.1
        ),
        file_created: watermark.file_created,
        record_count: watermark.record_count,
        prefix_sha256: watermark
            .prefix_sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        record_boundary: true,
        session_meta_digest: crate::services::codex_desktop_window::sha256_prefix12(
            &watermark.session_meta_id,
        ),
    })
}

/// 采集前后夹读水位：pre/post 各一份。缺任一侧返回 `None`（回放按
/// `raw_alignment_bracket_missing` 拒绝）；两侧不一致时如实返回两份，由回放
/// 报 `raw_alignment_bracket_unstable`。
pub fn raw_generation_bracket(
    pre: &IndexLineage,
    post: &IndexLineage,
    thread_id: &str,
) -> Option<RawGenerationBracket> {
    Some(RawGenerationBracket {
        pre: raw_watermark_read(pre, thread_id)?,
        post: raw_watermark_read(post, thread_id)?,
    })
}

/// A/B 两侧的 pre/post 夹读对（目标侧 + 旁路侧）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BothSidesBracket {
    pub target: RawGenerationBracket,
    pub side: RawGenerationBracket,
}

/// 双侧夹读判读：只有目标与旁路都完整、`pre == post` 才算可签收。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BothSidesBracketVerdict {
    /// 两侧都完整且未换代。
    Stable(BothSidesBracket),
    /// 目标侧缺 pre/post 水位。
    TargetMissing,
    /// 旁路侧缺 pre/post 水位；目标侧水位保留供诊断。
    SideMissing {
        target: Option<RawGenerationBracket>,
    },
    /// 目标侧 pre/post 不一致（含换文件/换代）。
    TargetUnstable(BothSidesBracket),
    /// 旁路侧 pre/post 不一致（含换文件/换代）。
    SideUnstable(BothSidesBracket),
}

impl BothSidesBracketVerdict {
    /// 稳定诊断码；`bracket_sides_verified` 是唯一可签收态。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Stable(_) => "bracket_sides_verified",
            Self::TargetMissing => "bracket_missing",
            Self::SideMissing { .. } => "bracket_side_missing",
            Self::TargetUnstable(_) => "bracket_unstable",
            Self::SideUnstable(_) => "bracket_side_unstable",
        }
    }

    /// 仅当两侧都稳定时返回夹读对。
    pub fn stable(&self) -> Option<&BothSidesBracket> {
        match self {
            Self::Stable(pair) => Some(pair),
            _ => None,
        }
    }
}

/// 正式帧的 pre/post 夹读必须同时覆盖目标侧与旁路侧。
///
/// * 目标/旁路任一缺失或水位不完整 → 拒绝；
/// * 任一侧 `pre != post`（改写、截短、换文件/换代）→ 拒绝；
/// * 只有两侧都稳定才返回 `Stable`。
pub fn raw_generation_bracket_pair(
    pre: &IndexLineage,
    post: &IndexLineage,
    target_thread_id: &str,
    side_thread_id: &str,
) -> BothSidesBracketVerdict {
    let Some(target) = raw_generation_bracket(pre, post, target_thread_id) else {
        return BothSidesBracketVerdict::TargetMissing;
    };
    let Some(side) = raw_generation_bracket(pre, post, side_thread_id) else {
        return BothSidesBracketVerdict::SideMissing {
            target: Some(target),
        };
    };
    let pair = BothSidesBracket { target, side };
    if pair.target.pre != pair.target.post {
        return BothSidesBracketVerdict::TargetUnstable(pair);
    }
    if pair.side.pre != pair.side.post {
        return BothSidesBracketVerdict::SideUnstable(pair);
    }
    BothSidesBracketVerdict::Stable(pair)
}

/// 把持久化水位转成判据使用的索引血缘（字段一一对应，不重算）。
pub(crate) fn formal_index_watermark(watermark: &FormalWatermark) -> FormalIndexWatermark {
    FormalIndexWatermark {
        file_identity: watermark.file_identity,
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256: watermark.prefix_sha256,
    }
}

#[cfg(test)]
fn read_rollout(path: &str) -> Option<(Option<String>, Vec<ContentFingerprint>)> {
    let captured = capture_rollout(std::path::Path::new(path), None).ok()?;
    captured.complete.then_some((
        Some(captured.watermark.session_meta_id),
        captured
            .visible
            .into_iter()
            .filter(|fp| !fp.is_visible_gap())
            .collect(),
    ))
}

/// 从 rollout 的 `payload.content` 取正文（形态一：字符串；形态二：数组。
/// 数组元素形如 `{"type":"input_text","text":"..."}`）。
fn message_text_of(payload: &serde_json::Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let arr = content.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for item in arr {
        if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
            parts.push(t.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(""))
    }
}

/// 可持久化的正式记录边界。SHA-256 覆盖完整字节前缀，并非 UI 可见指纹。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FormalWatermark {
    pub file_identity: (u32, u64),
    pub file_created: u64,
    pub session_meta_id: String,
    /// 最后一条有换行符的完整记录之后的字节位置。
    pub file_len: u64,
    pub record_count: u64,
    pub prefix_sha256: [u8; 32],
}

/// 只读文件戳：仅文件元数据（身份/创建代际/长度/修改时间），不读 rollout 正文。
///
/// 供提交写许可的短窗口内确认“先算好的 A/B 水位仍属同一文件代际”：许可外
/// 的 `exact_append` 可能耗时（完整前缀核对），等待共享写许可期间另一写者
/// 仍可能追加/改写。持许可后只取本戳做 O(1) 逐项比对；读不到即不可确认，
/// 调用方必须零写。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormalFileStamp {
    pub file_identity: (u32, u64),
    pub file_created: u64,
    pub file_len: u64,
    pub modified_time: u64,
}

impl FormalFileStamp {
    /// 文件戳是否与一份已核对水位的身份/创建代际/长度逐项一致。
    ///
    /// `modified_time` 不参与这里：水位本身不记录修改时间；但它必须与
    /// “期望戳”逐项相等，用于捕捉同长原地改写（长度不变、修改时间变）。
    pub(crate) fn matches_watermark(&self, watermark: &FormalWatermark) -> bool {
        self.file_identity == watermark.file_identity
            && self.file_created == watermark.file_created
            && self.file_len == watermark.file_len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExactUserRecord {
    pub record_end: u64,
    /// 非纯文本或无正文的用户记录仍计数，但不得与纯文本载荷匹配。
    pub digest: Option<[u8; 32]>,
}

pub(crate) fn exact_text_hash(text: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExactFormalSnapshot {
    /// P1-4：同一次精确读返回的短期只读凭据（不持久化、不跨重启复用）。
    /// 调用方（W4 prepare/clear、普通 fill/submit 短守卫）直接使用本戳，
    /// 不得在精确读之后另取一份基线戳代替。
    pub stamp: VerifiedHistoryStamp,
    pub watermark: FormalWatermark,
    pub visible: Vec<ContentFingerprint>,
    pub exact_users: Vec<ExactUserRecord>,
    complete: bool,
    // 暂时兼容旧编排。T4 用 watermark + read_exact_formal_append 替换此接口。
    pub file_identity: (u32, u64),
    pub file_len: u64,
    pub exact_user: Vec<NonBlankDigest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    identity: (u32, u64),
    created: u64,
    len: u64,
    modified: u64,
    /// 文件元数据变更时刻（Windows `FILE_BASIC_INFO.ChangeTime`；unix `ctime`）。
    ///
    /// P1-4：LastWriteTime 可被写者/工具复原，单靠长度 + LastWrite 无法捕捉
    /// 同长原地改写。为零表示该形态取不到可信变更信号 → 精确读闭门。
    change: u64,
}

/// 精确历史读允许的文件形态白名单（P1-4）。
///
/// 短凭据依赖一个前提：同一路径/文件 ID/长度下的改写**一定**改变某个可观察
/// 元数据。该前提只在明确受支持的“文件系统 + 卷类型”组合上成立：
///
/// * Windows：本地固定 NTFS 卷——NTFS 在每次内容/元数据改写时更新
///   `ChangeTime`（`FILE_BASIC_INFO.ChangeTime`），可区分同长原地改写；
/// * unix：本地文件系统 ctime 可用的形态（本项目的 mac 开发路径）。
///
/// 其它形态（网络卷 / 可移动 / 光驱 / 未知卷、FAT32/exFAT/ReFS 等不维护
/// ChangeTime 或语义不足的文件系统）**一律闭门**：不能用长度 + 文件 ID 冒充
/// 短凭据。真实临时文件的测试只证明“测试卷属于受支持形态”，不能外推到所有
/// rollout 所在卷，因此每个文件都要在其真实句柄上重做本校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryFileForm {
    /// Windows：本地固定 NTFS 卷。
    #[cfg(windows)]
    LocalFixedNtfs,
    /// unix：本地文件系统，ctime 变更信号可用。
    #[cfg(unix)]
    UnixChangeTime,
}

impl HistoryFileForm {
    /// 形态的稳定诊断码（报告/P1-2 预检用；主写路径只看 `Result` 是否 Ok）。
    #[allow(dead_code)]
    pub(crate) fn code(&self) -> &'static str {
        match *self {
            #[cfg(windows)]
            Self::LocalFixedNtfs => "local_fixed_ntfs",
            #[cfg(unix)]
            Self::UnixChangeTime => "unix_change_time",
        }
    }

    /// 合成替身形态：只用于无真实文件的测试/回环宿主戳，绝不由生产读签发。
    #[cfg(any(test, feature = "uia-e2e"))]
    fn synthetic() -> Self {
        #[cfg(windows)]
        {
            Self::LocalFixedNtfs
        }
        #[cfg(unix)]
        {
            Self::UnixChangeTime
        }
    }

    /// `FormalContentOnly` 读取签发的占位形态：本次读取**没有**验证过形态。
    ///
    /// 它只让 `VerifiedHistoryStamp` 保持可构造；W4 短许可必须看
    /// `is_short_usable()`，false 即闭门，不会把这个占位值当成"已证明受支持"。
    #[cfg(windows)]
    fn unverified_for_content_only() -> Self {
        Self::LocalFixedNtfs
    }

    #[cfg(unix)]
    fn unverified_for_content_only() -> Self {
        Self::UnixChangeTime
    }
}

/// 文件形态校验的明确闭门原因（诊断/报告用；既有 reader 仍返回 `Err(())`，
/// 接口语义不变，原因只能从 [`exact_history_file_form`] 或本枚举读取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum HistoryFileFormRefusal {
    /// 卷/文件元数据取不到（句柄接口失败、卷序列号或文件系统名缺失）。
    MetadataUnavailable,
    /// 文件系统不在白名单（如 FAT32 / exFAT / 未知）。
    FilesystemUnsupported,
    /// 无法证明是本地固定卷（网络 / 可移动 / 光驱 / 未知，含查询失败）。
    VolumeNotFixedLocal,
    /// 卷信息查询到的序列号与句柄文件身份不一致（卷被替换 / 映射可疑）。
    VolumeIdentityMismatch,
    /// 取不到可信变更信号（ChangeTime 缺失或为零）。
    ChangeSignalUnavailable,
}

impl HistoryFileFormRefusal {
    /// 闭门原因的稳定诊断码（报告/P1-2 预检用；主写路径只看 `Err`）。
    #[allow(dead_code)]
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::MetadataUnavailable => "history_form_metadata_unavailable",
            Self::FilesystemUnsupported => "history_form_filesystem_unsupported",
            Self::VolumeNotFixedLocal => "history_form_volume_not_fixed_local",
            Self::VolumeIdentityMismatch => "history_form_volume_identity_mismatch",
            Self::ChangeSignalUnavailable => "history_form_change_signal_unavailable",
        }
    }
}

/// Win32 `GetDriveTypeW` 的 `DRIVE_FIXED` / `DRIVE_REMOTE` 字面值。
///
/// 用字面值而不是导入常量：常量位于 `Win32_System_WindowsProgramming`，
/// 本 crate 未启用该 feature，而这两个值是稳定的 Win32 ABI 契约。
#[cfg(windows)]
const WIN_DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const WIN_DRIVE_REMOTE: u32 = 4;

/// 合成/真实卷事实 → 形态判定（纯函数；测试可直接喂不支持形态）。
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
struct HistoryVolumeFacts<'a> {
    filesystem_name: Option<&'a str>,
    drive_type: Option<u32>,
    volume_serial: Option<u32>,
    file_volume_serial: u32,
    change_time: Option<u64>,
}

#[cfg(windows)]
fn classify_history_file_form(
    facts: HistoryVolumeFacts<'_>,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    let filesystem = facts
        .filesystem_name
        .ok_or(HistoryFileFormRefusal::MetadataUnavailable)?;
    if !filesystem.eq_ignore_ascii_case("NTFS") {
        return Err(HistoryFileFormRefusal::FilesystemUnsupported);
    }
    if facts.drive_type != Some(WIN_DRIVE_FIXED) {
        return Err(HistoryFileFormRefusal::VolumeNotFixedLocal);
    }
    let serial = facts
        .volume_serial
        .ok_or(HistoryFileFormRefusal::MetadataUnavailable)?;
    if serial != facts.file_volume_serial {
        return Err(HistoryFileFormRefusal::VolumeIdentityMismatch);
    }
    if facts.change_time.is_none_or(|change| change == 0) {
        return Err(HistoryFileFormRefusal::ChangeSignalUnavailable);
    }
    Ok(HistoryFileForm::LocalFixedNtfs)
}

/// 一次读取是否具备可信的“元数据变更”信号（ChangeTime 非零）。
///
/// 长度 + 文件 ID 不是短凭据；该信号缺失时宁可拒绝，也不退化成
/// “同长同 ID 即未变化”。注意这只是必要条件：[`HistoryFileForm`] 的卷/文件
/// 系统白名单由 [`history_file_form`] 在每个真实句柄上单独证明。
fn has_usable_change_signal(stamp: &FileStamp) -> Result<(), ()> {
    if stamp.change == 0 {
        return Err(());
    }
    Ok(())
}

/// 在真实句柄上验证受支持文件形态（Windows：本地固定 NTFS 卷）。
///
/// 任一事实缺失/不符即返回明确原因；调用方必须闭门。`stamp.change == 0`
/// 表示**本句柄**取不到 ChangeTime，排在卷/文件系统判定之后给出独立原因，
/// 避免把“看得到但不能信”的卷误报成“取不到元数据”。
#[cfg(windows)]
fn history_file_form(
    file: &std::fs::File,
    stamp: &FileStamp,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    let handle = HANDLE(file.as_raw_handle());
    let mut filesystem_buffer = [0u16; 64];
    let mut volume_serial = 0u32;
    // `addr_of_mut!` 只取地址、不制造 `&mut` 引用，避免临时可变借用与稍后
    // 读取 `volume_serial` 的借用检查纠缠。
    let volume_serial_ptr = std::ptr::addr_of_mut!(volume_serial);
    let query = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            None,
            Some(volume_serial_ptr),
            None,
            None,
            Some(filesystem_buffer.as_mut_slice()),
        )
    };
    let filesystem = query.ok().map(|()| {
        let end = filesystem_buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(filesystem_buffer.len());
        String::from_utf16_lossy(&filesystem_buffer[..end])
    });
    classify_history_file_form(HistoryVolumeFacts {
        filesystem_name: filesystem.as_deref(),
        drive_type: final_path_drive_type(handle),
        volume_serial: filesystem.is_some().then_some(volume_serial),
        file_volume_serial: stamp.identity.0,
        change_time: (stamp.change != 0).then_some(stamp.change),
    })
}

/// 句柄最终路径 → 卷根 → `GetDriveTypeW`。无法证明为本地固定卷返回 `None`
/// （含 UNC 之外的查询失败），由分类器统一按 `VolumeNotFixedLocal` 闭门。
#[cfg(windows)]
fn final_path_drive_type(handle: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetFinalPathNameByHandleW, GetVolumePathNameW, VOLUME_NAME_DOS,
    };

    let mut path_buffer = [0u16; 1024];
    let len =
        unsafe { GetFinalPathNameByHandleW(handle, &mut path_buffer, VOLUME_NAME_DOS) } as usize;
    if len == 0 || len > path_buffer.len() {
        return None;
    }
    let mut path: Vec<u16> = path_buffer[..len].to_vec();
    // 去掉 `\\?\` 前缀；之后仍是 UNC 形态（`\\server\...` 或
    // `UNC\server\...`）= 网络卷，直接按远端闭门。
    const PREFIX: [u16; 4] = [92, 92, 63, 92];
    if path.len() >= PREFIX.len() && path[..PREFIX.len()] == PREFIX {
        path.drain(..PREFIX.len());
    }
    const UNC_TAG: [u16; 4] = [85, 78, 67, 92]; // "UNC\"
    if (path.len() >= 2 && path[0] == 92 && path[1] == 92)
        || (path.len() >= UNC_TAG.len() && path[..UNC_TAG.len()] == UNC_TAG)
    {
        return Some(WIN_DRIVE_REMOTE);
    }
    path.push(0);
    let mut volume_buffer = [0u16; 1024];
    unsafe { GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut volume_buffer) }.ok()?;
    let root_len = volume_buffer.iter().position(|unit| *unit == 0)?;
    if root_len == 0 {
        return None;
    }
    let mut root: Vec<u16> = volume_buffer[..root_len].to_vec();
    root.push(0);
    // `GetDriveTypeW` 失败返回 `DRIVE_UNKNOWN(0)`，同样视为不可证明。
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    (drive_type != 0).then_some(drive_type)
}

/// unix 形态：本地文件系统由内核维护 ctime；仍要求变更信号非零。
#[cfg(unix)]
fn history_file_form(
    _file: &std::fs::File,
    stamp: &FileStamp,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    has_usable_change_signal(stamp)
        .map(|()| HistoryFileForm::UnixChangeTime)
        .map_err(|()| HistoryFileFormRefusal::ChangeSignalUnavailable)
}

/// 诊断入口：按路径回答“该精确历史读目标是否属于受支持文件形态”。
///
/// 只取句柄元数据（不读正文、不遍历），返回明确闭门原因；既有精确读
/// reader 仍按 `Err(())` 闭门，接口语义不变。供报告/诊断与 P1-2 预检使用，
/// 主写路径不依赖它。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn exact_history_file_form(
    path: &std::path::Path,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    let file =
        std::fs::File::open(path).map_err(|_| HistoryFileFormRefusal::MetadataUnavailable)?;
    let stamp = file_stamp(&file).map_err(|_| HistoryFileFormRefusal::MetadataUnavailable)?;
    history_file_form(&file, &stamp)
}

#[cfg(windows)]
fn file_stamp(file: &std::fs::File) -> Result<FileStamp, ()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
    };
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(|_| ())?;
    // ChangeTime 只能从 FILE_BASIC_INFO 取（BY_HANDLE_FILE_INFORMATION 没有）。
    //
    // 这里**不**因该调用失败或返回 0 而拒绝：底层 `file_stamp` 同时服务原生队列
    // reader（`read_formal_turn_append*`）等既有入口，其语义不得改变。只能签
    // 短凭据的精确历史读入口（[`capture_rollout_handle`]）用
    // [`has_usable_change_signal`] + [`history_file_form`] 双重闭门。
    let mut basic = FILE_BASIC_INFO::default();
    let change = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .ok()
    .map(|()| basic.ChangeTime as u64)
    .unwrap_or(0);
    let join = |hi, lo| (u64::from(hi) << 32) | u64::from(lo);
    let index = join(info.nFileIndexHigh, info.nFileIndexLow);
    let created = join(
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
    );
    if index == 0 || created == 0 {
        return Err(());
    }
    let stamp = FileStamp {
        identity: (info.dwVolumeSerialNumber, index),
        created,
        len: join(info.nFileSizeHigh, info.nFileSizeLow),
        modified: join(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        change,
    };
    Ok(stamp)
}

#[cfg(unix)]
fn file_stamp(file: &std::fs::File) -> Result<FileStamp, ()> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(|_| ())?;
    Ok(FileStamp {
        identity: (m.dev() as u32, m.ino()),
        created: m
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64),
        len: m.len(),
        modified: (m.mtime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.mtime_nsec() as u64),
        change: (m.ctime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.ctime_nsec() as u64),
    })
}

/// 精确读的签发策略（P1-4 P2 修正：UIA 短戳资格与 NQ 精确正文读取分离）。
///
/// `capture_rollout_handle` 同时服务两类消费者，收紧面必须分开：
///
/// * [`Self::UiaShortStamp`]：UIA/W4 需要**可短复核**的凭据。要求受支持文件形态
///   （本地固定 NTFS / unix ctime）与可用 ChangeTime，否则闭门——没有可信变更
///   信号就不能把长度 + 文件 ID 当短凭据。
/// * [`Self::FormalContentOnly`]：原生队列（NQ）只读正式水位/正文。它的契约是
///   「代际 + 双读 + 冻结前缀」，**不**依赖 ChangeTime，也不因卷非 NTFS 而拒绝；
///   语义与 P1-4 之前完全一致。该策略签发的戳只描述读取事实，W4 不得拿它做
///   短许可判据（`VerifiedHistoryStamp` 上的 `stamp_is_short_usable` 标记区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StampPolicy {
    UiaShortStamp,
    FormalContentOnly,
}

/// 一次精确历史读签发的短期只读凭据（P1-4）。
///
/// **不持久化、不序列化、不跨重启或重读复用。** 它只回答一个问题：
/// “刚才那次已经通过双读/读后/路径复核的精确读取，读到的到底是文件的哪个状态？”
/// W4 prepare/clear 在许可内直接拿这次读取返回的戳做 O(1) 元数据全等复查，
/// 而不是在精确读之后再另取一份基线戳（那会把校验之后、取戳之前的同长改写
/// 认成未变化）。
///
/// 绑定：
/// * `thread_id`：本次读取的 rollout `session_meta.id`；
/// * `path`：按索引解析并完成路径复核的 rollout 路径（钉句柄读取没有路径，
///   `None` 表示不可按路径复核）；
/// * `watermark`：同一次读取的完整持久水位（代际/长度/记录数/前缀摘要）；
/// * 文件身份、创建代际、读取长度、LastWrite 与 ChangeTime：同句柄首读前、
///   复读后以及路径复核一致才签发；
/// * `file_form`：签发时在**同一真实句柄**上验证过的受支持文件形态
///   （本地固定 NTFS 卷 / unix ctime 形态）。不属于白名单即不签发。
/// * `short_usable`：本戳是否具备 W4 短许可资格（`StampPolicy::UiaShortStamp`
///   签发为 true；`FormalContentOnly` 为 false，即使当前卷恰好受支持也不冒充）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedHistoryStamp {
    thread_id: String,
    path: Option<std::path::PathBuf>,
    watermark: FormalWatermark,
    file_identity: (u32, u64),
    file_created: u64,
    file_len: u64,
    last_write_time: u64,
    change_time: u64,
    file_form: HistoryFileForm,
    short_usable: bool,
}

impl VerifiedHistoryStamp {
    /// 测试/回环宿主替身：合成同读戳（无绑定路径；只能由覆写
    /// `verified_history_stamp_holds` 的合成 watcher 消费，绝不代表生产可复查）。
    #[cfg(any(test, feature = "uia-e2e"))]
    pub(crate) fn synthetic(watermark: FormalWatermark, change_time: u64) -> Self {
        Self {
            thread_id: watermark.session_meta_id.clone(),
            path: None,
            watermark,
            file_identity: (1, 1),
            file_created: 17,
            file_len: 0,
            last_write_time: 0,
            change_time,
            file_form: HistoryFileForm::synthetic(),
            short_usable: true,
        }
    }

    fn from_capture(
        watermark: FormalWatermark,
        stamp: &FileStamp,
        file_form: HistoryFileForm,
        policy: StampPolicy,
    ) -> Self {
        Self {
            thread_id: watermark.session_meta_id.clone(),
            path: None,
            watermark,
            file_identity: stamp.identity,
            file_created: stamp.created,
            file_len: stamp.len,
            last_write_time: stamp.modified,
            change_time: stamp.change,
            file_form,
            short_usable: policy == StampPolicy::UiaShortStamp,
        }
    }

    /// 路径复核通过后绑定路径；调用方必须先确认第二句柄元数据全等。
    fn bind_verified_path(&mut self, path: std::path::PathBuf) {
        self.path = Some(path);
    }

    pub(crate) fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn watermark(&self) -> &FormalWatermark {
        &self.watermark
    }

    /// 本次读取绑定的 rollout 路径；钉句柄读取为 `None`（不可按路径复核）。
    pub(crate) fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    pub(crate) fn change_time(&self) -> u64 {
        self.change_time
    }

    /// 旧式 `FormalFileStamp` 投影（不含 ChangeTime），仅供兼容/诊断；
    /// 短许可内**不得**拿它代替本凭据。
    pub(crate) fn formal_file_stamp(&self) -> FormalFileStamp {
        FormalFileStamp {
            file_identity: self.file_identity,
            file_created: self.file_created,
            file_len: self.file_len,
            modified_time: self.last_write_time,
        }
    }

    pub(crate) fn matches_watermark(&self, watermark: &FormalWatermark) -> bool {
        self.watermark == *watermark
    }

    /// 本戳是否具备 W4 短许可资格（只有 `StampPolicy::UiaShortStamp` 签发为真）。
    ///
    /// NQ 的 `FormalContentOnly` 读取也会产出 `VerifiedHistoryStamp`（携带同读
    /// 水位与元数据事实），但它**不是**短凭据：W4 侧必须先看本标记，false 即
    /// 按不可确认闭门，不得拿长度 + ID 冒充。
    pub(crate) fn is_short_usable(&self) -> bool {
        self.short_usable
    }

    fn matches_file_stamp(&self, current: &FileStamp) -> bool {
        self.file_identity == current.identity
            && self.file_created == current.created
            && self.file_len == current.len
            && self.last_write_time == current.modified
            && self.change_time == current.change
    }
}

/// 短许可内的 O(1) 元数据全等复查：**不读正文、不枚举、不持锁**。
///
/// 要求路径仍与戳绑定路径一致、文件仍可打开、文件形态仍与签发时一致且属
/// 受支持白名单（本地固定 NTFS / unix ctime 形态），且全部元数据（含
/// ChangeTime）与同读凭据逐项相等。任一不满足即 false，调用方零写。
pub(crate) fn verified_history_stamp_holds_at_path(
    stamp: &VerifiedHistoryStamp,
    mapped_path: &std::path::Path,
) -> bool {
    let Some(bound) = stamp.path.as_deref() else {
        return false;
    };
    if bound != mapped_path {
        return false;
    }
    let Ok(file) = std::fs::File::open(mapped_path) else {
        return false;
    };
    let Ok(current) = file_stamp(&file) else {
        return false;
    };
    let form = history_file_form(&file, &current).ok();
    // 双保险：绑定戳签发时已验过形态；当前形态若不再属于受支持白名单、与签发
    // 形态不一致或取不到变更信号，也必须闭门（不得退回长度 + ID 比对）。
    verified_history_stamp_holds_with_form(stamp, current, form)
}

/// 短复核的纯判定核心：短资格 + 元数据全等 + 形态与签发时一致。
///
/// `short_usable == false`（NQ `FormalContentOnly` 读取产生的戳）一律 false：
/// 那些戳只证明"读取事实"，不构成 W4 短凭据。测试可注入合成形态，不用真实
/// 网络盘/FAT32 卷。
fn verified_history_stamp_holds_with_form(
    stamp: &VerifiedHistoryStamp,
    current: FileStamp,
    current_form: Option<HistoryFileForm>,
) -> bool {
    stamp.is_short_usable()
        && has_usable_change_signal(&current).is_ok()
        && current_form == Some(stamp.file_form)
        && stamp.matches_file_stamp(&current)
}

/// 生产短复核：按线程做一次**无等待**只读索引映射点查，再做元数据全等复查。
///
/// 索引被锁/映射改指/线程消失/元数据不可用/任一字段不等 → false（闭门）。
/// 不使用默认 1000ms busy 等待，避免写许可或事务内被 SQLite 阻塞。
#[cfg(windows)]
pub(crate) fn verified_history_stamp_holds(stamp: &VerifiedHistoryStamp) -> bool {
    let Some(bound) = stamp.path.as_deref() else {
        return false;
    };
    match thread_rollout_path_nowait(&stamp.thread_id) {
        Ok(mapped) if mapped == bound => verified_history_stamp_holds_at_path(stamp, &mapped),
        _ => false,
    }
}

/// 首读 + 同句柄复读 + 解析 + 读后句柄戳复核的共用核心（**不重开路径**）。
///
/// P1-4：这里的严格形态门**只对 `StampPolicy::UiaShortStamp` 生效**。
/// 原生队列（NQ）的正式水位/精确正文读取沿用 `FormalContentOnly`：其契约是
/// 「代际 + 双读 + 冻结前缀」，不依赖 ChangeTime，也不因卷非 NTFS 而拒绝，
/// 语义与 P1-4 之前完全一致。底层 `file_stamp` 仍可报告 `change == 0`。
fn capture_rollout_handle(
    file: &mut std::fs::File,
    stamp: &FileStamp,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut file_form = None;
    if policy == StampPolicy::UiaShortStamp {
        // 短凭据资格：必须同时具备可信变更信号与受支持文件形态。
        has_usable_change_signal(stamp)?;
        file_form = Some(history_file_form(file, stamp).map_err(|_| ())?);
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    let mut bytes = Vec::new();
    (&mut *file)
        .take(stamp.len)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 != stamp.len {
        return Err(());
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    let mut buffer = [0u8; 32 * 1024];
    for chunk in bytes.chunks(buffer.len()) {
        file.read_exact(&mut buffer[..chunk.len()])
            .map_err(|_| ())?;
        if buffer[..chunk.len()] != *chunk {
            return Err(());
        }
    }
    let (session_meta_id, visible, exact_users, exact_user, file_len, record_count) =
        parse_complete_records(&bytes, baseline)?;
    let after = file_stamp(file)?;
    if after != *stamp {
        return Err(());
    }
    if policy == StampPolicy::UiaShortStamp {
        // 形态在同一次读取的后置戳上再验一次：读期间若卷被替换/重定向，
        // 前验通过也不代表后验仍属受支持形态。
        file_form = Some(history_file_form(file, &after).map_err(|_| ())?);
    }
    let watermark = FormalWatermark {
        file_identity: stamp.identity,
        file_created: stamp.created,
        session_meta_id,
        file_len: file_len as u64,
        record_count,
        prefix_sha256: Sha256::digest(&bytes[..file_len]).into(),
    };
    Ok(ExactFormalSnapshot {
        stamp: VerifiedHistoryStamp::from_capture(
            watermark.clone(),
            stamp,
            file_form.unwrap_or_else(HistoryFileForm::unverified_for_content_only),
            policy,
        ),
        watermark,
        visible,
        exact_users,
        exact_user,
        complete: file_len as u64 == stamp.len,
        file_identity: stamp.identity,
        file_len: file_len as u64,
    })
}

/// 首次读取与复读共用一个句柄和首次测得的固定长度。路径复核的第二句柄不读正文。
///
/// P1-4：返回的快照携带**同一次读取**得到的 [`VerifiedHistoryStamp`]。首读前、
/// 同句柄复读后与路径第二句柄三处元数据全等才签发（含 ChangeTime；后者由
/// [`StampPolicy`] 决定是否强制）；任一不一致或元数据不可用即 `Err(())`
/// （闭门），调用方不需要也不得再另取基线戳。
///
/// `policy` 区分两类消费者：UIA 短戳入口用 [`StampPolicy::UiaShortStamp`]，
/// NQ 正式水位/正文读取用 [`StampPolicy::FormalContentOnly`]（语义与 P1-4 前一致）。
fn capture_rollout_with(
    path: &std::path::Path,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    let mut file = std::fs::File::open(path).map_err(|_| ())?;
    let stamp = file_stamp(&file)?;
    // 过大的记录也不是排除证据；保留该索引项为不可读，不无界分配内存。
    if stamp.len > 128 * 1024 * 1024
        || baseline.is_some_and(|b| {
            b.file_identity != stamp.identity
                || b.file_created != stamp.created
                || b.file_len > stamp.len
        })
    {
        return Err(());
    }
    let mut captured = capture_rollout_handle(&mut file, &stamp, baseline, policy)?;
    let path_file = std::fs::File::open(path).map_err(|_| ())?;
    if file_stamp(&file)? != stamp || file_stamp(&path_file)? != stamp {
        return Err(());
    }
    // 路径第二句柄复核通过，才把“索引映射到的路径”写入同读戳。
    captured.stamp.bind_verified_path(path.to_path_buf());
    Ok(captured)
}

/// 既有两参入口：NQ/通用精确读取语义（`FormalContentOnly`）。
///
/// 不强制 UIA 短凭据的卷/形态门；水位、双读、读后戳复核、路径复核语义与
/// P1-4 之前完全一致。W4 短许可**不得**消费本入口签发的戳（其
/// `is_short_usable()` 为 false）。
fn capture_rollout(
    path: &std::path::Path,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    capture_rollout_with(path, baseline, StampPolicy::FormalContentOnly)
}

type ParsedRecords = (
    String,
    Vec<ContentFingerprint>,
    Vec<ExactUserRecord>,
    Vec<NonBlankDigest>,
    usize,
    u64,
);

fn parse_complete_records(
    bytes: &[u8],
    baseline: Option<&FormalWatermark>,
) -> Result<ParsedRecords, ()> {
    use sha2::{Digest, Sha256};
    let mut visible = Vec::new();
    let mut exact_user = Vec::new();
    let mut exact_users = Vec::new();
    let mut session_meta_id: Option<String> = None;
    let mut end = 0;
    let mut count = 0;
    let mut checked_baseline = baseline.is_none();
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if line.last() != Some(&b'\n') {
            break;
        }
        end += line.len();
        if !line.iter().all(u8::is_ascii_whitespace) {
            let value: serde_json::Value = serde_json::from_slice(line).map_err(|_| ())?;
            count += 1;
            let kind = value.get("type").and_then(|v| v.as_str()).ok_or(())?;
            let payload = value.get("payload");
            if kind == "response_item" && !payload.is_some_and(serde_json::Value::is_object) {
                return Err(());
            }
            if count == 1 {
                if kind != "session_meta" {
                    return Err(());
                }
                session_meta_id = Some(
                    payload
                        .and_then(|v| v.get("id"))
                        .and_then(|v| v.as_str())
                        .filter(|id| !id.trim().is_empty())
                        .ok_or(())?
                        .into(),
                );
            } else if kind == "session_meta" {
                return Err(());
            } else if let Some(payload) = payload {
                let role = record_role(kind, payload)?;
                let text = role.and_then(|_| message_text_of(payload));
                let tombstone = role == Some(ContentRole::User)
                    && text.as_deref().is_some_and(|s| {
                        s.starts_with(crate::monitor::codex_parser::CODEX_TURN_ABORTED_MARKER)
                    });
                // 既有墓碑切断可见段、不是正式用户消息。若出现在追加段，纯文本前缀
                // 不能区分系统墓碑与同文用户消息。拒绝核对，不把它删掉来凑唯一增量。
                if tombstone && baseline.is_some() && checked_baseline {
                    return Err(());
                }
                if role == Some(ContentRole::User) && !tombstone && checked_baseline {
                    let plain = exact_user_text(payload);
                    exact_users.push(ExactUserRecord {
                        record_end: end as u64,
                        digest: plain.as_deref().map(exact_text_hash),
                    });
                    if let Some(fp) = plain.as_deref().and_then(NonBlankDigest::of_text) {
                        exact_user.push(fp);
                    }
                }
                if tombstone {
                    visible.push(ContentFingerprint::uncertain(ContentRole::User));
                } else if is_question_boundary(kind, payload) {
                    visible.push(ContentFingerprint::boundary());
                } else if kind == "response_item"
                    && payload.get("type").and_then(|v| v.as_str()) == Some("message")
                    && payload.get("questions").is_some()
                {
                    // 有字段不等于有合法卡。不能丢正文后把这一位置当成确定断点。
                    if let Some(role) = role {
                        visible.push(ContentFingerprint::uncertain(role));
                    }
                } else if let Some(role) = role {
                    let fp = text
                        .as_deref()
                        .and_then(|text| ContentFingerprint::of_message(role, text));
                    visible.push(fp.unwrap_or_else(|| ContentFingerprint::uncertain(role)));
                }
            }
        }
        if let Some(b) = baseline.filter(|b| b.file_len == end as u64) {
            let hash: [u8; 32] = Sha256::digest(&bytes[..end]).into();
            if count != b.record_count
                || hash != b.prefix_sha256
                || session_meta_id.as_deref() != Some(b.session_meta_id.as_str())
            {
                return Err(());
            }
            checked_baseline = true;
        }
    }
    if !checked_baseline {
        return Err(());
    }
    Ok((
        session_meta_id.ok_or(())?,
        visible,
        exact_users,
        exact_user,
        end,
        count,
    ))
}

fn record_role(kind: &str, payload: &serde_json::Value) -> Result<Option<ContentRole>, ()> {
    if kind != "response_item" {
        return Ok(None);
    }
    if payload.get("type").and_then(|v| v.as_str()).ok_or(())? != "message" {
        return Ok(None);
    }
    match payload.get("role").and_then(|v| v.as_str()) {
        Some("user") => Ok(Some(ContentRole::User)),
        Some("assistant")
            if payload.get("phase").and_then(|v| v.as_str()) != Some("commentary") =>
        {
            Ok(Some(ContentRole::Assistant))
        }
        Some("assistant" | "developer" | "system") => Ok(None),
        // 缺失、非法或不认识的角色不能证明该条不是第二条用户消息。
        _ => Err(()),
    }
}

fn is_question_boundary(kind: &str, payload: &serde_json::Value) -> bool {
    let payload_type = payload.get("type").and_then(|v| v.as_str());
    let known_name = |name: &str| {
        matches!(
            name,
            "request_user_input"
                | "request_user_input_v2"
                | "requestUserInput"
                | "ask_user_question"
        )
    };
    if kind == "response_item" && payload_type == Some("function_call") {
        // 已知名称在参数损坏时仍是结构边界。未知名称使用与既有问答卡同一纯解析器，
        // 只有完整的 question/options/label 形态才算边界。
        return payload
            .get("name")
            .and_then(|v| v.as_str())
            .is_some_and(known_name)
            || payload
                .get("arguments")
                .and_then(|v| v.as_str())
                .is_some_and(|arguments| {
                    crate::inject::question::parse_questions(arguments).is_some()
                });
    }
    matches!(kind, "response_item" | "event_msg") && payload_type.is_some_and(known_name)
        || (kind == "response_item"
            && payload_type == Some("message")
            && payload.get("questions").is_some()
            && crate::inject::question::parse_questions(&payload.to_string()).is_some())
}

fn exact_user_text(payload: &serde_json::Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let parts = content.as_array()?;
    if parts.is_empty() {
        return None;
    }
    let mut text = String::new();
    for part in parts {
        if !matches!(
            part.get("type").and_then(|v| v.as_str()),
            Some("input_text" | "text")
        ) {
            return None;
        }
        text.push_str(part.get("text")?.as_str()?);
    }
    Some(text)
}

#[cfg(windows)]
fn thread_rollout_path(thread_id: &str) -> Result<std::path::PathBuf, ()> {
    let home = dirs::home_dir().ok_or(())?;
    thread_rollout_path_with(&home.join(".codex"), thread_id, None)
}

/// 无等待索引映射点查（P1-4 短许可内用）：`busy_timeout(0)`，锁忙立即失败。
#[cfg(windows)]
fn thread_rollout_path_nowait(thread_id: &str) -> Result<std::path::PathBuf, ()> {
    let home = dirs::home_dir().ok_or(())?;
    thread_rollout_path_with(
        &home.join(".codex"),
        thread_id,
        Some(std::time::Duration::ZERO),
    )
}

/// 索引映射点查核心：显式 codex 根，便于测试只碰临时目录。
#[cfg(windows)]
fn thread_rollout_path_with(
    codex_root: &std::path::Path,
    thread_id: &str,
    busy_timeout: Option<std::time::Duration>,
) -> Result<std::path::PathBuf, ()> {
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(codex_root);
    let conn = match busy_timeout {
        None => crate::monitor::sqlite::open_readonly_with_timeout(&roots.state_db),
        Some(timeout) => open_readonly_timeout(&roots.state_db, timeout),
    }
    .ok_or(())?;
    let path: String = conn
        .query_row(
            "SELECT rollout_path FROM threads WHERE id = ?1",
            [thread_id],
            |r| r.get(0),
        )
        .map_err(|_| ())?;
    Ok(path.into())
}

/// 只读打开工具数据库并设置显式 busy 预算（`ZERO` = 不等待）。
#[cfg(windows)]
fn open_readonly_timeout(
    path: &std::path::Path,
    timeout: std::time::Duration,
) -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(timeout);
    Some(conn)
}

#[cfg(windows)]
/// 只读文件戳查询：按线程解析 rollout 路径后打开同一文件，仅取
/// `GetFileInformationByHandle` 元数据（不读正文、不遍历、不持 DB 事务）。
///
/// 读不到（无索引/无路径/打开失败/元数据不可用）返回 `None`；调用方必须
/// 按“代际不可确认”处理并零写。
pub(crate) fn formal_watermark_stamp(thread_id: &str) -> Option<FormalFileStamp> {
    let path = thread_rollout_path(thread_id).ok()?;
    let file = std::fs::File::open(path).ok()?;
    let stamp = file_stamp(&file).ok()?;
    if stamp.identity.0 == 0 || stamp.identity.1 == 0 || stamp.created == 0 {
        return None;
    }
    Some(FormalFileStamp {
        file_identity: stamp.identity,
        file_created: stamp.created,
        file_len: stamp.len,
        modified_time: stamp.modified,
    })
}

#[cfg(windows)]
pub(crate) fn read_exact_formal_snapshot(thread_id: &str) -> Result<ExactFormalSnapshot, ()> {
    read_thread_capture(thread_id, None)
}

/// NQ 定位器专用：从**绑定路径**读完整正式快照，不按 thread_id 重解析索引。
#[cfg(windows)]
pub(crate) fn read_exact_formal_snapshot_at(
    path: &std::path::Path,
    thread_id: &str,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    // NQ 正式水位：沿用 P1-4 之前的契约，不引入 UIA 短凭据的卷/形态门。
    read_complete_thread_capture(path, thread_id, None, StampPolicy::FormalContentOnly)
}

#[cfg(all(test, windows))]
static PARENT_SNAPSHOT_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(all(test, windows))]
static PARENT_BUSY_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, windows))]
pub(crate) fn reset_parent_read_call_counters() {
    use std::sync::atomic::Ordering;
    PARENT_SNAPSHOT_CALLS.store(0, Ordering::SeqCst);
    PARENT_BUSY_CALLS.store(0, Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn parent_read_call_counts() -> (usize, usize) {
    use std::sync::atomic::Ordering;
    (
        PARENT_SNAPSHOT_CALLS.load(Ordering::SeqCst),
        PARENT_BUSY_CALLS.load(Ordering::SeqCst),
    )
}

/// NQ 定位器专用：从**已验证 `FileId` 的钉句柄**读完整正式快照。
///
/// 零二次按路径打开：同一句柄完成首读、复读、解析与读后句柄戳复核；钉句柄
/// 无 `FILE_SHARE_DELETE`，读期间路径不可替换。
#[cfg(windows)]
pub(crate) fn read_exact_formal_snapshot_from_file(
    file: &mut std::fs::File,
    expected_file_id: (u64, u64),
    thread_id: &str,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(test, windows))]
    PARENT_SNAPSHOT_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let stamp = file_stamp(file)?;
    if (u64::from(stamp.identity.0), stamp.identity.1) != expected_file_id {
        return Err(());
    }
    // 过大的记录也不是排除证据；不无界分配内存。
    if stamp.len > 128 * 1024 * 1024 {
        return Err(());
    }
    // NQ 正式水位：沿用 P1-4 之前的契约（代际 + 双读 + 冻结前缀），
    // 不引入 UIA 短凭据的卷/形态门。
    let captured = capture_rollout_handle(file, &stamp, None, StampPolicy::FormalContentOnly)?;
    // 半行可能是提交前已开始的记录，不能用于建立基线或声称追加已结束。
    if !captured.complete || captured.watermark.session_meta_id != thread_id {
        return Err(());
    }
    Ok(captured)
}

/// NQ 定位器专用：从**绑定路径**按冻结水位读追加段，不按 thread_id 重解析索引。
#[cfg(windows)]
pub(crate) fn read_exact_formal_append_at(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    // NQ 正式水位：沿用 P1-4 之前的契约，不引入 UIA 短凭据的卷/形态门。
    read_complete_thread_capture(
        path,
        &baseline.session_meta_id,
        Some(baseline),
        StampPolicy::FormalContentOnly,
    )
}

/// NQ 定位器专用：只读绑定路径的文件戳（`GetFileInformationByHandle`）。
#[cfg(windows)]
pub(crate) fn formal_watermark_stamp_at(path: &std::path::Path) -> Option<FormalFileStamp> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    let file = std::fs::File::open(path).ok()?;
    let stamp = file_stamp(&file).ok()?;
    if stamp.identity.0 == 0 || stamp.identity.1 == 0 || stamp.created == 0 {
        return None;
    }
    Some(FormalFileStamp {
        file_identity: stamp.identity,
        file_created: stamp.created,
        file_len: stamp.len,
        modified_time: stamp.modified,
    })
}

/// 跨重启按持久化水位复核。返回的 exact_users 仅含新增完整记录。
#[cfg(windows)]
pub(crate) fn read_exact_formal_append(
    baseline: &FormalWatermark,
) -> Result<ExactFormalSnapshot, ()> {
    read_thread_capture(&baseline.session_meta_id, Some(baseline))
}

#[cfg(windows)]
fn read_thread_capture(
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    let path = thread_rollout_path(thread_id)?;
    // UIA watcher 入口（`RolloutFileWatcher` / W4）：短戳必须过严格形态门。
    let captured =
        read_complete_thread_capture(&path, thread_id, baseline, StampPolicy::UiaShortStamp)?;
    if thread_rollout_path(thread_id)? != path {
        return Err(());
    }
    Ok(captured)
}

#[cfg(any(windows, test))]
fn read_complete_thread_capture(
    path: &std::path::Path,
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    let captured = capture_rollout_with(path, baseline, policy)?;
    // 半行可能是提交前已开始的记录，不能用于建立基线或声称追加已结束。
    if !captured.complete || captured.watermark.session_meta_id != thread_id {
        return Err(());
    }
    Ok(captured)
}

/// 用显式夹具路径复用生产快照核验，不查询 Codex 索引或用户目录。
///
/// `native-queue-e2e` 回环宿主（非 `cfg(test)`）也必须复用同一快照核，
/// 只把「rollout 路径来源」换成显式夹具，不允许复制一份解析逻辑。
///
/// 夹具走 [`StampPolicy::UiaShortStamp`]：UIA 内联测试用它产出可短复核的戳；
/// NQ 测试只消费 `.watermark`（短戳资格不影响水位语义）。真实 NQ 生产读链
/// 不经过本入口（见 `read_exact_formal_snapshot_at/_from_file`）。
#[cfg(any(test, all(windows, feature = "native-queue-e2e")))]
pub(crate) fn read_exact_formal_fixture(
    path: &std::path::Path,
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    read_complete_thread_capture(path, thread_id, baseline, StampPolicy::UiaShortStamp)
}

// ============================================================
// 原生队列：只读正式历史追加段事件归类（契约 §2.4）
//
// 与既有 `read_exact_formal_append` 的区别：旧函数只回答「追加段里有哪些
// 精确匹配的用户记录」，失败一律 `Err(())`；本组纯解析核把追加段逐条归为
// 用户消息 / 中止标记 / 正式助手回复 / 回合开始 / 回合完成 / 损坏记录，并把
// 「文件换代 / 前缀改写 / 尾部半行」区分成显式错误，供 T2 只读升级做
// 「保持 / observed / replied / unknown」四向判定。
//
// 只记录「记录结束位置」与纯文本摘要，不保留正文；非纯文本/空文本用户记录
// 仍计一条（`digest = None`），绝不与纯文本载荷误配。
// ============================================================

/// 追加段读取的显式失败原因（契约 §2.4）。
///
/// * [`GenerationChanged`](Self::GenerationChanged)：文件身份/创建代际变化、
///   长度回退或读不到——必须转 `unknown`，绝不当成「无新增」；
/// * [`PrefixMismatch`](Self::PrefixMismatch)：冻结前缀的记录数/SHA-256/首行
///   `session_meta.id` 不符，或出现重复 `session_meta`——必须转 `unknown`。
///
/// 末尾未以换行结束的半行（正在写入）不是读取失败：[`FormalTurnAppend`] 仍返回
/// 同一次已验证读取的完整前缀与已读字节，由调用方先复核既有观察锚再决定维持
/// 当前阶段（见 [`FormalTurnAppend::tail_incomplete`]）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormalAppendError {
    GenerationChanged,
    PrefixMismatch,
}

/// 追加段中一条已归类事件（位置 = 该记录含换行符后的字节结束位置）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormalTurnEvent {
    /// `response_item` + `message` + `role="user"`，且不是中止墓碑。
    /// `digest` 仅对纯文本正文计算；非纯文本/空文本为 `None`（仍算一条用户消息）。
    UserMessage {
        record_end: u64,
        digest: Option<[u8; 32]>,
    },
    /// 中止墓碑：`role="user"` 且正文以 `CODEX_TURN_ABORTED_MARKER` 开头，
    /// 或 `event_msg` 类型属于 `turn_aborted` / `task_failed` / `task_interrupted`。
    AbortedMarker { record_end: u64 },
    /// 正式助手回复：`role="assistant"`、非 commentary、正文 trim 非空。
    FormalAssistantReply { record_end: u64 },
    /// `event_msg` + `task_started`。
    TurnStarted {
        record_end: u64,
        turn_id: Option<String>,
    },
    /// `event_msg` + `task_complete`。
    TurnComplete {
        record_end: u64,
        turn_id: Option<String>,
    },
    /// 无法归类（损坏 JSON、缺失/未知 `role`、`response_item` 非对象 payload）：
    /// 调用方必须保守转 `unknown`。
    MalformedRecord { record_end: u64 },
}

/// 一次只读正式历史追加段的归类结果（只含冻结水位之后的新增记录）。
///
/// 事件、记录末尾偏移、前缀摘要与可证回合 ID 全部来自**同一次**已验证读取：
/// `bytes` 是本次通过文件身份/创建代际/双次内容复读与冻结前缀复核的完整字节，
/// 调用方不得再按路径二次打开文件重算摘要。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormalTurnAppend {
    pub events: Vec<FormalTurnEvent>,
    /// 同一次已验证读取的完整字节（已通过冻结前缀与双句柄复核）。
    bytes: Vec<u8>,
    /// 末尾存在未以换行结束的半行（正在写入）。
    incomplete_tail: bool,
}

#[cfg(any(windows, test))]
impl FormalTurnAppend {
    /// 尾部半行：本次读取停在正在写入的记录中断处，调用方须先复核既有观察锚，
    /// 通过后维持当前阶段。
    pub(crate) fn tail_incomplete(&self) -> bool {
        self.incomplete_tail
    }

    /// 本次已验证读取的字节总数（NQ 追加证据 DTO 的 `sample_len`）。
    pub(crate) fn sample_len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// 最后一条完整记录（含换行）之后的字节位置；末尾半行不计入。
    pub(crate) fn last_complete_end(&self) -> u64 {
        if !self.incomplete_tail {
            return self.bytes.len() as u64;
        }
        // 半行形态：取最后一个换行之后的位置；没有换行说明前缀本身不可信
        // （基线要求以换行结束），保守返回 0。
        self.bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|index| index as u64 + 1)
            .unwrap_or(0)
    }

    /// 本次已验证读取内 `[0, end)` 的字节 SHA-256 hex。
    ///
    /// `end` 超出已读长度、不是完整记录边界（末字节非换行）或为 0 → `None`
    /// （位置不可证；调用方保守处理）。
    pub(crate) fn prefix_digest_through(&self, end: u64) -> Option<String> {
        use sha2::{Digest, Sha256};
        let end = usize::try_from(end).ok()?;
        if end == 0 || end > self.bytes.len() || self.bytes[end - 1] != b'\n' {
            return None;
        }
        Some(
            Sha256::digest(&self.bytes[..end])
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }
}

/// 读取批准线程 A 的正式 rollout 追加段并归类（生产路径；只读，零越界）。
///
/// 只解析 `baseline.session_meta_id` 对应文件；`file_identity`/`file_created`
/// 变化、长度回退或文件不可读 → [`FormalAppendError::GenerationChanged`]；
/// 冻结前缀不复核通过或出现重复 `session_meta` → [`FormalAppendError::PrefixMismatch`]。
/// 末尾半行不算失败：结果里带 [`FormalTurnAppend::tail_incomplete`]，由调用方在
/// 锚复核之后维持当前阶段。
#[cfg(windows)]
pub(crate) fn read_formal_turn_append(
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    let path = thread_rollout_path(&baseline.session_meta_id)
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let append = read_formal_turn_append_at(&path, baseline)?;
    // 与既有双句柄核验同纪律：路径二次解析不一致 = 代际不可确认。
    let resolved = thread_rollout_path(&baseline.session_meta_id)
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    if resolved != path {
        return Err(FormalAppendError::GenerationChanged);
    }
    Ok(append)
}

/// 用显式夹具路径复用同一个追加段解析核（测试与 `native-queue-e2e` 回环宿主）。
#[cfg(any(test, all(windows, feature = "native-queue-e2e")))]
pub(crate) fn read_formal_turn_append_fixture(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    read_formal_turn_append_at(path, baseline)
}

/// 追加段读取 + 双次内容复读 + 归类（生产/夹具共用）。
///
/// * 首句柄只认冻结代际（身份/创建时间/长度下界）；
/// * 读满首句柄长度后按块复读，内容变化 → 代际不可确认；
/// * 第二次打开同一路径复核身份/创建时间（**允许文件继续增长**：并发追加
///   不影响本次已读前缀），路径被替换/截短 → 代际不可确认；
/// * 解析核只归类 `baseline.file_len` 之后的完整记录；末尾半行以
///   [`FormalTurnAppend::tail_incomplete`] 标记（不丢弃同一次读取的字节）。
#[cfg(any(windows, test))]
pub(crate) fn read_formal_turn_append_at(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    let mut file = std::fs::File::open(path).map_err(|_| FormalAppendError::GenerationChanged)?;
    let (append, stamp) = read_formal_turn_append_handle(&mut file, baseline)?;
    // 兼容旧的显式路径入口：再按路径开第二句柄确认未被替换/截短。
    let path_file = std::fs::File::open(path).map_err(|_| FormalAppendError::GenerationChanged)?;
    let latest = file_stamp(&path_file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if latest.identity != stamp.identity
        || latest.created != stamp.created
        || latest.len < stamp.len
    {
        return Err(FormalAppendError::GenerationChanged);
    }
    Ok(append)
}

/// NQ 定位器专用：从**已验证句柄**读正式追加段。
///
/// 同一句柄完成身份/创建代际核验、首读、同句柄复读与读后戳复核；因
/// `BoundRolloutFile` 持无 `FILE_SHARE_DELETE` 句柄，读期间路径不可替换。
#[cfg(windows)]
pub(crate) fn read_formal_turn_append_from_file(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    read_formal_turn_append_handle(file, baseline).map(|(append, _)| append)
}

/// 追加段读取的预算拒绝（R6 §7：事件数 / 单行 / 总记录上限）。
///
/// 与 [`FormalAppendError`] 分开，避免改变既有消费方的两向判定语义。预算只由
/// NQ 专用入口（[`read_formal_turn_append_from_file_limited`]）开启，既有
/// UIA/delivery 入口保持无 NQ 上限。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormalTurnAppendLimitError {
    Append(FormalAppendError),
    /// 事件数、单行字节或完整记录总数越过 NQ 上限：整次拒绝，无部分结果。
    LimitExceeded,
}

#[cfg(any(windows, test))]
impl From<FormalAppendError> for FormalTurnAppendLimitError {
    fn from(error: FormalAppendError) -> Self {
        Self::Append(error)
    }
}

/// NQ 追加段预算（R6 §7）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct AppendBudgets {
    max_events: usize,
    max_record_bytes: usize,
    max_records: u64,
}

/// NQ 定位器专用（bounded）：从**已验证句柄**读正式追加段，并在解析循环内执行
/// 事件数预算（`max_events`）。遇第 `max_events + 1` 个事件立即 `LimitExceeded`，
/// **不**保留前 `max_events` 项假装完整。
#[cfg(windows)]
pub(crate) fn read_formal_turn_append_from_file_limited(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
    max_events: usize,
) -> Result<FormalTurnAppend, FormalTurnAppendLimitError> {
    read_formal_turn_append_handle_impl(
        file,
        baseline,
        Some(AppendBudgets {
            max_events,
            max_record_bytes: MAX_APPEND_RECORD_BYTES,
            max_records: MAX_APPEND_RECORD_COUNT,
        }),
    )
    .map(|(append, _)| append)
}

/// 首读 + 同句柄复读 + 解析 + 读后复核的共用核心（返回首次句柄戳供路径复核）。
#[cfg(any(windows, test))]
fn read_formal_turn_append_handle(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
) -> Result<(FormalTurnAppend, FileStamp), FormalAppendError> {
    read_formal_turn_append_handle_impl(file, baseline, None).map_err(|error| match error {
        FormalTurnAppendLimitError::Append(error) => error,
        // 无预算入口不会触发该分支；保守归前缀不可证。
        FormalTurnAppendLimitError::LimitExceeded => FormalAppendError::PrefixMismatch,
    })
}

#[cfg(any(windows, test))]
fn read_formal_turn_append_handle_impl(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
    budgets: Option<AppendBudgets>,
) -> Result<(FormalTurnAppend, FileStamp), FormalTurnAppendLimitError> {
    use std::io::{Read, Seek, SeekFrom};

    file.seek(SeekFrom::Start(0))
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let stamp = file_stamp(file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if stamp.identity != baseline.file_identity || stamp.created != baseline.file_created {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    if stamp.len < baseline.file_len || stamp.len > 128 * 1024 * 1024 {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    let mut bytes = Vec::new();
    (&mut *file)
        .take(stamp.len)
        .read_to_end(&mut bytes)
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    if bytes.len() as u64 != stamp.len {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let mut buffer = [0u8; 32 * 1024];
    for chunk in bytes.chunks(buffer.len()) {
        file.read_exact(&mut buffer[..chunk.len()])
            .map_err(|_| FormalAppendError::GenerationChanged)?;
        if buffer[..chunk.len()] != *chunk {
            return Err(FormalAppendError::GenerationChanged.into());
        }
    }
    let parsed = parse_formal_turn_append_limited(&bytes, baseline, budgets)?;
    let latest = file_stamp(file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if latest.identity != stamp.identity
        || latest.created != stamp.created
        || latest.len < stamp.len
    {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    Ok((
        FormalTurnAppend {
            events: parsed.events,
            bytes,
            incomplete_tail: parsed.incomplete_tail,
        },
        stamp,
    ))
}

/// 逐行解析的中间产物：已归类事件 + 尾部半行标记。
#[cfg(any(windows, test))]
struct ParsedFormalTurnAppend {
    events: Vec<FormalTurnEvent>,
    incomplete_tail: bool,
}

/// 追加段单行原始字节上限（R6 §7：2 MiB）。
#[cfg(any(windows, test))]
const MAX_APPEND_RECORD_BYTES: usize = 2 * 1024 * 1024;
/// 追加段完整记录总数上限（R6 §7：1,000,000）。
#[cfg(any(windows, test))]
const MAX_APPEND_RECORD_COUNT: u64 = 1_000_000;

/// 逐行解析完整记录（可选 NQ 预算）：冻结前缀逐项复核，追加段逐条归类。
///
/// 尾部半行不返回错误（锚复核需要同一次读取的字节），以 `incomplete_tail` 标记
/// 停止解析；半行落在冻结前缀内仍按前缀不可信拒绝。`budgets` 为 `None` 时保持
/// 既有 UIA/delivery 语义（无 NQ 单行/记录/事件上限）；NQ 入口启用全部预算，
/// 均在计数/分配前判定，越限整次拒绝。
#[cfg(any(windows, test))]
fn parse_formal_turn_append_limited(
    bytes: &[u8],
    baseline: &FormalWatermark,
    budgets: Option<AppendBudgets>,
) -> Result<ParsedFormalTurnAppend, FormalTurnAppendLimitError> {
    let mut events = Vec::new();
    let mut end = 0usize;
    let mut count = 0u64;
    let mut session_meta_id: Option<String> = None;
    let mut checked_baseline = false;
    let mut incomplete_tail = false;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if line.last() != Some(&b'\n') {
            // 末尾半行：正在写入。锚复核由调用方用同一次读取的字节完成；
            // 若半行落在冻结前缀内，说明冻结水位本身不是完整记录边界 → 前缀不可信。
            if end as u64 >= baseline.file_len {
                incomplete_tail = true;
                break;
            }
            return Err(FormalAppendError::PrefixMismatch.into());
        }
        if let Some(budgets) = budgets {
            if checked_baseline && line.len() > budgets.max_record_bytes {
                // 单行越限：仅对追加段拒绝整次（冻结前缀已由 SHA-256 校验，可能含历史大图/长输出）。
                return Err(FormalTurnAppendLimitError::LimitExceeded);
            }
        }
        end += line.len();
        let blank = line.iter().all(u8::is_ascii_whitespace);
        if !blank {
            count += 1;
            if budgets.is_some_and(|budgets| count > budgets.max_records) {
                return Err(FormalTurnAppendLimitError::LimitExceeded);
            }
            if !checked_baseline
                && count > 1
                && budgets.is_some_and(|budgets| line.len() > budgets.max_record_bytes)
            {
                if end as u64 == baseline.file_len {
                    verify_formal_prefix(bytes, end, count, session_meta_id.as_deref(), baseline)?;
                    checked_baseline = true;
                    continue;
                }
                if end as u64 > baseline.file_len {
                    return Err(FormalAppendError::PrefixMismatch.into());
                }
                continue;
            }
            let value: serde_json::Value = match serde_json::from_slice(line) {
                Ok(value) => value,
                Err(_) => {
                    if !checked_baseline {
                        // 冻结前缀无法复核 = 前缀改写，不是「可归类的坏记录」。
                        return Err(FormalAppendError::PrefixMismatch.into());
                    }
                    if event_budget_reached(&events, budgets) {
                        return Err(FormalTurnAppendLimitError::LimitExceeded);
                    }
                    events.push(FormalTurnEvent::MalformedRecord {
                        record_end: end as u64,
                    });
                    continue;
                }
            };
            let kind = value.get("type").and_then(|v| v.as_str());
            let payload = value.get("payload");
            if count == 1 {
                if kind != Some("session_meta") {
                    return Err(FormalAppendError::PrefixMismatch.into());
                }
                session_meta_id = payload
                    .and_then(|p| p.get("id"))
                    .and_then(|v| v.as_str())
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_string);
                if session_meta_id.is_none() {
                    return Err(FormalAppendError::PrefixMismatch.into());
                }
            } else if kind == Some("session_meta") {
                // 重复 session_meta：契约 §2.4 前缀代际不复核。
                return Err(FormalAppendError::PrefixMismatch.into());
            }
            if !checked_baseline {
                if end as u64 == baseline.file_len {
                    verify_formal_prefix(bytes, end, count, session_meta_id.as_deref(), baseline)?;
                    checked_baseline = true;
                    continue;
                }
                if end as u64 > baseline.file_len {
                    // 冻结水位不是记录边界。
                    return Err(FormalAppendError::PrefixMismatch.into());
                }
                continue;
            }
            if let Some(event) = classify_formal_turn_event(kind, payload, end as u64) {
                if event_budget_reached(&events, budgets) {
                    return Err(FormalTurnAppendLimitError::LimitExceeded);
                }
                events.push(event);
            }
        } else if !checked_baseline && end as u64 == baseline.file_len {
            // 空白行不计数，但可以恰好是冻结水位的结尾。
            verify_formal_prefix(bytes, end, count, session_meta_id.as_deref(), baseline)?;
            checked_baseline = true;
        }
    }
    if !checked_baseline {
        return Err(FormalAppendError::PrefixMismatch.into());
    }
    Ok(ParsedFormalTurnAppend {
        events,
        incomplete_tail,
    })
}

/// 事件预算判定：只有启用 NQ 预算时才在 push 前拒绝第 `max_events + 1` 个事件。
#[cfg(any(windows, test))]
fn event_budget_reached(events: &[FormalTurnEvent], budgets: Option<AppendBudgets>) -> bool {
    budgets.is_some_and(|budgets| events.len() >= budgets.max_events)
}

/// 冻结前缀复核：记录数 + 前缀 SHA-256 + 首行 `session_meta.id`。
#[cfg(any(windows, test))]
fn verify_formal_prefix(
    bytes: &[u8],
    prefix_end: usize,
    record_count: u64,
    session_meta_id: Option<&str>,
    baseline: &FormalWatermark,
) -> Result<(), FormalAppendError> {
    use sha2::{Digest, Sha256};
    let hash: [u8; 32] = Sha256::digest(&bytes[..prefix_end]).into();
    if record_count != baseline.record_count
        || hash != baseline.prefix_sha256
        || session_meta_id != Some(baseline.session_meta_id.as_str())
    {
        return Err(FormalAppendError::PrefixMismatch);
    }
    Ok(())
}

/// 追加段单条记录归类（契约 §2.4「追加段事件归类」）。
///
/// 返回 `None` = 与本判定无关的良性记录（工具调用、推理、commentary、其他
/// `event_msg`、其他记录类别等），不参与升级；只有损坏 JSON、缺失 `type`、
/// `response_item` 非对象 payload 或未知/缺失 role 才落
/// [`FormalTurnEvent::MalformedRecord`]。
#[cfg(any(windows, test))]
fn classify_formal_turn_event(
    kind: Option<&str>,
    payload: Option<&serde_json::Value>,
    record_end: u64,
) -> Option<FormalTurnEvent> {
    let Some(kind) = kind else {
        // 缺 `type` 的记录无法证明不是用户消息。
        return Some(FormalTurnEvent::MalformedRecord { record_end });
    };
    match kind {
        "response_item" => {
            let Some(payload) = payload.filter(|p| p.is_object()) else {
                return Some(FormalTurnEvent::MalformedRecord { record_end });
            };
            match payload.get("type").and_then(|v| v.as_str()) {
                Some("message") => match payload.get("role").and_then(|v| v.as_str()) {
                    Some("user") => {
                        // 中止墓碑判定与既有解析器同口径（`message_text_of`）；
                        // 精确摘要只认纯文本形态（`exact_user_text`）。
                        let tombstone = message_text_of(payload).as_deref().is_some_and(|t| {
                            t.starts_with(crate::monitor::codex_parser::CODEX_TURN_ABORTED_MARKER)
                        });
                        if tombstone {
                            return Some(FormalTurnEvent::AbortedMarker { record_end });
                        }
                        Some(FormalTurnEvent::UserMessage {
                            record_end,
                            digest: exact_user_text(payload)
                                .filter(|t| !t.is_empty())
                                .map(|t| exact_text_hash(&t)),
                        })
                    }
                    Some("assistant") => {
                        let formal = payload.get("phase").and_then(|v| v.as_str())
                            != Some("commentary")
                            && message_text_of(payload)
                                .map(|t| !t.trim().is_empty())
                                .unwrap_or(false);
                        // commentary / 空正文助手记录不是正式回复。
                        formal.then_some(FormalTurnEvent::FormalAssistantReply { record_end })
                    }
                    // developer / system 与未知/缺失 role：
                    // 前者是良性非用户角色；后者无法证明不是第二条用户消息。
                    Some("developer" | "system") => None,
                    _ => Some(FormalTurnEvent::MalformedRecord { record_end }),
                },
                // 非 message 的 response_item（工具调用/推理等）不参与升级判定。
                _ => None,
            }
        }
        "event_msg" => {
            let payload_type = payload.and_then(|p| p.get("type")).and_then(|v| v.as_str());
            let turn_id = payload
                .and_then(|p| p.get("turn_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match payload_type {
                Some("task_started") => Some(FormalTurnEvent::TurnStarted {
                    record_end,
                    turn_id,
                }),
                Some("task_complete") => Some(FormalTurnEvent::TurnComplete {
                    record_end,
                    turn_id,
                }),
                Some("turn_aborted" | "task_failed" | "task_interrupted") => {
                    Some(FormalTurnEvent::AbortedMarker { record_end })
                }
                _ => None,
            }
        }
        // 其他记录类别（turn_context / compacted 等）与本判定无关。
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) fn read_formal_snapshot(
    thread_id: &str,
) -> Result<((u32, u64), Vec<ContentFingerprint>), ()> {
    let captured = read_exact_formal_snapshot(thread_id)?;
    Ok((
        captured.file_identity,
        captured
            .visible
            .into_iter()
            .filter(|fp| !fp.is_visible_gap())
            .collect(),
    ))
}

/// 目标线程是否有**运行中**的回合（窗口之外的"忙闲"证据）。
///
/// # 返回值语义
///
/// * `Some(true)`：最后一个回合状态是 inProgress → 忙；
/// * `Some(false)`：明确已完结（completed/failed/interrupted）→ 空闲；
/// * `None`：读不到（库打不开、没有回合记录、状态无法识别）→ **未证明空闲**。
///
/// 调用方必须把 `None` 当"未证明"处理（拒），不能当"空闲"。
pub fn latest_turn_running(thread_id: &str) -> Option<bool> {
    let home = dirs::home_dir()?;
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(
        &home.join(".codex"),
    );
    // 回合状态在 history 库（thread_turns）；缺失时退到 state 库同名表。
    for db in [&roots.history_db, &roots.state_db] {
        if let Some(running) = latest_turn_running_in(db, thread_id) {
            return Some(running);
        }
    }
    None
}

fn latest_turn_running_in(db: &std::path::Path, thread_id: &str) -> Option<bool> {
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(db)?;
    latest_turn_running_in_conn(&conn, thread_id)
}

fn latest_turn_running_in_conn(conn: &rusqlite::Connection, thread_id: &str) -> Option<bool> {
    let mut stmt = conn
        .prepare(
            "SELECT status FROM thread_turns WHERE thread_id = ?1              ORDER BY rollout_ordinal DESC LIMIT 1",
        )
        .ok()?;
    let status = stmt
        .query_row([thread_id], |r| r.get::<_, String>(0))
        .ok()?;
    match status.as_str() {
        "inProgress" | "in_progress" => Some(true),
        "completed" | "failed" | "interrupted" => Some(false),
        // 状态不认识的字符串：未证明（fail-closed）。
        _ => None,
    }
}

/// NQ 定位器专用忙闲判定：直接在**已验证绑定**的连接上查回合状态。
///
/// `history_conn` 必须来自 `VerifiedBoundLocator::history`：启动时未绑定即
/// `None`，绝不再传递/打开 `history_db` 路径；查不到历史表时回退 state 连接
/// （与原 `latest_turn_running_bound` 语义一致）。
#[cfg(windows)]
pub(crate) fn latest_turn_running_on_conns(
    state_conn: &rusqlite::Connection,
    history_conn: Option<&rusqlite::Connection>,
    thread_id: &str,
) -> Option<bool> {
    #[cfg(all(test, windows))]
    PARENT_BUSY_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(history) = history_conn {
        if let Some(running) = latest_turn_running_in_conn(history, thread_id) {
            return Some(running);
        }
    }
    latest_turn_running_in_conn(state_conn, thread_id)
}

/// NQ 定位器专用忙闲判定：只查定位器绑定的 `history_db` / `state_db`。
///
/// 与 [`latest_turn_running`] 的区别：后者按 `home` 现选最新版历史库，可能在
/// 领票后被较新版替换；本入口只查绑定文件，读不到即 `None`（未证明），
/// 调用方必须按忙闲未知拒绝。旧 UIA 调用者的语义完全不变。
#[cfg(windows)]
pub(crate) fn latest_turn_running_bound(
    state_db: &std::path::Path,
    history_db: Option<&std::path::Path>,
    thread_id: &str,
) -> Option<bool> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(state_db);
    if let Some(history_db) = history_db {
        #[cfg(all(windows, test))]
        crate::remote::codex_native_queue_identity::note_opened_file(history_db);
        if let Some(running) = latest_turn_running_in(history_db, thread_id) {
            return Some(running);
        }
    }
    latest_turn_running_in(state_db, thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_fixture_checks_thread_and_complete_records_for_baseline_and_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &prefix).unwrap();
        let baseline = read_exact_formal_fixture(&path, "t1", None)
            .unwrap()
            .watermark;
        assert!(read_exact_formal_fixture(&path, "other", None).is_err());

        let appended = format!("{prefix}{}", user("new payload"));
        std::fs::write(&path, &appended).unwrap();
        assert!(read_exact_formal_fixture(&path, "t1", None).is_err());
        assert!(read_exact_formal_fixture(&path, "t1", Some(&baseline)).is_err());

        std::fs::write(&path, format!("{appended}\n")).unwrap();
        assert!(read_exact_formal_fixture(&path, "other", Some(&baseline)).is_err());
        let verified = read_exact_formal_fixture(&path, "t1", Some(&baseline)).unwrap();
        assert_eq!(verified.exact_users.len(), 1);
        assert_eq!(
            verified.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
    }

    #[test]
    fn complete_record_watermark_never_counts_an_unterminated_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("复制"));
        std::fs::write(&path, format!("{prefix}{}", user("not-yet-complete"))).unwrap();
        let captured = capture_rollout(&path, None).unwrap();
        assert!(!captured.complete);
        assert_eq!(captured.watermark.file_len, prefix.len() as u64);
        assert_eq!(captured.watermark.record_count, 2);
        assert_eq!(captured.exact_users.len(), 1);
        assert_eq!(
            captured.exact_users[0].digest,
            Some(exact_text_hash("复制"))
        );
    }

    #[test]
    fn exact_append_reopens_without_accepting_rewrites_or_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &prefix).unwrap();
        let baseline = capture_rollout(&path, None).unwrap().watermark;
        let baseline: FormalWatermark =
            serde_json::from_slice(&serde_json::to_vec(&baseline).unwrap()).unwrap();
        let body = "**复制**，!\n第二行";
        let json = serde_json::json!({"type":"response_item", "payload": {
            "type":"message", "role":"user", "content": body
        }});
        let appended = format!("{prefix}{json}\n{}\n", assistant("later answer"));
        std::fs::write(&path, &appended).unwrap();
        let found = capture_rollout(&path, Some(&baseline)).unwrap();
        assert_eq!(found.exact_users.len(), 1);
        assert_eq!(found.exact_users[0].digest, Some(exact_text_hash(body)));
        assert_ne!(
            found.exact_users[0].digest,
            Some(exact_text_hash("复制，! 第二行"))
        );
        std::fs::write(&path, appended.replace("before", "change")).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
        std::fs::write(&path, format!("{}\n", meta("t1"))).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
        std::fs::rename(&path, dir.path().join("old.jsonl")).unwrap();
        std::fs::write(&path, appended).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
    }

    /// 写一个临时 rollout 文件并返回路径。
    fn write_rollout(dir: &std::path::Path, name: &str, lines: &[&str]) -> String {
        let p = dir.join(name);
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        p.to_string_lossy().to_string()
    }

    fn meta(id: &str) -> String {
        format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/w"}}}}"#)
    }

    fn user(text: &str) -> String {
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{text}"}}]}}}}"#
        )
    }

    fn assistant(text: &str) -> String {
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    #[test]
    fn index_never_substitutes_stale_projection_and_keeps_untitled_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_rollout(dir.path(), "t1.jsonl", &[&meta("wrong"), &user("direct")]);
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE threads (id, rollout_path, title, cwd, archived);
             CREATE TABLE thread_history_projection_state (thread_id, next_rollout_byte_offset, next_rollout_ordinal);
             CREATE TABLE thread_items (thread_id, item_type, item_json, rollout_ordinal);
             INSERT INTO thread_history_projection_state VALUES ('t1', 999999, 1);
             INSERT INTO thread_items VALUES ('t1', 'userMessage', '{"content":"stale"}', 0);"#,
        ).unwrap();
        conn.execute(
            "INSERT INTO threads VALUES ('t1', ?1, '', '/w', 0)",
            [&path],
        )
        .unwrap();
        let index = read_index_from(&db).unwrap();
        let [record] = index.records.as_slice() else {
            panic!("missing untitled candidate")
        };
        assert_eq!(record.title_hash, NonBlankDigest::missing_title());
        assert!(!record.rollout_complete);
        assert_eq!(record.session_meta_id.as_deref(), Some("wrong"));
        assert_eq!(
            record.formal_messages,
            [ContentFingerprint::of_message(ContentRole::User, "direct").unwrap()]
        );
    }

    #[test]
    fn question_v2_arguments_break_contiguity_without_counting_as_a_user_record() {
        let fixture = |name: &str, arguments: &str| {
            let call = serde_json::json!({"type":"response_item", "payload": {
                "type":"function_call", "name":name, "call_id":"call_fixture", "arguments":arguments,
            }});
            [
                meta("t1"),
                user("first"),
                assistant("reply one"),
                call.to_string(),
                user("second"),
                assistant("reply two"),
            ]
            .join("\n")
                + "\n"
        };
        let questions = r#"{"questions":[{"question":"q","options":[{"label":"a"}]}]}"#;
        for arguments in [questions, "<malformed>"] {
            let raw = fixture("request_user_input_v2", arguments);
            let (_, visible, users, _, _, _) =
                parse_complete_records(raw.as_bytes(), None).unwrap();
            assert_eq!(visible.len(), 5);
            assert!(visible[2].is_boundary());
            assert_eq!(users.len(), 2);
        }
        for (arguments, expected_len) in [
            (questions, 5),
            (r#"{"questions":[{"question":"q","options":[{}]}]}"#, 4),
        ] {
            let other_tool = fixture("example_tool", arguments);
            let (_, visible, users, _, _, _) =
                parse_complete_records(other_tool.as_bytes(), None).unwrap();
            assert_eq!(visible.len(), expected_len);
            assert_eq!(users.len(), 2);
        }
    }

    #[test]
    fn tombstone_is_not_exact_user_evidence_or_a_joinable_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let start = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &start).unwrap();
        let baseline = capture_rollout(&path, None).unwrap().watermark;
        let marker = "<turn_aborted> The user interrupted the previous turn on purpose.";
        let with_tombstone = format!("{start}{}\n{}\n", user(marker), user("new real payload"));
        let (_, visible, users, _, _, _) =
            parse_complete_records(with_tombstone.as_bytes(), None).unwrap();
        assert!(visible[1].is_uncertain());
        assert_eq!(users.len(), 2);
        assert_eq!(users[1].digest, Some(exact_text_hash("new real payload")));
        // 文本长得像墓碑也可能是用户原文；追加核对不能静默删掉并宣告只新增一条。
        std::fs::write(&path, with_tombstone).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
    }

    #[test]
    fn exact_append_counts_visible_empty_and_non_text_user_records_after_older_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("<turn_aborted> previous turn"));
        std::fs::write(&path, &before).unwrap();
        let baseline = read_exact_formal_fixture(&path, "t1", None).unwrap();
        assert!(baseline.visible[0].is_uncertain());
        assert!(baseline.exact_users.is_empty());
        let body = "<span>";
        assert!(ContentFingerprint::of_message(ContentRole::User, body).is_none());
        let image = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image"}]}}"#;
        std::fs::write(&path, format!("{before}{}\n{image}\n", user(body))).unwrap();
        let result = read_exact_formal_fixture(&path, "t1", Some(&baseline.watermark)).unwrap();
        assert_eq!(result.exact_users.len(), 2);
        assert_eq!(result.exact_users[0].digest, Some(exact_text_hash(body)));
        assert_eq!(result.exact_users[1].digest, None);
        assert!(result.exact_users[0].record_end < result.exact_users[1].record_end);
    }

    #[test]
    fn two_rollouts_do_not_exclude_marker_like_user_text_or_shared_content() {
        use crate::services::codex_desktop_uia_proof::{
            prove_target, ApprovedWindow, ClaimedHost, EnumerationCounts, ExpectedTarget,
            MessageDigest, ObservedRow, ProofOutcome, ProofRefusal, SampleProvenance, WindowSample,
        };
        let dir = tempfile::tempdir().unwrap();
        let a = [
            user("first"),
            assistant("one"),
            user("second"),
            assistant("two"),
        ];
        let a_path = write_rollout(
            dir.path(),
            "a.jsonl",
            &[&meta("a"), &a[0], &a[1], &a[2], &a[3]],
        );
        let observed = read_exact_formal_fixture(std::path::Path::new(&a_path), "a", None)
            .unwrap()
            .visible;
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES ('a', ?1, 'A', '/fixture', 0)",
            [&a_path],
        )
        .unwrap();
        let title = NonBlankDigest::of_text("A").unwrap();
        let host = ClaimedHost {
            pid: 3,
            launch_generation: 4,
            login_session: 5,
        };
        let approved = ApprovedWindow {
            host: host.clone(),
            window_generation: 6,
        };
        let expected = ExpectedTarget {
            thread_id: "a".into(),
            workspace_key: "/fixture".into(),
            title_hash: title,
            project_label_hash: title,
        };
        let frame = WindowSample {
            host,
            window_generation: 6,
            window_count: 1,
            window_title_hash: MessageDigest::of_text("app"),
            provenance: SampleProvenance {
                observation_seq: 1,
                content_observation_seq: 1,
                navigated_at_seq: None,
                dispatch_token: None,
            },
            rows: vec![ObservedRow {
                label_hash: title,
                readable: true,
                workspace_key: String::new(),
                project_label_hash: None,
                project_group: String::new(),
                node_id: "row".into(),
            }],
            counts: EnumerationCounts {
                nodes_visited: 1,
                ax_calls: 1,
                rows_enumerated: 1,
                structural_unknown: 0,
                budget_hit: false,
                read_failed: false,
                title_recheck_stable: true,
            },
            content_fingerprints: observed,
        };
        let c_meta = meta("c");
        let marker = user("<turn_aborted> first");
        let other = user("unrelated");
        assert_eq!(
            ContentFingerprint::of_message(ContentRole::User, "<turn_aborted> first"),
            None
        );
        let c_path = write_rollout(dir.path(), "c.jsonl", &[&c_meta, &other]);
        conn.execute(
            "INSERT INTO threads VALUES ('c', ?1, '', '/elsewhere', 1)",
            [&c_path],
        )
        .unwrap();
        assert!(
            prove_target(&expected, &approved, &frame, &read_index_from(&db).unwrap())
                .is_verified()
        );
        for lines in [
            vec![
                c_meta.as_str(),
                marker.as_str(),
                a[1].as_str(),
                a[2].as_str(),
                a[3].as_str(),
            ],
            vec![
                c_meta.as_str(),
                a[0].as_str(),
                a[1].as_str(),
                a[2].as_str(),
                a[3].as_str(),
            ],
            vec![
                c_meta.as_str(),
                a[0].as_str(),
                a[1].as_str(),
                a[2].as_str(),
                a[3].as_str(),
                other.as_str(),
            ],
        ] {
            write_rollout(dir.path(), "c.jsonl", &lines);
            let idx = read_index_from(&db).unwrap();
            assert!(
                idx.records
                    .iter()
                    .find(|r| r.thread_id == "c")
                    .unwrap()
                    .rollout_complete
            );
            assert_eq!(
                prove_target(&expected, &approved, &frame, &idx),
                ProofOutcome::Refused(ProofRefusal::AmbiguousTarget)
            );
        }
        let card = |questions| {
            serde_json::json!({"type":"response_item", "payload": {
                "type":"message", "role":"assistant", "content":"one", "questions":questions,
            }})
            .to_string()
        };
        for (questions, should_verify) in [
            (serde_json::json!([{}]), false),
            (serde_json::json!(null), false),
            (
                serde_json::json!([{"question":"q", "options":[{"label":"a"}]}]),
                true,
            ),
        ] {
            let card = card(questions);
            write_rollout(
                dir.path(),
                "c.jsonl",
                &[&c_meta, &a[0], &card, &a[2], &a[3]],
            );
            let idx = read_index_from(&db).unwrap();
            let c = idx.records.iter().find(|r| r.thread_id == "c").unwrap();
            assert_eq!(c.formal_messages[1].is_boundary(), should_verify);
            assert_eq!(c.formal_messages[1].is_uncertain(), !should_verify);
            assert_eq!(
                prove_target(&expected, &approved, &frame, &idx).is_verified(),
                should_verify
            );
        }
        for (label, should_verify, uncertain) in [
            ("[**one**](https://example.test)", false, false),
            ("[**different**](https://example.test)", true, false),
            ("[outer [inner]](https://example.test)", false, true),
        ] {
            let link = assistant(label);
            write_rollout(
                dir.path(),
                "c.jsonl",
                &[&c_meta, &a[0], &link, &a[2], &a[3]],
            );
            let idx = read_index_from(&db).unwrap();
            let c = idx.records.iter().find(|r| r.thread_id == "c").unwrap();
            assert_eq!(c.formal_messages[1].is_uncertain(), uncertain);
            let outcome = prove_target(&expected, &approved, &frame, &idx);
            if should_verify {
                assert!(outcome.is_verified(), "{label}");
            } else {
                assert_eq!(
                    outcome,
                    ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
                    "{label}"
                );
            }
        }
        let isolated = card(serde_json::json!([{"question":"q", "options":[{"label":"a"}]}]));
        for lines in [
            vec![
                c_meta.as_str(),
                marker.as_str(),
                isolated.as_str(),
                other.as_str(),
            ],
            vec![c_meta.as_str(), marker.as_str(), a[1].as_str()],
        ] {
            write_rollout(dir.path(), "c.jsonl", &lines);
            let idx = read_index_from(&db).unwrap();
            assert!(prove_target(&expected, &approved, &frame, &idx).is_verified());
        }
        for (observed_body, competitor, should_verify, uncertain) in [
            ("A·B", "[A·B](https://example.test)", false, false),
            ("A·B", "[A·C](https://example.test)", true, false),
            ("x & y", "x &amp;amp; y", false, true),
            ("x & y", "x & z", true, false),
            ("继续", "## 继续 ##", false, true),
            ("继续", "继续\n===", false, true),
            ("继续", "暂停", true, false),
            ("-5", "  -5", false, false),
            ("-5", "  -6", true, false),
            ("#42", "  #42", false, false),
            ("#42", "  #43", true, false),
            ("继续", "- ## 继续 ##", false, true),
        ] {
            let observed_record = assistant(observed_body);
            write_rollout(
                dir.path(),
                "a.jsonl",
                &[&meta("a"), &a[0], &observed_record, &a[2], &a[3]],
            );
            let mut observed_frame = frame.clone();
            observed_frame.content_fingerprints[1] =
                ContentFingerprint::of_message(ContentRole::Assistant, observed_body).unwrap();
            let competitor_record = serde_json::json!({"type":"response_item", "payload": {
                "type":"message", "role":"assistant", "content": competitor,
            }})
            .to_string();
            write_rollout(
                dir.path(),
                "c.jsonl",
                &[&c_meta, &a[0], &competitor_record, &a[2], &a[3]],
            );
            let idx = read_index_from(&db).unwrap();
            let c = idx.records.iter().find(|r| r.thread_id == "c").unwrap();
            assert_eq!(c.formal_messages[1].is_uncertain(), uncertain);
            let outcome = prove_target(&expected, &approved, &observed_frame, &idx);
            if should_verify {
                assert!(outcome.is_verified(), "{competitor}");
            } else {
                assert_eq!(
                    outcome,
                    ProofOutcome::Refused(ProofRefusal::AmbiguousTarget),
                    "{competitor}"
                );
            }
        }
    }

    #[test]
    fn incomplete_message_role_never_yields_a_single_user_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let start = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &start).unwrap();
        let baseline = capture_rollout(&path, None).unwrap().watermark;
        for malformed in [
            r#"{"type":"response_item","payload":{"type":"message","content":"could be another user"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":null,"content":"could be another user"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"unknown","content":"could be another user"}}"#,
        ] {
            std::fs::write(
                &path,
                format!("{start}{malformed}\n{}\n", user("expected payload")),
            )
            .unwrap();
            assert!(capture_rollout(&path, Some(&baseline)).is_err());
        }
        let known = r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":"system instructions"}}"#;
        std::fs::write(
            &path,
            format!("{start}{known}\n{}\n", user("expected payload")),
        )
        .unwrap();
        let found = capture_rollout(&path, Some(&baseline)).unwrap();
        assert_eq!(found.exact_users.len(), 1);
        assert_eq!(
            found.exact_users[0].digest,
            Some(exact_text_hash("expected payload"))
        );
    }

    #[test]
    fn direct_rollout_keeps_both_sides_of_the_question_boundary_separate() {
        let dir = tempfile::tempdir().unwrap();
        let question = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input"}}"#;
        let file = write_rollout(
            dir.path(),
            "t1.jsonl",
            &[
                &meta("t1"),
                &user("first"),
                &assistant("first answer"),
                question,
                &user("second"),
                &assistant("second answer"),
            ],
        );
        let captured = capture_rollout(std::path::Path::new(&file), None).unwrap();
        assert_eq!(captured.visible.len(), 5);
        assert!(captured.visible[2].is_boundary());
        assert_eq!(captured.exact_users.len(), 2);
    }

    #[test]
    fn reads_session_meta_and_formal_messages_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_rollout(
            dir.path(),
            "r.jsonl",
            &[
                &meta("tid-1"),
                &user("问一"),
                &assistant("答一"),
                &user("问二"),
                &assistant("答二"),
            ],
        );
        let (id, formal) = read_rollout(&p).expect("应可读");
        assert_eq!(id.as_deref(), Some("tid-1"));
        assert_eq!(formal.len(), 4);
        assert_eq!(formal[0].role, ContentRole::User);
        assert_eq!(formal[1].role, ContentRole::Assistant);
        assert_eq!(formal[2].role, ContentRole::User);
        assert_eq!(formal[3].role, ContentRole::Assistant);
    }

    /// 首行不是 session_meta → 整条历史"读不出来"（不能只读到正文就算可读）。
    #[test]
    fn rollout_without_session_meta_first_line_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_rollout(dir.path(), "r.jsonl", &[&user("问一")]);
        assert!(read_rollout(&p).is_none());
    }

    /// 中途出现坏行 → 整条不可读（不允许"读到多少算多少"）。
    #[test]
    fn truncated_rollout_is_unreadable_not_partially_usable() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_rollout(
            dir.path(),
            "r.jsonl",
            &[&meta("tid-1"), &user("问一"), "{not json"],
        );
        assert!(
            read_rollout(&p).is_none(),
            "中途解析失败必须整体判不可读，否则残缺历史会冒充完整尾部"
        );
    }

    /// developer / system 消息不进内容面。
    #[test]
    fn non_user_assistant_roles_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let dev = r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"text","text":"系统提示"}]}}"#;
        let p = write_rollout(
            dir.path(),
            "r.jsonl",
            &[&meta("tid-1"), dev, &user("问一"), &assistant("答一")],
        );
        let (_, formal) = read_rollout(&p).unwrap();
        assert_eq!(formal.len(), 2, "只保留 user/assistant");
    }

    /// 空正文的消息不进内容面（`NonBlankDigest` 拒绝空白）。
    #[test]
    fn blank_message_text_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_rollout(
            dir.path(),
            "r.jsonl",
            &[
                &meta("tid-1"),
                &user("   "),
                &user("问一"),
                &assistant("答一"),
            ],
        );
        let (_, formal) = read_rollout(&p).unwrap();
        assert_eq!(formal.len(), 2, "空白正文不得成为证据");
    }

    /// 文件不存在 → 不可读。
    #[test]
    fn missing_file_is_unreadable() {
        assert!(read_rollout(r"C:\不存在\的\路径.jsonl").is_none());
        assert!(read_rollout("").is_none());
    }

    /// 正文取值支持字符串形态与数组形态。
    #[test]
    fn message_text_supports_both_content_shapes() {
        let as_str: serde_json::Value = serde_json::json!({"content": "纯字符串正文"});
        assert_eq!(message_text_of(&as_str).as_deref(), Some("纯字符串正文"));
        let as_arr: serde_json::Value = serde_json::json!({
            "content": [{"type":"input_text","text":"一"},{"type":"input_text","text":"二"}]
        });
        assert_eq!(message_text_of(&as_arr).as_deref(), Some("一二"));
        let empty: serde_json::Value = serde_json::json!({"content": []});
        assert!(message_text_of(&empty).is_none());
    }

    fn insert_thread(
        conn: &rusqlite::Connection,
        id: &str,
        rollout_path: &str,
        title: &str,
        archived: i64,
    ) {
        conn.execute(
            "INSERT INTO threads VALUES (?1, ?2, ?3, '/fixture', ?4)",
            rusqlite::params![id, rollout_path, title, archived],
        )
        .unwrap();
    }

    fn watermarked_lineage(path: &std::path::Path, thread_id: &str) -> ThreadFormalLineage {
        let captured = read_exact_formal_fixture(path, thread_id, None).unwrap();
        ThreadFormalLineage {
            thread_id: thread_id.to_string(),
            watermark: formal_index_watermark(&captured.watermark),
        }
    }

    /// 范围外 C 的 rollout 必须在任何打开动作之前被排除：只读索引元数据，
    /// 文件零打开、正文/摘要零读取；A/B 正常读到底。
    #[test]
    fn raw_capture_scoped_read_never_opens_out_of_scope_rollout() {
        use crate::services::codex_desktop_uia_proof::{
            align_raw_history_formal, check_history_index_completeness, RawFrameGeneration,
            RawFrameSideGeneration,
        };
        const A: &str = "01a17628-1111-7def-8123-0000000000a1";
        const B: &str = "01a17628-1111-7def-8123-0000000000b2";
        const C: &str = "01a17628-1111-7def-8123-0000000000c3";
        let dir = tempfile::tempdir().unwrap();
        let a_path = write_rollout(
            dir.path(),
            "a.jsonl",
            &[&meta(A), &user("a question"), &assistant("a answer")],
        );
        let b_path = write_rollout(
            dir.path(),
            "b.jsonl",
            &[&meta(B), &user("b question"), &assistant("b answer")],
        );
        // C 与 A 标题、正文都相同：若被打开/读入，会成为真实竞争候选。
        let c_path = write_rollout(
            dir.path(),
            "c.jsonl",
            &[&meta(C), &user("a question"), &assistant("a answer")],
        );
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        insert_thread(&conn, A, &a_path, "A", 0);
        insert_thread(&conn, B, &b_path, "B", 0);
        insert_thread(&conn, C, &c_path, "A", 0);
        drop(conn);

        let approved = vec![A.to_string(), B.to_string()];
        let mut opened: Vec<std::path::PathBuf> = Vec::new();
        let (index, lineage, out_of_scope_ids) =
            read_index_from_with_lineage_scoped(&db, &approved, &mut |path| {
                opened.push(path.to_path_buf());
                capture_rollout(path, None)
            })
            .unwrap();

        assert!(
            opened
                .iter()
                .any(|path| path == std::path::Path::new(&a_path)),
            "批准 A 的 rollout 应被打开"
        );
        assert!(
            opened
                .iter()
                .any(|path| path == std::path::Path::new(&b_path)),
            "批准 B 的 rollout 应被打开"
        );
        assert!(
            !opened
                .iter()
                .any(|path| path == std::path::Path::new(&c_path)),
            "范围外 C 的 rollout 从未被打开"
        );
        assert_eq!(out_of_scope_ids.len(), 1);
        assert!(out_of_scope_ids.contains(C));

        let a_record = index.records.iter().find(|r| r.thread_id == A).unwrap();
        let b_record = index.records.iter().find(|r| r.thread_id == B).unwrap();
        let c_record = index.records.iter().find(|r| r.thread_id == C).unwrap();
        assert!(a_record.rollout_complete);
        assert!(b_record.rollout_complete);
        assert!(!c_record.rollout_complete);
        assert_eq!(
            a_record.rollout_read_state,
            RolloutReadState::OpenedComplete
        );
        assert_eq!(
            b_record.rollout_read_state,
            RolloutReadState::OpenedComplete
        );
        assert_eq!(
            c_record.rollout_read_state,
            RolloutReadState::OutOfScopeUnopened
        );
        assert_eq!(
            index.competitor_scope,
            CompetitorReadScope::ScopedUnverified { unopened_count: 1 }
        );
        assert!(c_record.session_meta_id.is_none());
        assert!(c_record.formal_messages.is_empty());

        let read = ScopedIndexRead {
            index,
            lineage,
            out_of_scope_ids,
        };
        let aliases = vec![
            ("A".to_string(), A.to_string()),
            ("B".to_string(), B.to_string()),
        ];
        // pre/post 用同一份读取：C 在两次里都存在，并集仍为 1。
        let history = raw_history_index(
            &read.index,
            &read.lineage,
            &aliases,
            scoped_unverified_competitors(&read, &read),
        );
        assert_eq!(
            history.index_completeness,
            RawHistoryIndexCompleteness::Complete
        );
        assert_eq!(
            history.unverified_competitor_count,
            Some(1),
            "存在未打开的候选时不能报 0"
        );
        assert_eq!(
            check_history_index_completeness(&history)
                .unwrap_err()
                .code(),
            "raw_alignment_competitor_unverifiable"
        );

        let pair = raw_generation_bracket_pair(&read.lineage, &read.lineage, A, B);
        let BothSidesBracketVerdict::Stable(pair) = pair else {
            panic!("A/B 两侧夹具应形成稳定夹读")
        };
        let target = history.records.iter().find(|r| r.alias == "A").unwrap();
        let side = history.records.iter().find(|r| r.alias == "B").unwrap();
        let generation = RawFrameGeneration {
            record_count: target.generation.record_count,
            prefix_digest: target.generation.prefix_digest.clone().unwrap(),
            bracket: Some(pair.target),
            side: Some(RawFrameSideGeneration {
                record_count: side.generation.record_count,
                prefix_digest: side.generation.prefix_digest.clone().unwrap(),
                bracket: pair.side,
            }),
        };
        let observed = read
            .index
            .records
            .iter()
            .find(|r| r.thread_id == A)
            .unwrap()
            .formal_messages
            .clone();
        assert_eq!(
            align_raw_history_formal(&observed, &history, Some("A"), Some(&generation)).code(),
            "raw_alignment_competitor_unverifiable",
            "C 存在时正式帧不能被签收"
        );
    }

    #[test]
    fn scoped_read_counts_empty_path_without_opening_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        insert_thread(&conn, "C", "", "C", 0);
        drop(conn);
        let mut opened = Vec::new();
        let (index, _, ids) =
            read_index_from_with_lineage_scoped(&db, &["A".into(), "B".into()], &mut |path| {
                opened.push(path.to_path_buf());
                capture_rollout(path, None)
            })
            .unwrap();
        assert!(opened.is_empty());
        assert!(ids.contains("C"));
        assert_eq!(
            index.records[0].rollout_read_state,
            RolloutReadState::EmptyRolloutPath
        );
        assert_eq!(
            index.competitor_scope,
            CompetitorReadScope::ScopedUnverified { unopened_count: 1 }
        );
    }

    #[test]
    fn empty_approval_list_never_opens_rollouts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        insert_thread(&conn, "A", "a.jsonl", "A", 0);
        insert_thread(&conn, "B", "b.jsonl", "B", 0);
        drop(conn);
        let mut opened = Vec::new();
        let (index, _, ids) = read_index_from_with_lineage_scoped(&db, &[], &mut |path| {
            opened.push(path.to_path_buf());
            capture_rollout(path, None)
        })
        .unwrap();
        assert!(opened.is_empty());
        assert_eq!(ids.len(), 2);
        assert!(index
            .records
            .iter()
            .all(|r| r.rollout_read_state == RolloutReadState::OutOfScopeUnopened));
        assert_eq!(
            index.competitor_scope,
            CompetitorReadScope::ScopedUnverified { unopened_count: 2 }
        );
    }

    #[test]
    fn failed_scan_reports_unknown_competitor_scope() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("missing.sqlite");
        assert!(read_index_from_with_lineage_scoped(&db, &[], &mut |path| {
            capture_rollout(path, None)
        })
        .is_err());
        let index = failed_index();
        assert_eq!(index.competitor_scope, CompetitorReadScope::Unknown);
        assert!(!index.completeness.traversal_complete);
    }

    /// 只有 A/B 时索引完整度与正式对齐必须正常成立（不能靠恒拒过测试）。
    #[test]
    fn raw_capture_scoped_read_without_out_of_scope_candidate_is_signoff_ready() {
        use crate::services::codex_desktop_uia_proof::{
            align_raw_history_formal, check_history_index_completeness, RawFrameGeneration,
            RawFrameSideGeneration,
        };
        const A: &str = "01a17628-1111-7def-8123-0000000000a1";
        const B: &str = "01a17628-1111-7def-8123-0000000000b2";
        let dir = tempfile::tempdir().unwrap();
        let a_path = write_rollout(
            dir.path(),
            "a.jsonl",
            &[&meta(A), &user("a question"), &assistant("a answer")],
        );
        let b_path = write_rollout(
            dir.path(),
            "b.jsonl",
            &[&meta(B), &user("b question"), &assistant("b answer")],
        );
        let db = dir.path().join("state.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        insert_thread(&conn, A, &a_path, "A", 0);
        insert_thread(&conn, B, &b_path, "B", 0);
        drop(conn);

        let mut opened: Vec<std::path::PathBuf> = Vec::new();
        let (index, lineage, out_of_scope_ids) = read_index_from_with_lineage_scoped(
            &db,
            &[A.to_string(), B.to_string()],
            &mut |path| {
                opened.push(path.to_path_buf());
                capture_rollout(path, None)
            },
        )
        .unwrap();
        assert_eq!(opened.len(), 2, "只应打开 A/B 两个 rollout");
        assert!(out_of_scope_ids.is_empty());
        assert_eq!(
            index.competitor_scope,
            CompetitorReadScope::AllOpenedComplete
        );
        assert!(index
            .records
            .iter()
            .all(|r| r.rollout_read_state == RolloutReadState::OpenedComplete));

        let read = ScopedIndexRead {
            index,
            lineage,
            out_of_scope_ids,
        };
        let aliases = vec![
            ("A".to_string(), A.to_string()),
            ("B".to_string(), B.to_string()),
        ];
        let history = raw_history_index(
            &read.index,
            &read.lineage,
            &aliases,
            scoped_unverified_competitors(&read, &read),
        );
        assert_eq!(
            history.index_completeness,
            RawHistoryIndexCompleteness::Complete
        );
        assert_eq!(history.unverified_competitor_count, Some(0));
        assert!(check_history_index_completeness(&history).is_ok());

        let pair = raw_generation_bracket_pair(&read.lineage, &read.lineage, A, B);
        let BothSidesBracketVerdict::Stable(pair) = pair else {
            panic!("A/B 两侧夹具应形成稳定夹读")
        };
        let target = history.records.iter().find(|r| r.alias == "A").unwrap();
        let side = history.records.iter().find(|r| r.alias == "B").unwrap();
        let generation = RawFrameGeneration {
            record_count: target.generation.record_count,
            prefix_digest: target.generation.prefix_digest.clone().unwrap(),
            bracket: Some(pair.target),
            side: Some(RawFrameSideGeneration {
                record_count: side.generation.record_count,
                prefix_digest: side.generation.prefix_digest.clone().unwrap(),
                bracket: pair.side,
            }),
        };
        let observed = read
            .index
            .records
            .iter()
            .find(|r| r.thread_id == A)
            .unwrap()
            .formal_messages
            .clone();
        let verdict = align_raw_history_formal(&observed, &history, Some("A"), Some(&generation));
        assert_eq!(verdict.code(), "raw_alignment_matched");
    }

    /// 正式帧的夹读必须覆盖目标侧与旁路侧；旁路缺失/不稳（含换代）拒绝。
    #[test]
    fn raw_capture_bracket_requires_both_sides_stable() {
        let dir = tempfile::tempdir().unwrap();
        let a_path = dir.path().join("a.jsonl");
        let b_path = dir.path().join("b.jsonl");
        std::fs::write(&a_path, format!("{}\n{}\n", meta("a"), user("a"))).unwrap();
        std::fs::write(&b_path, format!("{}\n{}\n", meta("b"), user("b"))).unwrap();
        let a = watermarked_lineage(&a_path, "a");
        let b_before = watermarked_lineage(&b_path, "b");
        let pre = IndexLineage::new(vec![a.clone(), b_before.clone()]);
        let stable_post = pre.clone();
        assert_eq!(
            raw_generation_bracket_pair(&pre, &stable_post, "a", "b").code(),
            "bracket_sides_verified"
        );

        // 旁路缺失：目标侧单独存在也不能形成正式夹读。
        let target_only = IndexLineage::new(vec![a.clone()]);
        assert_eq!(
            raw_generation_bracket_pair(&pre, &target_only, "a", "b").code(),
            "bracket_side_missing"
        );

        // 旁路换代/追加：pre != post，必须拒绝。
        std::fs::write(
            &b_path,
            format!("{}\n{}\n{}\n", meta("b"), user("b"), assistant("b answer")),
        )
        .unwrap();
        let b_after = watermarked_lineage(&b_path, "b");
        let moved_post = IndexLineage::new(vec![a, b_after]);
        assert_eq!(
            raw_generation_bracket_pair(&pre, &moved_post, "a", "b").code(),
            "bracket_side_unstable"
        );
    }

    // ============================================================
    // P1-4：同一次精确历史读返回 W4 短凭据
    //
    // 全部主用例使用 Windows 新临时目录里的真实文件；只有
    // `unavailable_metadata...` 末尾的 ChangeTime=0 校验是合成替身
    // （真实文件无法制造“元数据不可用”），单独记账。
    // ============================================================

    /// 让两次文件元数据更新落在不同时间戳 tick（避免同 tick 偶发）。
    #[cfg(windows)]
    fn wait_for_distinct_timestamp_tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    /// 未变化正例：同一次精确读返回的戳可复核，正常追加后的新读也签发新戳。
    #[cfg(windows)]
    #[test]
    fn exact_read_returns_verified_stamp_for_unchanged_and_appended_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &before).unwrap();

        let first = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        assert_eq!(first.stamp.thread_id(), "t1");
        assert_eq!(first.stamp.watermark(), &first.watermark);
        assert_eq!(first.stamp.path(), Some(path.as_path()));
        assert!(first.stamp.matches_watermark(&first.watermark));
        assert!(verified_history_stamp_holds_at_path(&first.stamp, &path));
        // 旧式另取戳与同读戳的旧式投影一致：未变化正例不因新增 ChangeTime 误拒。
        assert_eq!(
            formal_watermark_stamp_at(&path),
            Some(first.stamp.formal_file_stamp())
        );

        // 精确追加复核（baseline 之后无新增）直接返回同一次读取的戳。
        let unchanged = read_exact_formal_fixture(&path, "t1", Some(&first.watermark)).unwrap();
        assert_eq!(unchanged.watermark, first.watermark);
        assert!(verified_history_stamp_holds_at_path(
            &unchanged.stamp,
            &path
        ));

        // 正常追加：新一次读返回绑定新水位的戳，且对追加后的文件成立。
        wait_for_distinct_timestamp_tick();
        let grown = format!("{before}{}\n", user("new payload"));
        std::fs::write(&path, &grown).unwrap();
        let appended = read_exact_formal_fixture(&path, "t1", Some(&first.watermark)).unwrap();
        assert!(!appended.stamp.matches_watermark(&first.watermark));
        assert!(appended.stamp.matches_watermark(&appended.watermark));
        assert!(verified_history_stamp_holds_at_path(&appended.stamp, &path));
    }

    /// 精确校验之后、旧逻辑另取基线戳之前发生同长改写（mtime 变）：
    /// 同读凭据必须识别；按同读投影比对旧式另取戳也必须不等。
    #[cfg(windows)]
    #[test]
    fn same_length_rewrite_with_changed_mtime_is_detected_by_the_read_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("AAAA"));
        std::fs::write(&path, &before).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let old_before = formal_watermark_stamp_at(&path).unwrap();

        wait_for_distinct_timestamp_tick();
        let after = format!("{}\n{}\n", meta("t1"), user("BBBB"));
        assert_eq!(after.len(), before.len(), "fixture must keep byte length");
        std::fs::write(&path, &after).unwrap();

        // 同读凭据：识别同路径/同 ID/同创建代际/同长度下的正文改写。
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        // 旧式另取戳（此时文件已是改写后状态）与同读投影不等 → 若拿它当基线
        // 再互比，会被新同读凭据拒绝；但它仍满足旧水位长度/ID 核对，说明旧裂缝
        // 确实存在（旧逻辑会把改写后的文件认成“基线”）。
        let old_after = formal_watermark_stamp_at(&path).unwrap();
        assert_ne!(old_after, old_before);
        assert_ne!(old_after, captured.stamp.formal_file_stamp());
        assert!(old_after.matches_watermark(&captured.watermark));
        // 正文已变：按旧水位精确追加复核必须失败。
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );
    }

    /// LastWrite 复原但 ChangeTime 可区分：旧式戳完全看不出同长改写，
    /// 只有同读凭据里的 ChangeTime 能识别。
    #[cfg(windows)]
    #[test]
    fn restored_last_write_is_only_detected_by_change_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("AAAA"));
        std::fs::write(&path, &before).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let original_modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        wait_for_distinct_timestamp_tick();
        let after = format!("{}\n{}\n", meta("t1"), user("BBBB"));
        std::fs::write(&path, &after).unwrap();
        // 复原 LastWrite：长度 + 文件 ID + 创建代际 + LastWrite 全部与精确读时相同。
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(original_modified))
            .unwrap();
        drop(file);

        let old_after = formal_watermark_stamp_at(&path).unwrap();
        assert_eq!(
            old_after,
            captured.stamp.formal_file_stamp(),
            "旧式戳被 LastWrite 复原点，不能作为短凭据"
        );
        // ChangeTime 仍是新的：同读凭据识别。
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        assert_ne!(current.change, captured.stamp.change_time());
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );
    }

    /// 截短、换代、映射改指：同读凭据都必须拒绝。
    #[cfg(windows)]
    #[test]
    fn truncation_generation_rotation_and_mapping_redirect_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let body = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &body).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();

        // 截短：同路径/同 ID/同创建代际，长度回退。
        wait_for_distinct_timestamp_tick();
        std::fs::write(&path, format!("{}\n", meta("t1"))).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );

        // 换代：原文件移走，同路径换成新文件（新标识/新创建代际）。
        wait_for_distinct_timestamp_tick();
        std::fs::write(&path, &body).unwrap();
        let moved = dir.path().join("moved.jsonl");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, &body).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );

        // 映射改指：原文件还活着并被索引改指到另一路径；旧式戳只看元数据，
        // 在改指后的路径上仍能取到同一文件，同读凭据因绑定原路径而拒绝。
        let fresh = capture_rollout_with(&moved, None, StampPolicy::UiaShortStamp).unwrap();
        assert!(verified_history_stamp_holds_at_path(&fresh.stamp, &moved));
        assert_eq!(
            formal_watermark_stamp_at(&moved),
            Some(fresh.stamp.formal_file_stamp())
        );
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &moved
        ));
    }

    /// 索引映射点查：无等待只读解析线程 → 路径；映射改指/线程消失即闭门。
    #[cfg(windows)]
    #[test]
    fn index_mapping_point_query_binds_thread_to_rollout_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".codex");
        std::fs::create_dir_all(&root).unwrap();
        let first = dir.path().join("first.jsonl");
        let second = dir.path().join("second.jsonl");
        let body = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&first, &body).unwrap();
        std::fs::write(&second, &body).unwrap();
        let db = root.join("state_1.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE threads (id, rollout_path, title, cwd, archived);")
            .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES ('t1', ?1, '', '/w', 0)",
            [first.to_string_lossy().to_string()],
        )
        .unwrap();
        drop(conn);

        let mapped =
            thread_rollout_path_with(&root, "t1", Some(std::time::Duration::ZERO)).unwrap();
        assert_eq!(mapped, first);
        let captured = capture_rollout_with(&first, None, StampPolicy::UiaShortStamp).unwrap();
        assert!(verified_history_stamp_holds_at_path(
            &captured.stamp,
            &mapped
        ));

        // 映射改指：点查返回另一路径，同读凭据绑定路径不同 → 拒绝。
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE threads SET rollout_path = ?1 WHERE id = 't1'",
            [second.to_string_lossy().to_string()],
        )
        .unwrap();
        let remapped =
            thread_rollout_path_with(&root, "t1", Some(std::time::Duration::ZERO)).unwrap();
        assert_eq!(remapped, second);
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &remapped
        ));

        // 线程消失/映射不可读：点查失败，调用方必须闭门。
        conn.execute("DELETE FROM threads WHERE id = 't1'", [])
            .unwrap();
        assert!(thread_rollout_path_with(&root, "t1", Some(std::time::Duration::ZERO)).is_err());
    }

    /// 元数据不可用：文件消失后同读凭据必须拒绝；ChangeTime=0 的合成替身
    /// 也必须被闭门（不得退回长度+ID 短凭据）。
    #[cfg(windows)]
    #[test]
    fn unavailable_metadata_or_change_signal_closes_the_door() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).is_err());

        // 合成替身（单独记账）：长度/ID/创建代际齐全但无 ChangeTime =
        // 当前形态无法证明同长未改写，精确读必须闭门。
        let no_change_signal = FileStamp {
            identity: (1, 1),
            created: 1,
            len: 1,
            modified: 1,
            change: 0,
        };
        assert!(has_usable_change_signal(&no_change_signal).is_err());
    }

    /// 真实临时文件上的形态接线不变量：精确读能否签发短凭据，必须与
    /// `exact_history_file_form` 对同一卷的判定完全一致。
    ///
    /// * 受支持卷（本仓开发机为本地固定 NTFS）：精确读成功，戳内形态与判定一致，
    ///   短复核成立；
    /// * 不支持卷（ReFS / 网络 / FAT32 等）：精确读**必须**闭门、零签发。
    ///
    /// 这样测试既不会在非 NTFS 开发机上假绿，也不会把“测试卷行为”外推成
    /// “所有 rollout 卷都可信”。
    #[cfg(windows)]
    #[test]
    fn real_temp_file_form_matches_stamp_capability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        match exact_history_file_form(&path) {
            Ok(form) => {
                assert!(
                    form.code().starts_with("local_fixed_") || form.code() == "unix_change_time"
                );
                let captured =
                    capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
                assert_eq!(captured.stamp.file_form, form);
                assert!(verified_history_stamp_holds_at_path(&captured.stamp, &path));
            }
            Err(reason) => {
                assert!(reason.code().starts_with("history_form_"));
                assert!(
                    capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).is_err(),
                    "unsupported volume must not sign a short stamp: {reason:?}"
                );
            }
        }
    }

    /// 不支持形态反例（合成卷事实，不依赖本机是否真有网络盘/FAT32 卷）：
    /// 网络卷、可移动、未知驱动类型、FAT32/exFAT、卷序列号不一致、ChangeTime
    /// 缺失都必须闭门，且各有明确原因码。
    #[cfg(windows)]
    #[test]
    fn unsupported_history_file_forms_are_refused_with_explicit_reason() {
        let volume = |filesystem: Option<&'static str>,
                      drive_type: Option<u32>,
                      volume_serial: Option<u32>,
                      change_time: Option<u64>| HistoryVolumeFacts {
            filesystem_name: filesystem,
            drive_type,
            volume_serial,
            file_volume_serial: 7,
            change_time,
        };
        // 正例先立：本地固定 NTFS + 序列号一致 + ChangeTime 可用 → 受支持。
        assert_eq!(
            classify_history_file_form(volume(
                Some("ntfs"),
                Some(WIN_DRIVE_FIXED),
                Some(7),
                Some(9)
            )),
            Ok(HistoryFileForm::LocalFixedNtfs)
        );
        for (name, facts, expected) in [
            (
                "remote volume",
                volume(Some("NTFS"), Some(WIN_DRIVE_REMOTE), Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "removable volume",
                volume(Some("NTFS"), Some(2), Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "unknown drive type",
                volume(Some("NTFS"), None, Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "fat32 filesystem",
                volume(Some("FAT32"), Some(WIN_DRIVE_FIXED), Some(7), Some(9)),
                HistoryFileFormRefusal::FilesystemUnsupported,
            ),
            (
                "exfat filesystem",
                volume(Some("exFAT"), Some(WIN_DRIVE_FIXED), Some(7), Some(9)),
                HistoryFileFormRefusal::FilesystemUnsupported,
            ),
            (
                "metadata missing",
                volume(None, Some(WIN_DRIVE_FIXED), None, Some(9)),
                HistoryFileFormRefusal::MetadataUnavailable,
            ),
            (
                "volume serial mismatch",
                volume(Some("NTFS"), Some(WIN_DRIVE_FIXED), Some(8), Some(9)),
                HistoryFileFormRefusal::VolumeIdentityMismatch,
            ),
            (
                "change time missing",
                volume(Some("NTFS"), Some(WIN_DRIVE_FIXED), Some(7), Some(0)),
                HistoryFileFormRefusal::ChangeSignalUnavailable,
            ),
        ] {
            assert_eq!(
                classify_history_file_form(facts),
                Err(expected),
                "case: {name}"
            );
            assert!(expected.code().starts_with("history_form_"));
        }
    }

    /// 端到端形态反例（真实临时文件 + 合成形态事实）：即使元数据逐项全等，
    /// 只要当前形态不是签发时的受支持形态（如卷变成网络卷/FAT32 被判不支持），
    /// 短复核也必须拒绝。合成部分只是注入形态判定，不伪造文件内容。
    #[cfg(windows)]
    #[test]
    fn metadata_identical_but_unsupported_form_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let Ok(captured) = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp) else {
            // 非受支持开发卷：本用例不适用，形态闭门已由上一用例覆盖。
            return;
        };
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        // 真实文件、元数据完全一致 → 受支持形态下成立。
        assert!(verified_history_stamp_holds_with_form(
            &captured.stamp,
            current.clone(),
            Some(captured.stamp.file_form)
        ));
        // 同一真实文件，形态判定变成不支持（None = 未证明受支持）→ 必须拒绝。
        assert!(!verified_history_stamp_holds_with_form(
            &captured.stamp,
            current,
            None
        ));
    }

    // ============================================================
    // P1-4 P2：UIA 短戳资格与 NQ 精确正文读取分离的回归
    //
    // 复审指出的缺口：文件形态门原本落在共用读核里，会连带收紧 NQ 的正式
    // 水位/正文读取。以下用例锁定分离后的两端语义。
    // ============================================================

    /// NQ 语义不受 UIA 形态门影响：
    ///
    /// * `capture_rollout`（两参，`FormalContentOnly`）与 UIA 严格读在**受支持
    ///   卷**上产出完全相同的水位/正文，说明分离没有改变正常路径；
    /// * 卷形态不可证明时（合成替身：把 `history_file_form` 的判定注入为失败），
    ///   UIA 严格读闭门，而 `FormalContentOnly` 仍然成功——NQ 的「代际 + 双读 +
    ///   冻结前缀」契约不依赖 ChangeTime 或卷类型。
    #[cfg(windows)]
    #[test]
    fn formal_content_only_reads_are_not_gated_by_uia_file_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();

        // 受支持卷：两条策略结果一致（水位、正文、完整标记）。
        let strict = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let content = capture_rollout(&path, None).unwrap();
        assert_eq!(strict.watermark, content.watermark);
        assert_eq!(strict.exact_users, content.exact_users);
        assert_eq!(strict.visible, content.visible);
        // 资格标记是唯一区别：NQ 戳不可当短凭据。
        assert!(strict.stamp.is_short_usable());
        assert!(!content.stamp.is_short_usable());

        // 追加读取：NQ 的冻结前缀核对同样不受形态门影响。
        wait_for_distinct_timestamp_tick();
        let grown = format!(
            "{}\n{}\n{}\n",
            meta("t1"),
            user("before"),
            user("new payload")
        );
        std::fs::write(&path, &grown).unwrap();
        let appended = capture_rollout(&path, Some(&content.watermark)).unwrap();
        assert_eq!(appended.exact_users.len(), 1);
        assert_eq!(
            appended.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
        assert!(!appended.stamp.is_short_usable());
    }

    /// NQ 签发的戳即使元数据全等，也不能通过 W4 短复核。
    ///
    /// 这是分离方案的安全端：`FormalContentOnly` 会产出携带真实元数据的戳
    /// （NQ 自己需要水位与正文事实），但 `is_short_usable() == false` 使所有
    /// 短许可入口恒 false——长度 + 文件 ID 不会因为走 NQ 路径就被当成短凭据。
    #[cfg(windows)]
    #[test]
    fn nq_content_stamp_is_never_usable_as_a_w4_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let content = capture_rollout(&path, None).unwrap();
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        // 元数据完全一致、形态也确实受支持：仍然拒绝，因为戳的资格是 false。
        assert!(!verified_history_stamp_holds_with_form(
            &content.stamp,
            current.clone(),
            Some(content.stamp.file_form)
        ));
        // 若按路径复核（潜台词：路径存在且元数据全等），同样 false。
        assert!(!verified_history_stamp_holds_at_path(&content.stamp, &path));

        // 对照：同一文件的严格读签发的戳可以过（证明不是路径/元数据问题）。
        if let Ok(strict) = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp) {
            assert!(strict.stamp.is_short_usable());
            assert!(verified_history_stamp_holds_with_form(
                &strict.stamp,
                current,
                Some(strict.stamp.file_form)
            ));
        }
    }

    /// NQ 的钉句柄读取（`read_exact_formal_snapshot_from_file`）同样保持既有
    /// 语义：不因体积/形态门而额外拒绝，且签发的戳不带 W4 短资格。
    #[cfg(windows)]
    #[test]
    fn nq_pinned_handle_read_keeps_legacy_semantics_and_no_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t1").unwrap();
        assert_eq!(snapshot.watermark.session_meta_id, "t1");
        assert!(!snapshot.stamp.is_short_usable());
        // 短复核仍拒绝（内容戳不是短凭据）。
        assert!(!verified_history_stamp_holds_at_path(
            &snapshot.stamp,
            &path
        ));
    }

    /// NQ 的绑定路径读取（`_at` 入口，含追加段）同样不受 UIA 形态门约束，
    /// 且签发的戳一律不可当短凭据；冻结前缀与新增记录的既有语义不变。
    #[cfg(windows)]
    #[test]
    fn nq_bound_path_reads_keep_legacy_semantics_and_no_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();

        let snapshot = read_exact_formal_snapshot_at(&path, "t1").unwrap();
        assert!(!snapshot.stamp.is_short_usable());
        assert_eq!(snapshot.watermark.record_count, 2);

        wait_for_distinct_timestamp_tick();
        let grown = format!(
            "{}\n{}\n{}\n",
            meta("t1"),
            user("before"),
            user("new payload")
        );
        std::fs::write(&path, &grown).unwrap();
        let appended = read_exact_formal_append_at(&path, &snapshot.watermark).unwrap();
        assert_eq!(appended.exact_users.len(), 1);
        assert_eq!(
            appended.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
        assert!(!appended.stamp.is_short_usable());
        assert_eq!(appended.watermark.record_count, 3);
    }

    #[cfg(windows)]
    #[test]
    fn append_allows_oversized_historical_line_in_frozen_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let big_text = "x".repeat(MAX_APPEND_RECORD_BYTES + 4096);
        let prefix = format!("{}\n{}\n", meta("t1"), user(&big_text));
        std::fs::write(&path, &prefix).unwrap();
        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t1").unwrap();

        let appended = format!(
            "{prefix}{}\n{}\n{}\n{}\n",
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
            user("测试发送"),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"收到，发送正常。"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}"#
        );
        std::fs::write(&path, &appended).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let result =
            read_formal_turn_append_from_file_limited(&mut file, &snapshot.watermark, 64)
                .expect("冻结前缀中的历史超长行不应阻塞追加段对账");
        assert_eq!(result.events.len(), 4);
    }
}
