//! 两根共用一个 TPS 事务，各文件独立推进。只接受主 transcript 的同次完整请求。
mod timing;
use super::{host_instance_tag, TAIL_READ_MAX_BYTES};
use crate::monitor::antigravity::transcript::{
    files, model_step, reconcile_owner, timestamp_ms, CallSequence,
};
use crate::services::tps::{
    model::*,
    store::{TPS_BATCH_MAX_ROWS, TPS_RETENTION_MS},
};
use crate::services::usage::error::UsageError;
use crate::session::ProcessForm;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

pub const SOURCE: &str = "antigravity";
const APP: &str = "antigravity-app";
const CLI: &str = "antigravity-cli";
const UNKNOWN: &str = "antigravity-unknown";

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    offsets: BTreeMap<String, Position>,
    next: usize,
    #[serde(default)]
    // 同一次调用从无 ID 到有 ID 时认回首次使用的键。两个不同的原生 ID 始终分别入库。
    owners: BTreeMap<String, (String, u8, i64)>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    // 仅传递本批身份依据，持久映射由事实事务独立维护，不能依赖文件游标存活。
    #[serde(default)]
    identities: BTreeMap<String, Identity>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub native: Option<String>,
    pub replays: std::collections::BTreeSet<String>,
    pub strength: u8,
    // 同一份原生步骤元数据中的创建、生成结束、步骤完成时刻，用于核对晚到字段。
    #[serde(default)]
    pub completion: Option<(i64, i64, i64)>,
}

#[derive(Default, Serialize, Deserialize)]
struct Position {
    offset: u64,
    // 校验已消费尾部，避免截短后再增长或同长度替换沿用旧偏移。
    fingerprint: String,
    skipping: bool,
    #[serde(default)]
    sequence: CallSequence,
    #[serde(default)]
    db_stamp: Option<(u64, u64)>,
    // 数据库代际变化时从最早待补位置重读。追至本批起始时的文件尾前不再回卷，避免热库饿死后续行。
    #[serde(default)]
    replay_until: u64,
    #[serde(default)]
    checkpoint: Option<(u64, String, CallSequence)>,
}

/// 同批合并与事务内补写共用三时刻校验。旧步骤完成时刻须由带生成结束的同一条原生记录再次证实。
pub(crate) fn verified_finish(
    start: i64,
    end: i64,
    response: Option<i64>,
    previous_end: i64,
    proof: Option<(i64, i64, i64)>,
) -> bool {
    proof == Some((start, end, previous_end))
        && start < end
        && end < previous_end
        && response == end.checked_sub(start)
}

fn fingerprint(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(&bytes[bytes.len().saturating_sub(256)..])
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn same_generation(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (a.dev(), a.ino(), a.ctime(), a.ctime_nsec())
            != (b.dev(), b.ino(), b.ctime(), b.ctime_nsec())
        {
            return false;
        }
    }
    a.len() == b.len()
        && a.modified().ok() == b.modified().ok()
        && a.created().ok() == b.created().ok()
}

// 同一文件句柄读取旧指纹窗口和新增字节。校验后只用内存中的该代字节推进指纹。
fn stable_tail(
    path: &Path,
    pos: &mut Position,
    budget: &mut usize,
    after_read: impl FnOnce(),
) -> std::io::Result<Option<(Vec<u8>, usize, bool)>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    let start = pos.offset.saturating_sub(256);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(pos.offset - start)
        .read_to_end(&mut bytes)?;
    let reset =
        pos.offset > before.len() || (pos.offset > 0 && fingerprint(&bytes) != pos.fingerprint);
    if reset {
        file.seek(SeekFrom::Start(0))?;
        bytes.clear();
    }
    let prefix = bytes.len();
    (&mut file).take(*budget as u64).read_to_end(&mut bytes)?;
    *budget -= bytes.len() - prefix;
    after_read();
    if !same_generation(&before, &file.metadata()?)
        || !std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_file() && same_generation(&before, &m))
    {
        return Ok(None);
    }
    if reset {
        *pos = Position::default();
    }
    let eof = pos.offset + (bytes.len() - prefix) as u64 >= before.len();
    Ok(Some((bytes, prefix, eof)))
}

