//! Antigravity 特有的原始调用索引。所有写入经 ledger 的同一短事务，
//! 明细保留期结束后仍须阻止重采翻倍。只留分账键和计量数字，不存对话或登录信息。
use crate::monitor::antigravity::transcript::reconcile_owner;
use crate::services::usage::{
    delta::{DetailDelta, IdentifiedCall},
    model::{SourceKind, UsageBuckets},
    UsageError,
};
use rusqlite::{params, Connection, OptionalExtension};

/// 从早期只有防重键和数字的实验表升级。不重置任何游标或删除旧调用。
pub(crate) fn ensure_columns(conn: &Connection) -> rusqlite::Result<()> {
    let existing: std::collections::HashSet<String> = conn
        .prepare("PRAGMA table_info(usage_antigravity_calls)")?
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    for (name, decl) in [
        ("native_key", "TEXT"),
        ("replay_key", "TEXT"),
        ("strength", "INTEGER NOT NULL DEFAULT 0"),
        ("session_id", "TEXT NOT NULL DEFAULT ''"),
        ("hour_key", "TEXT NOT NULL DEFAULT ''"),
        ("day_key", "TEXT NOT NULL DEFAULT ''"),
        ("project_key", "TEXT NOT NULL DEFAULT ''"),
        ("model", "TEXT NOT NULL DEFAULT ''"),
        ("provider", "TEXT NOT NULL DEFAULT ''"),
        ("provider_kind", "TEXT NOT NULL DEFAULT 'unknown'"),
        ("tool_stats", "TEXT NOT NULL DEFAULT '{}'"),
        ("ts_ms", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !existing.contains(name) {
            conn.execute_batch(&format!(
                "ALTER TABLE usage_antigravity_calls ADD COLUMN {name} {decl}"
            ))?;
        }
    }
    conn.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS idx_ag_usage_native ON usage_antigravity_calls(native_key);
        CREATE INDEX IF NOT EXISTS idx_ag_usage_replay ON usage_antigravity_calls(replay_key);
        CREATE INDEX IF NOT EXISTS idx_ag_usage_day ON usage_antigravity_calls(day_key, source_id);
        CREATE INDEX IF NOT EXISTS idx_ag_usage_hour ON usage_antigravity_calls(hour_key, source_id);
        CREATE INDEX IF NOT EXISTS idx_ag_usage_session ON usage_antigravity_calls(session_id, source_id);")
}

fn db_error(e: rusqlite::Error) -> UsageError {
    UsageError::new("usage-db-failed", e.to_string())
}

pub(crate) enum Claim {
    New,
    Replay,
    Correct {
        old: Box<DetailDelta>,
        replacement: Box<DetailDelta>,
    },
}

fn align_speed(tx: &Connection, key: &str, owner: &str) -> Result<(), UsageError> {
    // 只改已存在的归属，不生成速度样本，不推进任何计时源的水位。
    tx.execute(
        "UPDATE tps_observation SET source=?1 WHERE stable_call_key=?2 AND source<>?1
         AND source IN ('antigravity-app','antigravity-cli','antigravity-unknown')",
        params![owner, key],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn claim(tx: &Connection, call: &IdentifiedCall) -> Result<Claim, UsageError> {
    let step = &call.step;
    let detail = &call.detail;
    let key = &detail.key;
    let tools = serde_json::to_string(&detail.counters.tool_stats)
        .map_err(|e| UsageError::internal(e.to_string()))?;
    // 稳定调用 ID 优先。次键只能用来认回原先缺 ID 的记录，不能把两个不同 ID 并成一个。
    let known = tx.prepare_cached(
        "SELECT call_key,native_key,source_id,strength,day_key,cache_read_tokens,cache_write_tokens,
                input_tokens,output_tokens,model
         FROM usage_antigravity_calls
         WHERE native_key=?1 OR call_key=?2
            OR (replay_key=?3 AND (native_key IS NULL OR ?1 IS NULL))
            OR (call_key=?4 AND day_key='' AND (native_key IS NULL OR ?1 IS NULL OR native_key=?1))
         ORDER BY native_key=?1 DESC, call_key=?2 DESC LIMIT 1"
    ).map_err(db_error)?.query_row(params![step.native_key,step.call_key,step.replay_key,step.legacy_key],
        |r| Ok((r.get::<_,String>(0)?, r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,u8>(3)?,
            r.get::<_,String>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,Option<i64>>(6)?,
            r.get::<_,i64>(7)?,r.get::<_,i64>(8)?,r.get::<_,String>(9)?))
    ).optional().map_err(db_error)?;
    let Some((stored_key, native, old, level, day, read, write, input, output, model)) = known
    else {
        let inserted = tx
        .prepare_cached(
            "INSERT INTO usage_antigravity_calls
            (call_key, native_key, source_id, strength, session_id, hour_key, day_key, project_key,
             model, provider, provider_kind, tool_stats, ts_ms, input_tokens, output_tokens,
             cache_read_tokens, cache_write_tokens, thinking_tokens, response_tokens, total_tokens, replay_key)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
        )
        .map_err(db_error)?
        .execute(params![
            step.call_key,
            step.native_key,
            detail.source_id,
            call.strength,
            key.session_id,
            key.hour_key,
            key.day_key,
            key.project_key,
            key.model,
            key.provider,
            detail.provider_kind.as_db(),
            tools,
            detail.ts_ms,
            step.input_tokens,
            step.output_tokens,
            step.cache_read_tokens,
            step.cache_write_tokens,
            step.thinking_tokens,
            step.response_tokens,
            step.total_tokens,
            step.replay_key
        ])
        .map_err(db_error)?;
        if inserted != 1 {
            return Err(UsageError::internal(
                "Antigravity claim not persisted".into(),
            ));
        }
        align_speed(tx, &step.call_key, &detail.source_id)?;
        return Ok(Claim::New);
    };
    if day.is_empty() {
        // 初版实验表没有可用于抵扣的账本维度。只补回放身份，不修改旧账和归属。
        tx.execute(
            "UPDATE usage_antigravity_calls SET native_key=COALESCE(native_key,?2),
            replay_key=COALESCE(replay_key,?3) WHERE call_key=?1",
            params![stored_key, step.native_key, step.replay_key],
        )
        .map_err(db_error)?;
        return Ok(Claim::Replay);
    }
    let (owner, strength) = reconcile_owner(&old, level, &detail.source_id, call.strength);
    let compatible = input == step.input_tokens
        && output == step.output_tokens
        && model == step.model
        && read.zip(step.cache_read_tokens).is_none_or(|(a, b)| a == b)
        && write
            .zip(step.cache_write_tokens)
            .is_none_or(|(a, b)| a == b);
    if !compatible {
        log::warn!("Antigravity: conflicting measurements for an existing call");
    }
    let new_read = if compatible {
        read.or(step.cache_read_tokens)
    } else {
        read
    };
    let new_write = if compatible {
        write.or(step.cache_write_tokens)
    } else {
        write
    };
    if (native.is_none() && step.native_key.is_some())
        || strength != level
        || new_read != read
        || new_write != write
    {
        tx.execute(
            "UPDATE usage_antigravity_calls SET source_id=?2, strength=?3, native_key=COALESCE(native_key,?4),
                cache_read_tokens=?5, cache_write_tokens=?6
             WHERE call_key=?1", params![stored_key,owner,strength,step.native_key,new_read,new_write]
        ).map_err(db_error)?;
    }
    if owner == old && read == new_read && write == new_write {
        return Ok(Claim::Replay);
    }
    align_speed(tx, &stored_key, &owner)?;
    if stored_key != step.call_key {
        align_speed(tx, &step.call_key, &owner)?;
    }
    let mut previous = detail.clone();
    let tools: String = tx
        .query_row(
            "SELECT session_id,hour_key,day_key,project_key,model,provider,provider_kind,ts_ms,tool_stats
         FROM usage_antigravity_calls WHERE call_key=?1",
            [&stored_key],
            |r| {
                previous.source_id = old.clone();
                previous.key.session_id = r.get(0)?;
                previous.key.hour_key = r.get(1)?;
                previous.key.day_key = r.get(2)?;
                previous.key.project_key = r.get(3)?;
                previous.key.model = r.get(4)?;
                previous.key.provider = r.get(5)?;
                previous.provider_kind = SourceKind::from_db(&r.get::<_, String>(6)?);
                previous.ts_ms = r.get(7)?;
                r.get(8)
            },
        )
        .map_err(db_error)?;
    // 索引可能已经补齐缓存值。抵扣必须严格使用本事务修改前读到的旧计量，
    // 否则同一聚合桶还留有其他调用时会把迟到的增量一并扣掉。
    previous.buckets = UsageBuckets {
        input_fresh: input,
        output,
        cache_read: read.unwrap_or_default(),
        cache_write: write.unwrap_or_default(),
    };
    previous.request_total = previous.buckets.total() - previous.buckets.output;
    previous.counters.tool_stats =
        serde_json::from_str(&tools).map_err(|e| UsageError::internal(e.to_string()))?;
    previous.counters.tool_calls = previous.counters.tool_stats.values().map(|v| v.0).sum();
    let mut replacement = previous.clone();
    replacement.source_id = owner;
    replacement.buckets.cache_read = new_read.unwrap_or_default();
    replacement.buckets.cache_write = new_write.unwrap_or_default();
    replacement.request_total = input
        .checked_add(replacement.buckets.cache_read)
        .and_then(|v| v.checked_add(replacement.buckets.cache_write))
        .filter(|r| r.checked_add(output).is_some())
        .ok_or_else(|| UsageError::internal("Antigravity call overflow".into()))?;
    Ok(Claim::Correct {
        old: Box::new(previous),
        replacement: Box::new(replacement),
    })
}

/// 抵扣原端后清除空聚合。历史小时明细若已过保留期，只移动日账，不重造小时明细。
pub(crate) fn remove_previous(tx: &Connection, old: &DetailDelta) -> Result<bool, UsageError> {
    let k = &old.key;
    let b = &old.buckets;
    let day = tx.execute(
        "UPDATE usage_daily SET input_fresh=input_fresh-?6,cache_read=cache_read-?7,
         cache_write=cache_write-?8,output=output-?9,request_total=request_total-?10,requests=requests-1
         WHERE source_id=?1 AND day_key=?2 AND project_key=?3 AND model=?4 AND provider=?5 AND requests>0",
        params![old.source_id,k.day_key,k.project_key,k.model,k.provider,b.input_fresh,b.cache_read,b.cache_write,b.output,old.request_total]
    ).map_err(db_error)?;
    if day != 1 {
        return Err(UsageError::internal(
            "Antigravity daily attribution missing".into(),
        ));
    }
    tx.execute(
        "DELETE FROM usage_daily WHERE source_id=?1 AND day_key=?2 AND project_key=?3 AND model=?4 AND provider=?5 AND requests=0",
        params![old.source_id,k.day_key,k.project_key,k.model,k.provider]
    ).map_err(db_error)?;
    let args = params![
        old.source_id,
        k.session_id,
        k.project_key,
        k.hour_key,
        k.model,
        k.provider
    ];
    let stats: Option<String> = tx.query_row(
        "SELECT tool_stats FROM usage_detail WHERE source_id=?1 AND session_id=?2 AND project_key=?3 AND hour_key=?4 AND model=?5 AND provider=?6",
        args, |r| r.get(0)
    ).optional().map_err(db_error)?;
    if let Some(stats) = &stats {
        let mut remaining: std::collections::BTreeMap<String, (i64, i64)> =
            serde_json::from_str(stats).map_err(|e| UsageError::internal(e.to_string()))?;
        for (name, (count, _)) in &old.counters.tool_stats {
            if let Some(item) = remaining.get_mut(name) {
                item.0 -= count;
            }
        }
        remaining.retain(|_, v| v.0 > 0);
        let json =
            serde_json::to_string(&remaining).map_err(|e| UsageError::internal(e.to_string()))?;
        tx.execute(
            "UPDATE usage_detail SET input_fresh=input_fresh-?7,cache_read=cache_read-?8,
             cache_write=cache_write-?9,output=output-?10,request_total=request_total-?11,
             requests=requests-1,tool_calls=tool_calls-?12,tool_stats=?13
             WHERE source_id=?1 AND session_id=?2 AND project_key=?3 AND hour_key=?4 AND model=?5 AND provider=?6",
            params![old.source_id,k.session_id,k.project_key,k.hour_key,k.model,k.provider,
                b.input_fresh,b.cache_read,b.cache_write,b.output,old.request_total,old.counters.tool_calls,json]
        ).map_err(db_error)?;
        tx.execute(
            "DELETE FROM usage_detail WHERE source_id=?1 AND session_id=?2 AND project_key=?3 AND hour_key=?4 AND model=?5 AND provider=?6 AND requests=0",
            args
        ).map_err(db_error)?;
    }
    tx.execute(
        "DELETE FROM usage_session WHERE source_id=?1 AND session_id=?2 AND NOT EXISTS (
            SELECT 1 FROM usage_antigravity_calls WHERE source_id=?1 AND session_id=?2)",
        params![old.source_id, k.session_id],
    )
    .map_err(db_error)?;
    Ok(stats.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_p3_previous_index_keeps_claims_on_repeat_upgrade() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE usage_antigravity_calls(
            call_key TEXT PRIMARY KEY, source_id TEXT NOT NULL, input_tokens INTEGER NOT NULL,
            output_tokens INTEGER NOT NULL,cache_read_tokens INTEGER,cache_write_tokens INTEGER,
            thinking_tokens INTEGER,response_tokens INTEGER,total_tokens INTEGER);
            INSERT INTO usage_antigravity_calls VALUES ('a','antigravity-app',100,50,NULL,NULL,NULL,NULL,NULL);").unwrap();
        for _ in 0..2 {
            crate::database::schema::init(&conn).unwrap();
        }
        let row: (i64,i64,String) = conn.query_row("SELECT input_tokens, strength,day_key FROM usage_antigravity_calls WHERE call_key='a'",
             [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(row, (100, 0, String::new()));
    }
}
