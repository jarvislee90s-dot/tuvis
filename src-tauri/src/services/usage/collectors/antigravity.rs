//! 每个物理数据根是一条独立游标流。模型步骤先保留原始调用身份，
//! 两端都读完再核对归属。最终防重由账本事务执行，绝不依赖当前活卡。
use super::{file_key_of, file_read_failure_is_benign, DeltaBuilder};
use crate::monitor::antigravity::{
    discovery::{data_roots, read_summary_db_readonly, SUMMARY_DB_FILENAME},
    transcript::{self, model_step, text},
};
use crate::services::usage::{
    collect::{CollectContext, UsageCollector},
    delta::{DetailDelta, DetailKey, IdentifiedCall, SessionCounters, SourceDelta},
    model::{UsageSourceId, UsageSourceStatus},
    project::project_key_of,
    range::{day_key_of_host, hour_key_of_host},
    semantics::{default_policy, normalize, resolve_semantics, RawUsage},
    UsageError,
};
use crate::session::ProcessForm;
use serde_json::Value;
use std::{collections::HashMap, fs::Metadata, sync::Arc};

pub struct AntigravityCollector(pub ProcessForm);

#[derive(serde::Serialize, serde::Deserialize)]
struct FileState {
    version: u8,
    generation: String,
    sequence: transcript::CallSequence,
}

pub fn source(form: ProcessForm) -> UsageSourceId {
    match form {
        ProcessForm::App => UsageSourceId::AntigravityApp,
        ProcessForm::Cli => UsageSourceId::AntigravityCli,
    }
}

// 版本标记与文件身份一起写入。无本版标记的游标不能把旧的零水位当作可靠的已读位置。
// 截断、换文件和重排允许重放，持久调用键会挡住已入账部分。
fn generation(meta: &Metadata) -> String {
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let id = {
        use std::os::windows::fs::MetadataExt;
        meta.creation_time().to_string()
    };
    #[cfg(not(any(unix, windows)))]
    let id = String::new();
    id
}

fn io_error(error: std::io::Error) -> UsageError {
    UsageError::new(
        "usage-source-io",
        format!("Antigravity transcript: {:?}", error.kind()),
    )
}

impl UsageCollector for AntigravityCollector {
    fn source_id(&self) -> UsageSourceId {
        source(self.0)
    }