pub(crate) fn identities(cursor: &SourceCursor) -> BTreeMap<String, Identity> {
    serde_json::from_str::<Cursor>(&cursor.value)
        .unwrap_or_default()
        .identities
}

fn precise_ms(value: &Value) -> Option<i64> {
    // 秒级 created_at 无法支撑短请求速度。只接收毫秒（或更细）精度。
    let precise = value.as_str().is_some_and(|s| {
        s.split_once('.')
            .is_some_and(|(_, tail)| tail.bytes().take_while(u8::is_ascii_digit).count() >= 3)
    }) || value.as_i64().is_some_and(|n| n >= 1_000_000_000_000);
    precise.then(|| timestamp_ms(value)).flatten()
}

fn request_window(v: &Value) -> Option<(i64, i64)> {
    let start = precise_ms(v.get("created_at").or_else(|| v.get("createdAt"))?)?;
    let end = precise_ms(
        v.get("finished_generating_at")
            .or_else(|| v.get("finishedGeneratingAt"))?,
    )?;
    (start > 0 && end > start).then_some((start, end))
}

fn io_error(e: std::io::Error) -> UsageError {
    UsageError::internal(format!("antigravity-transcript: {:?}", e.kind()))
}

pub fn read_incremental(
    home: &Path,
    cursor: &SourceCursor,
    now_ms: i64,
) -> Result<ReadBatch, UsageError> {
    let mut state: Cursor = serde_json::from_str(&cursor.value).unwrap_or_default();
    state.identities.clear();
    let root = home.join(".gemini");
    let host = host_instance_tag(&root);
    let mut paths = Vec::new();
    for (name, source) in [("antigravity", APP), ("antigravity-cli", CLI)] {
        for (id, path) in files(&root.join(name)).map_err(io_error)? {
            paths.push((format!("{source}/{id}"), source, id, path));
        }
    }
    paths.sort_unstable();
    state
        .offsets
        .retain(|k, _| paths.binary_search_by(|p| p.0.cmp(k)).is_ok());
    state
        .owners
        .retain(|_, (_, _, end)| *end > now_ms.saturating_sub(TPS_RETENTION_MS));
    state
        .aliases
        .retain(|_, primary| state.owners.contains_key(primary));
    let mut rows: BTreeMap<String, (TpsObservation, u8)> = BTreeMap::new();
    let mut budget = TAIL_READ_MAX_BYTES;
    let mut db_budget = TAIL_READ_MAX_BYTES;
    let mut db_queries = TPS_BATCH_MAX_ROWS;
    for _ in 0..paths.len().min(200) {
        if budget == 0 || rows.len() == TPS_BATCH_MAX_ROWS {
            break;
        }
        let (key, origin, id, path) = &paths[state.next % paths.len()];
        state.next = (state.next + 1) % paths.len();
        let pos = state.offsets.entry(key.clone()).or_default();
        let db_path = root
            .join(if *origin == APP {
                "antigravity"
            } else {
                "antigravity-cli"
            })
            .join("conversations")
            .join(format!("{id}.db"));
        let stamp = timing::stamp(&db_path);
        if stamp.is_some() && (db_budget < timing::STEP_LIMIT || db_queries == 0) {
            state.next = (state.next + paths.len() - 1) % paths.len();
            break;
        }
        let refreshing = stamp.is_some() && pos.db_stamp != stamp && pos.replay_until == 0;
        if refreshing {
            if let Some((offset, fingerprint, sequence)) = pos.checkpoint.take() {
                pos.replay_until = path.metadata().map_err(io_error)?.len();
                pos.offset = offset;
                pos.fingerprint = fingerprint;
                pos.sequence = sequence;
                pos.skipping = false;
            } else if pos.db_stamp.is_none() {
                *pos = Position::default();
            }
        }
        let Some((bytes, prefix, eof)) =
            stable_tail(path, pos, &mut budget, || {}).map_err(io_error)?
        else {
            continue;
        };
        if prefix == bytes.len() {
            continue;
        }
        let db = match stamp.and_then(|_| timing::Native::open(&db_path, &mut db_budget)) {
            Some(timing::Loaded::Locked) => continue,
            Some(timing::Loaded::RetryNextRound) => {
                state.next = (state.next + paths.len() - 1) % paths.len();
                break;
            }
            Some(timing::Loaded::Ready(db)) => {
                if refreshing || pos.replay_until == 0 || pos.db_stamp.is_none() {
                    pos.db_stamp = stamp;
                }
                Some(db)
            }
            None => None,
        };
        let before = pos.offset;
        let checkpoint = (before, pos.fingerprint.clone(), pos.sequence.clone());
        let mut needs_timing = false;
        let mut deferred = false;
        for line in bytes[prefix..].split_inclusive(|&b| b == b'\n') {
            if !line.ends_with(b"\n") {
                if eof {
                    pos.replay_until = 0;
                }
                // 半行等下轮。单行超整批上限时丢到下一换行，避免卡死或解析后半行。
                if !eof && line.len() == TAIL_READ_MAX_BYTES {
                    pos.skipping = true;
                    pos.offset += line.len() as u64;
                }
                break;
            }
            pos.offset += line.len() as u64;
            if std::mem::take(&mut pos.skipping) {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let Some(mut step) = model_step(&value, id) else {
                continue;
            };
            let direct = request_window(&value);
            // 父目录可带子会话的副本。即使步骤号、时刻和计数相同，也不能借用父库计时。
            let local = step.conversation_id == *id
                && [
                    "conversation_id",
                    "conversationId",
                    "origin_conversation_id",
                ]
                .iter()
                .all(|field| {
                    value
                        .get(field)
                        .and_then(Value::as_str)
                        .is_none_or(|cid| cid.trim() == id)
                });
            let native = if let Some(db) = db.as_ref().filter(|_| local) {
                if db_queries == 0 || db_budget < timing::STEP_LIMIT {
                    deferred = true;
                    pos.offset -= line.len() as u64;
                    break;
                }
                db_queries -= 1;
                match db.timing(&value, &step, &mut db_budget) {
                    Ok(t) => t,
                    Err(()) => {
                        // 只回退当前未消费行。锁释放不一定改变数据库时间戳。
                        pos.offset -= line.len() as u64;
                        break;
                    }
                }
            } else {
                None
            };
            let native = native.filter(|t| {
                direct.is_none_or(|w| w == (t.start, t.end))
                    && (t.response.is_some() || t.first.is_some() || t.generation.is_some())
            });
            let window = native.map(|t| (t.start, t.end)).or(direct);
            needs_timing |= local
                && step.created_at_ms > now_ms.saturating_sub(TPS_RETENTION_MS)
                && native.is_none_or(|t| t.first.is_none() || t.generation.is_none());
            // 扫描时钟早于读取时刻。近期新完成的步骤留待下一拍，远未来异常值不能阻塞后续步骤。
            if window.is_some_and(|(_, end)| end > now_ms && end <= now_ms.saturating_add(60_000)) {
                pos.offset -= line.len() as u64;
                break;
            }
            pos.sequence.identify(&value, &mut step);
            let Some((start, end)) = window else { continue };
            if end <= now_ms.saturating_sub(TPS_RETENTION_MS) || end > now_ms {
                continue;
            }
            if step.output_tokens <= 0 || (native.is_none() && step.created_at_ms != start) {
                continue;
            }
            if let Some(primary) = step
                .native_key
                .as_ref()
                .and_then(|id| state.aliases.get(id))
            {
                step.call_key.clone_from(primary);
            }
            if let Some(replay) = &step.replay_key {
                if let Some(native) = &step.native_key {
                    if !state.aliases.contains_key(native)
                        && !state.aliases.contains_key(replay)
                        && (state.owners.contains_key(replay) || rows.contains_key(replay))
                    {
                        step.call_key.clone_from(replay);
                    }
                    state.aliases.insert(native.clone(), step.call_key.clone());
                    state
                        .aliases
                        .entry(replay.clone())
                        .or_insert_with(|| step.call_key.clone());
                } else if let Some(primary) = state.aliases.get(replay) {
                    step.call_key.clone_from(primary);
                }
            }
            let identity = state.identities.entry(step.call_key.clone()).or_default();
            if let Some(t) = native.filter(|t| t.response.is_some()) {
                identity.completion = t.completed.map(|completed| (t.start, t.end, completed));
            }
            if let Some(native) = step.native_key {
                identity.native = Some(native);
            }
            if let Some(replay) = step.replay_key {
                identity.replays.insert(replay);
            }
            let source = match step.form {
                Some(ProcessForm::App) => APP,
                Some(ProcessForm::Cli) => CLI,
                None => *origin,
            };
            let explicit = if step.form.is_some() { 2 } else { 0 };
            rows.entry(step.call_key.clone())
                .and_modify(|(obs, strong)| {
                    if let Some(t) = native.filter(|_| {
                        obs.started_at_ms == start
                            && obs.model == step.model
                            && obs.output_tokens == Some(step.output_tokens)
                    }) {
                        // 首份只有步骤完成时刻和 TTFT。完整副本须与旧首点一致，不能移动已核实的请求窗。
                        if obs.response_elapsed_ms.is_none()
                            && obs.generation_ms.is_none()
                            && obs.first_token_at_ms.is_some_and(|first| {
                                (start..=end).contains(&first)
                                    && t.first.is_none_or(|other| other == first)
                            })
                            && verified_finish(
                                start,
                                end,
                                t.response,
                                obs.ended_at_ms,
                                identity.completion,
                            )
                        {
                            obs.ended_at_ms = end;
                        }
                        if obs.ended_at_ms == end {
                            obs.response_elapsed_ms = obs.response_elapsed_ms.or(t.response);
                            obs.first_token_at_ms = obs.first_token_at_ms.or(t.first);
                            obs.generation_ms = obs.generation_ms.or(t.generation);
                        }
                    }
                    if explicit == 2 && *strong < 2 {
                        obs.source = source.into();
                        *strong = 2;
                    } else if explicit == *strong && obs.source != source {
                        obs.source = UNKNOWN.into();
                        *strong = if explicit == 2 { 3 } else { 1 };
                    }
                })
                .or_insert_with(|| {
                    (
                        TpsObservation {
                            source: source.into(),
                            host_instance: host.clone(),
                            stable_call_key: step.call_key,
                            started_at_ms: start,
                            ended_at_ms: end,
                            response_elapsed_ms: native.map_or(Some(end - start), |t| t.response),
                            generation_ms: native.and_then(|t| t.generation),
                            first_token_at_ms: native.and_then(|t| t.first),
                            native_duration_ms: None,
                            output_tokens: Some(step.output_tokens),
                            output_scope: OutputScope::ProviderReported,
                            model: step.model,
                            session_key: Some(host_instance_tag(Path::new(&step.conversation_id))),
                            channel: None,
                            turn_key: None,
                            tool_ms: None,
                            purpose: Purpose::MainTask,
                            outcome: Outcome::Success,
                            method: TimingMethod::ClientNative,
                            failure_reason: None,
                        },
                        explicit,
                    )
                });
            if rows.len() == TPS_BATCH_MAX_ROWS {
                break;
            }
        }
        if needs_timing && pos.offset != before {
            pos.checkpoint.get_or_insert(checkpoint);
        }
        if pos.offset >= pos.replay_until {
            pos.replay_until = 0;
        }
        if pos.offset != before {
            pos.fingerprint = fingerprint(&bytes[..prefix + (pos.offset - before) as usize]);
        }
        if deferred {
            state.next = (state.next + paths.len() - 1) % paths.len();
            break;
        }
    }
    for (key, (obs, strength)) in &mut rows {
        if let Some((old, level, _)) = state.owners.get(key) {
            (obs.source, *strength) = reconcile_owner(old, *level, &obs.source, *strength);
        }
        state.identities.entry(key.clone()).or_default().strength = *strength;
        state.owners.insert(
            key.clone(),
            (obs.source.clone(), *strength, obs.ended_at_ms),
        );
    }
    let next_cursor = SourceCursor {
        source: SOURCE.into(),
        value: serde_json::to_string(&state).map_err(|e| UsageError::internal(e.to_string()))?,
    };
    Ok(ReadBatch {
        observations: rows.into_values().map(|(obs, _)| obs).collect(),
        source_state: SourceState {
            source: SOURCE.into(),
            cursor: SourceCursor::empty(SOURCE),
            ok: true,
            detail: None,
        },
        diagnostics: vec![],
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_precise_positive_window() {
        let mut row = json!({"created_at":"2026-01-01T00:00:00.000Z","duration_seconds":4});
        assert_eq!(request_window(&row), None);
        row["completed_at"] = json!("2026-01-01T00:00:01.234Z");
        assert_eq!(request_window(&row), None);
        row["finished_generating_at"] = row["completed_at"].clone();
        assert_eq!(request_window(&row).map(|(a, b)| b - a), Some(1234));
        row["created_at"] = json!("2026-01-01T00:00:00Z");
        assert_eq!(request_window(&row), None);
        row["created_at"] = json!("2026-01-01T00:00:01.235Z");
        assert_eq!(request_window(&row), None);
    }

    #[test]
    fn dual_roots_and_partial_lines_are_incremental() {
        use std::io::Write;
        let home = tempfile::tempdir().unwrap();
        let now = 1_800_000_000_000_i64;
        let record = json!({"type":"PLANNER_RESPONSE", "status":"DONE", "model":"fixture",
            "step_index":1, "input_tokens":100,"output_tokens":80,
            "created_at":now-2000,"finished_generating_at":now});
        let mut other = record.clone();
        other["step_index"] = json!(2);
        other["status"] = json!("CANCELLED");
        let path = |root: &str| {
            home.path()
                .join(".gemini")
                .join(root)
                .join("brain/session-1")
                .join(crate::monitor::antigravity::transcript::LOG)
        };
        for root in ["antigravity", "antigravity-cli"] {
            let file = path(root);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, format!("{record}\n{other}\n")).unwrap();
        }
        let read = |cursor: &SourceCursor| read_incremental(home.path(), cursor, now).unwrap();
        let first = read(&SourceCursor::empty(SOURCE));
        assert_eq!(first.observations.len(), 1);
        let obs = &first.observations[0];
        assert_eq!(obs.source, UNKNOWN);
        assert_eq!(obs.response_elapsed_ms, Some(2000));
        assert_eq!(obs.generation_ms, None);
        assert_eq!(obs.first_token_at_ms, None);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path("antigravity-cli"))
            .unwrap();
        other["status"] = json!("DONE");
        write!(file, "{other}").unwrap();
        let partial = read(&first.next_cursor);
        assert!(partial.observations.is_empty());
        writeln!(file).unwrap();
        let completed = read(&partial.next_cursor);
        assert_eq!(completed.observations.len(), 1);
        assert_eq!(completed.observations[0].source, CLI);
        assert!(read(&completed.next_cursor).observations.is_empty());
    }

    #[test]
    fn rotation_discards_tail_and_preserves_position() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("transcript.jsonl");
        std::fs::write(&path, b"prefix\nold\n").unwrap();
        let mut pos = Position {
            offset: 7,
            fingerprint: fingerprint(b"prefix\n"),
            ..Default::default()
        };
        let mut budget = TAIL_READ_MAX_BYTES;
        let tail = stable_tail(&path, &mut pos, &mut budget, || {
            std::fs::rename(&path, home.path().join("old")).unwrap();
            std::fs::write(&path, b"replacement\nnew\n").unwrap();
        })
        .unwrap();
        assert!(tail.is_none());
        assert_eq!(pos.offset, 7);
        let (new, prefix, _) = stable_tail(&path, &mut pos, &mut budget, || {})
            .unwrap()
            .unwrap();
        assert_eq!(&new[prefix..], b"replacement\nnew\n");
        assert_eq!(pos.offset, 0);
    }

    #[test]
    fn recent_future_waits_but_far_future_does_not_block() {
        let home = tempfile::tempdir().unwrap();
        let now = 1_800_000_000_000_i64;
        let path = home
            .path()
            .join(".gemini/antigravity/brain/session-1")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let row = |idx, end: i64| {
            json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"fixture","step_index":idx,
            "input_tokens":7,"output_tokens":5,"created_at":end-1000,"finished_generating_at":end})
        };
        std::fs::write(
            path,
            format!(
                "{}\n{}\n{}\n",
                row(1, now + 600_000),
                row(2, now),
                row(3, now + 1)
            ),
        )
        .unwrap();
        let first = read_incremental(home.path(), &SourceCursor::empty(SOURCE), now).unwrap();
        assert_eq!(first.observations.len(), 1);
        assert_eq!(first.observations[0].ended_at_ms, now);
        let next = read_incremental(home.path(), &first.next_cursor, now + 1).unwrap();
        assert_eq!(next.observations.len(), 1);
        assert_eq!(next.observations[0].ended_at_ms, now + 1);
    }

    #[test]
    fn untimed_steps_advance_the_same_retry_sequence() {
        let home = tempfile::tempdir().unwrap();
        let now = 1_800_000_000_000_i64;
        let path = home
            .path()
            .join(".gemini/antigravity/brain/session-1")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let first = json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"fixture","step_index":1,
            "input_tokens":7,"output_tokens":5,"created_at":now-1000});
        let mut second = first.clone();
        second["step_index"] = json!(2);
        second["finished_generating_at"] = json!(now);
        std::fs::write(path, format!("{first}\n{second}\n")).unwrap();
        let batch = read_incremental(home.path(), &SourceCursor::empty(SOURCE), now).unwrap();
        let mut sequence = CallSequence::default();
        let mut a = model_step(&first, "session-1").unwrap();
        let mut b = model_step(&second, "session-1").unwrap();
        sequence.identify(&first, &mut a);
        sequence.identify(&second, &mut b);
        assert_ne!(a.call_key, b.call_key);
        assert_eq!(batch.observations.len(), 1);
        assert_eq!(batch.observations[0].stable_call_key, b.call_key);
    }

    #[test]
    fn agy_p3_tps_native_ids_separate_lookalikes_and_unify_updated_content() {
        let temp = tempfile::tempdir().unwrap();
        let now = 1_800_000_000_000_i64;
        let mut a = json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"fixture","step_index":1,
            "model_call_id":"A","input_tokens":7,"output_tokens":5,"created_at":now-1000,"finished_generating_at":now});
        let path = |root: &str| {
            temp.path()
                .join(".gemini")
                .join(root)
                .join("brain/shared")
                .join(crate::monitor::antigravity::transcript::LOG)
        };
        let mut b = a.clone();
        b["model_call_id"] = json!("B");
        for (root, record) in [("antigravity", &a), ("antigravity-cli", &b)] {
            std::fs::create_dir_all(path(root).parent().unwrap()).unwrap();
            std::fs::write(path(root), format!("{record}\n")).unwrap();
        }
        let batch = read_incremental(temp.path(), &SourceCursor::empty(SOURCE), now).unwrap();
        assert_eq!(batch.observations.len(), 2);
        a["content"] = json!("completed text");
        std::fs::write(path("antigravity-cli"), format!("{a}\n")).unwrap();
        let batch = read_incremental(temp.path(), &SourceCursor::empty(SOURCE), now).unwrap();
        assert_eq!(batch.observations.len(), 1);
    }

    #[test]
    fn agy_tps_alias_survives_cursor_loss_and_partial_native_replay() {
        use crate::services::tps::store;
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&db).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let now = 1_800_000_000_000_i64;
        let path = temp
            .path()
            .join(".gemini/antigravity/brain/shared")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut row = json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"fixture","step_index":1,
            "input_tokens":7,"output_tokens":5,"created_at":now-1000,"finished_generating_at":now});
        let read = |row: &Value, cursor: &SourceCursor| {
            std::fs::write(&path, format!("{row}\n")).unwrap();
            read_incremental(temp.path(), cursor, now).unwrap()
        };
        let empty = SourceCursor::empty(SOURCE);
        let first = read(&row, &empty);
        store::commit_batch(&mut db, &first).unwrap();
        let primary = first.observations[0].stable_call_key.clone();
        row["model_call_id"] = json!("A");
        let with_id = read(&row, &first.next_cursor);
        store::commit_batch(&mut db, &with_id).unwrap();
        let mut broken = empty.clone();
        broken.value = "{".into();
        for cursor in [&empty, &broken] {
            store::commit_batch(&mut db, &read(&row, cursor)).unwrap();
        }
        let mut native = row.clone();
        native.as_object_mut().unwrap().remove("step_index");
        native["execution_form"] = json!("cli");
        for cursor in [&empty, &with_id.next_cursor] {
            store::commit_batch(&mut db, &read(&native, cursor)).unwrap();
        }
        let facts = store::load_recent(&db, 0).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].stable_call_key, primary);
        assert_eq!(facts[0].source, CLI);
        native["execution_form"] = json!("app");
        store::commit_batch(&mut db, &read(&native, &empty)).unwrap();
        assert_eq!(store::load_recent(&db, 0).unwrap()[0].source, UNKNOWN);
        row["model_call_id"] = json!("B");
        store::commit_batch(&mut db, &read(&row, &empty)).unwrap();
        assert_eq!(store::load_recent(&db, 0).unwrap().len(), 2);
        let mut second_host = read(&row, &empty);
        second_host.observations[0].host_instance = "other".into();
        store::commit_batch(&mut db, &second_host).unwrap();
        assert_eq!(store::load_recent(&db, 0).unwrap().len(), 3);
        store::purge(&db, now + TPS_RETENTION_MS + 1).unwrap();
        assert!(store::load_recent(&db, 0).unwrap().is_empty());
        assert_eq!(
            store::load_state(&db, "antigravity:identity:v1").unwrap(),
            Some(json!({}))
        );
    }

    #[test]
    fn agy_tps_existing_replay_fact_without_identity_index() {
        use crate::services::tps::store;
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&db).unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = home
            .path()
            .join(".gemini/antigravity/brain/shared")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let now = 1_800_000_000_000_i64;
        let mut row = json!({"type":"PLANNER_RESPONSE","status":"DONE","model":"fixture","step_index":1,
            "input_tokens":7,"output_tokens":5,"created_at":now-1000,"finished_generating_at":now});
        let read = |row: &Value| {
            std::fs::write(&path, format!("{row}\n")).unwrap();
            read_incremental(home.path(), &SourceCursor::empty(SOURCE), now).unwrap()
        };
        let original = read(&row);
        crate::database::dao::tps::upsert_observations_conn(&db, &original.observations).unwrap();
        row["model_call_id"] = json!("A");
        store::commit_batch(&mut db, &read(&row)).unwrap();
        row.as_object_mut().unwrap().remove("step_index");
        store::commit_batch(&mut db, &read(&row)).unwrap();
        assert_eq!(store::load_recent(&db, 0).unwrap(), original.observations);
    }
}
