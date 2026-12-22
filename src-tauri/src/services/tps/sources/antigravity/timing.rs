//! B16 只读计时。字段依据见功能证据矩阵 U03–04 及 Usage Monitor 的 native-step.mjs。
//! SQLite 的 gen_metadata.idx 不是步骤号，必须用载荷 stepIndices 明确对位。
use crate::monitor::antigravity::transcript::ModelStep;
use rusqlite::{Connection, OpenFlags};
use std::{collections::BTreeMap, path::Path};

use crate::monitor::antigravity::wire::{varint, Field, Message};

impl Message<'_> {
    fn matches_counts(&self, step: &ModelStep) -> bool {
        self.num(2) == Some(step.input_tokens)
            && self.num(3) == Some(step.output_tokens)
            && step
                .cache_read_tokens
                .is_none_or(|n| self.num(5).unwrap_or(0) == n)
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Timing {
    pub start: i64,
    pub end: i64,
    pub response: Option<i64>,
    pub completed: Option<i64>,
    pub first: Option<i64>,
    pub generation: Option<i64>,
}
pub(super) const STEP_LIMIT: usize = 262144;

fn locked(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

pub(super) enum Loaded {
    Locked,
    RetryNextRound,
    Ready(Native),
}

pub(super) struct Native {
    db: Connection,
    by_step: BTreeMap<u64, Option<Vec<u8>>>,
}

pub(super) fn stamp(path: &Path) -> Option<(u64, u64)> {
    if !path.parent()?.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let part = |p: &Path| {
        let m = p.symlink_metadata().ok()?;
        if !m.is_file() {
            return None;
        }
        Some(
            m.modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos() as u64
                ^ m.len(),
        )
    };
    Some((
        part(path)?,
        part(&path.with_extension("db-wal")).unwrap_or_default(),
    ))
}

impl Native {
    pub fn open(path: &Path, budget: &mut usize) -> Option<Loaded> {
        if *budget == 0 || stamp(path).is_none() {
            return None;
        }
        match Self::open_sql(path, budget) {
            Ok(loaded) => Some(loaded),
            Err(e) if locked(&e) => Some(Loaded::Locked),
            Err(_) => None,
        }
    }

    fn open_sql(path: &Path, budget: &mut usize) -> rusqlite::Result<Loaded> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
        let mut by_step = BTreeMap::new();
        // 只缓存有显式步骤关联的尾部记录。单条最多 1 MiB，整轮另有共享字节上限。
        // 先只查长度。共享余额不足时整个文件下轮优先处理；单库本身超限则仅使用步骤起止。
        let size_sql = "SELECT COALESCE(SUM(n),0) FROM
            (SELECT length(data) AS n FROM gen_metadata ORDER BY idx DESC LIMIT 200)";
        let size = db.query_row(size_sql, [], |row| row.get::<_, i64>(0));
        if matches!(&size,Err(e) if locked(e)) {
            return Ok(Loaded::Locked);
        }
        if let Ok(size) = size {
            let size = usize::try_from(size).unwrap_or(usize::MAX);
            if size > super::TAIL_READ_MAX_BYTES - STEP_LIMIT {
                return Ok(Loaded::Ready(Self { db, by_step }));
            }
            if size > budget.saturating_sub(STEP_LIMIT) {
                return Ok(Loaded::RetryNextRound);
            }
            let mut stmt = db.prepare(
                "SELECT CASE WHEN length(data)<=1048576 THEN data END
                FROM gen_metadata ORDER BY idx DESC LIMIT 200",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let Ok(blob) = row.get_ref(0)?.as_blob() else {
                    continue;
                };
                *budget -= blob.len();
                let Some(meta) = Message::parse(blob) else {
                    continue;
                };
                let index = match meta.get(2) {
                    Some(Field::Num(index)) => index,
                    Some(Field::Bytes(mut packed)) => {
                        let Some(index) = varint(&mut packed) else {
                            continue;
                        };
                        if !packed.is_empty() {
                            continue;
                        }
                        index
                    }
                    _ => continue,
                };
                let value = (!meta.has(5)).then(|| blob.to_vec());
                by_step
                    .entry(index)
                    .and_modify(|v| *v = None)
                    .or_insert(value);
            }
        }
        Ok(Loaded::Ready(Self { db, by_step }))
    }

    pub fn timing(
        &self,
        v: &serde_json::Value,
        step: &ModelStep,
        budget: &mut usize,
    ) -> Result<Option<Timing>, ()> {
        let Some(idx) = v.get("step_index").and_then(serde_json::Value::as_u64) else {
            return Ok(None);
        };
        let Ok(sql_idx) = i64::try_from(idx) else {
            return Ok(None);
        };
        let kind = match crate::monitor::antigravity::transcript::step_type(v) {
            "PLANNER_RESPONSE" => 15,
            "CHECKPOINT" => 23,
            _ => return Ok(None),
        };
        let sql = "SELECT metadata FROM steps WHERE idx=?1 AND step_type=?3
                   AND status=3 AND length(metadata)<=?2";
        let blob: Vec<u8> = match self.db.query_row(
            sql,
            rusqlite::params![sql_idx, STEP_LIMIT as i64, kind],
            |row| row.get(0),
        ) {
            Ok(b) => b,
            Err(e) if locked(&e) => return Err(()),
            Err(_) => return Ok(None),
        };
        *budget -= blob.len();
        Ok(self.decode(v, step, idx, kind, &blob))
    }

    fn decode(
        &self,
        v: &serde_json::Value,
        step: &ModelStep,
        idx: u64,
        kind: i32,
        blob: &[u8],
    ) -> Option<Timing> {
        let meta = Message::parse(blob)?;
        let start = meta.millis(1)?;
        let finished = meta.millis(7);
        // completedAt 只用于已完成步骤的分桶与时长上界，不能作为请求吞吐分母。
        let end = if meta.has(7) {
            finished?
        } else {
            meta.millis(8)?
        };
        if end <= start
            || (start % 1000 == 0 && end % 1000 == 0)
            || start / 1000 != step.created_at_ms / 1000
            || (step.created_at_ms % 1000 != 0 && start != step.created_at_ms)
            || !meta.sub(9)?.matches_counts(step)
        {
            return None;
        }
        let mut timing = Timing {
            start,
            end,
            response: finished.map(|t| t - start),
            completed: meta.millis(8).filter(|t| *t >= end),
            ..Default::default()
        };
        let Some(gm) = self
            .by_step
            .get(&idx)
            .and_then(Option::as_deref)
            .and_then(Message::parse)
        else {
            return Some(timing);
        };
        let Some(chat) = gm.sub(1) else {
            return Some(timing);
        };
        let Some(usage) = chat.sub(4) else {
            return Some(timing);
        };
        if !usage.matches_counts(step)
            || chat.has(17)
            || (chat.has(14) && chat.num(14) != Some(0))
            || (gm.has(4) && meta.has(12) && gm.bytes(4) != meta.bytes(12))
            || chat
                .bytes(19)
                .is_some_and(|model| model != step.model.as_bytes())
        {
            return Some(timing);
        }
        let elapsed = end - start;
        let wait = chat.millis(11).filter(|w| *w <= elapsed);
        timing.first = wait.map(|w| start + w);
        // 工具缓冲、思考区间未对齐均不产生均速。缺 TTFT 时要求正文计数完整覆盖输出。
        let plain = kind == 15
            && !meta.has(4)
            && !v
                .get("tool_calls")
                .is_some_and(|t| !t.is_null() && !t.as_array().is_some_and(Vec::is_empty))
            && (!usage.has(9) || usage.num(9) == Some(0))
            && step.thinking_tokens.unwrap_or(0) == 0;
        timing.generation = chat.millis(12).filter(|&duration| {
            if !plain || duration < 100 || duration > elapsed {
                return false;
            }
            match wait {
                Some(wait) if finished.is_some() => (elapsed - wait).abs_diff(duration) <= 2,
                _ => !chat.has(11) && usage.num(10) == Some(step.output_tokens),
            }
        });
        Some(timing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tps::{
        model::SourceCursor,
        sources::antigravity::{read_incremental, SOURCE},
        store,
    };
    use serde_json::json;
    fn var(mut n: u64) -> Vec<u8> {
        let mut out = vec![];
        while n >= 128 {
            out.push((n as u8) | 128);
            n >>= 7;
        }
        out.push(n as u8);
        out
    }
    fn num(id: u64, n: u64) -> Vec<u8> {
        [var(id << 3), var(n)].concat()
    }
    fn bytes(id: u64, b: &[u8]) -> Vec<u8> {
        [var((id << 3) | 2), var(b.len() as u64), b.to_vec()].concat()
    }
    fn time(id: u64, ms: u64) -> Vec<u8> {
        bytes(
            id,
            &[num(1, ms / 1000), num(2, (ms % 1000) * 1_000_000)].concat(),
        )
    }
    const NOW: u64 = 1_800_000_000_000;
    fn generator(idx: u64, output: u64, wait: u64, stream: u64) -> Vec<u8> {
        let usage = [num(2, 7), num(3, output)].concat();
        let chat = [
            bytes(4, &usage),
            time(11, wait),
            time(12, stream),
            bytes(19, b"fixture"),
        ]
        .concat();
        [bytes(1, &chat), bytes(2, &var(idx))].concat()
    }
    #[test]
    fn agy_b16_alignment_late_metadata_and_independent_windows() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".gemini/antigravity-cli");
        let path = root
            .join("brain/shared")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("conversations")).unwrap();
        let mut row = json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":7,"model":"fixture","input_tokens":7,"output_tokens":20,"created_at":NOW/1000});
        std::fs::write(&path, format!("{row}\n")).unwrap();
        let read = |cursor: &SourceCursor| {
            read_incremental(home.path(), cursor, (NOW + 5000) as i64).unwrap()
        };
        let cold = read(&SourceCursor::empty(SOURCE));
        assert!(cold.observations.is_empty());
        let db = Connection::open(root.join("conversations/shared.db")).unwrap();
        db.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB);CREATE TABLE gen_metadata(idx INTEGER PRIMARY KEY,data BLOB);").unwrap();
        let meta = [
            time(1, NOW + 100),
            time(7, NOW + 2600),
            bytes(9, &[num(2, 7), num(3, 20)].concat()),
        ]
        .concat();
        db.execute("INSERT INTO steps VALUES(7,15,3,?1)", [&meta])
            .unwrap();
        let request = read(&cold.next_cursor);
        assert_eq!(request.observations[0].response_elapsed_ms, Some(2500));
        assert_eq!(request.observations[0].generation_ms, None);
        let mut ledger = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&ledger).unwrap();
        store::commit_batch(&mut ledger, &request).unwrap();
        db.execute(
            "INSERT INTO gen_metadata VALUES(97,?1)",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        let full = read(&request.next_cursor);
        let obs = &full.observations[0];
        assert_eq!(obs.generation_ms, Some(2000));
        assert_eq!(obs.first_token_at_ms, Some((NOW + 600) as i64));
        store::commit_batch(&mut ledger, &full).unwrap();
        let facts = store::load_recent(&ledger, 0).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].generation_ms, Some(2000));
        assert_eq!(facts[0].ttft_ms(), Some(500));
        use crate::services::tps::v2::{
            model::{SpeedDashboardQuery, SpeedMetricMode, SpeedRange, SpeedSort},
            query,
        };
        ledger
            .execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES ('usage.settings',?1)",
                [r#"{"enabled":true}"#],
            )
            .unwrap();
        let snap = query::dashboard(
            &ledger,
            &SpeedDashboardQuery {
                range: SpeedRange::Last1h,
                selection: None,
                metric_mode: SpeedMetricMode::Stream,
                tool_id: Some("antigravity-cli".into()),
                search: String::new(),
                sort: SpeedSort::Tool,
            },
            (NOW + 5000) as i64,
        )
        .unwrap();
        assert_eq!(snap.series.len(), 1);
        let metrics = &snap.series[0].metrics;
        assert_eq!(metrics.stream.value, Some(10.0));
        assert_eq!(metrics.response.value, Some(8.0));
        assert_eq!(metrics.avg_first_token_ms, Some(500.0));
        assert!(read(&full.next_cursor).observations.is_empty());
        for (data, ttft) in [
            (generator(8, 20, 500, 2000), None),
            (generator(7, 21, 500, 2000), None),
            (generator(7, 20, 500, 1), Some(500)),
            (generator(7, 20, 500, 1500), Some(500)),
            (vec![0xff; 32], None),
        ] {
            db.execute("UPDATE gen_metadata SET data=?1", [data])
                .unwrap();
            let batch = read(&SourceCursor::empty(SOURCE));
            let sample = &batch.observations[0];
            assert_eq!(sample.response_elapsed_ms, Some(2500));
            assert_eq!(sample.generation_ms, None);
            assert_eq!(sample.ttft_ms(), ttft);
        }
        db.execute(
            "UPDATE gen_metadata SET data=?1",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        let only_wait = [
            time(1, NOW + 100),
            time(8, NOW + 4600),
            bytes(9, &[num(2, 7), num(3, 20)].concat()),
        ]
        .concat();
        db.execute("UPDATE steps SET metadata=?1", [only_wait])
            .unwrap();
        let sample = read(&SourceCursor::empty(SOURCE));
        assert_eq!(sample.observations[0].response_elapsed_ms, None);
        assert_eq!(sample.observations[0].ttft_ms(), Some(500));
        db.execute("UPDATE steps SET metadata=?1", [&meta]).unwrap();
        let no_wait = bytes(
            1,
            &[
                bytes(4, &[num(2, 7), num(3, 20), num(10, 20)].concat()),
                time(12, 2000),
            ]
            .concat(),
        );
        db.execute(
            "UPDATE gen_metadata SET data=?1",
            [[no_wait, num(2, 7)].concat()],
        )
        .unwrap();
        let sample = read(&SourceCursor::empty(SOURCE));
        assert_eq!(sample.observations[0].generation_ms, Some(2000));
        assert_eq!(sample.observations[0].ttft_ms(), None);
        db.execute(
            "UPDATE gen_metadata SET data=?1",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        row["tool_calls"] = json!([{"id":"tool"}]);
        std::fs::write(&path, format!("{row}\n")).unwrap();
        let tool = read(&SourceCursor::empty(SOURCE));
        assert_eq!(tool.observations[0].generation_ms, None);
        assert_eq!(tool.observations[0].ttft_ms(), Some(500));
        db.execute(
            "INSERT INTO gen_metadata VALUES(98,?1)",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        assert_eq!(
            read(&SourceCursor::empty(SOURCE)).observations[0].ttft_ms(),
            None
        );
        db.execute_batch("UPDATE steps SET status=4").unwrap();
        assert!(read(&SourceCursor::empty(SOURCE)).observations.is_empty());
    }

    fn fixture(home: &Path, id: &str) -> (Connection, std::path::PathBuf) {
        fixture_at(&home.join(".gemini/antigravity"), id)
    }
    fn fixture_at(root: &Path, id: &str) -> (Connection, std::path::PathBuf) {
        let path = root
            .join("brain")
            .join(id)
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("conversations")).unwrap();
        let db = Connection::open(root.join("conversations").join(format!("{id}.db"))).unwrap();
        db.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,metadata BLOB);
            CREATE TABLE gen_metadata(idx INTEGER PRIMARY KEY,data BLOB);").unwrap();
        let meta = [
            time(1, NOW + 100),
            time(7, NOW + 2600),
            bytes(9, &[num(2, 7), num(3, 20)].concat()),
        ]
        .concat();
        db.execute("INSERT INTO steps VALUES(7,15,3,?1)", [&meta])
            .unwrap();
        (db, path)
    }
    fn append(path: &Path, v: &serde_json::Value) {
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .unwrap(),
            "{v}"
        )
        .unwrap();
    }
    fn record(idx: u64) -> serde_json::Value {
        json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":idx,"model":"fixture",
            "input_tokens":7,"output_tokens":20,"created_at":NOW/1000})
    }
    #[test]
    fn agy_b16_earliest_pending_survives_another_batch_and_concurrent_append() {
        let home = tempfile::tempdir().unwrap();
        let (db, path) = fixture(home.path(), "shared");
        let read =
            |c: &SourceCursor| read_incremental(home.path(), c, (NOW + 5000) as i64).unwrap();
        append(&path, &record(7));
        let first = read(&SourceCursor::empty(SOURCE));
        assert_eq!(first.observations[0].generation_ms, None);
        append(&path, &record(8));
        let second = read(&first.next_cursor);
        assert!(second.observations.is_empty());
        db.execute(
            "INSERT INTO gen_metadata VALUES(97,?1)",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        append(&path, &record(9));
        let third = read(&second.next_cursor);
        assert_eq!(third.observations.len(), 1);
        assert_eq!(third.observations[0].generation_ms, Some(2000));
        assert!(read(&third.next_cursor).observations.is_empty());
    }
    #[test]
    fn agy_b16_shared_budget_defers_next_database_without_consuming_it() {
        let home = tempfile::tempdir().unwrap();
        for (id, extra) in [("a", 7 * 1024 * 1024 + 700 * 1024), ("b", 100 * 1024)] {
            let (db, path) = fixture(home.path(), id);
            append(&path, &record(7));
            db.execute(
                "INSERT INTO gen_metadata VALUES(97,?1)",
                [generator(7, 20, 500, 2000)],
            )
            .unwrap();
            for (i, chunk) in (0..extra).step_by(1024 * 1024).enumerate() {
                db.execute(
                    "INSERT INTO gen_metadata VALUES(?1,zeroblob(?2))",
                    rusqlite::params![i as i64, (extra - chunk).min(1024 * 1024)],
                )
                .unwrap();
            }
        }
        let read =
            |c: &SourceCursor| read_incremental(home.path(), c, (NOW + 5000) as i64).unwrap();
        let a = read(&SourceCursor::empty(SOURCE));
        let b = read(&a.next_cursor);
        assert_eq!(a.observations.len(), 1);
        assert_eq!(b.observations.len(), 1);
        assert_eq!(b.observations[0].generation_ms, Some(2000));
        assert_ne!(
            a.observations[0].stable_call_key,
            b.observations[0].stable_call_key
        );
        assert!(read(&b.next_cursor).observations.is_empty());
    }
    #[test]
    fn agy_b16_foreign_transcript_copy_cannot_borrow_parent_database() {
        let home = tempfile::tempdir().unwrap();
        let (db, path) = fixture(home.path(), "parent");
        db.execute(
            "INSERT INTO gen_metadata VALUES(97,?1)",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        for field in [
            "conversation_id",
            "origin_conversation_id",
            "conversationId",
        ] {
            let mut row = record(7);
            row[field] = json!("child");
            append(&path, &row);
        }
        let read =
            |c: &SourceCursor| read_incremental(home.path(), c, (NOW + 5000) as i64).unwrap();
        let parent = read(&SourceCursor::empty(SOURCE));
        assert!(parent.observations.is_empty());
        let (child, path) = fixture(home.path(), "child");
        child
            .execute(
                "INSERT INTO gen_metadata VALUES(97,?1)",
                [generator(7, 20, 500, 2000)],
            )
            .unwrap();
        append(&path, &record(7));
        let original = read(&parent.next_cursor);
        assert_eq!(original.observations.len(), 1);
        assert_eq!(original.observations[0].generation_ms, Some(2000));
    }

    #[test]
    fn agy_b16_busy_retries_unchanged_file_and_rotates_other_sessions() {
        let home = tempfile::tempdir().unwrap();
        let (db, path) = fixture(home.path(), "a");
        append(&path, &record(7));
        let (_other, path) = fixture(home.path(), "b");
        append(&path, &record(7));
        let file = Path::new(db.path().unwrap());
        let blocker = Connection::open(file).unwrap();
        blocker
            .execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE")
            .unwrap();
        let initial = stamp(file);
        let read =
            |c: &SourceCursor| read_incremental(home.path(), c, (NOW + 5000) as i64).unwrap();
        let busy = read(&SourceCursor::empty(SOURCE));
        assert_eq!(busy.observations.len(), 1);
        blocker.execute_batch("ROLLBACK").unwrap();
        assert_eq!(stamp(file), initial);
        let retry = read(&busy.next_cursor);
        assert_eq!(retry.observations.len(), 1);
        assert_ne!(
            retry.observations[0].stable_call_key,
            busy.observations[0].stable_call_key
        );
        assert!(read(&retry.next_cursor).observations.is_empty());
    }

    #[test]
    fn agy_b16_late_finished_requires_original_completion_and_start() {
        let home = tempfile::tempdir().unwrap();
        let (db, path) = fixture(home.path(), "shared");
        append(&path, &record(7));
        db.execute(
            "INSERT INTO gen_metadata VALUES(97,?1)",
            [generator(7, 20, 500, 2000)],
        )
        .unwrap();
        let mut ledger = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&ledger).unwrap();
        let read = |start, completed, finished: bool, cursor: &SourceCursor| {
            let meta = [
                time(1, NOW + start),
                time(8, NOW + completed),
                if finished {
                    time(7, NOW + start + 2500)
                } else {
                    vec![]
                },
                bytes(9, &[num(2, 7), num(3, 20)].concat()),
            ]
            .concat();
            db.execute("UPDATE steps SET metadata=?1", [meta]).unwrap();
            read_incremental(home.path(), cursor, (NOW + 5000) as i64).unwrap()
        };
        let first = read(100, 4600, false, &SourceCursor::empty(SOURCE));
        store::commit_batch(&mut ledger, &first).unwrap();
        for (start, completed) in [(100, 4500), (200, 4600)] {
            let bad = read(start, completed, true, &SourceCursor::empty(SOURCE));
            store::commit_batch(&mut ledger, &bad).unwrap();
            let facts = store::load_recent(&ledger, 0).unwrap();
            assert_eq!(facts.len(), 1);
            assert_eq!(facts[0].ended_at_ms, (NOW + 4600) as i64);
            assert_eq!(facts[0].response_elapsed_ms, None);
        }
        db.execute_batch("CREATE TABLE new_generation(marker INTEGER)")
            .unwrap();
        let late = read(100, 4600, true, &first.next_cursor);
        store::commit_batch(&mut ledger, &late).unwrap();
        let facts = store::load_recent(&ledger, 0).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].ended_at_ms, (NOW + 2600) as i64);
        assert_eq!(facts[0].response_elapsed_ms, Some(2500));
        assert_eq!(facts[0].generation_ms, Some(2000));
        assert_eq!(facts[0].ttft_ms(), Some(500));
    }

    #[test]
    fn agy_b16_same_batch_complete_copy_requires_matching_anchors() {
        let home = tempfile::tempdir().unwrap();
        let (app, app_path) = fixture(home.path(), "shared");
        let (cli, cli_path) = fixture_at(&home.path().join(".gemini/antigravity-cli"), "shared");
        let mut row = record(7);
        row["model_call_id"] = json!("same-call");
        append(&app_path, &row);
        row["execution_form"] = json!("cli");
        append(&cli_path, &row);
        let set = |db: &Connection, start: u64, completed: u64, finished: bool, wait: u64| {
            let meta = [
                time(1, NOW + start),
                time(8, NOW + completed),
                if finished {
                    time(7, NOW + start + 2500)
                } else {
                    vec![]
                },
                bytes(9, &[num(2, 7), num(3, 20)].concat()),
            ]
            .concat();
            db.execute("UPDATE steps SET metadata=?1", [meta]).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO gen_metadata VALUES(97,?1)",
                [generator(7, 20, wait, 2500 - wait)],
            )
            .unwrap();
        };
        set(&app, 100, 4600, false, 500);
        let read = || {
            read_incremental(
                home.path(),
                &SourceCursor::empty(SOURCE),
                (NOW + 5000) as i64,
            )
            .unwrap()
        };
        for (start, completed, wait) in [(100, 4500, 500), (200, 4600, 500), (100, 4600, 600)] {
            set(&cli, start, completed, true, wait);
            let batch = read();
            assert_eq!(batch.observations.len(), 1);
            let obs = &batch.observations[0];
            assert_eq!(obs.ended_at_ms, (NOW + 4600) as i64);
            assert_eq!(obs.response_elapsed_ms, None);
            assert_eq!(obs.generation_ms, None);
            assert_eq!(obs.ttft_ms(), Some(500));
        }
        set(&cli, 100, 4600, true, 500);
        let batch = read();
        assert_eq!(batch.observations.len(), 1);
        let mut ledger = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&ledger).unwrap();
        store::commit_batch(&mut ledger, &batch).unwrap();
        store::commit_batch(&mut ledger, &read()).unwrap();
        let facts = store::load_recent(&ledger, 0).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].source, "antigravity-cli");
        assert_eq!(facts[0].ended_at_ms, (NOW + 2600) as i64);
        assert_eq!(facts[0].response_elapsed_ms, Some(2500));
        assert_eq!(facts[0].generation_ms, Some(2000));
        assert_eq!(facts[0].ttft_ms(), Some(500));
    }
}