    fn collect(&self, ctx: &CollectContext<'_>) -> Result<SourceDelta, UsageError> {
        let source_id = self.source_id();
        let mut builder = DeltaBuilder::new(source_id, ctx.provider_rules());
        let (_, root) = data_roots(ctx.home)
            .into_iter()
            .find(|(f, _)| *f == self.0)
            .unwrap();
        let files = transcript::files(&root).map_err(io_error)?;
        if files.is_empty() {
            return Ok(SourceDelta::default());
        }
        let summaries: HashMap<_, _> =
            read_summary_db_readonly(self.0, &root.join(SUMMARY_DB_FILENAME))
                .into_iter()
                .map(|s| (s.conversation_id.clone(), s))
                .collect();
        let mut calls = Vec::new();
        let mut invalid = 0;
        for (file_id, path) in files {
            let key = file_key_of(&root, &path);
            let meta = match path.metadata() {
                Ok(meta) => meta,
                Err(e) if file_read_failure_is_benign(&path, &e) => continue,
                Err(e) => return Err(io_error(e)),
            };
            let stamp = generation(&meta);
            let mut state = ctx
                .cursor_of(&key)
                .and_then(|cursor| serde_json::from_str::<FileState>(&cursor.state_json).ok())
                .filter(|state| state.version == 1 && state.generation == stamp);
            let previous = ctx.cursor_of(&key).filter(|cursor| {
                state.is_some()
                    && cursor.byte_offset >= 0
                    && cursor.byte_offset <= cursor.file_size
                    && !(meta.len() as i64 <= cursor.file_size
                        && meta
                            .modified()
                            .ok()
                            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                            .is_some_and(|m| m.as_millis() as i64 != cursor.mtime_ms))
            });
            let mut read = match ctx.read_incremental_from(&path, &key, previous) {
                Ok(read) => read,
                Err(e) if file_read_failure_is_benign(&path, &e) => continue,
                Err(e) => return Err(io_error(e)),
            };
            if previous.is_some_and(|p| p == &read.next) {
                continue;
            }
            // 轮换发生在读和取尾指纹之间时，不提交相互矛盾的水位。
            let after = path.metadata().map_err(io_error)?;
            if generation(&after) != stamp
                || after.len() != meta.len()
                || after.modified().ok() != meta.modified().ok()
            {
                continue;
            }
            if read.rescan {
                state = None;
            }
            let mut sequence = state.map(|s| s.sequence).unwrap_or_default();
            builder.parsed_files += 1;
            for line in read.lines {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    invalid += 1;
                    continue;
                };
                let Some(mut step) = model_step(&value, &file_id) else {
                    if transcript::completed(&value)
                        && matches!(
                            transcript::step_type(&value),
                            "PLANNER_RESPONSE" | "CHECKPOINT"
                        )
                        && (value.get("input_tokens").is_some()
                            || value.get("output_tokens").is_some())
                    {
                        invalid += 1;
                    }
                    continue;
                };
                sequence.identify(&value, &mut step);
                let cid = step.conversation_id.as_str();
                let summary = summaries.get(cid);
                let cwd =
                    text(&value, "cwd").or_else(|| summary.and_then(|s| s.project_path.as_deref()));
                let parent = text(&value, "root_conversation_id")
                    .or_else(|| text(&value, "rootConversationId"))
                    .or_else(|| text(&value, "parent_conversation_id"))
                    .or_else(|| summary.and_then(|s| s.root_conversation_id.as_deref()))
                    .filter(|id| *id != cid);
                let ts_ms = step.created_at_ms;
                let raw = RawUsage {
                    input_raw: step.input_tokens,
                    cache_read: step.cache_read_tokens.unwrap_or_default(),
                    cache_write: step.cache_write_tokens.unwrap_or_default(),
                    output: step.output_tokens,
                    reasoning: 0, // 已包含在总输出，分项原值仅用于解释。
                    total_raw: step.total_tokens,
                };
                let cache_semantics = resolve_semantics(default_policy(source_id), &raw);
                let Some(normalized) = normalize(&raw, cache_semantics) else {
                    continue;
                };
                let explicit = text(&value, "api_provider").or_else(|| text(&value, "provider"));
                let (provider, provider_kind) = builder.provider_of(explicit, &step.model);
                let mut counters = SessionCounters::default();
                for tool in value
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(name) = text(tool, "name")
                        .or_else(|| tool.get("function").and_then(|f| text(f, "name")))
                    else {
                        continue;
                    };
                    counters.tool_calls += 1;
                    counters.tool_stats.entry(name.to_string()).or_default().0 += 1;
                }
                let owner = step.form.map(source).unwrap_or(source_id);
                let detail = DetailDelta {
                    source_id: owner.db_id().to_owned(),
                    provider_kind,
                    key: DetailKey {
                        session_id: cid.to_owned(),
                        project_key: project_key_of(cwd),
                        model: step.model.clone(),
                        provider,
                        hour_key: hour_key_of_host(ts_ms),
                        day_key: day_key_of_host(ts_ms),
                    },
                    buckets: normalized.buckets,
                    request_total: normalized.request_total,
                    requests: 1,
                    user_est: None,
                    cache_semantics,
                    counters,
                    ts_ms,
                };
                builder.session(
                    cid,
                    cwd,
                    summary.and_then(|s| s.title.clone()),
                    parent.is_some(),
                    parent.map(str::to_owned),
                    None,
                    ts_ms,
                );
                calls.push((step, detail));
            }
            read.next.state_json = serde_json::to_string(&FileState {
                version: 1,
                generation: stamp,
                sequence,
            })
            .map_err(|e| UsageError::internal(e.to_string()))?;
            builder.push_cursor(read.next);
        }
        if invalid != 0 {
            log::warn!(
                "Antigravity: {} invalid or inconsistent transcript steps ({})",
                invalid,
                source_id.db_id()
            );
        }
        let mut delta = builder.finish();
        let dims: HashMap<_, _> = std::mem::take(&mut delta.sessions)
            .into_iter()
            .map(|row| (row.session_id.clone(), Arc::new(row)))
            .collect();
        delta.identified_calls = calls
            .into_iter()
            .map(|(step, detail)| {
                let session = dims[&step.conversation_id].clone();
                IdentifiedCall {
                    strength: if step.form.is_some() { 2 } else { 0 },
                    step,
                    detail,
                    session,
                }
            })
            .collect();
        delta.new_records = delta.identified_calls.len() as i64;
        Ok(delta)
    }
}

/// 两个根都出现同一调用时，只信调用自身的执行端证据。来源冲突或两边都未注明时
/// 计入未归属。保留两边的候选直至各自事务成功，单端失败不吞掉另一端可用的记录。
pub(crate) fn reconcile(sources: &mut [(UsageSourceStatus, SourceDelta)]) {
    let mut evidence = HashMap::<String, (u8, u8)>::new();
    for (_, delta) in sources.iter() {
        for call in &delta.identified_calls {
            let (explicit, roots) = evidence.entry(call.step.call_key.clone()).or_default();
            if let Some(form) = call.step.form {
                *explicit |= if form == ProcessForm::App { 1 } else { 2 };
            }
            *roots |= if call.detail.source_id == UsageSourceId::AntigravityApp.db_id() {
                1
            } else {
                2
            };
        }
    }
    for (_, delta) in sources {
        for call in &mut delta.identified_calls {
            let (explicit, roots) = evidence[&call.step.call_key];
            let owner = match if explicit == 0 { roots } else { explicit } {
                1 => UsageSourceId::AntigravityApp,
                2 => UsageSourceId::AntigravityCli,
                _ => UsageSourceId::AntigravityUnknown,
            };
            call.detail.source_id = owner.db_id().to_owned();
            call.strength = match (explicit, roots) {
                (3, _) => 3,
                (1 | 2, _) => 2,
                (0, 3) => 1,
                _ => 0,
            };
        }
    }
}

// ==== usage 自省锁：以下为排除区（测试代码），勿删勿复制 ====
#[cfg(test)]
mod tests {
    use super::*;

    use crate::database::{dao::usage as dao, schema};
    use crate::services::usage::{
        collect::collect_source,
        ledger::apply_delta_conn,
        model::*,
        query,
        v2::{
            cost_query,
            model::{CostTrendView, DistributionGroup},
        },
    };
    use rusqlite::Connection;
    use serde_json::json;
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
    };

    const NOW: i64 = 1_800_000_000_000;
    fn row(index: u64, input: i64, output: i64) -> Value {
        json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":index,
            "created_at":NOW-1000,"model":"fixture-no-price","api_provider":"fixture-provider",
            "input_tokens":input,"output_tokens":output,"cwd":"/work/agy-project"})
    }

    fn transcript_path(home: &Path, root: &str, id: &str) -> PathBuf {
        let file = home
            .join(".gemini")
            .join(root)
            .join("brain")
            .join(id)
            .join(transcript::LOG);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        file
    }

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        schema::init(&c).unwrap();
        c
    }

    fn run(home: &Path, c: &mut Connection) -> Result<i64, UsageError> {
        let mut scans: Vec<_> = [ProcessForm::App, ProcessForm::Cli]
            .into_iter()
            .map(|form| {
                let src = source(form);
                let cursors = dao::load_cursors_conn(c, src.db_id());
                let (status, delta, stats) =
                    collect_source(&AntigravityCollector(form), home, NOW, &cursors);
                assert!(status.ok);
                assert_eq!(stats.repeat_reads, 0);
                (status, delta)
            })
            .collect();
        reconcile(&mut scans);
        let mut inserted = 0;
        for (status, delta) in scans {
            let stats = apply_delta_conn(c, status.source_id, &delta)?;
            assert!(stats.max_batch_rows <= 200);
            inserted += stats.inserted_calls;
        }
        Ok(inserted)
    }

    fn total(c: &Connection, table: &str) -> i64 {
        c.query_row(
            &format!("SELECT COALESCE(SUM(request_total+output),0) FROM {table}"),
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn agy_p3_both_forms_replay_copies_retries_and_query_conserve_tokens() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut db = conn();
        let mut app = row(1, 700, 200);
        app["cache_read_tokens"] = json!(300);
        app["thinking_tokens"] = json!(80);
        app["response_tokens"] = json!(120);
        app["tool_calls"] = json!([{"id":"one","name":"read_file","args":"PRIVATE"}]);
        let a = transcript_path(root, "antigravity", "shared");
        let b = transcript_path(root, "antigravity-cli", "shared");
        fs::write(&a, format!("{app}\n")).unwrap();
        fs::write(
            a.with_file_name("transcript_full.jsonl"),
            format!("{app}\n"),
        )
        .unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 1);
        let cli = row(3, 300, 100);
        let shared = row(7, 40, 10);
        fs::write(&b, format!("{app}\n{cli}\n{shared}\n")).unwrap();
        fs::write(&a, format!("{app}\n{shared}\n")).unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 2);
        assert_eq!(run(root, &mut db).unwrap(), 0);
        for table in ["usage_detail", "usage_daily"] {
            assert_eq!(total(&db, table), 1650);
        }
        for preset in [UsageRangePreset::Today, UsageRangePreset::Last7d] {
            let range = UsageRange {
                preset,
                from: None,
                to: None,
            };
            let dash = query::dashboard_with_conn(&db, &range, UsageGroupBy::Tool, NOW).unwrap();
            assert_eq!((dash.hero, dash.totals.requests), (1650, 3));
            assert_eq!(
                dash.totals_buckets,
                UsageBuckets {
                    input_fresh: 1040,
                    cache_read: 300,
                    cache_write: 0,
                    output: 310
                }
            );
            assert_eq!(dash.work_summary.tool_avg_ms, None);
            assert!(dash.work_summary.top_tool_ms.is_none());
            for (id, tokens) in [
                ("antigravity-app", 1200),
                ("antigravity-cli", 400),
                ("antigravity-unknown", 50),
            ] {
                let filter = UsageFilters {
                    tool_ids: Some(vec![id.into()]),
                    ..Default::default()
                };
                let records =
                    query::records_with_conn(&db, &range, UsageGroupBy::Tool, &filter, NOW)
                        .unwrap();
                assert_eq!(records.cards.len(), 1);
                assert_eq!(records.cards[0].buckets.total(), tokens);
            }
            let costs = cost_query::grouped_costs_with_conn(
                &db,
                &range,
                DistributionGroup::Tool,
                NOW,
                None,
            )
            .unwrap();
            assert_eq!(costs.groups.len(), 3);
            assert_eq!(
                costs.groups.iter().map(|g| g.unpriced_tokens).sum::<i64>(),
                1650
            );
            assert!(costs.groups.iter().all(|g| g.estimated_usd.is_none()));
            let trend =
                cost_query::cost_trend_with_conn(&db, &range, CostTrendView::Tool, NOW, None)
                    .unwrap();
            assert_eq!(trend.series.len(), 3);
            assert_eq!(
                trend
                    .series
                    .iter()
                    .map(|s| s.total.token_usage)
                    .sum::<i64>(),
                1650
            );
        }
        let mut retry = cli.clone();
        retry["step_index"] = json!(5);
        let mut file = fs::OpenOptions::new().append(true).open(&b).unwrap();
        write!(&mut file, "{retry}").unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 0, "半行不得入账");
        writeln!(&mut file).unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 1);
        drop(file);
        // 截短、重排、老游标、清空游标重采都不能重复记账。
        fs::write(&b, format!("{retry}\n{cli}\n")).unwrap();
        db.execute(
            "UPDATE usage_cursor SET state_json='{}',last_cumulative=0",
            [],
        )
        .unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 0);
        db.execute("DELETE FROM usage_cursor", []).unwrap();
        assert_eq!(run(root, &mut db).unwrap(), 0);
        for table in ["usage_detail", "usage_daily"] {
            assert_eq!(total(&db, table), 2050);
        }
        let facts: (i64,Option<i64>,i64,i64) = db.query_row(
            "SELECT cache_read_tokens,cache_write_tokens,thinking_tokens,response_tokens FROM usage_antigravity_calls WHERE source_id='antigravity-app'",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(facts, (300, None, 80, 120));
    }

    #[test]
    fn agy_p3_parent_copy_explicit_owner_and_original_day_survive_reimport() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = conn();
        let mut child = row(2, 2369, 70);
        child["cache_read_tokens"] = json!(12029);
        child["conversation_id"] = json!("child");
        child["root_conversation_id"] = json!("parent");
        child["execution_form"] = json!("cli");
        child["created_at"] = json!("2026-01-09T04:12:34Z");
        let ts = transcript::timestamp_ms(&child["created_at"]).unwrap();
        for (root, id) in [("antigravity", "parent"), ("antigravity-cli", "child")] {
            fs::write(transcript_path(temp.path(), root, id), format!("{child}\n")).unwrap();
        }
        assert_eq!(run(temp.path(), &mut db).unwrap(), 1);
        assert_eq!(total(&db, "usage_daily"), 14468);
        let dim = dao::load_sessions_conn(&db, None);
        assert_eq!(dim.len(), 1);
        assert_eq!(dim[0].source_id, "antigravity-cli");
        assert!(dim[0].is_subagent);
        let daily = dao::query_daily_conn(&db, &day_key_of_host(ts), &day_key_of_host(ts));
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].project_key, "agy-project");
        assert_eq!(daily[0].provider, "fixture-provider");
        assert_eq!(daily[0].model, "fixture-no-price");
        db.execute_batch("DELETE FROM usage_detail; DELETE FROM usage_cursor;")
            .unwrap();
        assert_eq!(run(temp.path(), &mut db).unwrap(), 0);
        assert_eq!(total(&db, "usage_daily"), 14468);
    }

    #[test]
    fn agy_p3_call_claim_rolls_back_with_daily_failure_and_cursor_failure_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = conn();
        let file = transcript_path(temp.path(), "antigravity", "s1");
        let rows: String = (0..102)
            .map(|index| format!("{}\n", row(index, 10, 2)))
            .collect();
        fs::write(&file, rows).unwrap();
        db.execute_batch("CREATE TRIGGER poison BEFORE INSERT ON usage_daily BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        assert!(run(temp.path(), &mut db).is_err());
        for table in [
            "usage_detail",
            "usage_daily",
            "usage_cursor",
            "usage_antigravity_calls",
        ] {
            assert_eq!(dao::count_rows_conn(&db, table), 0);
        }
        db.execute_batch("DROP TRIGGER poison; CREATE TRIGGER poison BEFORE INSERT ON usage_cursor BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        assert!(run(temp.path(), &mut db).is_err());
        db.execute_batch("DROP TRIGGER poison").unwrap();
        assert_eq!(run(temp.path(), &mut db).unwrap(), 0);
        assert_eq!(dao::count_rows_conn(&db, "usage_antigravity_calls"), 102);
        assert_eq!(total(&db, "usage_detail"), 1224);
        assert_eq!(total(&db, "usage_daily"), 1224);
        assert_eq!(dao::count_rows_conn(&db, "usage_cursor"), 1);
    }

    #[test]
    fn agy_p3_compaction_reindex_late_identity_and_reassignment_are_atomic() {
        let home = tempfile::tempdir().unwrap();
        let mut db = conn();
        let mut first = row(7, 400, 50);
        first["tool_calls"] = json!([{"name":"read_file"}]);
        let app = transcript_path(home.path(), "antigravity", "shared");
        fs::write(&app, format!("{first}\n")).unwrap();
        assert_eq!(run(home.path(), &mut db).unwrap(), 1);
        first["step_index"] = json!(1);
        first["request_id"] = json!("native-call-1");
        fs::write(&app, format!("{first}\n")).unwrap();
        assert_eq!(
            run(home.path(), &mut db).unwrap(),
            0,
            "重编号和补 ID 均属重放"
        );
        first["execution_form"] = json!("cli");
        let cli = transcript_path(home.path(), "antigravity-cli", "shared");
        fs::write(&cli, format!("{first}\n")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER abort_move BEFORE INSERT ON usage_daily
            WHEN NEW.source_id='antigravity-cli' BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        )
        .unwrap();
        assert!(run(home.path(), &mut db).is_err());
        let owner = |db: &Connection, table: &str| -> String {
            db.query_row(&format!("SELECT source_id FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        for table in [
            "usage_antigravity_calls",
            "usage_detail",
            "usage_daily",
            "usage_session",
        ] {
            assert_eq!(owner(&db, table), "antigravity-app");
        }
        db.execute_batch("DROP TRIGGER abort_move;").unwrap();
        assert_eq!(run(home.path(), &mut db).unwrap(), 0);
        for table in [
            "usage_antigravity_calls",
            "usage_detail",
            "usage_daily",
            "usage_session",
        ] {
            assert_eq!(dao::count_rows_conn(&db, table), 1);
            assert_eq!(owner(&db, table), "antigravity-cli");
        }
        assert_eq!(total(&db, "usage_detail"), 450);
        assert_eq!(total(&db, "usage_daily"), 450);
        first["execution_form"] = json!("app");
        fs::write(&app, format!("{first}\n")).unwrap();
        assert_eq!(run(home.path(), &mut db).unwrap(), 0);
        assert_eq!(owner(&db, "usage_daily"), "antigravity-unknown");
        assert_eq!(total(&db, "usage_detail"), 450);
        assert_eq!(total(&db, "usage_daily"), 450);
    }

    #[test]
    fn agy_p3_missing_cache_and_measured_zero_stay_distinct_when_priced_and_exported() {
        use crate::services::usage::v2::{
            model::{PriceCurrency, PriceOverrideRequest},
            pricing,
        };
        let home = tempfile::tempdir().unwrap();
        let mut db = conn();
        let mut measured = row(1, 30, 10);
        let unknown = measured.clone();
        measured["cache_read_tokens"] = json!(0);
        measured["cache_write_tokens"] = json!(0);
        for (root, value) in [("antigravity", unknown), ("antigravity-cli", measured)] {
            fs::write(
                transcript_path(home.path(), root, root),
                format!("{value}\n"),
            )
            .unwrap();
        }
        assert_eq!(run(home.path(), &mut db).unwrap(), 2);
        pricing::set_override_with_conn(
            &mut db,
            &PriceOverrideRequest {
                normalized_model_id: "fixture-no-price".into(),
                currency: PriceCurrency::Usd,
                input: Some("2".into()),
                cache_read: Some("1".into()),
                cache_write: Some("3".into()),
                output: Some("4".into()),
                time_rule: None,
            },
            NOW,
        )
        .unwrap();
        for preset in [
            UsageRangePreset::Today,
            UsageRangePreset::Last7d,
            UsageRangePreset::Last7d,
        ] {
            let range = UsageRange {
                preset,
                from: None,
                to: None,
            };
            let costs = cost_query::grouped_costs_with_conn(
                &db,
                &range,
                DistributionGroup::Tool,
                NOW,
                None,
            )
            .unwrap();
            let csv =
                query::csv_with_conn(&db, &range, UsageGroupBy::Tool, &Default::default(), NOW)
                    .unwrap();
            let dash = query::dashboard_with_conn(&db, &range, UsageGroupBy::Tool, NOW).unwrap();
            assert!(dash.totals.cache_read_incomplete && dash.totals.cache_write_incomplete);
            assert_eq!(costs.groups.len(), 2);
            for group in costs.groups {
                let absent = group.source_ids == [UsageSourceId::AntigravityApp];
                assert_eq!(group.rows[0].components.cache_read.is_none(), absent);
                assert_eq!(group.rows[0].components.cache_write.is_none(), absent);
                assert_eq!(group.cache_hit_rate.is_none(), absent);
                assert_eq!(group.estimated_usd.as_deref(), Some("0.0001"));
                let cells: Vec<_> = csv
                    .lines()
                    .find(|l| l.starts_with(group.source_ids[0].db_id()))
                    .unwrap()
                    .split(',')
                    .collect();
                for i in [3, 4, 7] {
                    assert_eq!(cells[i].is_empty(), absent);
                }
            }
            if preset == UsageRangePreset::Last7d {
                db.execute_batch("DELETE FROM usage_detail").unwrap();
            }
        }
    }

    #[test]
    fn agy_p3_native_call_identity_beats_lookalikes_and_late_cache_is_counted_once() {
        let home = tempfile::tempdir().unwrap();
        let mut db = conn();
        let app = transcript_path(home.path(), "antigravity", "shared");
        let cli = transcript_path(home.path(), "antigravity-cli", "shared");
        let mut a = row(1, 700, 200);
        a["model_call_id"] = json!("A");
        let mut b = a.clone();
        b["model_call_id"] = json!("B");
        fs::write(&app, format!("{a}\n")).unwrap();
        fs::write(&cli, format!("{b}\n")).unwrap();
        assert_eq!(run(home.path(), &mut db).unwrap(), 2);
        assert_eq!(total(&db, "usage_detail"), 1800);
        a["content"] = json!("incomplete record filled in");
        a["cache_read_tokens"] = json!(300);
        fs::write(&cli, format!("{b}\n{a}\n")).unwrap();
        for _ in 0..2 {
            db.execute("DELETE FROM usage_cursor", []).unwrap();
            assert_eq!(run(home.path(), &mut db).unwrap(), 0);
            assert_eq!(total(&db, "usage_detail"), 2100);
            assert_eq!(total(&db, "usage_daily"), 2100);
            assert_eq!(dao::count_rows_conn(&db, "usage_antigravity_calls"), 2);
        }
        assert_eq!(
            db.query_row(
                "SELECT cache_read FROM usage_daily WHERE source_id='antigravity-app'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            300
        );
    }

    #[test]
    fn agy_p3_late_cache_keeps_other_calls_in_the_same_bucket_intact() {
        for move_to_cli in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let mut db = conn();
            let app = transcript_path(home.path(), "antigravity", "shared");
            let mut first = row(1, 700, 200);
            first["model_call_id"] = json!("A");
            let mut other = row(2, 200, 100);
            other["model_call_id"] = json!("B");
            other["cache_read_tokens"] = json!(10);
            other["cache_write_tokens"] = json!(5);
            fs::write(&app, format!("{first}\n{other}\n")).unwrap();
            assert_eq!(run(home.path(), &mut db).unwrap(), 2);
            assert_eq!(total(&db, "usage_daily"), 1215);
            first["cache_read_tokens"] = json!(300);
            first["cache_write_tokens"] = json!(50);
            if move_to_cli {
                first["execution_form"] = json!("cli");
            }
            fs::write(&app, format!("{first}\n{other}\n")).unwrap();
            for _ in 0..2 {
                db.execute("DELETE FROM usage_cursor", []).unwrap();
                assert_eq!(run(home.path(), &mut db).unwrap(), 0);
                for table in ["usage_detail", "usage_daily"] {
                    assert_eq!(total(&db, table), 1565);
                    let sql = format!(
                        "SELECT requests,cache_read,cache_write,request_total,output
                         FROM {table} WHERE source_id=?1"
                    );
                    let bucket = |source| -> (i64, i64, i64, i64, i64) {
                        db.query_row(&sql, [source], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })
                        .unwrap()
                    };
                    if move_to_cli {
                        assert_eq!(bucket("antigravity-app"), (1, 10, 5, 215, 100));
                        assert_eq!(bucket("antigravity-cli"), (1, 300, 50, 1050, 200));
                    } else {
                        assert_eq!(bucket("antigravity-app"), (2, 310, 55, 1265, 300));
                    }
                }
            }
        }
    }

    #[test]
    fn agy_p3_old_unmapped_claim_is_never_subtracted_from_an_empty_day() {
        let home = tempfile::tempdir().unwrap();
        let mut db = conn();
        let mut step = row(1, 300, 100);
        let old_key = model_step(&step, "old").unwrap().call_key;
        db.execute("INSERT INTO usage_antigravity_calls(call_key,source_id,input_tokens,output_tokens) VALUES (?1,'antigravity-app',300,100)",[old_key]).unwrap();
        // 升级前记录没有原生 ID。首次重读已经补 ID，也应按旧步骤键认回。
        step["model_call_id"] = json!("first");
        let path = transcript_path(home.path(), "antigravity-cli", "old");
        for _ in 0..2 {
            step["execution_form"] = json!("cli");
            fs::write(&path, format!("{step}\n")).unwrap();
            db.execute("DELETE FROM usage_cursor", []).unwrap();
            assert_eq!(run(home.path(), &mut db).unwrap(), 0);
            assert_eq!(dao::count_rows_conn(&db, "usage_antigravity_calls"), 1);
            assert_eq!(dao::count_rows_conn(&db, "usage_cursor"), 1);
        }
        // 另一原生 ID 不能借同一旧键并入上一调用。
        step["model_call_id"] = json!("different");
        fs::write(&path, format!("{step}\n")).unwrap();
        db.execute("DELETE FROM usage_cursor", []).unwrap();
        assert_eq!(run(home.path(), &mut db).unwrap(), 1);
        assert_eq!(dao::count_rows_conn(&db, "usage_antigravity_calls"), 2);
    }

    #[test]
    fn agy_p3_source_roots_independent() {
        assert_eq!(source(ProcessForm::App).db_id(), "antigravity-app");
        assert_eq!(source(ProcessForm::Cli).db_id(), "antigravity-cli");
    }
}
// ==== usage 自省锁：排除区结束，勿删勿复制 ====
