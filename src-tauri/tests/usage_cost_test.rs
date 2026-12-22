//! Task 10：模型级等价费用查询与 CSV（只读账本）。
//! 所有用例使用 `support::open_ledger_db` 的私有库；不触碰真实账本、不访问网络。

mod support;

use multi_agents_manager_lib::services::usage::model::{UsageRange, UsageRangePreset};
use multi_agents_manager_lib::services::usage::v2::cost_query::{
    cost_csv_with_conn, cost_trend_with_conn, costs_with_conn, grouped_costs_with_conn,
};
use multi_agents_manager_lib::services::usage::v2::model::{
    AttributionKind, ChannelKind, CostStatus, CostTrendState, CostTrendValue, CostTrendView,
    DistributionGroup, PriceCurrency, PriceOverrideRequest, PriceRuleKind, PricingBasis,
    TimePriceRule, TimePriceTimezone, TimePriceWindow, UsageCostGroup, UsageCostTrend,
    UsageGranularity, UsageGroupedCosts,
};
use multi_agents_manager_lib::services::usage::v2::model::{
    ModelDisplayNameRequest, PricingIdentityRequest, PricingReference,
};
use multi_agents_manager_lib::services::usage::v2::model_config;
use multi_agents_manager_lib::services::usage::v2::pricing;
use multi_agents_manager_lib::services::usage::UsageError;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

fn local_ms(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
    use chrono::TimeZone;
    chrono::Local
        .with_ymd_and_hms(y, m, d, h, min, 0)
        .single()
        .unwrap()
        .timestamp_millis()
}

fn now_ms() -> i64 {
    local_ms(2026, 10, 17, 12, 0)
}

fn range(preset: UsageRangePreset) -> UsageRange {
    UsageRange {
        preset,
        from: None,
        to: None,
    }
}

fn add_daily(
    conn: &Connection,
    day: &str,
    source: &str,
    provider: &str,
    provider_kind: &str,
    model: &str,
    output: i64,
) {
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES (?1, ?2, '', ?3, ?4, ?5, 10, 0, 0, ?6, 10, 1, NULL, 0)",
        params![day, source, provider, provider_kind, model, output],
    )
    .unwrap();
}

/// 小时档明细行（Last5h 只读 `usage_detail`）；桶形状与日档用例保持一致：
/// `requestTotal = fresh + read + write = 130`，因此四个分量都满足互斥推导。
fn add_detail(conn: &Connection, day: &str, hour: &str, source: &str, provider: &str) {
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', '', ?2, ?3, 'm', ?4, 'measured', 100, 20, 10, 30, 130, 1, NULL, 0, 0)",
        params![source, hour, day, provider],
    )
    .unwrap();
}

/// 指定四桶的小时明细行（分时价格用例）：`requestTotal = fresh + read + write`，
/// 保证 `safe_components` 的互斥恢复口径与生产一致。
#[allow(clippy::too_many_arguments)]
fn add_detail_buckets(
    conn: &Connection,
    hour_key: &str,
    source: &str,
    provider: &str,
    model: &str,
    input_fresh: i64,
    cache_read: i64,
    cache_write: i64,
    output: i64,
) {
    let day_key: String = hour_key.chars().take(10).collect();
    let request_total = input_fresh + cache_read + cache_write;
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', '', ?2, ?3, ?4, ?5, 'measured', ?6, ?7, ?8, ?9, ?10, 1, NULL, 0, 0)",
        params![
            source,
            hour_key,
            day_key,
            model,
            provider,
            input_fresh,
            cache_read,
            cache_write,
            output,
            request_total
        ],
    )
    .unwrap();
}

fn timed_override_request(
    model: &str,
    peak_input: &str,
    peak_output: Option<&str>,
    offpeak_input: Option<&str>,
    offpeak_output: Option<&str>,
    timezone: TimePriceTimezone,
    windows: &[(&str, &str)],
) -> PriceOverrideRequest {
    PriceOverrideRequest {
        normalized_model_id: model.to_string(),
        currency: PriceCurrency::Usd,
        input: Some(peak_input.to_string()),
        cache_read: None,
        cache_write: None,
        output: peak_output.map(str::to_string),
        time_rule: Some(TimePriceRule {
            timezone,
            windows: windows
                .iter()
                .map(|(start, end)| TimePriceWindow {
                    start: (*start).to_string(),
                    end: (*end).to_string(),
                })
                .collect(),
            offpeak_input: offpeak_input.map(str::to_string),
            offpeak_cache_read: None,
            offpeak_cache_write: None,
            offpeak_output: offpeak_output.map(str::to_string),
        }),
    }
}

fn profile(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name, "kind": "api", "note": "", "archived": false})
}

fn billing_rule(
    id: &str,
    source: &str,
    provider: Option<&str>,
    model: &str,
    profile_id: &str,
) -> Value {
    json!({
        "id": id,
        "identity": {"sourceId": source, "observedProvider": provider, "modelId": model},
        "match": "exact",
        "billingProfileId": profile_id,
        "effectiveFrom": 0,
        "effectiveTo": null,
        "mixed": false
    })
}

fn pricing_rule(
    id: &str,
    source: &str,
    provider: Option<&str>,
    model: &str,
    match_kind: &str,
    ref_provider: &str,
    ref_model: &str,
) -> Value {
    json!({
        "id": id,
        "identity": {"sourceId": source, "observedProvider": provider, "modelId": model},
        "match": match_kind,
        "reference": {"providerId": ref_provider, "modelId": ref_model}
    })
}

fn put_config(conn: &Connection, profiles: Value, rules: Value, pricing_rules: Value) {
    let config = json!({
        "revision": 1,
        "profiles": profiles,
        "rules": rules,
        "pricingRules": pricing_rules
    });
    conn.execute(
        "INSERT INTO usage_billing_state (singleton, revision, config_json)
         VALUES (1, 1, ?1)
         ON CONFLICT(singleton) DO UPDATE SET revision = 1, config_json = excluded.config_json",
        params![config.to_string()],
    )
    .unwrap();
}

fn put_pricing(conn: &Connection, payload: &str, fetched_at: i64) {
    // 与生产一致的内容寻址 id：进程级目录缓存按 id 复用，固定 id 会让并行用例串用目录。
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(payload.as_bytes());
    let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = format!("{hash}:{fetched_at}");
    conn.execute(
        "INSERT INTO usage_pricing_snapshot (id, source_url, fetched_at, payload_json)
         VALUES (?1, 'https://models.dev/api.json', ?2, ?3)",
        params![id, fetched_at, payload],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO usage_pricing_state (singleton, enabled, active_snapshot_id, last_error)
         VALUES (1, 1, ?1, NULL)
         ON CONFLICT(singleton) DO UPDATE SET
             enabled = 1, active_snapshot_id = excluded.active_snapshot_id, last_error = NULL",
        params![id],
    )
    .unwrap();
}

fn priced_model(model_name: &str, include_write: bool) -> Value {
    let mut cost = json!({"input": 2, "cache_read": 1, "output": 10});
    if include_write {
        cost["cache_write"] = json!(3);
    }
    json!({
        "id": model_name,
        "cost": cost,
        "modalities": {"input": ["text"], "output": ["text"]}
    })
}

fn catalog(models: Value) -> String {
    json!({"openai": {"id": "openai", "name": "OpenAI", "models": models}}).to_string()
}

fn obj_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

fn csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' {
            quoted = true;
        } else if ch == ',' {
            record.push(std::mem::take(&mut field));
        } else if ch == '\n' {
            record.push(std::mem::take(&mut field));
            records.push(std::mem::take(&mut record));
        } else if ch != '\r' {
            field.push(ch);
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

fn snapshot_table(conn: &Connection, sql: &str) -> Vec<Vec<String>> {
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map([], |row| {
        let mut values = Vec::new();
        for index in 0..row.as_ref().column_count() {
            values.push(match row.get_ref(index)? {
                rusqlite::types::ValueRef::Null => "NULL".to_string(),
                rusqlite::types::ValueRef::Integer(v) => v.to_string(),
                rusqlite::types::ValueRef::Real(v) => format!("{v:?}"),
                rusqlite::types::ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
                rusqlite::types::ValueRef::Blob(v) => {
                    v.iter().map(|b| format!("{b:02x}")).collect()
                }
            });
        }
        Ok(values)
    })
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap()
}

#[test]
fn same_model_different_profiles_are_not_merged() {
    let conn = support::open_ledger_db("cost_profiles");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);
    put_config(
        &conn,
        json!([profile("A", "Profile A"), profile("B", "Profile B")]),
        json!([
            billing_rule("r1", "codex", None, "m", "A"),
            billing_rule("r2", "claude", None, "m", "B")
        ]),
        json!([
            pricing_rule("p1", "codex", None, "m", "exact", "openai", "m"),
            pricing_rule("p2", "claude", None, "m", "exact", "openai", "m")
        ]),
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "不同 profile 绝不合并");
    let profiles: Vec<&str> = costs
        .rows
        .iter()
        .filter_map(|row| row.billing_profile_id.as_deref())
        .collect();
    assert!(profiles.contains(&"A"));
    assert!(profiles.contains(&"B"));
    assert!(costs.rows.iter().all(|row| row.estimated_usd.is_some()));
    assert!(costs
        .rows
        .iter()
        .all(|row| row.status == CostStatus::Priced));
}

#[test]
fn same_profile_different_pricing_reference_is_not_merged() {
    let conn = support::open_ledger_db("cost_refs");
    add_daily(&conn, "2026-10-17", "codex", "prov1", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "codex", "prov2", "measured", "m", 7);
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([
            billing_rule("r1", "codex", Some("prov1"), "m", "A"),
            billing_rule("r2", "codex", Some("prov2"), "m", "A")
        ]),
        json!([
            pricing_rule("p1", "codex", Some("prov1"), "m", "exact", "openai", "m1"),
            pricing_rule("p2", "codex", Some("prov2"), "m", "exact", "openai", "m2")
        ]),
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "m1": priced_model("m1", true),
            "m2": priced_model("m2", true)
        })),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "同 profile 不同 reference 不得合并");
    let refs: Vec<&str> = costs
        .rows
        .iter()
        .filter_map(|row| row.pricing_reference.as_ref().map(|r| r.model_id.as_str()))
        .collect();
    assert!(refs.contains(&"m1"));
    assert!(refs.contains(&"m2"));
    assert!(costs
        .rows
        .iter()
        .all(|row| row.billing_profile_id.as_deref() == Some("A")));
}

#[test]
fn unknown_context_keeps_source_provider_and_model() {
    let conn = support::open_ledger_db("cost_unknown");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(
        &conn,
        "2026-10-17",
        "claude",
        "anthropic",
        "measured",
        "m",
        7,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2);
    for row in &costs.rows {
        assert_eq!(row.billing_profile_id, None);
        assert_eq!(
            row.attribution_kind,
            multi_agents_manager_lib::services::usage::v2::model::AttributionKind::Unknown
        );
    }
    let providers: Vec<Option<String>> = costs
        .rows
        .iter()
        .map(|row| row.identity.observed_provider.clone())
        .collect();
    assert!(providers.contains(&Some("openai".to_string())));
    assert!(providers.contains(&Some("anthropic".to_string())));
}

#[test]
fn cost_rows_have_no_aggregate_total_fields() {
    let conn = support::open_ledger_db("cost_no_total");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let value = serde_json::to_value(&costs).unwrap();
    assert_eq!(
        obj_keys(&value),
        vec![
            "fxFallback",
            "fxFetchedAt",
            "fxRate",
            "fxSource",
            "pricing",
            "range",
            "rows"
        ],
        "UsageCosts 带 2026-10-20 的 fx 面"
    );
    let row = &value["rows"][0];
    assert_eq!(
        obj_keys(row),
        vec![
            "attributionKind",
            "billingProfileId",
            "cacheHitRate",
            "channelKey",
            "channelKind",
            "cnyConverted",
            "components",
            "coverageRate",
            "coverageRateCny",
            "displayModelName",
            "displayProvider",
            "estimatedCny",
            "estimatedUsd",
            "hasEmptyProvider",
            "identity",
            "key",
            "normalizedModelId",
            "observedProviders",
            "priceOverride",
            "priceRuleKind",
            "priceUpdatedAt",
            "pricedTokens",
            "pricedTokensCny",
            "pricingBasis",
            "pricingReference",
            "pricingReleaseDate",
            "pricingSnapshotId",
            "reasons",
            "sourceIds",
            "status",
            "statusCny",
            "timeBreakdown",
            "tokenUsage",
            "unpricedTokens",
            "unpricedTokensCny",
            "usdConverted",
        ],
        "CostRow 带双币种字段（2026-10-20）"
    );
    for key in obj_keys(row) {
        let lower = key.to_lowercase();
        assert!(
            !lower.contains("total") && !lower.contains("subtotal"),
            "费用行不得出现总计字段：{key}"
        );
    }
    assert_eq!(
        obj_keys(&row["components"]),
        vec!["cacheRead", "cacheWrite", "input", "output"]
    );
}

#[test]
fn ledger_tokens_and_cursor_are_unchanged() {
    let conn = support::open_ledger_db("cost_conservation");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    conn.execute(
        "INSERT INTO usage_cursor
         (source_id, session_id, fingerprint, byte_offset, ordinal, last_cumulative,
          mtime_ms, file_size, state_json, updated_at)
         VALUES ('codex','s1','fp',42,3,99,123,456,'{\"k\":1}',789)",
        [],
    )
    .unwrap();
    let before_daily = snapshot_table(
        &conn,
        "SELECT * FROM usage_daily ORDER BY day_key, source_id",
    );
    let before_cursor = snapshot_table(
        &conn,
        "SELECT * FROM usage_cursor ORDER BY source_id, session_id",
    );

    costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();

    assert_eq!(
        before_daily,
        snapshot_table(
            &conn,
            "SELECT * FROM usage_daily ORDER BY day_key, source_id"
        )
    );
    assert_eq!(
        before_cursor,
        snapshot_table(
            &conn,
            "SELECT * FROM usage_cursor ORDER BY source_id, session_id"
        )
    );
}

#[test]
fn csv_header_is_frozen_and_cells_are_escaped() {
    let conn = support::open_ledger_db("cost_csv");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    let evil_name = "=SUM(\"a\",1)\nnext";
    put_config(
        &conn,
        json!([profile("A", evil_name)]),
        json!([billing_rule("r1", "codex", None, "m", "A")]),
        json!([pricing_rule(
            "p1", "codex", None, "m", "exact", "openai", "m"
        )]),
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let header = "billing_profile_id,billing_profile_name,source_ids,observed_provider,model_id,attribution_kind,token_usage,estimated_usd,status,priced_tokens,unpriced_tokens,coverage_rate,pricing_provider,pricing_model,pricing_snapshot_id,pricing_basis,price_updated_at,channel_key,channel_kind,display_provider,normalized_model_id,pricing_release_date,price_override,price_rule_kind,display_model_name";
    assert!(csv.starts_with(&format!("{header}\n")));
    assert!(!csv.starts_with('\u{feff}'));

    let records = csv_records(&csv);
    assert_eq!(records.len(), 2, "header + 1 data row，无总计行");
    assert_eq!(records[0].len(), 25);
    assert_eq!(records[1].len(), 25, "引号内的逗号/换行不得破坏列数");
    assert_eq!(records[1][1], format!("'{evil_name}"), "公式前缀必须先中和");
    assert_eq!(records[1][2], "codex");
    assert_eq!(records[1][16], "1000");
    assert_eq!(records[1][23], "none", "无自定义规则必须标记 none");
    assert!(!records
        .iter()
        .any(|record| record.iter().any(|cell| cell.eq_ignore_ascii_case("total"))));
}

/// 公式注入的中和不能只钉 `=` 一种前缀：`csv_cell` 对 `= + - @ \t \r \n` 开头的值
/// 都必须补 `'` 前缀。参数化恶意渠道名逐前缀断言。
#[test]
fn csv_cells_neutralize_every_dangerous_formula_prefix() {
    for evil_name in ["+cmd", "-1", "@x", "\tev"] {
        let conn = support::open_ledger_db("cost_csv_injection");
        add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
        put_config(
            &conn,
            json!([profile("A", evil_name)]),
            json!([billing_rule("r1", "codex", None, "m", "A")]),
            json!([pricing_rule(
                "p1", "codex", None, "m", "exact", "openai", "m"
            )]),
        );
        put_pricing(
            &conn,
            &catalog(json!({"m": priced_model("m", true)})),
            1_000,
        );

        let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
        let records = csv_records(&csv);
        assert_eq!(records.len(), 2, "header + 1 data row");
        assert_eq!(
            records[1][1],
            format!("'{evil_name}"),
            "前缀 {evil_name:?} 必须被 `'` 中和"
        );
        // 中和后的单元格不得被表格软件按公式求值：原始危险前缀不能裸露在引号外。
        assert!(
            !records[1][1].starts_with(evil_name),
            "前缀 {evil_name:?} 不得原样输出"
        );
    }
}

#[test]
fn missing_snapshot_keeps_tokens_but_no_amount() {
    let conn = support::open_ledger_db("cost_no_snapshot");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, 15);
    assert_eq!(row.estimated_usd, None);
    assert_eq!(row.status, CostStatus::Unpriced);
    assert_eq!(row.priced_tokens, 0);
    assert_eq!(row.unpriced_tokens, 15);
    assert_eq!(row.coverage_rate, Some(0.0));
    assert!(row.reasons.iter().any(|reason| reason == "noPrice"));
    assert_eq!(row.pricing_snapshot_id, None);
    assert_eq!(row.price_updated_at, None);
    assert!(costs.pricing.stale);
    assert_eq!(costs.pricing.snapshot_id, None);

    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1][7], "", "缺金额必须是空字段，不能写 0");
    assert_eq!(records[1][8], "unpriced");
    assert_eq!(records[1][11], "0.000000");
}

#[test]
fn daily_only_custom_range_is_queryable() {
    let conn = support::open_ledger_db("cost_daily_only");
    add_daily(&conn, "2026-01-01", "codex", "", "measured", "m", 5);
    let custom = UsageRange {
        preset: UsageRangePreset::Custom,
        from: Some("2026-01-01".to_string()),
        to: Some("2026-01-01".to_string()),
    };
    let costs = costs_with_conn(&conn, &custom, now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "日聚合-only 历史区间必须可查询");
    assert_eq!(costs.rows[0].token_usage, 15);
}

#[test]
fn conditional_quote_is_priced_at_base_rate_with_reason() {
    const CONDITIONAL: &str =
        include_str!("../../tests/fixtures/usage-v2/pricing/conditional.json");
    let conn = support::open_ledger_db("cost_conditional");
    add_daily(&conn, "2026-10-17", "codex", "p", "measured", "m", 5);
    // 2026-10-20 Task 3：自动匹配收窄到精选来源，非精选 provider p 不再被自动命中；
    // 本用例改走 PricingRule（精确键路径与作用域无关）。
    put_config(
        &conn,
        json!([]),
        json!([]),
        json!([pricing_rule(
            "p1",
            "codex",
            Some("p"),
            "m",
            "exact",
            "p",
            "m"
        )]),
    );
    put_pricing(&conn, CONDITIONAL, 1_000);

    // 2026-10-20 条件价放宽：多模态/上下文阶梯不再导致整行未估价——
    // 费用行用基础文本价估算，reasons 标注 conditionalBaseRate。
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    // input 10 × $2 + output 5 × $10 = $0.00007（基础文本价，阶梯价不参与）。
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00007"));
    assert_eq!(
        row.status,
        CostStatus::Priced,
        "四桶全部按基础价计价 ⇒ priced（不是 unpriced）"
    );
    assert_eq!(row.pricing_basis, PricingBasis::BaseCurrent);
    assert_eq!(row.priced_tokens, 15);
    assert_eq!(row.unpriced_tokens, 0);
    assert!(
        row.reasons
            .iter()
            .any(|reason| reason == "conditionalBaseRate"),
        "条件价按基础价估算必须带 conditionalBaseRate：{:?}",
        row.reasons
    );
    assert!(
        !row.reasons
            .iter()
            .any(|reason| reason == "unpricedComponent"),
        "条件价不再产生未估价分量：{:?}",
        row.reasons
    );

    // 双币种面：无原生人民币价 ⇒ CNY 按兜底汇率 7.2 换算（converted=true）。
    // 10 × ¥14.4 + 5 × ¥72 = ¥0.000504。
    assert_eq!(row.estimated_cny.as_deref(), Some("0.000504"));
    assert_eq!(row.status_cny, CostStatus::Priced);
    assert_eq!(row.priced_tokens_cny, 15);
    assert_eq!(row.coverage_rate_cny, Some(1.0));
    assert!(!row.usd_converted, "USD 是目录原生币种，不得标 converted");
    assert!(row.cny_converted, "CNY 由 USD 换算而来，必须标 converted");
    let input = row.components.input.as_ref().unwrap();
    assert!(!input.usd_converted);
    assert!(input.cny_converted);
    assert_eq!(input.unit_usd_per_million.as_deref(), Some("2"));
    assert_eq!(input.unit_cny_per_million.as_deref(), Some("14.4"));
    // wire 形态：CostComponent 的 USD/CNY 单价与金额 + 逐分量 converted 标记。
    let input_wire = serde_json::to_value(row.components.input.as_ref().unwrap()).unwrap();
    assert_eq!(
        obj_keys(&input_wire),
        vec![
            "cnyConverted",
            "estimatedCny",
            "estimatedUsd",
            "tokens",
            "unitCnyPerMillion",
            "unitUsdPerMillion",
            "usdConverted"
        ],
        "CostComponent 的 wire 字段逐字冻结（双币种面）"
    );
}

#[test]
fn partial_price_coverage_is_conserved() {
    let conn = support::open_ledger_db("cost_partial");
    // 带 cache_write 的两行（request_total = fresh+read+write），缺 cache_write 价。
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','codex','','', 'measured','m', 10, 0, 2, 5, 12, 1, NULL, 0)",
        [],
    )
    .unwrap();
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([billing_rule("r1", "codex", None, "m", "A")]),
        json!([pricing_rule(
            "p1", "codex", None, "m", "exact", "openai", "m"
        )]),
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", false)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.status, CostStatus::Partial);
    assert_eq!(row.priced_tokens + row.unpriced_tokens, row.token_usage);
    let expected = row.priced_tokens as f64 / row.token_usage as f64;
    assert!((row.coverage_rate.unwrap() - expected).abs() < 1e-12);
}

// ── Task 10 复审修复 ────────────────────────────────────────────────────────

#[test]
fn all_missing_rates_cannot_claim_base_current() {
    const MISSING: &str = include_str!("../../tests/fixtures/usage-v2/pricing/missing.json");
    let conn = support::open_ledger_db("cost_all_missing");
    add_daily(&conn, "2026-10-17", "codex", "p", "measured", "m", 5);
    // 同上：非精选 provider 经 PricingRule 精确键取价（全缺价 ⇒ noPrice + 候选 reference）。
    put_config(
        &conn,
        json!([]),
        json!([]),
        json!([pricing_rule(
            "p1",
            "codex",
            Some("p"),
            "m",
            "exact",
            "p",
            "m"
        )]),
    );
    put_pricing(&conn, MISSING, 1_000);

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.pricing_basis, PricingBasis::Insufficient);
    assert_eq!(row.estimated_usd, None);
    assert_eq!(row.priced_tokens, 0);
    assert_eq!(row.unpriced_tokens, 15);
    assert!(row.reasons.iter().any(|reason| reason == "noPrice"));
    assert_eq!(
        row.pricing_reference
            .as_ref()
            .map(|reference| reference.model_id.as_str()),
        Some("m"),
        "PricingRule 候选 reference 必须如实记录"
    );
}

#[test]
fn estimate_overflow_degrades_only_that_row() {
    let conn = support::open_ledger_db("cost_estimate_overflow");
    // 费率 × 百万级 token 溢出 i128：该行必须降级为 Unpriced，而不是整表 Err。
    // 27 个 9（scaled=1e36）原本只撑爆估算层；修复前 USD→CNY 换算会先在
    // currency.rs::usd_to_cny 溢出并令整表 Err——现已按分量降级，本用例即回归钉。
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','codex','','p','measured','m', 1000000, 0, 0, 0, 1000000, 1, NULL, 0)",
        [],
    )
    .unwrap();
    let huge_catalog = r#"{"openai":{"models":{"m":{"cost":{"input":999999999999999999999999999},"modalities":{"input":["text"],"output":["text"]}}}}}"#;
    put_pricing(&conn, huge_catalog, 1_000);

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1);
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, 1_000_000);
    assert_eq!(row.status, CostStatus::Unpriced);
    assert_eq!(row.priced_tokens, 0);
    assert_eq!(row.unpriced_tokens, 1_000_000);
    assert_eq!(row.coverage_rate, Some(0.0));
    assert_eq!(row.estimated_usd, None);
    assert_eq!(
        row.coverage_rate_cny,
        Some(0.0),
        "CNY 口径同样降级（不因换算成功而虚报覆盖率）"
    );
    assert!(row
        .reasons
        .iter()
        .any(|reason| reason == "estimateOverflow"));
}

#[test]
fn token_usage_overflow_also_degrades_instead_of_failing_the_table() {
    let conn = support::open_ledger_db("cost_usage_overflow");
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','codex','','','measured','huge', 9223372036854775807, 0, 0, 1, 9223372036854775807, 1, NULL, 0)",
        [],
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, i64::MAX);
    assert_eq!(row.status, CostStatus::Unpriced);
    assert_eq!(row.priced_tokens, 0);
    assert_eq!(row.unpriced_tokens, i64::MAX);
    assert!(row
        .reasons
        .iter()
        .any(|reason| reason == "estimateOverflow"));
}

#[test]
fn pricing_reference_prefers_exact_over_longest_prefix() {
    let conn = support::open_ledger_db("cost_exact_prefix");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "gpt-5", 5);
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([billing_rule("r1", "codex", None, "gpt-5", "A")]),
        json!([
            pricing_rule("short", "codex", None, "gpt", "prefix", "openai", "short"),
            pricing_rule("exact", "codex", None, "gpt-5", "exact", "openai", "exact")
        ]),
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "short": priced_model("short", true),
            "exact": priced_model("exact", true)
        })),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(
        costs.rows[0]
            .pricing_reference
            .as_ref()
            .map(|reference| reference.model_id.as_str()),
        Some("exact")
    );
}

#[test]
fn same_rank_reference_conflict_is_ambiguous_and_unpriced() {
    let conn = support::open_ledger_db("cost_ref_conflict");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([billing_rule("r1", "codex", None, "m", "A")]),
        json!([
            pricing_rule("a", "codex", None, "m", "exact", "openai", "m1"),
            pricing_rule("b", "codex", None, "m", "exact", "openai", "m2")
        ]),
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.pricing_reference, None);
    assert_eq!(row.status, CostStatus::Unpriced);
    assert_eq!(row.estimated_usd, None);
    assert!(row
        .reasons
        .iter()
        .any(|reason| reason == "pricingReferenceAmbiguous"));
}

#[test]
fn inferred_or_empty_provider_now_uses_automatic_match() {
    let conn = support::open_ledger_db("cost_no_alias");
    add_daily(&conn, "2026-10-17", "codex", "p", "inferred", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2);
    for row in &costs.rows {
        // Task 5 起自动匹配不依赖 provider_kind：归一化精确命中即可估价。
        assert_eq!(
            row.pricing_reference
                .as_ref()
                .map(|reference| reference.model_id.as_str()),
            Some("m")
        );
        assert_eq!(row.normalized_model_id.as_deref(), Some("m"));
        assert!(row.estimated_usd.is_some());
    }
}

#[test]
fn csv_null_coverage_is_an_empty_cell() {
    let conn = support::open_ledger_db("cost_csv_null_coverage");
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','codex','','','measured','zero', 0, 0, 0, 0, 0, 0, NULL, 0)",
        [],
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows[0].token_usage, 0);
    assert_eq!(costs.rows[0].coverage_rate, None);

    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1].len(), 25);
    assert_eq!(records[1][11], "", "coverage null 必须是空字段");
    assert_eq!(records[1][7], "", "amount null 必须是空字段");
}

// ── Task 5：自动定价、显示渠道行与手动覆盖价 ─────────────────────────────────

fn priced_model_with_release(model_name: &str, release_date: &str) -> Value {
    let mut value = priced_model(model_name, true);
    value["release_date"] = json!(release_date);
    value
}

fn override_request(
    normalized_model_id: &str,
    input: Option<&str>,
    cache_read: Option<&str>,
    cache_write: Option<&str>,
    output: Option<&str>,
) -> PriceOverrideRequest {
    PriceOverrideRequest {
        normalized_model_id: normalized_model_id.to_string(),
        currency: PriceCurrency::Usd,
        input: input.map(str::to_string),
        cache_read: cache_read.map(str::to_string),
        cache_write: cache_write.map(str::to_string),
        output: output.map(str::to_string),
        time_rule: None,
    }
}

#[test]
fn automatic_match_prices_without_pricing_rule() {
    let conn = support::open_ledger_db("cost_auto_match");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "openai/gpt-4o-2024-08-06",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "gpt-4o-2024-08-06":
                priced_model_with_release("gpt-4o-2024-08-06", "2024-08-06")
        })),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1);
    let row = &costs.rows[0];
    assert_eq!(row.pricing_basis, PricingBasis::BaseCurrent);
    assert_eq!(
        row.pricing_reference
            .as_ref()
            .map(|reference| (reference.provider_id.as_str(), reference.model_id.as_str())),
        Some(("openai", "gpt-4o-2024-08-06"))
    );
    assert_eq!(row.normalized_model_id.as_deref(), Some("gpt-4o"));
    assert_eq!(
        row.observed_providers,
        vec!["openai".to_string()],
        "费用行必须保留原始 provider 证据"
    );
    assert_eq!(row.pricing_release_date.as_deref(), Some("2024-08-06"));
    assert!(row.pricing_snapshot_id.is_some());
    assert_eq!(row.price_updated_at, Some(1_000));
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00007"));
    assert!(!row.price_override);
    assert_eq!(row.channel_key, "provider:openai");
    assert_eq!(row.channel_kind, ChannelKind::Provider);
    assert_eq!(row.display_provider.as_deref(), Some("openai"));
}

#[test]
fn same_normalized_model_different_channels_split_with_identical_unit_prices() {
    let conn = support::open_ledger_db("cost_channel_split");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-4o-2024-08-06",
        5,
    );
    add_daily(
        &conn,
        "2026-10-17",
        "claude",
        "azure",
        "measured",
        "gpt-4o-2024-08-06",
        7,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "gpt-4o-2024-08-06":
                priced_model_with_release("gpt-4o-2024-08-06", "2024-08-06")
        })),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "不同显示渠道即使同模型也必须分行");
    let mut channels: Vec<&str> = costs
        .rows
        .iter()
        .map(|row| row.channel_key.as_str())
        .collect();
    channels.sort_unstable();
    assert_eq!(channels, vec!["provider:azure", "provider:openai"]);
    for row in &costs.rows {
        assert_eq!(row.channel_kind, ChannelKind::Provider);
        assert_eq!(row.normalized_model_id.as_deref(), Some("gpt-4o"));
        assert_eq!(
            row.components
                .input
                .as_ref()
                .and_then(|component| component.unit_usd_per_million.as_deref()),
            Some("2"),
            "同一归一化模型在不同渠道必须共用同一单价"
        );
    }
    assert!(costs.rows.iter().all(|row| row.estimated_usd.is_some()));
}

#[test]
fn same_display_channel_across_tools_merges_into_one_row() {
    let conn = support::open_ledger_db("cost_channel_merge");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "openai", "measured", "m", 7);
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "同显示渠道跨工具必须合并");
    let row = &costs.rows[0];
    assert_eq!(row.channel_key, "provider:openai");
    assert_eq!(row.token_usage, 32);
    assert_eq!(
        row.observed_providers,
        vec!["openai".to_string()],
        "同原始 provider 跨工具合并后证据唯一"
    );
    let mut sources: Vec<&str> = row.source_ids.iter().map(|source| source.db_id()).collect();
    sources.sort_unstable();
    assert_eq!(sources, vec!["claude", "codex"]);
}

#[test]
fn unassigned_rows_keep_tool_context_in_row_key() {
    let conn = support::open_ledger_db("cost_unassigned_context");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "未指定渠道仍按工具上下文拆行");
    assert!(costs.rows.iter().all(|row| row.channel_key == "unassigned"
        && row.channel_kind == ChannelKind::Unassigned
        && row.observed_providers.is_empty()));
    assert_ne!(costs.rows[0].key, costs.rows[1].key);
}

#[test]
fn merged_alias_channel_keeps_every_raw_provider() {
    let conn = support::open_ledger_db("cost_alias_merge_evidence");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(
        &conn,
        "2026-10-17",
        "claude",
        "azure-openai",
        "measured",
        "m",
        7,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'provider', 'azure-openai', NULL, NULL, 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "同显示名跨原始 provider 合并为一行");
    let row = &costs.rows[0];
    assert_eq!(row.channel_key, "provider:OpenAI");
    assert_eq!(row.channel_kind, ChannelKind::Alias);
    assert_eq!(
        row.observed_providers,
        vec!["azure-openai".to_string(), "openai".to_string()],
        "合并渠道的费用行必须保留全部去重后的原始 provider"
    );
    assert!(
        row.identity.observed_provider.is_none(),
        "多个原始 provider 合并后单值证据必须为空"
    );
    assert!(
        !row.has_empty_provider,
        "组内没有空 provider 行时 has_empty_provider 为 false"
    );
}

#[test]
fn cost_row_flags_group_with_empty_provider_rows() {
    let conn = support::open_ledger_db("cost_mixed_empty_provider");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'toolModel', NULL, 'claude', 'm', 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "别名把空 provider 行并入同一渠道");
    let row = &costs.rows[0];
    assert_eq!(row.channel_key, "provider:OpenAI");
    assert_eq!(
        row.observed_providers,
        vec!["openai".to_string()],
        "非空原始 provider 仍完整保留"
    );
    assert!(
        row.has_empty_provider,
        "组内混入空 provider 行时必须显式标记证据不完整"
    );
    assert!(
        row.identity.observed_provider.is_none(),
        "唯一非空串不得伪装成完整单值证据"
    );
}

#[test]
fn csv_observed_provider_is_blank_for_merged_or_unlabeled_evidence() {
    // 场景 1：两个原始 provider 合并为同一显示渠道 → 单值列留空。
    let conn = support::open_ledger_db("cost_csv_merged_provider");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(
        &conn,
        "2026-10-17",
        "claude",
        "azure-openai",
        "measured",
        "m",
        7,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'provider', 'azure-openai', NULL, NULL, 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records.len(), 2, "header + 合并后的 1 行");
    assert_eq!(
        records[1].len(),
        25,
        "固定 25 列契约（末尾追加 display_model_name）"
    );
    assert_eq!(
        records[1][3], "",
        "多个原始 provider 合并时 observed_provider 列必须留空"
    );

    // 场景 2：唯一非空 provider 混入空 provider 行 → 同样留空。
    let conn = support::open_ledger_db("cost_csv_unlabeled_provider");
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'toolModel', NULL, 'claude', 'm', 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records.len(), 2, "header + 混合后的 1 行");
    assert_eq!(records[1].len(), 25);
    assert_eq!(
        records[1][3], "",
        "存在未标注行时 observed_provider 列必须留空"
    );
}

#[test]
fn ambiguous_rows_keep_tool_context_in_row_key() {
    let conn = support::open_ledger_db("cost_ambiguous_context");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    add_daily(&conn, "2026-10-17", "claude", "", "measured", "m", 7);
    put_config(
        &conn,
        json!([profile("A", "Profile A"), profile("B", "Profile B")]),
        json!([
            billing_rule("r1", "codex", None, "m", "A"),
            billing_rule("r2", "codex", None, "m", "B"),
            billing_rule("r3", "claude", None, "m", "A"),
            billing_rule("r4", "claude", None, "m", "B")
        ]),
        json!([]),
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "渠道可能混合仍按工具上下文拆行");
    assert!(costs
        .rows
        .iter()
        .all(|row| row.channel_key == "ambiguous" && row.channel_kind == ChannelKind::Ambiguous));
    assert_ne!(costs.rows[0].key, costs.rows[1].key);
}

#[test]
fn user_pricing_rule_still_wins_over_automatic_match() {
    let conn = support::open_ledger_db("cost_rule_priority");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-4o-2024-08-06",
        5,
    );
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([billing_rule(
            "r1",
            "codex",
            Some("openai"),
            "gpt-4o-2024-08-06",
            "A"
        )]),
        json!([pricing_rule(
            "p1",
            "codex",
            Some("openai"),
            "gpt-4o-2024-08-06",
            "exact",
            "openai",
            "custom"
        )]),
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "gpt-4o-2024-08-06": priced_model("gpt-4o-2024-08-06", true),
            "custom": priced_model("custom", true)
        })),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(
        row.pricing_reference
            .as_ref()
            .map(|reference| reference.model_id.as_str()),
        Some("custom"),
        "用户 PricingRule 必须优先于自动匹配"
    );
    assert_eq!(row.channel_kind, ChannelKind::BillingProfile);
}

#[test]
fn unique_noise_prefix_fallback_is_used() {
    let conn = support::open_ledger_db("cost_prefix_unique");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "p",
        "measured",
        "claude-3-5-sonnet-beta",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({"claude-3-5-sonnet": priced_model("claude-3-5-sonnet", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.pricing_basis, PricingBasis::BaseCurrent);
    assert_eq!(
        row.pricing_reference
            .as_ref()
            .map(|reference| reference.model_id.as_str()),
        Some("claude-3-5-sonnet")
    );
    assert_eq!(
        row.normalized_model_id.as_deref(),
        Some("claude-3-5-sonnet")
    );
    assert!(row
        .reasons
        .iter()
        .all(|reason| reason != "pricingPrefixAmbiguous"));
}

#[test]
fn ambiguous_noise_prefix_is_unpriced_with_reason() {
    let conn = support::open_ledger_db("cost_prefix_ambiguous");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "p",
        "measured",
        "qwen-alpha-alpha",
        5,
    );
    // 两个候选同模型族但费率不同：不得猜价。
    let payload = catalog(json!({
        "qwen": json!({"id": "qwen", "cost": {"input": 1},
            "modalities": {"input": ["text"], "output": ["text"]}}),
        "qwen-alpha": json!({"id": "qwen-alpha", "cost": {"input": 2},
            "modalities": {"input": ["text"], "output": ["text"]}})
    }));
    put_pricing(&conn, &payload, 1_000);

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.pricing_reference, None);
    assert_eq!(row.pricing_basis, PricingBasis::Insufficient);
    assert_eq!(row.estimated_usd, None);
    assert!(
        row.reasons
            .iter()
            .any(|reason| reason == "pricingPrefixAmbiguous"),
        "多候选异价必须输出 pricingPrefixAmbiguous：{:?}",
        row.reasons
    );
    assert!(!row.reasons.iter().any(|reason| reason == "noPrice"));
}

#[test]
fn manual_override_applies_over_catalog_and_survives_refresh_failure() {
    let mut conn = support::open_ledger_db("cost_override");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-4o",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({"gpt-4o": priced_model("gpt-4o", true)})),
        1_000,
    );
    pricing::set_override_with_conn(
        &mut conn,
        &override_request("gpt-4o", Some("5"), None, None, None),
        now_ms(),
    )
    .unwrap();
    let overrides_before = pricing::overrides_with_conn(&conn, now_ms()).unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert!(row.price_override);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert_eq!(
        row.price_rule_kind,
        multi_agents_manager_lib::services::usage::v2::model::PriceRuleKind::Fixed,
        "固定价覆盖必须标记 fixed"
    );
    assert_eq!(row.time_breakdown, None);
    assert_eq!(
        row.components
            .input
            .as_ref()
            .and_then(|component| component.unit_usd_per_million.as_deref()),
        Some("5"),
        "覆盖分量必须生效"
    );
    assert_eq!(
        row.components
            .cache_write
            .as_ref()
            .and_then(|component| component.unit_usd_per_million.as_deref()),
        Some("3"),
        "未覆盖的分量继续使用目录费率"
    );
    assert!(row.pricing_reference.is_some());
    assert!(row.pricing_snapshot_id.is_some());
    let amount_before = row.estimated_usd.clone();

    pricing::refresh_with_conn(&mut conn, now_ms(), true, || {
        Err(UsageError::internal("offline in test".to_string()))
    })
    .unwrap();

    assert_eq!(
        pricing::overrides_with_conn(&conn, now_ms()).unwrap(),
        overrides_before,
        "刷新失败不得改写覆盖表"
    );
    let after = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(after.rows[0].estimated_usd, amount_before);
    assert!(after.rows[0].price_override);
}

#[test]
fn manual_override_prices_without_catalog_and_hides_source_fields() {
    let mut conn = support::open_ledger_db("cost_override_no_catalog");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    pricing::set_override_with_conn(
        &mut conn,
        &override_request("m", Some("5"), None, None, Some("20")),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert!(row.price_override);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert_eq!(
        row.price_rule_kind,
        multi_agents_manager_lib::services::usage::v2::model::PriceRuleKind::Fixed
    );
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00015"));
    assert_eq!(row.status, CostStatus::Priced);
    assert_eq!(row.pricing_reference, None, "纯覆盖价不得冒充目录来源");
    assert_eq!(row.pricing_snapshot_id, None);
    assert_eq!(row.price_updated_at, None);
    assert_eq!(row.pricing_release_date, None);
    assert_eq!(
        row.normalized_model_id.as_deref(),
        Some("m"),
        "纯覆盖价保留覆盖键的归一化 ID（供核对），但不冒充目录 reference"
    );
}

// ── 分时价格（2026-10-21）──────────────────────────────────────────────────

/// DeepSeek 两个高峰窗口（09–12、14–18）：高峰小时用高峰价、午休与夜间用低谷价，
/// `timeBreakdown` 与加权单价必须按真实小时分布给出。
#[test]
fn time_override_uses_peak_and_offpeak_rates_per_window() {
    let mut conn = support::open_ledger_db("cost_time_windows");
    for hour in ["09", "11", "14", "17"] {
        add_detail_buckets(
            &conn,
            &format!("2026-10-16T{hour}"),
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    for hour in ["08", "12", "18", "23"] {
        add_detail_buckets(
            &conn,
            &format!("2026-10-16T{hour}"),
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "deepseek-chat",
            "5",
            None,
            Some("2"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00"), ("14:00", "18:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "同一渠道/模型聚合成一行");
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, 8_000_000);
    assert!(row.price_override);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert_eq!(row.price_rule_kind, PriceRuleKind::Time);
    let breakdown = row
        .time_breakdown
        .as_ref()
        .expect("分时行必须带 timeBreakdown");
    assert_eq!(breakdown.peak_tokens, 4_000_000, "09/11/14/17 为高峰");
    assert_eq!(breakdown.offpeak_tokens, 4_000_000, "08/12/18/23 为低谷");
    assert_eq!(breakdown.daily_fallback_tokens, 0);
    assert_eq!(row.estimated_usd.as_deref(), Some("28"), "4M×5 + 4M×2 = 28");
    let input = row.components.input.as_ref().expect("input 必须计价");
    assert_eq!(input.tokens, 8_000_000);
    assert_eq!(
        input.unit_usd_per_million.as_deref(),
        Some("3.5"),
        "跨小时单价必须用金额/Token 加权，不得取最后一个小时的费率"
    );
    assert_eq!(input.estimated_usd.as_deref(), Some("28"));
    assert!(
        !row.reasons
            .iter()
            .any(|reason| reason == "timePriceDailyFallback"),
        "小时明细可用时不得走日聚合回退：{:?}",
        row.reasons
    );

    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1].len(), 25);
    assert_eq!(records[1][23], "time", "CSV 末列必须标记分时价");
}

/// 手动显式 0 价是最优先来源：不得被目录价补洞（与自动匹配跳过全 0 相反）。
#[test]
fn manual_explicit_zero_rate_is_used_instead_of_catalog_price() {
    let mut conn = support::open_ledger_db("cost_override_zero");
    add_detail_buckets(
        &conn,
        "2026-10-16T10",
        "codex",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );
    pricing::set_override_with_conn(
        &mut conn,
        &override_request("m", Some("0"), None, None, None),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert!(row.price_override);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert_eq!(row.price_rule_kind, PriceRuleKind::Fixed);
    assert_eq!(
        row.estimated_usd.as_deref(),
        Some("0"),
        "显式 0 价金额就是 0"
    );
    assert_eq!(
        row.components
            .input
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("0"),
        "不得被目录 input=2 补洞"
    );
}

/// 跨午夜窗口（22–02）：工作日深夜与次日凌晨都算高峰，周六深夜/周日凌晨不算。
#[test]
fn time_override_handles_cross_midnight_and_weekend_boundaries() {
    let mut conn = support::open_ledger_db("cost_time_cross_midnight");
    for hour in [
        "2026-10-15T23", // Thursday
        "2026-10-16T01", // Friday, from Thursday
        "2026-10-17T01", // Saturday, from Friday
    ] {
        add_detail_buckets(
            &conn,
            hour,
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    for hour in ["2026-10-16T12", "2026-10-16T21", "2026-10-17T12"] {
        add_detail_buckets(
            &conn,
            hour,
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "deepseek-chat",
            "5",
            None,
            Some("1"),
            None,
            TimePriceTimezone::Local,
            &[("22:00", "02:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    let breakdown = row.time_breakdown.as_ref().unwrap();
    assert_eq!(breakdown.peak_tokens, 3_000_000);
    assert_eq!(breakdown.offpeak_tokens, 3_000_000);
    assert_eq!(row.estimated_usd.as_deref(), Some("18"), "3M×5 + 3M×1 = 18");
    assert_eq!(
        row.components
            .input
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("3")
    );
}

/// 日聚合回退（无小时明细）：无法区分峰谷 ⇒ 整段按低谷价估算，标注 reason 与
/// `dailyFallbackTokens`；低谷缺项的分量回退目录价。
#[test]
fn time_override_daily_fallback_uses_offpeak_and_reports_reason() {
    let mut conn = support::open_ledger_db("cost_time_daily_fallback");
    add_daily(&conn, "2026-10-16", "codex", "", "measured", "m", 5);
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "m",
            "5",
            Some("20"),
            Some("1"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, 15);
    assert_eq!(row.price_rule_kind, PriceRuleKind::Time);
    let breakdown = row.time_breakdown.as_ref().expect("回退行仍属分时规则");
    assert_eq!(breakdown.peak_tokens, 0);
    assert_eq!(breakdown.offpeak_tokens, 0);
    assert_eq!(breakdown.daily_fallback_tokens, 15);
    assert!(
        row.reasons
            .iter()
            .any(|reason| reason == "timePriceDailyFallback"),
        "日聚合回退必须标注 timePriceDailyFallback：{:?}",
        row.reasons
    );
    // input 10 tokens × 低谷 1；output 5 tokens × 目录 10（低谷未给 output）。
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00006"));
    assert_eq!(
        row.components
            .input
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("1"),
        "日聚合回退按低谷价估算"
    );
    assert_eq!(
        row.components
            .output
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("10"),
        "低谷 output 缺项必须回退目录价"
    );
    assert!(row.pricing_reference.is_some(), "回退分量仍使用目录来源");
}

/// 小时明细下低谷缺项同样回退目录价（不是 0 价，也不是高峰价）。
#[test]
fn time_override_offpeak_missing_component_falls_back_to_catalog() {
    let mut conn = support::open_ledger_db("cost_time_offpeak_fallback");
    add_detail_buckets(
        &conn,
        "2026-10-16T12",
        "codex",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        1_000_000,
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "m",
            "5",
            Some("20"),
            Some("2"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    let breakdown = row.time_breakdown.as_ref().unwrap();
    assert_eq!(breakdown.offpeak_tokens, 2_000_000);
    assert_eq!(breakdown.peak_tokens, 0);
    assert_eq!(
        row.estimated_usd.as_deref(),
        Some("12"),
        "input 1M×低谷 2 + output 1M×目录 10 = 12"
    );
    assert_eq!(
        row.components
            .input
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        row.components
            .output
            .as_ref()
            .unwrap()
            .unit_usd_per_million
            .as_deref(),
        Some("10")
    );
    assert_eq!(row.price_rule_kind, PriceRuleKind::Time);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);

    // CSV 的 price_rule_kind 与行内标记一致（不依赖高峰判定）。
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1].len(), 25);
    assert_eq!(records[1][23], "time");
}

#[test]
fn csv_appends_channel_and_pricing_context_columns() {
    let mut conn = support::open_ledger_db("cost_csv_channels");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-4o-2024-08-06",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "gpt-4o-2024-08-06":
                priced_model_with_release("gpt-4o-2024-08-06", "2024-08-06")
        })),
        1_000,
    );
    pricing::set_override_with_conn(
        &mut conn,
        &override_request("gpt-4o", Some("5"), None, None, None),
        now_ms(),
    )
    .unwrap();

    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let header = "billing_profile_id,billing_profile_name,source_ids,observed_provider,model_id,attribution_kind,token_usage,estimated_usd,status,priced_tokens,unpriced_tokens,coverage_rate,pricing_provider,pricing_model,pricing_snapshot_id,pricing_basis,price_updated_at,channel_key,channel_kind,display_provider,normalized_model_id,pricing_release_date,price_override,price_rule_kind,display_model_name";
    assert!(csv.starts_with(&format!("{header}\n")));
    let records = csv_records(&csv);
    assert_eq!(records.len(), 2, "header + 1 data row，无总计行");
    assert_eq!(records[0].len(), 25);
    assert_eq!(records[1].len(), 25);
    assert_eq!(records[1][15], "userOverride");
    assert_eq!(records[1][17], "provider:openai");
    assert_eq!(records[1][18], "provider");
    assert_eq!(records[1][19], "openai");
    assert_eq!(records[1][20], "gpt-4o");
    assert_eq!(records[1][21], "2024-08-06");
    assert_eq!(records[1][22], "true");
    assert_eq!(records[1][23], "fixed", "CSV 末列必须标记固定价覆盖");
    assert!(!records
        .iter()
        .any(|record| record.iter().any(|cell| cell.eq_ignore_ascii_case("total"))));
}

// ── dsh 日档：只计价 output（2026-10-19 修复）──────────────────────────────

#[test]
fn dsh_day_row_prices_output_only() {
    let conn = support::open_ledger_db("cost_dsh_day_output_only");
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','dsh','','edenai','measured','m', 100, 20, 10, 30, 130, 1, NULL, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.token_usage, 160);
    assert_eq!(row.status, CostStatus::Partial, "只计价 output ⇒ partial");
    assert_eq!(row.priced_tokens, 30);
    assert_eq!(row.unpriced_tokens, 130);
    assert!(
        (row.coverage_rate.unwrap() - 30.0 / 160.0).abs() < 1e-12,
        "覆盖率分母仍是 requestTotal+output：{:?}",
        row.coverage_rate
    );
    assert_eq!(row.estimated_usd.as_deref(), Some("0.0003"));

    let output = row.components.output.as_ref().expect("output 必须计价");
    assert_eq!(output.tokens, 30);
    assert_eq!(output.unit_usd_per_million.as_deref(), Some("10"));
    assert_eq!(output.estimated_usd.as_deref(), Some("0.0003"));
    assert!(
        row.components.input.is_none()
            && row.components.cache_read.is_none()
            && row.components.cache_write.is_none(),
        "日聚合无法区分缓存语义：输入/缓存读/缓存写必须保持未估价"
    );
    assert!(
        row.reasons
            .iter()
            .any(|reason| reason == "untrustedInputBuckets"),
        "必须给出输入桶不可信的明确原因：{:?}",
        row.reasons
    );
    assert!(row
        .reasons
        .iter()
        .any(|reason| reason == "unpricedComponent"));
}

#[test]
fn dsh_day_negative_output_stays_unpriced() {
    let conn = support::open_ledger_db("cost_dsh_day_negative_output");
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','dsh','','','measured','m', 10, 0, 0, -1, 10, 1, NULL, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.status, CostStatus::Unpriced);
    assert_eq!(row.estimated_usd, None);
    assert_eq!(row.priced_tokens, 0);
    assert_eq!(row.token_usage, 9, "requestTotal 10 + output -1");
    assert!(row.components.output.is_none(), "负 output 不得计价");
}

#[test]
fn zcode_day_row_keeps_full_pricing() {
    let conn = support::open_ledger_db("cost_zcode_day_full");
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','zcode','','','measured','m', 100, 20, 10, 30, 130, 1, NULL, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.status, CostStatus::Priced, "其他源日档保持 full 行为");
    assert_eq!(row.priced_tokens, 160);
    assert_eq!(row.unpriced_tokens, 0);
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00055"));
    assert!(
        row.components.input.is_some()
            && row.components.cache_read.is_some()
            && row.components.cache_write.is_some()
            && row.components.output.is_some(),
        "zcode 日档四个分量都必须计价"
    );
    assert!(!row
        .reasons
        .iter()
        .any(|reason| reason == "untrustedInputBuckets"));
}

#[test]
fn dsh_hour_row_keeps_full_pricing() {
    let conn = support::open_ledger_db("cost_dsh_hour_full");
    add_detail(&conn, "2026-10-17", "2026-10-17T11", "dsh", "edenai");
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    // now = 2026-10-17 12:00 → Last5h 的完整小时桶为 07..11。
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last5h), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1);
    let row = &costs.rows[0];
    assert_eq!(row.status, CostStatus::Priced, "dsh 小时档保持 full 行为");
    assert_eq!(row.priced_tokens, 160);
    assert_eq!(row.unpriced_tokens, 0);
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00055"));
    assert!(
        row.components.input.is_some()
            && row.components.cache_read.is_some()
            && row.components.cache_write.is_some()
            && row.components.output.is_some(),
        "dsh 小时档四个分量都必须计价"
    );
    assert!(!row
        .reasons
        .iter()
        .any(|reason| reason == "untrustedInputBuckets"));
}

// ── 2026-10-20 计划 Task 4：小时明细聚合计费（Detail/Daily 整段回退）──────────

/// 明细行夹具：四桶齐全且 `request_total = fresh + read + write`（互斥推导成立）。
#[allow(clippy::too_many_arguments)]
fn add_detail_row(
    conn: &Connection,
    day: &str,
    source: &str,
    provider: &str,
    model: &str,
    fresh: i64,
    read: i64,
    write: i64,
    output: i64,
    request_total: i64,
) {
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', '', ?2, ?3, ?4, ?5, 'measured', ?6, ?7, ?8, ?9, ?10, 1, NULL, 0, 0)",
        params![
            source,
            format!("{day}T10"),
            day,
            model,
            provider,
            fresh,
            read,
            write,
            output,
            request_total
        ],
    )
    .unwrap();
}

/// 明细全覆盖夹具：3 天 ×（codex/openai/gpt-5 + dsh/zhipu/gpt-5），
/// usage_daily 同形同值（Detail 路径的权威数据是 usage_detail）。
fn seed_detail_covered(conn: &Connection) {
    for (index, day) in ["2026-10-15", "2026-10-16", "2026-10-17"]
        .iter()
        .enumerate()
    {
        let fresh = 10 + index as i64;
        // codex 行：四桶齐全。
        conn.execute(
            "INSERT INTO usage_daily
             (day_key, source_id, project_key, provider, provider_kind, model,
              input_fresh, cache_read, cache_write, output, request_total, requests,
              user_est, updated_at)
             VALUES (?1, 'codex', '', 'openai', 'measured', 'gpt-5', ?2, 4, 2, 6, ?3, 1, NULL, 0)",
            params![day, fresh, fresh + 6],
        )
        .unwrap();
        add_detail_row(
            conn,
            day,
            "codex",
            "openai",
            "gpt-5",
            fresh,
            4,
            2,
            6,
            fresh + 6,
        );
        // dsh 行：四桶齐全（Detail 路径下应全量计价）。
        conn.execute(
            "INSERT INTO usage_daily
             (day_key, source_id, project_key, provider, provider_kind, model,
              input_fresh, cache_read, cache_write, output, request_total, requests,
              user_est, updated_at)
             VALUES (?1, 'dsh', '', 'zhipu', 'measured', 'gpt-5', ?2, 2, 0, 3, ?3, 1, NULL, 0)",
            params![day, fresh, fresh + 2],
        )
        .unwrap();
        add_detail_row(
            conn,
            day,
            "dsh",
            "zhipu",
            "gpt-5",
            fresh,
            2,
            0,
            3,
            fresh + 2,
        );
    }
}

#[test]
fn detail_full_coverage_prices_all_buckets_including_dsh() {
    let conn = support::open_ledger_db("cost_detail_full");
    seed_detail_covered(&conn);
    put_pricing(
        &conn,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2, "codex 与 dsh 各一行");
    for row in &costs.rows {
        assert_eq!(row.status, CostStatus::Priced, "{:?}", row.identity);
        assert_eq!(
            row.pricing_basis,
            PricingBasis::BaseCurrent,
            "明细路径走目录基准价"
        );
        assert!(
            !row.reasons.iter().any(|reason| reason == "untrustedSource"),
            "明细四桶可信：不得出现 untrustedSource"
        );
        assert!(
            !row.reasons
                .iter()
                .any(|reason| reason == "untrustedInputBuckets"),
            "明细路径 dsh 输入/缓存桶可计价"
        );
        assert!(
            row.components.input.is_some()
                && row.components.cache_read.is_some()
                && row.components.cache_write.is_some()
                && row.components.output.is_some(),
            "四个分量全价"
        );
    }
    // dsh 行：全价（旧日档 output-only 下 input 分量必为 null——本断言锁明细增益）。
    let dsh_source = multi_agents_manager_lib::services::usage::model::UsageSourceId::Dsh;
    let dsh = costs
        .rows
        .iter()
        .find(|row| row.identity.source_id == dsh_source)
        .unwrap();
    let input = dsh.components.input.as_ref().unwrap();
    assert_eq!(
        input.tokens,
        10 + 11 + 12,
        "明细三天 input 聚合（10+11+12）"
    );
    // codex 行 token 总量 = Σ(request_total + output) = (16+6)+(17+6)+(18+6) = 69。
    let codex_source = multi_agents_manager_lib::services::usage::model::UsageSourceId::Codex;
    let codex = costs
        .rows
        .iter()
        .find(|row| row.identity.source_id == codex_source)
        .unwrap();
    assert_eq!(
        codex.token_usage,
        16 + 17 + 18 + 3 * 6,
        "requestTotal(16+17+18) + output(6×3)"
    );
}

#[test]
fn missing_detail_day_falls_back_to_daily_for_the_whole_range() {
    let conn = support::open_ledger_db("cost_detail_gap");
    seed_detail_covered(&conn);
    // 删掉一天的明细 ⇒ daily 天集 ⊄ detail 天集 ⇒ 整段回退日聚合（不做逐日混合）。
    conn.execute("DELETE FROM usage_detail WHERE day_key = '2026-10-16'", [])
        .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let dsh_source = multi_agents_manager_lib::services::usage::model::UsageSourceId::Dsh;
    let dsh = costs
        .rows
        .iter()
        .find(|row| row.identity.source_id == dsh_source)
        .unwrap();
    assert!(
        dsh.reasons.iter().any(|reason| reason == "untrustedSource")
            && dsh
                .reasons
                .iter()
                .any(|reason| reason == "untrustedInputBuckets"),
        "回退日聚合后 dsh 必须 output-only + reasons 披露：{:?}",
        dsh.reasons
    );
    assert!(
        dsh.components.input.is_none() && dsh.components.cache_read.is_none(),
        "回退路径 dsh 输入/缓存桶保持未估价"
    );
    assert!(dsh.components.output.is_some(), "output 仍单独计价");
    // 其余源两 provenance 均 trusted：codex 照常全价，总量 = usage_daily 三天行值。
    let codex_source = multi_agents_manager_lib::services::usage::model::UsageSourceId::Codex;
    let codex = costs
        .rows
        .iter()
        .find(|row| row.identity.source_id == codex_source)
        .unwrap();
    assert_eq!(codex.status, CostStatus::Priced);
    assert!(codex.components.input.is_some());
    assert_eq!(
        codex.token_usage,
        16 + 17 + 18 + 3 * 6,
        "回退日聚合与明细聚合同值（夹具同形）"
    );
}

#[test]
fn empty_detail_table_falls_back_without_panic() {
    let conn = support::open_ledger_db("cost_detail_empty");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-5",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "无明细行时整段回退日聚合，不 panic");
    assert_eq!(costs.rows[0].status, CostStatus::Priced);
}

/// 计价身份覆盖的四级优先级链（§3.3）：
/// 四价覆盖 > PricingRule > 计价身份覆盖 > Curated 自动匹配。
#[test]
fn pricing_identity_override_sits_between_rule_and_auto_match() {
    let mut conn = support::open_ledger_db("cost_identity_chain");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-5",
        5,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "gpt-5": priced_model("gpt-5", true),
            "gpt-5-custom": priced_model("gpt-5-custom", true),
            "rule-model": priced_model("rule-model", true)
        })),
        1_000,
    );
    let identity_request = |reference: Option<PricingReference>| PricingIdentityRequest {
        provider_raw: Some("openai".to_string()),
        source_id: None,
        model_id: "gpt-5".to_string(),
        reference,
    };
    let reference_of = |model: &str| {
        Some(PricingReference {
            provider_id: "openai".to_string(),
            model_id: model.to_string(),
        })
    };

    // (a) 仅计价身份覆盖 > 自动匹配：命中目录精确键 ⇒ baseCurrent + 自定义 reference。
    model_config::set_pricing_identity_with_conn(
        &conn,
        &identity_request(reference_of("gpt-5-custom")),
        1_000,
    )
    .unwrap();
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(
        row.pricing_reference.as_ref().unwrap().model_id,
        "gpt-5-custom",
        "计价身份覆盖压过 Curated 自动匹配"
    );
    assert_eq!(
        row.pricing_basis,
        PricingBasis::BaseCurrent,
        "身份覆盖仍走目录费率"
    );
    assert!(!row.price_override);

    // (b) PricingRule > 计价身份覆盖。
    put_config(
        &conn,
        json!([]),
        json!([]),
        json!([pricing_rule(
            "p1",
            "codex",
            Some("openai"),
            "gpt-5",
            "exact",
            "openai",
            "rule-model"
        )]),
    );
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(
        costs.rows[0].pricing_reference.as_ref().unwrap().model_id,
        "rule-model",
        "高级覆盖参考价规则压过计价身份"
    );

    // (c) 四价手动覆盖 > 一切：按原始模型归一化 ID 覆盖 output 分量。
    pricing::set_override_with_conn(
        &mut conn,
        &PriceOverrideRequest {
            normalized_model_id: "gpt-5".to_string(),
            currency: PriceCurrency::Usd,
            input: None,
            cache_read: None,
            cache_write: None,
            output: Some("99".to_string()),
            time_rule: None,
        },
        now_ms(),
    )
    .unwrap();
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert!(row.price_override);

    // (d) 身份覆盖指向目录缺失条目 ⇒ noPrice（保留候选 reference，不回退自动匹配）。
    let conn2 = support::open_ledger_db("cost_identity_ghost_quote");
    add_daily(
        &conn2,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-5",
        5,
    );
    put_pricing(
        &conn2,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );
    model_config::set_pricing_identity_with_conn(
        &conn2,
        &identity_request(reference_of("not-in-catalog")),
        1_000,
    )
    .unwrap();
    let costs = costs_with_conn(&conn2, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    assert_eq!(row.status, CostStatus::Unpriced);
    assert!(
        row.reasons.iter().any(|reason| reason == "noPrice"),
        "目录缺条目必须 noPrice：{:?}",
        row.reasons
    );
    assert_eq!(
        row.pricing_reference.as_ref().unwrap().model_id,
        "not-in-catalog",
        "noPrice 时必须保留候选 reference（不静默回退自动匹配）"
    );
}

/// 同渠道同价只合并相同的改名状态。
#[test]
fn display_model_name_resolution_isolates_distinct_names() {
    let conn = support::open_ledger_db("cost_display_model");
    add_daily(
        &conn,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-5",
        5,
    );
    add_daily(
        &conn,
        "2026-10-17",
        "claude",
        "azure-openai",
        "measured",
        "gpt-5",
        7,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'provider', 'azure-openai', NULL, NULL, 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([
            billing_rule("r1", "codex", Some("openai"), "gpt-5", "A"),
            billing_rule("r2", "claude", Some("azure-openai"), "gpt-5", "A")
        ]),
        json!([]),
    );
    put_pricing(
        &conn,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );
    let set_name = |provider: &str, name: Option<&str>| {
        model_config::set_display_name_with_conn(
            &conn,
            &ModelDisplayNameRequest {
                provider_raw: Some(provider.to_string()),
                source_id: None,
                model_id: "gpt-5".to_string(),
                display_name: name.map(str::to_string),
            },
            1_000,
        )
        .unwrap();
    };

    // 无人配置 ⇒ null。
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 1, "同显示渠道同模型合并为一行");
    assert_eq!(costs.rows[0].display_model_name, None);

    // 两成员一致 ⇒ 生效。
    set_name("openai", Some("My GPT"));
    set_name("azure-openai", Some("My GPT"));
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(
        costs.rows[0].display_model_name.as_deref(),
        Some("My GPT"),
        "全成员一致的自定义模型名必须生效"
    );

    set_name("azure-openai", Some("Other"));
    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2);
    assert_eq!(costs.rows[0].display_model_name.as_deref(), Some("Other"));
    assert_eq!(costs.rows[1].display_model_name.as_deref(), Some("My GPT"));

    // 单成员行：配置即生效。
    let conn2 = support::open_ledger_db("cost_display_model_single");
    add_daily(
        &conn2,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "gpt-5",
        5,
    );
    put_pricing(
        &conn2,
        &catalog(json!({"gpt-5": priced_model("gpt-5", true)})),
        1_000,
    );
    model_config::set_display_name_with_conn(
        &conn2,
        &ModelDisplayNameRequest {
            provider_raw: Some("openai".to_string()),
            source_id: None,
            model_id: "gpt-5".to_string(),
            display_name: Some("Solo".to_string()),
        },
        1_000,
    )
    .unwrap();
    let costs = costs_with_conn(&conn2, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows[0].display_model_name.as_deref(), Some("Solo"));
}

/// 性能基准（#[ignore]：手动跑 `cargo test -- --ignored` 记录数据，不断言墙钟上限）：
/// 31 天 × ≥10 万 usage_detail 行，`costs_with_conn` 明细聚合路径的正确性 + 耗时打印。
#[test]
#[ignore = "性能基准：手动运行并记录行数/耗时（计划 §7）"]
fn benchmark_100k_detail_rows_costs_query() {
    let conn = support::open_ledger_db("cost_bench_100k");
    let days: i64 = 31;
    let sources = [
        "claude",
        "codex",
        "kimi",
        "opencode",
        "workbuddy",
        "zcode",
        "dsh",
    ];
    let models = ["m0", "m1", "m2", "m3", "m4", "m5"];
    let providers = ["p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7"];
    let sessions = 80;
    let mut rows = 0i64;
    conn.execute("BEGIN", []).unwrap();
    for day_index in 0..days {
        let day = format!("2026-09-{:02}", 1 + day_index);
        for (source_index, source) in sources.iter().enumerate() {
            for (model_index, model) in models.iter().enumerate() {
                let provider = providers[(source_index + model_index) % providers.len()];
                for session in 0..sessions {
                    // Task 2：4 个项目均匀分布在会话维度（项目维 SQL 分组基数 = 42 × 4）。
                    conn.execute(
                        "INSERT INTO usage_detail
                         (source_id, session_id, project_key, hour_key, day_key, model, provider,
                          provider_kind, input_fresh, cache_read, cache_write, output,
                          request_total, requests, user_est, first_seen_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'measured', 6, 2, 1, 3, 9, 1, NULL, 0, 0)",
                        params![
                            source,
                            format!("s{session}"),
                            format!("proj{}", session % 4),
                            format!("{day}T10"),
                            day,
                            model,
                            provider
                        ],
                    )
                    .unwrap();
                    rows += 1;
                }
            }
        }
    }
    conn.execute("COMMIT", []).unwrap();
    assert!(rows >= 100_000, "基准要求 ≥10 万明细行，实际 {rows}");

    // 全部模型都进精选目录（openai 官方）⇒ 明细路径全价。
    let mut models_json = json!({});
    for model in models {
        models_json[model] = priced_model(model, true);
    }
    put_pricing(&conn, &catalog(models_json), 1_000);

    // 自定义 31 天窗口（上限 MAX_CUSTOM_SPAN_DAYS=31）：09-01..10-01 全部落在窗口内。
    let custom = UsageRange {
        preset: UsageRangePreset::Custom,
        from: Some("2026-09-01".to_string()),
        to: Some("2026-10-01".to_string()),
    };
    let started = std::time::Instant::now();
    let costs = costs_with_conn(&conn, &custom, now_ms(), None).unwrap();
    let legacy_elapsed = started.elapsed();
    // 正确性：42 个身份组（7 源 × 6 模型）；每组 token =
    // 31 天 × 80 会话 × (request_total 9 + output 3) = 29760。
    assert_eq!(costs.rows.len(), sources.len() * models.len());
    for row in &costs.rows {
        assert_eq!(row.token_usage, 31 * 80 * (9 + 3));
        assert_eq!(row.status, CostStatus::Priced);
    }
    let legacy_json = serde_json::to_string(&costs).unwrap();
    println!(
        "benchmark_100k_detail_rows_costs_query: path=legacy_costs detail_rows={rows} groups={} elapsed_ms={} bytes={}",
        costs.rows.len(),
        legacy_elapsed.as_millis(),
        legacy_json.len()
    );

    // Task 2 新路径：四维逐维记录耗时/组数/响应大小；项目维验证 42×4 = 168 组。
    let expected_tokens: i64 = 31 * 80 * (9 + 3) * (sources.len() * models.len()) as i64;
    for group_by in [
        DistributionGroup::Model,
        DistributionGroup::Tool,
        DistributionGroup::BillingProfile,
        DistributionGroup::Project,
    ] {
        let started = std::time::Instant::now();
        let grouped = grouped_costs_with_conn(&conn, &custom, group_by, now_ms(), None).unwrap();
        let elapsed = started.elapsed();
        let tokens: i64 = grouped.groups.iter().map(|group| group.token_usage).sum();
        assert_eq!(tokens, expected_tokens, "{group_by:?} Token 守恒");
        for group in &grouped.groups {
            assert_eq!(group.status, CostStatus::Priced);
            assert_eq!(
                group.token_usage,
                group.rows.iter().map(|row| row.token_usage).sum::<i64>(),
                "{group_by:?} 父组 = 明细之和"
            );
        }
        if group_by == DistributionGroup::Project {
            // 项目维只按记录级 project_key 分：4 个项目 = 4 组（42 身份都落进各自项目），
            // 但 SQL 分组行数是 42 身份 × 4 项目 = 168 行（每身份每项目一个聚合行）。
            assert_eq!(grouped.groups.len(), 4, "项目维组数 = 项目数");
            for group in &grouped.groups {
                assert_eq!(
                    group.token_usage,
                    31 * (sources.len() * models.len()) as i64 * 20 * (9 + 3),
                    "每项目 20/80 会话 × 42 身份"
                );
                assert_eq!(
                    group.rows.len(),
                    sources.len() * models.len(),
                    "明细行仍按原身份拆分（42 条/项目）"
                );
            }
        }
        let json = serde_json::to_string(&grouped).unwrap();
        println!(
            "benchmark_100k_detail_rows_costs_query: path=grouped_{group_by:?} detail_rows={rows} groups={} elapsed_ms={} bytes={}",
            grouped.groups.len(),
            elapsed.as_millis(),
            json.len()
        );
    }

    // Task 3：复用同一大窗夹具记录费用时序投影的查询次数/耗时/响应体量。
    // 每次调用按窗口一次取数 + 一次配置/快照/汇率加载，不逐桶/逐组查库；
    // 不设跨机器墙钟门槛，只记录实测数据。
    for view in [
        multi_agents_manager_lib::services::usage::v2::model::CostTrendView::Total,
        multi_agents_manager_lib::services::usage::v2::model::CostTrendView::BillingProfile,
        multi_agents_manager_lib::services::usage::v2::model::CostTrendView::Model,
    ] {
        let started = std::time::Instant::now();
        let trend = cost_trend_with_conn(&conn, &custom, view, now_ms(), None).unwrap();
        let elapsed = started.elapsed();
        let json = serde_json::to_string(&trend).unwrap();
        println!(
            "benchmark_100k_detail_rows_costs_query: path=cost_trend_{view:?} detail_rows={rows} buckets={} series={} elapsed_ms={} bytes={}",
            trend.buckets.len(),
            trend.series.len(),
            elapsed.as_millis(),
            json.len()
        );
        assert_eq!(trend.buckets.len(), 31, "31 天窗口 31 个唯一展示桶");
    }
}

// ── 2026-10-20 双币种费用行（原生人民币价 / CNY 覆盖价 / per-currency 口径）────

/// 种入 `usage_pricing_native` 的原生人民币价（替换 active 快照同名条目）。
fn put_native(
    conn: &mut Connection,
    snapshot_id: &str,
    provider_id: &str,
    model_id: &str,
    rates: [Option<i128>; 4],
) {
    use multi_agents_manager_lib::database::dao::usage_billing::{
        replace_native_prices_conn, NativePriceRecord,
    };
    let normalized = pricing::normalize_model_id(model_id);
    replace_native_prices_conn(
        conn,
        snapshot_id,
        &[NativePriceRecord {
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            normalized_model_id: normalized,
            rates,
            source_url: format!("https://example.test/{provider_id}/{model_id}.toml"),
            fetched_at: 1_000,
        }],
    )
    .unwrap();
}

#[test]
fn native_cny_prices_win_without_conversion_flag_and_coverage_diverges_per_currency() {
    let mut conn = support::open_ledger_db("cost_native_cny");
    // openai（无人民币来源）与 zhipuai（有）各一行账本；glm 行带 1 个 cache_write
    // token（fresh 8 + read 1 + write 1 = request_total 10，无写重叠），
    // 让「USD 全价 / CNY 缺 cacheWrite 价」的口径分歧可见。
    add_daily(&conn, "2026-10-17", "codex", "openai", "measured", "m", 5);
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES ('2026-10-17','codex','','','measured','glm-5.3', 8, 1, 1, 5, 10, 1, NULL, 0)",
        [],
    )
    .unwrap();
    let payload = r#"{
        "openai": {"models": {"m": {"cost": {"input": 2, "output": 10},
            "modalities": {"input": ["text"], "output": ["text"]}}}},
        "zhipuai": {"models": {"glm-5.3": {"cost": {"input": 2, "cache_read": 1,
            "cache_write": 3, "output": 10},
            "modalities": {"input": ["text"], "output": ["text"]}}}}
    }"#;
    put_pricing(&conn, payload, 1_000);
    let snapshot_id =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &conn,
        )
        .unwrap()
        .map(|meta| meta.0)
        .expect("active 快照必须在场");

    // 原生人民币价只覆盖 input/cacheRead/output（无 cacheWrite）——
    // USD 目录价齐全 ⇒ CNY 口径缺一个分量，状态与覆盖率必须分币种各自成立。
    put_native(
        &mut conn,
        &snapshot_id,
        "zhipuai",
        "glm-5.3",
        [
            Some(8_000_000_000),
            Some(2_000_000_000),
            None,
            Some(28_000_000_000),
        ],
    );

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2);
    let glm = costs
        .rows
        .iter()
        .find(|row| row.identity.model_id == "glm-5.3")
        .unwrap();
    // 原生人民币价生效：input 8 × ¥8 + read 1 × ¥2 + output 5 × ¥28 = ¥0.000206，
    // 不是 USD 价 × 7.2（那会是 ¥0.0014976）。
    assert_eq!(glm.estimated_cny.as_deref(), Some("0.000206"));
    assert!(
        !glm.cny_converted,
        "原生人民币分量不得标 converted（转换面才标）"
    );
    let glm_input = glm.components.input.as_ref().unwrap();
    assert!(!glm_input.cny_converted);
    assert_eq!(glm_input.unit_cny_per_million.as_deref(), Some("8"));
    assert_eq!(glm_input.unit_usd_per_million.as_deref(), Some("2"));
    assert!(!glm_input.usd_converted, "USD 目录原生分量不得标 converted");
    // USD 口径全价（15/15）；CNY 口径 cacheWrite 缺原生价 ⇒ Partial（14/15）。
    assert_eq!(glm.status, CostStatus::Priced);
    assert_eq!(glm.priced_tokens, 15);
    assert_eq!(glm.coverage_rate, Some(1.0));
    assert_eq!(
        glm.status_cny,
        CostStatus::Partial,
        "CNY 口径缺 cacheWrite 价 ⇒ 独立降级为 partial"
    );
    assert_eq!(glm.priced_tokens_cny, 14);
    assert_eq!(glm.unpriced_tokens_cny, 1);
    let expected_cny_coverage = 14.0 / 15.0;
    assert!((glm.coverage_rate_cny.unwrap() - expected_cny_coverage).abs() < 1e-12);

    // openai（无人民币来源）⇒ CNY 按 7.2 兜底换算并标 converted。
    let openai = costs
        .rows
        .iter()
        .find(|row| row.identity.model_id == "m")
        .unwrap();
    assert_eq!(openai.estimated_usd.as_deref(), Some("0.00007"));
    assert_eq!(openai.estimated_cny.as_deref(), Some("0.000504"));
    assert!(openai.cny_converted);
    assert!(!openai.usd_converted);
    assert_eq!(costs.fx_rate.as_deref(), Some("7.2"));
    assert_eq!(costs.fx_source.as_deref(), Some("default"));
    assert!(costs.fx_fallback);
}

#[test]
fn cny_override_prices_convert_into_usd_row_with_converted_flag() {
    let conn = support::open_ledger_db("cost_cny_override");
    add_daily(&conn, "2026-10-17", "codex", "", "measured", "m", 5);
    put_config(&conn, json!([]), json!([]), json!([]));
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );
    // CNY 覆盖价：input ¥8（约 $1.11 @7.2）；其余分量回落目录 USD 价。
    let mut mutable = conn;
    pricing::set_override_with_conn(
        &mut mutable,
        &PriceOverrideRequest {
            normalized_model_id: "m".to_string(),
            currency: PriceCurrency::Cny,
            input: Some("8".to_string()),
            cache_read: None,
            cache_write: None,
            output: None,
            time_rule: None,
        },
        2_000,
    )
    .unwrap();
    let conn = mutable;

    let costs = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let row = &costs.rows[0];
    let input = row.components.input.as_ref().unwrap();
    // CNY 覆盖价原样落 CNY 面（不标 converted）；USD 面换算（8/7.2 ≈ 1.111111111）标 converted。
    assert_eq!(input.unit_cny_per_million.as_deref(), Some("8"));
    assert!(!input.cny_converted, "覆盖价自身币种的分量不得标 converted");
    assert_eq!(input.unit_usd_per_million.as_deref(), Some("1.111111111"));
    assert!(input.usd_converted, "换算出的 USD 分量必须标 converted");
    assert!(row.usd_converted);
    // output 分量回落目录 USD 价（10），其 CNY 面按 7.2 换算（72）标 converted。
    let output = row.components.output.as_ref().unwrap();
    assert_eq!(output.unit_usd_per_million.as_deref(), Some("10"));
    assert!(!output.usd_converted);
    assert_eq!(output.unit_cny_per_million.as_deref(), Some("72"));
    assert!(output.cny_converted);
    assert_eq!(row.pricing_basis, PricingBasis::UserOverride);
    assert!(row.price_override);
}

// ── Task 2：四维分组费用（逐计价单元估价后再按展示维度聚合）────────────────

/// 明细/日表都写入同一天的记录（Detail 全覆盖路径：provenance = Detail）。
#[allow(clippy::too_many_arguments)]
fn add_detail_row_in_project(
    conn: &Connection,
    day: &str,
    source: &str,
    project: &str,
    provider: &str,
    model: &str,
    fresh: i64,
    output: i64,
) {
    let request_total = fresh;
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?6, 'measured', ?7, 0, 0, ?8, ?9, 1, NULL, 0, 0)",
        params![
            source,
            project,
            format!("{day}T10"),
            day,
            model,
            provider,
            fresh,
            output,
            request_total
        ],
    )
    .unwrap();
}

/// 与 [`add_detail_row_in_project`] 同形的 usage_daily 行（保证 Detail 覆盖判定成立）。
#[allow(clippy::too_many_arguments)]
fn add_daily_row_in_project(
    conn: &Connection,
    day: &str,
    source: &str,
    project: &str,
    provider: &str,
    model: &str,
    fresh: i64,
    output: i64,
) {
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'measured', ?5, ?6, 0, 0, ?7, ?6, 1, NULL, 0)",
        params![day, source, project, provider, model, fresh, output],
    )
    .unwrap();
}

/// Task 2 头号夹具：同显示渠道 + 同模型，两个工具 / 两个项目，
/// 原始身份参考价不同 ⇒ 100 万 Token × $1 与 200 万 Token × $3（= $6），
/// 再加一笔 50 万 Token 未定价用量。
///
/// * codex/openai/m @ p-alpha：1,000,000 input，参考价 `cheap`（$1/M）⇒ $1；
/// * claude/openai/m @ p-beta：2,000,000 input，参考价 `expensive`（$3/M）⇒ $6；
/// * codex/openai/mystery @ p-gamma：500,000 input，目录无价 ⇒ 未定价。
fn seed_identity_split_fixture(conn: &Connection) {
    put_config(
        conn,
        json!([]),
        json!([]),
        json!([
            pricing_rule(
                "p-cheap",
                "codex",
                Some("openai"),
                "m",
                "exact",
                "openai",
                "cheap"
            ),
            pricing_rule(
                "p-expensive",
                "claude",
                Some("openai"),
                "m",
                "exact",
                "openai",
                "expensive"
            )
        ]),
    );
    put_pricing(
        conn,
        &catalog(json!({
            "cheap": {
                "id": "cheap",
                "cost": {"input": 1, "output": 0},
                "modalities": {"input": ["text"], "output": ["text"]}
            },
            "expensive": {
                "id": "expensive",
                "cost": {"input": 3, "output": 0},
                "modalities": {"input": ["text"], "output": ["text"]}
            }
        })),
        1_000,
    );
    // 项目标签字典（记录级键 → 显示名原文）只用于展示。
    conn.execute(
        "INSERT INTO usage_session
         (source_id, session_id, project_key, project_label, first_seen_at, last_seen_at)
         VALUES ('codex', 's1', 'p-alpha', 'Alpha Project', 0, 100)",
        [],
    )
    .unwrap();
    for (source, project, model, fresh) in [
        ("codex", "p-alpha", "m", 1_000_000i64),
        ("claude", "p-beta", "m", 2_000_000),
        ("codex", "p-gamma", "mystery", 500_000),
    ] {
        add_daily_row_in_project(
            conn,
            "2026-10-17",
            source,
            project,
            "openai",
            model,
            fresh,
            0,
        );
        add_detail_row_in_project(
            conn,
            "2026-10-17",
            source,
            project,
            "openai",
            model,
            fresh,
            0,
        );
    }
}

fn group_of<'a>(costs: &'a UsageGroupedCosts, key: &str) -> &'a UsageCostGroup {
    costs
        .groups
        .iter()
        .find(|group| group.key == key)
        .unwrap_or_else(|| {
            panic!(
                "缺少分组 {key}：{:?}",
                costs.groups.iter().map(|g| &g.key).collect::<Vec<_>>()
            )
        })
}

#[test]
fn grouped_costs_price_by_original_identity_then_group_by_dimension() {
    let conn = support::open_ledger_db("cost_grouped_identity");
    seed_identity_split_fixture(&conn);

    // 四维分别查询：关键反例是「模型」维会把两个原始身份合并成一个父组，
    // 组金额必须是 1 + 6 = 7（定点金额相加），而不是 3M Token × 任一单价。
    for group_by in [
        DistributionGroup::Model,
        DistributionGroup::Tool,
        DistributionGroup::BillingProfile,
        DistributionGroup::Project,
    ] {
        let costs = grouped_costs_with_conn(
            &conn,
            &range(UsageRangePreset::Last7d),
            group_by,
            now_ms(),
            None,
        )
        .unwrap();
        assert_eq!(costs.group_by, group_by);
        let tokens: i64 = costs.groups.iter().map(|group| group.token_usage).sum();
        let priced: i64 = costs.groups.iter().map(|group| group.priced_tokens).sum();
        let unpriced: i64 = costs.groups.iter().map(|group| group.unpriced_tokens).sum();
        assert_eq!(tokens, 3_500_000, "{group_by:?} Token 守恒");
        assert_eq!(priced, 3_000_000, "{group_by:?} 已计价 Token 守恒");
        assert_eq!(unpriced, 500_000, "{group_by:?} 缺价 Token 守恒");
    }

    let by_model = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let m = group_of(&by_model, "5:model15:provider:openai1:m");
    assert_eq!(m.label, "m");
    assert_eq!(m.token_usage, 3_000_000);
    assert_eq!(
        m.estimated_usd.as_deref(),
        Some("7"),
        "成员 1 + 6 USD 定点相加"
    );
    assert_eq!(m.status, CostStatus::Priced);
    assert_eq!(m.priced_tokens, 3_000_000);
    assert_eq!(m.unpriced_tokens, 0);
    assert_eq!(m.coverage_rate, Some(1.0));
    assert!(!m.usd_converted, "目录 USD 价不是换算值");
    assert_eq!(m.rows.len(), 2, "两个原始身份参考价必须保持两条明细");
    let mut detail_amounts: Vec<(String, Option<String>)> = m
        .rows
        .iter()
        .map(|row| {
            (
                row.pricing_reference
                    .as_ref()
                    .map(|reference| reference.model_id.clone())
                    .unwrap_or_default(),
                row.estimated_usd.clone(),
            )
        })
        .collect();
    detail_amounts.sort();
    assert_eq!(
        detail_amounts,
        vec![
            ("cheap".to_string(), Some("1".to_string())),
            ("expensive".to_string(), Some("6".to_string()))
        ],
        "每条明细必须保留自己的原价与金额"
    );
    for row in &m.rows {
        assert_eq!(
            row.token_usage,
            if row.estimated_usd.as_deref() == Some("1") {
                1_000_000
            } else {
                2_000_000
            }
        );
        assert_ne!(row.key, m.key, "明细 key 必须与父组 key 隔离");
    }
    assert_ne!(m.rows[0].key, m.rows[1].key);

    // 纯缺价组不是 0：金额 null、状态 unpriced、覆盖率 0。
    let mystery = group_of(&by_model, "5:model15:provider:openai7:mystery");
    assert_eq!(mystery.token_usage, 500_000);
    assert_eq!(mystery.estimated_usd, None, "无价不得填 0");
    assert_eq!(mystery.status, CostStatus::Unpriced);
    assert_eq!(mystery.priced_tokens, 0);
    assert_eq!(mystery.unpriced_tokens, 500_000);
    assert_eq!(mystery.coverage_rate, Some(0.0));

    let by_channel = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    let channel = group_of(&by_channel, "7:channel15:provider:openai");
    assert_eq!(channel.token_usage, 3_500_000);
    assert_eq!(channel.estimated_usd.as_deref(), Some("7"));
    assert_eq!(channel.status, CostStatus::Partial, "共同父组覆盖 3M/3.5M");
    assert_eq!(channel.priced_tokens, 3_000_000);
    assert_eq!(channel.unpriced_tokens, 500_000);
    assert!((channel.coverage_rate.unwrap() - 3_000_000.0 / 3_500_000.0).abs() < 1e-12);
    assert_eq!(channel.channel_key.as_deref(), Some("provider:openai"));
    assert_eq!(channel.channel_kind, Some(ChannelKind::Provider));
    assert_eq!(
        channel.rows.len(),
        3,
        "渠道父组下三条计价明细（两个参考价 + 缺价）"
    );

    let by_tool = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Tool,
        now_ms(),
        None,
    )
    .unwrap();
    let codex = group_of(&by_tool, "4:tool5:codex");
    assert_eq!(
        codex.token_usage, 1_500_000,
        "工具从计价前的身份取，不从 sourceIds 倒推"
    );
    assert_eq!(codex.estimated_usd.as_deref(), Some("1"));
    assert_eq!(codex.status, CostStatus::Partial);
    assert_eq!(codex.unpriced_tokens, 500_000);
    let claude = group_of(&by_tool, "4:tool6:claude");
    assert_eq!(claude.token_usage, 2_000_000);
    assert_eq!(claude.estimated_usd.as_deref(), Some("6"));
    assert_eq!(claude.status, CostStatus::Priced);

    let by_project = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        by_project.groups.len(),
        3,
        "项目维必须按记录级 project_key 拆开"
    );
    let alpha = group_of(&by_project, "7:project7:p-alpha");
    assert_eq!(alpha.label, "Alpha Project", "标签取现有会话字典");
    assert_eq!(alpha.token_usage, 1_000_000);
    assert_eq!(alpha.estimated_usd.as_deref(), Some("1"));
    let beta = group_of(&by_project, "7:project6:p-beta");
    assert_eq!(beta.estimated_usd.as_deref(), Some("6"));
    let gamma = group_of(&by_project, "7:project7:p-gamma");
    assert_eq!(gamma.estimated_usd, None, "纯缺价项目组不是 0");
    assert_eq!(gamma.status, CostStatus::Unpriced);

    // 旧 `usage_costs` 输出不接入新分组：仍然按原计价上下文拆行（3 行），
    // 且项目 GROUP BY 改动不得改变旧金额/Token。
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(legacy.rows.len(), 3);
    assert_eq!(
        legacy.rows.iter().map(|row| row.token_usage).sum::<i64>(),
        3_500_000
    );
    let legacy_m_amounts: Vec<Option<String>> = legacy
        .rows
        .iter()
        .filter(|row| row.identity.model_id == "m")
        .map(|row| row.estimated_usd.clone())
        .collect();
    assert_eq!(
        legacy_m_amounts,
        vec![Some("6".to_string()), Some("1".to_string())],
        "旧费用行按 Token 降序：$6 行在前、$1 行在后"
    );
}

/// 四维全量守恒（**干净夹具**）：无跨记录合并歧义时，每个维度上各组已计价/缺价
/// Token 与同币种定点已计价金额，必须与同一窗口旧 `usage_costs` 的对应合计一致。
///
/// 注意：旧查询在 `safe_components` 之前按 (day/source/provider/model) 合并桶，
/// 新查询按记录级项目先拆再估；若夹具存在「合并后 request==base」这类异常可信桶，
/// 两者会有**真实差异**（170 vs 70），由 `legacy_loader_aggregates_before_safe_components`
/// 显式锁定，本用例不覆盖那种形态、也不得靠改旧查询凑守恒。
#[test]
fn grouped_costs_conserve_four_dimension_totals_against_legacy_rows() {
    let conn = support::open_ledger_db("cost_grouped_conserve");
    seed_identity_split_fixture(&conn);

    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    let legacy_tokens: i64 = legacy.rows.iter().map(|row| row.token_usage).sum();
    let legacy_priced: i64 = legacy.rows.iter().map(|row| row.priced_tokens).sum();
    let legacy_priced_cny: i64 = legacy.rows.iter().map(|row| row.priced_tokens_cny).sum();
    let legacy_unpriced: i64 = legacy.rows.iter().map(|row| row.unpriced_tokens).sum();
    let legacy_amount_cents: i128 = legacy
        .rows
        .iter()
        .filter_map(|row| row.estimated_usd.as_deref())
        .map(parse_scaled_amount)
        .sum();
    let legacy_amount_cny: i128 = legacy
        .rows
        .iter()
        .filter_map(|row| row.estimated_cny.as_deref())
        .map(parse_scaled_amount)
        .sum();

    for group_by in [
        DistributionGroup::Model,
        DistributionGroup::Tool,
        DistributionGroup::BillingProfile,
        DistributionGroup::Project,
    ] {
        let costs = grouped_costs_with_conn(
            &conn,
            &range(UsageRangePreset::Last7d),
            group_by,
            now_ms(),
            None,
        )
        .unwrap();
        let tokens: i64 = costs.groups.iter().map(|group| group.token_usage).sum();
        let priced: i64 = costs.groups.iter().map(|group| group.priced_tokens).sum();
        let priced_cny: i64 = costs
            .groups
            .iter()
            .map(|group| group.priced_tokens_cny)
            .sum();
        let unpriced: i64 = costs.groups.iter().map(|group| group.unpriced_tokens).sum();
        let amount_usd: i128 = costs
            .groups
            .iter()
            .filter_map(|group| group.estimated_usd.as_deref())
            .map(parse_scaled_amount)
            .sum();
        let amount_cny: i128 = costs
            .groups
            .iter()
            .filter_map(|group| group.estimated_cny.as_deref())
            .map(parse_scaled_amount)
            .sum();
        assert_eq!(tokens, legacy_tokens, "{group_by:?}");
        assert_eq!(priced, legacy_priced, "{group_by:?} 已计价 Token 守恒");
        assert_eq!(
            priced_cny, legacy_priced_cny,
            "{group_by:?} CNY 已计价 Token 守恒"
        );
        assert_eq!(unpriced, legacy_unpriced, "{group_by:?} 缺价 Token 守恒");
        assert_eq!(
            amount_usd, legacy_amount_cents,
            "{group_by:?} USD 定点金额守恒"
        );
        assert_eq!(
            amount_cny, legacy_amount_cny,
            "{group_by:?} CNY 定点金额守恒"
        );

        // 父组 = 明细之和（Token/金额/覆盖率分子都由同源定点累加）。
        for group in &costs.groups {
            assert_eq!(
                group.token_usage,
                group.rows.iter().map(|row| row.token_usage).sum::<i64>(),
                "{group_by:?} 父组 Token = 明细之和"
            );
            assert_eq!(
                group.priced_tokens,
                group.rows.iter().map(|row| row.priced_tokens).sum::<i64>()
            );
            let group_amount: i128 = group
                .estimated_usd
                .as_deref()
                .map(parse_scaled_amount)
                .unwrap_or(0);
            let detail_amount: i128 = group
                .rows
                .iter()
                .filter_map(|row| row.estimated_usd.as_deref())
                .map(parse_scaled_amount)
                .sum();
            assert_eq!(
                group_amount, detail_amount,
                "{group_by:?} 父组金额 = 明细定点之和"
            );
        }
    }
}

/// 金额字符串（10^-15 定点十进制）→ i128；`"1"` → 1e15。
///
/// 后端 `usd_string`/`cny_string` 的金额单位是 10^-15（`estimate_components`
/// 的 scaled 定点），测试解析必须同精度，否则非整额夹具会静默截断。
fn parse_scaled_amount(text: &str) -> i128 {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let whole: i128 = whole.parse().unwrap();
    let mut fraction = fraction.to_string();
    assert!(fraction.len() <= 15, "金额精度超 10^-15：{text}");
    while fraction.len() < 15 {
        fraction.push('0');
    }
    whole * 1_000_000_000_000_000 + fraction.parse::<i128>().unwrap()
}

/// 长窗明细全覆盖且无分时规则：按日（`load_detail_daily_rows`）取数也必须保留
/// 记录级 `project_key`；两个项目即使同工具同模型也拆成两组，标签取会话字典。
#[test]
fn grouped_costs_detail_daily_preserves_project_key_without_time_rules() {
    let conn = support::open_ledger_db("cost_grouped_detail_daily");
    for (day, project) in [
        ("2026-10-15", "p-a"),
        ("2026-10-16", "p-a"),
        ("2026-10-17", "p-b"),
    ] {
        add_daily_row_in_project(&conn, day, "codex", project, "openai", "m", 1_000_000, 0);
        add_detail_row_in_project(&conn, day, "codex", project, "openai", "m", 1_000_000, 0);
    }
    conn.execute(
        "INSERT INTO usage_session
         (source_id, session_id, project_key, project_label, first_seen_at, last_seen_at)
         VALUES ('codex', 's1', 'p-b', 'Beta', 0, 100)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {
                "id": "m",
                "cost": {"input": 1, "output": 0},
                "modalities": {"input": ["text"], "output": ["text"]}
            }
        })),
        1_000,
    );

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    // 3 天 × 100 万 input ⇒ 3M Token；两个项目 2M / 1M。
    assert_eq!(
        costs.groups.len(),
        2,
        "{:?}",
        costs.groups.iter().map(|g| &g.label).collect::<Vec<_>>()
    );
    let a = group_of(&costs, "7:project3:p-a");
    assert_eq!(a.token_usage, 2_000_000);
    assert_eq!(a.label, "p-a", "无标签时回退 key");
    assert_eq!(a.estimated_usd.as_deref(), Some("2"));
    let b = group_of(&costs, "7:project3:p-b");
    assert_eq!(b.token_usage, 1_000_000);
    assert_eq!(b.label, "Beta", "标签取现有会话字典");
    assert_eq!(b.estimated_usd.as_deref(), Some("1"));
    assert_eq!(
        a.rows.len(),
        1,
        "按 (day, project, source, provider, model) 聚合后同项目一日一条"
    );
    assert_eq!(b.rows.len(), 1);
}

/// 长窗明细全覆盖 + 有分时规则：`load_detail_hourly_rows` 小时取数路径也必须保留
/// `project_key`；高峰/低谷按原小时桶计价后再按项目聚合，分时分布不丢。
#[test]
fn grouped_costs_hourly_detail_with_time_rule_keeps_project_and_breakdown() {
    let mut conn = support::open_ledger_db("cost_grouped_hourly_time");
    // 日表每个 (day, project, provider, model) 只有一行：覆盖判定只需要天集。
    add_daily_row_in_project(
        &conn,
        "2026-10-16",
        "codex",
        "p-peak",
        "deepseek",
        "deepseek-chat",
        2_000_000,
        0,
    );
    add_daily_row_in_project(
        &conn,
        "2026-10-16",
        "codex",
        "p-offpeak",
        "deepseek",
        "deepseek-chat",
        1_000_000,
        0,
    );
    for (hour, project) in [
        ("2026-10-16T09", "p-peak"),
        ("2026-10-16T14", "p-peak"),
        ("2026-10-16T12", "p-offpeak"),
    ] {
        let day: String = hour.chars().take(10).collect();
        conn.execute(
            "INSERT INTO usage_detail
             (source_id, session_id, project_key, hour_key, day_key, model, provider,
              provider_kind, input_fresh, cache_read, cache_write, output,
              request_total, requests, user_est, first_seen_at, updated_at)
             VALUES ('codex', 's1', ?1, ?2, ?3, 'deepseek-chat', 'deepseek', 'measured',
                     1000000, 0, 0, 0, 1000000, 1, NULL, 0, 0)",
            params![project, hour, day],
        )
        .unwrap();
    }
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "deepseek-chat",
            "5",
            None,
            Some("2"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00"), ("14:00", "18:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(costs.groups.len(), 2, "小时明细路径同样按项目拆组");
    let peak = group_of(&costs, "7:project6:p-peak");
    assert_eq!(peak.token_usage, 2_000_000);
    assert_eq!(peak.estimated_usd.as_deref(), Some("10"), "高峰 2M × $5");
    assert_eq!(
        peak.rows[0].price_rule_kind,
        PriceRuleKind::Time,
        "计价证据保留在明细行"
    );
    assert!(peak.rows[0].price_override, "分时覆盖价同样保留在明细");
    let peak_breakdown = peak.rows[0].time_breakdown.as_ref().unwrap();
    assert_eq!(peak_breakdown.peak_tokens, 2_000_000);
    assert_eq!(peak_breakdown.offpeak_tokens, 0);
    let offpeak = group_of(&costs, "7:project9:p-offpeak");
    assert_eq!(offpeak.estimated_usd.as_deref(), Some("2"), "低谷 1M × $2");
    let off_breakdown = offpeak.rows[0].time_breakdown.as_ref().unwrap();
    assert_eq!(off_breakdown.offpeak_tokens, 1_000_000);
    // 明细隔离键 = 父组 key + 原计价上下文：两个高峰小时同价同上下文 ⇒ 一条明细，
    // 金额/加权单价由分时累加器合并（不是按小时拆散后各自格式化）。
    assert_eq!(peak.rows.len(), 1);
    assert_eq!(
        peak.rows[0]
            .components
            .input
            .as_ref()
            .and_then(|component| component.unit_usd_per_million.as_deref()),
        Some("5"),
        "两个高峰小时同价，加权单价仍为 5"
    );
}

/// 缺一天明细 ⇒ 整窗回退日聚合：项目键仍取 `usage_daily.project_key`，dsh 只估 output。
#[test]
fn grouped_costs_daily_fallback_keeps_project_and_dsh_output_only() {
    let conn = support::open_ledger_db("cost_grouped_daily_fallback");
    for day in ["2026-10-15", "2026-10-16", "2026-10-17"] {
        add_daily_row_in_project(&conn, day, "codex", "p-a", "openai", "m", 100, 10);
        add_daily_row_in_project(&conn, day, "dsh", "p-dsh", "zhipu", "m", 100, 10);
        add_detail_row_in_project(&conn, day, "codex", "p-a", "openai", "m", 100, 10);
        add_detail_row_in_project(&conn, day, "dsh", "p-dsh", "zhipu", "m", 100, 10);
    }
    // 删掉一天的全部明细 ⇒ daily 天集 ⊄ detail 天集 ⇒ 整段回退日聚合。
    conn.execute("DELETE FROM usage_detail WHERE day_key = '2026-10-16'", [])
        .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(costs.groups.len(), 2, "回退路径同样按项目拆组");
    let codex = group_of(&costs, "7:project3:p-a");
    assert_eq!(codex.status, CostStatus::Priced, "codex 日档全价");
    assert_eq!(codex.token_usage, 3 * 110);
    let dsh = group_of(&costs, "7:project5:p-dsh");
    assert_eq!(dsh.status, CostStatus::Partial, "dsh 日回退只估 output");
    assert_eq!(dsh.priced_tokens, 30);
    assert_eq!(dsh.unpriced_tokens, 300);
    assert_eq!(
        dsh.estimated_usd.as_deref(),
        Some("0.0003"),
        "3 天 × 10 output × $10/M"
    );
    assert!(dsh.rows.iter().all(|row| row
        .reasons
        .iter()
        .any(|reason| reason == "untrustedInputBuckets")));
}

/// 未知项目 / 未知模型 / 未标注 provider / 渠道可能混合 / 无快照：
/// 空键不猜归属、缺价不为 0、可能混合保留工具上下文、无快照 Token 仍守恒。
#[test]
fn grouped_costs_unknown_project_model_and_ambiguous_channel() {
    let conn = support::open_ledger_db("cost_grouped_unknown");
    // 未知项目（空 project_key）+ 未知模型（空 model）各行。
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "", "", "m", 100, 0);
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "p-a", "openai", "", 50, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "codex", "", "", "m", 100, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "codex", "p-a", "openai", "", 50, 0);
    // 渠道可能混合：同身份两条冲突规则（不同 profile）⇒ ambiguous。
    put_config(
        &conn,
        json!([profile("A", "Profile A"), profile("B", "Profile B")]),
        json!([
            billing_rule("r1", "codex", None, "m", "A"),
            billing_rule("r2", "codex", None, "m", "B")
        ]),
        json!([]),
    );

    // 无快照：所有行缺价，但 Token 不丢；渠道可能混合仍可见。
    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let tokens: i64 = costs.groups.iter().map(|group| group.token_usage).sum();
    assert_eq!(tokens, 150, "无快照 Token 守恒");
    assert!(costs
        .groups
        .iter()
        .all(|group| group.estimated_usd.is_none()));
    assert!(costs
        .groups
        .iter()
        .all(|group| group.status == CostStatus::Unpriced));

    let by_project = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    let unknown = group_of(&by_project, "7:project0:");
    assert_eq!(unknown.label, "", "空项目键不回填、不猜归属");
    assert_eq!(unknown.token_usage, 100);
    let named = group_of(&by_project, "7:project3:p-a");
    assert_eq!(named.token_usage, 50);
    assert_eq!(named.model_id, None, "项目维不声明模型");

    let by_model = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Tool,
        now_ms(),
        None,
    )
    .unwrap();
    let codex = group_of(&by_model, "4:tool5:codex");
    assert_eq!(codex.token_usage, 150);
    assert_eq!(
        codex.attribution_kind,
        AttributionKind::Ambiguous,
        "同工具内一条 userAssigned + 一条 ambiguous ⇒ 组级 ambiguous"
    );
    assert_eq!(
        codex.billing_profile_id, None,
        "不得在混合组上声称单一 profile"
    );
    assert_eq!(codex.channel_key, None, "工具维不声明渠道");
}

/// CNY 原生价 / USD 换算混合：同一父组内两条明细各自维护币种口径，
/// 父组金额 = 各自定点相加；换算标记按成员合并（任一分量换算 ⇒ true）。
#[test]
fn grouped_costs_currency_mix_native_and_converted_within_one_group() {
    let mut conn = support::open_ledger_db("cost_grouped_currency_mix");
    // 同一显示渠道 + 同模型 + 同项目：glm（zhipuai，有原生人民币价）与 m（openai 目录 USD 价）。
    add_daily_row_in_project(
        &conn,
        "2026-10-17",
        "codex",
        "p-a",
        "zhipuai",
        "glm-5.3",
        1_000_000,
        0,
    );
    add_detail_row_in_project(
        &conn,
        "2026-10-17",
        "codex",
        "p-a",
        "zhipuai",
        "glm-5.3",
        1_000_000,
        0,
    );
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "p-a", "", "m", 1_000_000, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "codex", "p-a", "", "m", 1_000_000, 0);
    // 两个 provider 都用别名映射到同一显示渠道，从而落进同一父组。
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'zhipuai', NULL, NULL, 'Shared', 0, 0),
                ('a2', 'toolModel', NULL, 'codex', 'm', 'Shared', 0, 0)",
        [],
    )
    .unwrap();
    let payload = r#"{
        "openai": {"models": {"m": {"cost": {"input": 2, "output": 10},
            "modalities": {"input": ["text"], "output": ["text"]}}}},
        "zhipuai": {"models": {"glm-5.3": {"cost": {"input": 2, "cache_read": 1,
            "cache_write": 3, "output": 10},
            "modalities": {"input": ["text"], "output": ["text"]}}}}
    }"#;
    put_pricing(&conn, payload, 1_000);
    let snapshot_id =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &conn,
        )
        .unwrap()
        .map(|meta| meta.0)
        .expect("active 快照必须在场");
    // glm 原生人民币价：input ¥8/M（1M Token ⇒ ¥8）。
    put_native(
        &mut conn,
        &snapshot_id,
        "zhipuai",
        "glm-5.3",
        [Some(8_000_000_000), None, None, Some(28_000_000_000)],
    );

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        costs.groups.len(),
        1,
        "别名把两条原始身份并进同一显示渠道父组"
    );
    let group = &costs.groups[0];
    assert_eq!(group.token_usage, 2_000_000);
    assert_eq!(group.rows.len(), 2, "两个原始身份各保留一条计价明细");
    // USD：glm input 2M × $2/M = $2；m input 2M... 实际 m 为 1M × $2 = $2 ⇒ 合计 $4。
    // （glm 1M input + m 1M input，两条各 $2 ⇒ 父组 $4。）
    assert_eq!(group.estimated_usd.as_deref(), Some("4"));
    // CNY：glm 原生 ¥8/M × 1M = ¥0.000008；m 无人民币来源 ⇒ 按 7.2 换算 $2 → ¥14.4。
    // （glm 输出 0；这里只验「原生 + 换算混合」标记在父组为 true，金额逐条保留。）
    assert!(
        group.cny_converted,
        "父组含换算满量（m 行）时必须标 cnyConverted"
    );
    let glm_row = group
        .rows
        .iter()
        .find(|row| row.identity.model_id == "glm-5.3")
        .unwrap();
    assert!(!glm_row.cny_converted, "原生人民币价明细不标换算");
    assert_eq!(
        glm_row.estimated_cny.as_deref(),
        Some("8"),
        "原生人民币 1M × ¥8/M"
    );
    let usd_row = group
        .rows
        .iter()
        .find(|row| row.identity.model_id == "m")
        .unwrap();
    assert!(
        usd_row.cny_converted,
        "仅 USD 目录价的明细 CNY 面必须标换算"
    );
}

/// 渠道可能混合：渠道维保留 ambiguous 单组（含原始 provider 证据上下文），
/// 模型维按工具拆分；未指定渠道按工具拆行。旧渠道语义（绑定 > 别名 > provider）
/// 在新费用查询上与分布一致。
#[test]
fn grouped_costs_channel_semantics_match_distribution() {
    let conn = support::open_ledger_db("cost_grouped_channel_semantics");
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "p-a", "", "m", 10, 0);
    add_daily_row_in_project(&conn, "2026-10-17", "claude", "p-b", "", "m", 20, 0);
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "p-a", "openai", "m", 30, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "codex", "p-a", "", "m", 10, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "claude", "p-b", "", "m", 20, 0);
    add_detail_row_in_project(&conn, "2026-10-17", "codex", "p-a", "openai", "m", 30, 0);
    put_pricing(
        &conn,
        &catalog(json!({"m": priced_model("m", true)})),
        1_000,
    );

    let channels = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    let unassigned = group_of(&channels, "7:channel10:unassigned");
    assert_eq!(
        unassigned.token_usage, 30,
        "空 provider 未指派合并一行（渠道维全局）"
    );
    assert_eq!(unassigned.channel_kind, Some(ChannelKind::Unassigned));
    assert_eq!(unassigned.observed_providers, Vec::<String>::new());
    let provider = group_of(&channels, "7:channel15:provider:openai");
    assert_eq!(provider.token_usage, 30);
    assert_eq!(provider.channel_kind, Some(ChannelKind::Provider));
    assert_eq!(provider.observed_providers, vec!["openai".to_string()]);

    let models = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let unassigned_models: Vec<&UsageCostGroup> = models
        .groups
        .iter()
        .filter(|group| group.channel_kind == Some(ChannelKind::Unassigned))
        .collect();
    assert_eq!(unassigned_models.len(), 2, "未指定渠道按工具拆行");
    let mut tools: Vec<Option<&str>> = unassigned_models
        .iter()
        .map(|group| group.source_ids.first().map(|source| source.db_id()))
        .collect();
    tools.sort();
    assert_eq!(tools, vec![Some("claude"), Some("codex")]);
    let provider_models: Vec<&UsageCostGroup> = models
        .groups
        .iter()
        .filter(|group| group.channel_kind == Some(ChannelKind::Provider))
        .collect();
    assert_eq!(provider_models.len(), 1);
    assert_eq!(provider_models[0].model_id.as_deref(), Some("m"));
}

/// 绑定（bp）优先于别名：渠道维拆成 `bp:` 与 `provider:` 两组，组金额各自不串。
#[test]
fn grouped_costs_explicit_binding_splits_from_alias() {
    let conn = support::open_ledger_db("cost_grouped_binding");
    add_daily_row_in_project(
        &conn,
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
    );
    add_daily_row_in_project(
        &conn,
        "2026-10-17",
        "claude",
        "p-b",
        "azure-openai",
        "m",
        2_000_000,
        0,
    );
    add_detail_row_in_project(
        &conn,
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
    );
    add_detail_row_in_project(
        &conn,
        "2026-10-17",
        "claude",
        "p-b",
        "azure-openai",
        "m",
        2_000_000,
        0,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'openai', NULL, NULL, 'OpenAI', 0, 0),
                ('a2', 'provider', 'azure-openai', NULL, NULL, 'OpenAI', 0, 0)",
        [],
    )
    .unwrap();
    put_config(
        &conn,
        json!([profile("A", "Profile A")]),
        json!([billing_rule("r1", "claude", Some("azure-openai"), "m", "A")]),
        json!([]),
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {
                "id": "m",
                "cost": {"input": 1, "output": 0},
                "modalities": {"input": ["text"], "output": ["text"]}
            }
        })),
        1_000,
    );

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        costs.groups.len(),
        2,
        "绑定优先于别名：不得合并成 OpenAI 一组"
    );
    let bound = group_of(&costs, "7:channel4:bp:A");
    assert_eq!(bound.token_usage, 2_000_000);
    assert_eq!(bound.estimated_usd.as_deref(), Some("2"));
    assert_eq!(bound.attribution_kind, AttributionKind::UserAssigned);
    let alias = group_of(&costs, "7:channel15:provider:OpenAI");
    assert_eq!(alias.token_usage, 1_000_000);
    assert_eq!(alias.estimated_usd.as_deref(), Some("1"));
    assert_eq!(alias.attribution_kind, AttributionKind::Unknown);
}

/// 旧 CSV 与旧 `usage_costs` 契约不变（新分组查询不改变旧输出形状与金额），
/// 且新分组查询在采集关闭时返回空组。
#[test]
fn grouped_costs_disabled_returns_empty_and_legacy_csv_is_untouched() {
    let conn = support::open_ledger_db("cost_grouped_disabled_csv");
    seed_identity_split_fixture(&conn);

    // CSV 契约：25 列、无总计行、金额列仍来自旧查询。
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records.len(), 4, "header + 3 条旧费用行");
    assert!(records.iter().all(|record| record.len() == 25));
    assert!(!records
        .iter()
        .any(|record| record.iter().any(|cell| cell.eq_ignore_ascii_case("total"))));

    // 关闭采集：新分组不造数据（空组），旧查询同样空。
    let settings = multi_agents_manager_lib::services::usage::model::UsageSettings {
        enabled: false,
        ..Default::default()
    };
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('usage.settings', ?1)",
        params![serde_json::to_string(&settings).unwrap()],
    )
    .unwrap();
    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert!(grouped.groups.is_empty());
    assert_eq!(grouped.group_by, DistributionGroup::Project);
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert!(legacy.rows.is_empty());
}

/// wire 形状：camelCase、无全卡总额字段、组/明细字段显式 null。
#[test]
fn grouped_costs_wire_shape_is_camel_case_without_grand_total() {
    let conn = support::open_ledger_db("cost_grouped_wire");
    seed_identity_split_fixture(&conn);
    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let value = serde_json::to_value(&costs).unwrap();
    assert_eq!(
        obj_keys(&value),
        vec![
            "fxFallback",
            "fxFetchedAt",
            "fxRate",
            "fxSource",
            "groupBy",
            "groups",
            "pricing"
        ],
        "UsageGroupedCosts 无全卡总额字段"
    );
    let group = value["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["modelId"] == json!("m"))
        .expect("模型 m 组必须在场");
    for key in [
        "attributionKind",
        "billingProfileId",
        "cacheHitRate",
        "channelKey",
        "channelKind",
        "cnyConverted",
        "coverageRate",
        "coverageRateCny",
        "displayModelName",
        "displayProvider",
        "estimatedCny",
        "estimatedUsd",
        "hasEmptyProvider",
        "key",
        "label",
        "modelId",
        "observedProvider",
        "observedProviders",
        "pricedTokens",
        "pricedTokensCny",
        "rows",
        "sourceIds",
        "status",
        "statusCny",
        "tokenUsage",
        "unpricedTokens",
        "unpricedTokensCny",
        "usdConverted",
    ] {
        assert!(group.get(key).is_some(), "缺少 wire 字段 {key}");
    }
    assert_eq!(group["rows"].as_array().unwrap().len(), 2);
    assert_eq!(group["estimatedUsd"], json!("7"));
    assert_eq!(group["billingProfileId"], Value::Null);
    assert_eq!(group["modelId"], json!("m"));
    // 明细行仍复用 CostRow wire（含 identity/components/pricingBasis 等证据字段）。
    let row = &group["rows"][0];
    for key in ["identity", "components", "pricingBasis", "reasons", "key"] {
        assert!(row.get(key).is_some(), "明细缺少 CostRow 字段 {key}");
    }
    assert!(value["groups"].as_array().unwrap().iter().all(|group| {
        let lower_keys: Vec<String> = obj_keys(group)
            .into_iter()
            .map(|key| key.to_lowercase())
            .collect();
        !lower_keys
            .iter()
            .any(|key| key.contains("total") && key != "tokentotal")
    }));
}

/// 近 5 小时（Hour 粒度）：只读 `usage_detail` 的完整小时桶（排除进行中的 12 点），
/// 日表同窗行不参与；项目按记录级键拆组。
#[test]
fn grouped_costs_last5h_reads_only_complete_detail_hours() {
    let conn = support::open_ledger_db("cost_grouped_last5h");
    // now = 2026-10-17 12:00 ⇒ Last5h 完整小时 07..11。
    for hour in ["2026-10-17T07", "2026-10-17T09", "2026-10-17T11"] {
        conn.execute(
            "INSERT INTO usage_detail
             (source_id, session_id, project_key, hour_key, day_key, model, provider,
              provider_kind, input_fresh, cache_read, cache_write, output,
              request_total, requests, user_est, first_seen_at, updated_at)
             VALUES ('codex', 's1', 'p-a', ?1, '2026-10-17', 'm', 'openai', 'measured',
                     100, 0, 0, 0, 100, 1, NULL, 0, 0)",
            params![hour],
        )
        .unwrap();
    }
    // 进行中的当前小时（12 点）不得计入。
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('codex', 's1', 'p-a', '2026-10-17T12', '2026-10-17', 'm', 'openai', 'measured',
                 999, 0, 0, 0, 999, 1, NULL, 0, 0)",
        [],
    )
    .unwrap();
    // 日表同窗行（小时档不得读它）。
    add_daily_row_in_project(&conn, "2026-10-17", "codex", "p-a", "openai", "m", 7_777, 0);
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {
                "id": "m",
                "cost": {"input": 1, "output": 0},
                "modalities": {"input": ["text"], "output": ["text"]}
            }
        })),
        1_000,
    );

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    let project = group_of(&costs, "7:project3:p-a");
    assert_eq!(project.token_usage, 300, "只计 07/09/11 三个完整小时");
    assert_eq!(
        project.estimated_usd.as_deref(),
        Some("0.0003"),
        "300 × $1/M"
    );
    assert_eq!(
        project.rows.len(),
        1,
        "同小时上下文聚合为一条明细（行键含父组）"
    );
    // 小时明细路径下 request_total=100 且四桶互斥成立 ⇒ 全价。
    assert_eq!(project.status, CostStatus::Priced);
}

/// 分时规则 + 日聚合回退：整段按低谷价估算并标注 `timePriceDailyFallback`，
/// 项目维分组保留；`dailyFallbackTokens` 与原因在明细行上可见。
#[test]
fn grouped_costs_time_rule_daily_fallback_marks_reason_per_project() {
    let mut conn = support::open_ledger_db("cost_grouped_time_fallback");
    add_daily_row_in_project(&conn, "2026-10-16", "codex", "p-a", "", "m", 15, 0);
    add_daily_row_in_project(&conn, "2026-10-16", "codex", "p-b", "", "m", 15, 0);
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "m",
            "5",
            None,
            Some("1"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let costs = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(costs.groups.len(), 2);
    for (key, expected) in [
        ("7:project3:p-a", "0.000015"),
        ("7:project3:p-b", "0.000015"),
    ] {
        let group = group_of(&costs, key);
        assert_eq!(group.token_usage, 15);
        assert_eq!(
            group.estimated_usd.as_deref(),
            Some(expected),
            "15 × 低谷 $1/M"
        );
        assert_eq!(group.rows.len(), 1);
        let row = &group.rows[0];
        assert_eq!(row.price_rule_kind, PriceRuleKind::Time);
        let breakdown = row.time_breakdown.as_ref().expect("分时回退仍有分布");
        assert_eq!(breakdown.daily_fallback_tokens, 15);
        assert!(row
            .reasons
            .iter()
            .any(|reason| reason == "timePriceDailyFallback"));
    }
}

// ── Task 2 review 修复：旧聚合粒度、父组币种收敛、明细费率隔离 ────────────────

/// 插入指定四桶的明细行 + 同形日表行（Detail 覆盖成立）；项目键参与明细主键。
#[allow(clippy::too_many_arguments)]
fn add_detail_and_daily_buckets(
    conn: &Connection,
    day: &str,
    hour: &str,
    source: &str,
    project: &str,
    provider: &str,
    model: &str,
    fresh: i64,
    read: i64,
    write: i64,
    output: i64,
    request_total: i64,
) {
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?6, 'measured', ?7, ?8, ?9, ?10, ?11, 1, NULL, 0, 0)",
        params![
            source,
            project,
            hour,
            day,
            model,
            provider,
            fresh,
            read,
            write,
            output,
            request_total
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests,
          user_est, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'measured', ?5, ?6, ?7, ?8, ?9, ?10, 1, NULL, 0)",
        params![
            day,
            source,
            project,
            provider,
            model,
            fresh,
            read,
            write,
            output,
            request_total
        ],
    )
    .unwrap();
}

fn flat_one_dollar_model(model: &str) -> Value {
    json!({
        "id": model,
        "cost": {"input": 1, "cache_read": 1, "cache_write": 1, "output": 1},
        "modalities": {"input": ["text"], "output": ["text"]}
    })
}

/// review 1（RED 钉子）：旧 legacy 路径必须先按旧 SQL 的日/小时粒度聚合，再做
/// `safe_components` 的写重叠推导——同源同桶两笔（A fresh80/read20/write10/out30/
/// request100，B fresh100/0/0/out20/request100）合并后 request==base(200) ⇒ 只保留
/// read+output ⇒ 70/250、$0.00007。若先用记录级项目键拆开再计价，会变成 170/250、
/// $0.00017（新口径的已知差异，不得回改旧查询凑数）。
#[test]
fn legacy_loader_aggregates_before_safe_components() {
    let mut conn = support::open_ledger_db("cost_legacy_aggregate_first");
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-17",
        "2026-10-17T10",
        "codex",
        "p-a",
        "openai",
        "m",
        80,
        20,
        10,
        30,
        100,
    );
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-17",
        "2026-10-17T10",
        "codex",
        "p-b",
        "openai",
        "m",
        100,
        0,
        0,
        20,
        100,
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": flat_one_dollar_model("m")})),
        1_000,
    );

    // 无分时规则（日聚合明细路径）。
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(legacy.rows.len(), 1, "旧路径同源同桶必须合并成一行");
    let row = &legacy.rows[0];
    assert_eq!(
        row.token_usage, 250,
        "旧口径 Token = 聚合桶 request200 + output50"
    );
    assert_eq!(
        row.priced_tokens, 70,
        "旧口径合并后 request==base ⇒ 仅 read20+output50=70 可计价"
    );
    assert_eq!(row.unpriced_tokens, 180);
    assert_eq!(row.estimated_usd.as_deref(), Some("0.00007"));

    // 有分时覆盖（小时聚合明细路径）：旧金额/Token 不得变化。
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "m",
            "1",
            Some("1"),
            Some("1"),
            Some("1"),
            TimePriceTimezone::Local,
            &[("00:00", "23:00")],
        ),
        now_ms(),
    )
    .unwrap();
    let timed = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(timed.rows.len(), 1, "旧小时路径同样先聚合");
    assert_eq!(timed.rows[0].token_usage, 250);
    assert_eq!(timed.rows[0].priced_tokens, 70);
    assert_eq!(timed.rows[0].estimated_usd.as_deref(), Some("0.00007"));

    // 新四维查询：同一原始计价单位（仅按项目键标拆）四维全量必须一致 170/250、$0.00017。
    for group_by in [
        DistributionGroup::Model,
        DistributionGroup::Tool,
        DistributionGroup::BillingProfile,
        DistributionGroup::Project,
    ] {
        let grouped = grouped_costs_with_conn(
            &conn,
            &range(UsageRangePreset::Last7d),
            group_by,
            now_ms(),
            None,
        )
        .unwrap();
        let tokens: i64 = grouped.groups.iter().map(|group| group.token_usage).sum();
        let priced: i64 = grouped.groups.iter().map(|group| group.priced_tokens).sum();
        let amount: i128 = grouped
            .groups
            .iter()
            .filter_map(|group| group.estimated_usd.as_deref())
            .map(parse_scaled_amount)
            .sum();
        assert_eq!(tokens, 250, "{group_by:?} 新口径 Token 守恒");
        assert_eq!(priced, 170, "{group_by:?} 新口径按记录级项目先拆再估");
        assert_eq!(
            amount,
            170 * 1_000_000_000,
            "{group_by:?} 新口径 $0.00017（10^-15 定点 = 170×1e9）"
        );
    }
}

/// 动态别名反例（review 1）：p-a 的 Zulu 别名映射到 Alpha、p-z 原生 Alpha，
/// 合进同一 `provider:Alpha` 渠道组时种类必须是 `provider`（组内存在真实同名
/// 原生 provider），不能因项目排序先遇到别名行而翻成 `alias`；旧 JSON/CSV 同步对拍。
#[test]
fn group_channel_kind_stays_provider_when_alias_merges_with_native() {
    let conn = support::open_ledger_db("cost_group_alias_native_kind");
    // 项目键字典序 p-a < p-z：项目投影会先产出别名行。
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-17",
        "2026-10-17T10",
        "codex",
        "p-a",
        "Zulu",
        "m",
        10,
        0,
        0,
        0,
        10,
    );
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-17",
        "2026-10-17T10",
        "codex",
        "p-z",
        "Alpha",
        "m",
        10,
        0,
        0,
        0,
        10,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'Zulu', NULL, NULL, 'Alpha', 0, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": flat_one_dollar_model("m")})),
        1_000,
    );

    // 新四维（按渠道）：合成一组，种类 provider。
    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(grouped.groups.len(), 1, "同显示渠道合组");
    let group = &grouped.groups[0];
    assert_eq!(group.channel_key.as_deref(), Some("provider:Alpha"));
    assert_eq!(
        group.channel_kind,
        Some(ChannelKind::Provider),
        "组内存在原生 Alpha ⇒ 不得翻成 alias"
    );
    assert_eq!(
        group.observed_providers,
        vec!["Alpha".to_string(), "Zulu".to_string()]
    );
    assert_eq!(group.rows.len(), 2, "两个原始 provider 明细各自保留");

    // 旧 JSON / CSV 对拍同一合组证据。
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(legacy.rows.len(), 1);
    let value = serde_json::to_value(&legacy).unwrap();
    assert_eq!(value["rows"][0]["channelKind"], json!("provider"));
    assert_eq!(value["rows"][0]["channelKey"], json!("provider:Alpha"));
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1][17], "provider:Alpha");
    assert_eq!(
        records[1][18], "provider",
        "CSV channel_kind 不得翻转成 alias"
    );
    assert_eq!(records[1][19], "Alpha");
}

/// review 2（RED 钉子）：父组 USD/CNY 各自收敛。两个模型同工具/项目各 1 个
/// cacheWrite token；USD 都有价，CNY 只有一个有原生 cacheWrite 价。
/// 父组必须返回各自覆盖率（1.0 / 0.5），不得因组件 token 数不同让整组失败。
#[test]
fn grouped_costs_parent_currency_coverage_diverges_without_failure() {
    let mut conn = support::open_ledger_db("cost_group_parent_currency");
    for model in ["m1", "m2"] {
        add_detail_and_daily_buckets(
            &conn,
            "2026-10-17",
            "2026-10-17T10",
            "codex",
            "p-a",
            "openai",
            model,
            0,
            0,
            1,
            0,
            1,
        );
    }
    put_pricing(
        &conn,
        &catalog(json!({
            "m1": flat_one_dollar_model("m1"),
            "m2": flat_one_dollar_model("m2")
        })),
        1_000,
    );
    let snapshot_id =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &conn,
        )
        .unwrap()
        .map(|meta| meta.0)
        .expect("active 快照必须在场");
    // m1 有原生 cacheWrite ¥8；m2 的 CNY 缺 cacheWrite（None）。
    use multi_agents_manager_lib::database::dao::usage_billing::{
        replace_native_prices_conn, NativePriceRecord,
    };
    replace_native_prices_conn(
        &mut conn,
        &snapshot_id,
        &[
            NativePriceRecord {
                provider_id: "openai".to_string(),
                model_id: "m1".to_string(),
                normalized_model_id: "m1".to_string(),
                rates: [
                    Some(1_000_000_000),
                    Some(1_000_000_000),
                    Some(8_000_000_000),
                    Some(1_000_000_000),
                ],
                source_url: "https://example.test/m1.toml".to_string(),
                fetched_at: 1_000,
            },
            NativePriceRecord {
                provider_id: "openai".to_string(),
                model_id: "m2".to_string(),
                normalized_model_id: "m2".to_string(),
                rates: [
                    Some(1_000_000_000),
                    Some(1_000_000_000),
                    None,
                    Some(1_000_000_000),
                ],
                source_url: "https://example.test/m2.toml".to_string(),
                fetched_at: 1_000,
            },
        ],
    )
    .unwrap();

    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(grouped.groups.len(), 1, "同项目聚成父组");
    let group = &grouped.groups[0];
    assert_eq!(group.token_usage, 2);
    // USD：两个 cacheWrite token 都有价。
    assert_eq!(group.priced_tokens, 2);
    assert_eq!(group.unpriced_tokens, 0);
    assert_eq!(group.status, CostStatus::Priced);
    assert_eq!(group.coverage_rate, Some(1.0));
    assert_eq!(group.estimated_usd.as_deref(), Some("0.000002"));
    assert!(!group.usd_converted);
    // CNY：只有一个 cacheWrite token 有原生价。
    assert_eq!(group.priced_tokens_cny, 1);
    assert_eq!(group.unpriced_tokens_cny, 1);
    assert_eq!(group.status_cny, CostStatus::Partial);
    assert_eq!(group.coverage_rate_cny, Some(0.5));
    assert_eq!(group.estimated_cny.as_deref(), Some("0.000008"));
    assert!(!group.cny_converted, "CNY 金额来自原生价，不标换算");
    assert_eq!(group.rows.len(), 2, "明细各自收敛，互不拖挂");
}

/// review 3（RED 钉子）：明细按实际生效费率/币种来源/分时上下文隔离。
/// 同项目同模型峰谷各 100 万输入；目录 USD2、原生 CNY8；峰输入覆盖 USD5、
/// 谷只覆盖输出。明细必须分别保留 CNY36（USD5 换算）与 CNY8（原生），父组 ¥44。
#[test]
fn grouped_costs_details_keep_time_slot_rates_and_currency_source() {
    let mut conn = support::open_ledger_db("cost_group_time_currency_details");
    // 日表覆盖判定只看天集；明细两行：峰 09、谷 20，各 1M input。
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-16",
        "2026-10-16T09",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
        1_000_000,
    );
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('codex', 's1', 'p-a', '2026-10-16T20', '2026-10-16', 'm', 'openai', 'measured',
                 1000000, 0, 0, 0, 1000000, 1, NULL, 0, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {
                "id": "m",
                "cost": {"input": 2, "output": 1},
                "modalities": {"input": ["text"], "output": ["text"]}
            }
        })),
        1_000,
    );
    let snapshot_id =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &conn,
        )
        .unwrap()
        .map(|meta| meta.0)
        .expect("active 快照必须在场");
    put_native(
        &mut conn,
        &snapshot_id,
        "openai",
        "m",
        [Some(8_000_000_000), None, None, Some(8_000_000_000)],
    );
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "m",
            "5",
            None,
            None,
            Some("1"),
            TimePriceTimezone::Local,
            &[("09:00", "12:00")],
        ),
        now_ms(),
    )
    .unwrap();

    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(grouped.groups.len(), 1);
    let group = &grouped.groups[0];
    assert_eq!(group.token_usage, 2_000_000);
    assert_eq!(group.estimated_usd.as_deref(), Some("7"), "峰 $5 + 谷 $2");
    assert_eq!(group.estimated_cny.as_deref(), Some("44"), "峰 ¥36 + 谷 ¥8");
    assert!(group.cny_converted, "父组含换算分量");
    assert_eq!(group.rows.len(), 2, "峰谷必须各自保留一条明细");
    let mut peak = None;
    let mut offpeak = None;
    for row in &group.rows {
        let breakdown = row.time_breakdown.as_ref().expect("分时明细必须有分布");
        if breakdown.peak_tokens == 1_000_000 {
            peak = Some(row);
        } else if breakdown.offpeak_tokens == 1_000_000 {
            offpeak = Some(row);
        }
    }
    let peak = peak.expect("峰时明细缺失");
    assert_eq!(peak.estimated_usd.as_deref(), Some("5"));
    assert_eq!(peak.estimated_cny.as_deref(), Some("36"));
    assert!(
        peak.cny_converted,
        "峰输入 USD5 换算成 CNY 必须标 converted"
    );
    let peak_input = peak.components.input.as_ref().expect("峰 input 可价");
    assert_eq!(peak_input.unit_cny_per_million.as_deref(), Some("36"));
    assert!(peak_input.cny_converted);
    let offpeak = offpeak.expect("谷时明细缺失");
    assert_eq!(offpeak.estimated_usd.as_deref(), Some("2"));
    assert_eq!(offpeak.estimated_cny.as_deref(), Some("8"));
    let offpeak_input = offpeak.components.input.as_ref().expect("谷 input 可价");
    assert_eq!(
        offpeak_input.unit_cny_per_million.as_deref(),
        Some("8"),
        "谷回退目录原生人民币价"
    );
    assert!(!offpeak_input.cny_converted, "原生人民币分量不得标换算");
}

/// review 4：金额字符串按 10^-15 精确解析（非整额夹具）。1 token × 1e-9 USD/M
/// = 1e-15 USD；四维金额都必须精确等于该定点值。
#[test]
fn grouped_costs_amounts_are_exact_at_10e_15_scale() {
    let conn = support::open_ledger_db("cost_group_exact_fixed_point");
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-17",
        "2026-10-17T10",
        "codex",
        "p-a",
        "openai",
        "m",
        1,
        0,
        0,
        0,
        1,
    );
    // 费率必须是 JSON 数字字面量（字符串会被目录视为脏数据）；这里直接写原始
    // 十进制文本，避开 f64 序列化噪声。
    put_pricing(
        &conn,
        r#"{"openai":{"id":"openai","name":"OpenAI","models":{"m":{"id":"m","cost":{"input":0.000000001},"modalities":{"input":["text"],"output":["text"]}}}}}"#,
        1_000,
    );
    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Project,
        now_ms(),
        None,
    )
    .unwrap();
    let amount = grouped.groups[0].estimated_usd.clone().unwrap();
    assert_eq!(amount, "0.000000000000001", "1e-15 USD 必须逐位保留");
    assert_eq!(parse_scaled_amount(&amount), 1);
}

/// review fix 1：旧共享累加器**不得**让 Provider 优先改写首行种类。
/// 10/15 先到的是 Alpha→Zulu 别名行，10/16 才是原生 Zulu；两者同工具/模型合入
/// `provider:Zulu`。旧 JSON/CSV 的首行证据种类必须保留 `alias`；
/// 新四维父组仍按「组内存在真实同名 provider」定调 `provider`（仅新父组优先）。
/// 已有「原生先到」用例（p-z 原生与 p-a 别名）继续锁 provider。
#[test]
fn legacy_first_row_alias_kind_is_not_rewritten_by_later_native_provider() {
    let conn = support::open_ledger_db("cost_legacy_alias_first_kind");
    // 10/15：原始 provider Alpha，别名 Alpha→Zulu（Alias，key provider:Zulu）。
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-15",
        "2026-10-15T10",
        "codex",
        "p-a",
        "Alpha",
        "m",
        10,
        0,
        0,
        0,
        10,
    );
    // 10/16：原生 provider Zulu（Provider，同 key provider:Zulu）。
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-16",
        "2026-10-16T10",
        "codex",
        "p-b",
        "Zulu",
        "m",
        10,
        0,
        0,
        0,
        10,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'Alpha', NULL, NULL, 'Zulu', 0, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({"m": flat_one_dollar_model("m")})),
        1_000,
    );

    // 旧 JSON：别名行先到 ⇒ channelKind 必须保持 alias（不得被后到原生改写成 provider）。
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(legacy.rows.len(), 1, "同显示渠道合行");
    let value = serde_json::to_value(&legacy).unwrap();
    assert_eq!(value["rows"][0]["channelKey"], json!("provider:Zulu"));
    assert_eq!(
        value["rows"][0]["channelKind"],
        json!("alias"),
        "旧首行证据种类必须保留 alias"
    );
    let csv = cost_csv_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms()).unwrap();
    let records = csv_records(&csv);
    assert_eq!(records[1][17], "provider:Zulu");
    assert_eq!(
        records[1][18], "alias",
        "旧 CSV channel_kind 不得翻成 provider"
    );
    assert_eq!(records[1][19], "Zulu");

    // 新四维父组：组内存在真实同名 provider ⇒ provider（仅新父组允许优先）。
    let grouped = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(grouped.groups.len(), 1);
    assert_eq!(
        grouped.groups[0].channel_key.as_deref(),
        Some("provider:Zulu")
    );
    assert_eq!(grouped.groups[0].channel_kind, Some(ChannelKind::Provider));
}

/// review fix 2：明细隔离键必须包含已解析渠道身份（channel key + 绑定 profile）。
/// 同项目、同 codex/openai/m 两天各 100 万输入（$1/M）；10/16 本地午夜绑定 A→B。
/// 工具/项目父组 $2，但子行必须按 A、B 各 $1 独立保留，不能合成一条 $2 明细。
#[test]
fn grouped_detail_key_separates_binding_profiles_with_identical_prices() {
    let conn = support::open_ledger_db("cost_group_detail_binding_split");
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-15",
        "2026-10-15T10",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
        1_000_000,
    );
    add_detail_and_daily_buckets(
        &conn,
        "2026-10-16",
        "2026-10-16T10",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
        1_000_000,
    );
    put_config(
        &conn,
        json!([profile("A", "Profile A"), profile("B", "Profile B")]),
        json!([
            {
                "id": "r-a",
                "identity": {"sourceId": "codex", "observedProvider": "openai", "modelId": "m"},
                "match": "exact",
                "billingProfileId": "A",
                "effectiveFrom": 0,
                "effectiveTo": local_ms(2026, 10, 16, 0, 0),
                "mixed": false
            },
            {
                "id": "r-b",
                "identity": {"sourceId": "codex", "observedProvider": "openai", "modelId": "m"},
                "match": "exact",
                "billingProfileId": "B",
                "effectiveFrom": local_ms(2026, 10, 16, 0, 0),
                "effectiveTo": null,
                "mixed": false
            }
        ]),
        json!([]),
    );
    put_pricing(
        &conn,
        &catalog(json!({"m": flat_one_dollar_model("m")})),
        1_000,
    );

    // 工具维：父组 $2（两天合计），子行按绑定 A/B 各 $1。
    for group_by in [DistributionGroup::Tool, DistributionGroup::Project] {
        let grouped = grouped_costs_with_conn(
            &conn,
            &range(UsageRangePreset::Last7d),
            group_by,
            now_ms(),
            None,
        )
        .unwrap();
        assert_eq!(grouped.groups.len(), 1, "{group_by:?} 父组按工具/项目合并");
        let group = &grouped.groups[0];
        assert_eq!(group.token_usage, 2_000_000);
        assert_eq!(group.estimated_usd.as_deref(), Some("2"));
        assert_eq!(group.rows.len(), 2, "{group_by:?} 绑定 A/B 明细不得合并");
        let mut details: Vec<(Option<String>, String, i64)> = group
            .rows
            .iter()
            .map(|row| {
                (
                    row.billing_profile_id.clone(),
                    row.estimated_usd.clone().unwrap_or_default(),
                    row.token_usage,
                )
            })
            .collect();
        details.sort();
        assert_eq!(
            details,
            vec![
                (Some("A".to_string()), "1".to_string(), 1_000_000),
                (Some("B".to_string()), "1".to_string(), 1_000_000),
            ],
            "{group_by:?} 子行必须按绑定 A/B 各 $1 独立"
        );
        for row in &group.rows {
            assert_eq!(
                row.channel_key,
                if row.billing_profile_id.as_deref() == Some("A") {
                    "bp:A"
                } else {
                    "bp:B"
                },
                "明细渠道键保留各自绑定"
            );
        }
    }

    // 旧查询同样按绑定分行（旧 row_key 已含 channel key），金额各 $1。
    let legacy = costs_with_conn(&conn, &range(UsageRangePreset::Last7d), now_ms(), None).unwrap();
    assert_eq!(legacy.rows.len(), 2);
    assert!(legacy
        .rows
        .iter()
        .all(|row| row.estimated_usd.as_deref() == Some("1")));
}

// ── Task 3：费用时序投影（本地只读，按展示桶复用四维计价单元）─────────────────

/// 费用时序专用明细行：四桶齐全（`request_total = fresh+read+write`），
/// 且带记录级项目键，供 Detail 投影逐条计价。
#[allow(clippy::too_many_arguments)]
fn add_trend_detail(
    conn: &Connection,
    hour: &str,
    day: &str,
    source: &str,
    project: &str,
    provider: &str,
    model: &str,
    fresh: i64,
    read: i64,
    write: i64,
    output: i64,
) {
    let request_total = fresh + read + write;
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?6, 'measured', ?7, ?8, ?9, ?10, ?11, 1, NULL, 0, 0)",
        params![
            source,
            project,
            hour,
            day,
            model,
            provider,
            fresh,
            read,
            write,
            output,
            request_total
        ],
    )
    .unwrap();
}

fn trend_of<'a>(
    trend: &'a UsageCostTrend,
    bucket: &str,
    series: Option<&str>,
) -> &'a CostTrendValue {
    match series {
        None => {
            &trend
                .buckets
                .iter()
                .find(|b| b.key == bucket)
                .unwrap_or_else(|| panic!("缺少桶 {bucket}"))
                .total
        }
        Some(key) => {
            let group = trend
                .series
                .iter()
                .find(|s| s.key == key)
                .unwrap_or_else(|| {
                    panic!(
                        "缺少组 {key}：{:?}",
                        trend.series.iter().map(|s| &s.key).collect::<Vec<_>>()
                    )
                });
            let idx = trend.buckets.iter().position(|b| b.key == bucket).unwrap();
            &group.values[idx]
        }
    }
}

/// 近 5 个完整小时 + 今天到当前小时：桶键、空位、金额都按小时投影；
/// 当前小时（12 点）只在 Today 出现，Last5h 不含它。定点金额与四维分组同投影。
#[test]
fn cost_trend_hours_and_today_buckets() {
    let conn = support::open_ledger_db("cost_trend_hours");
    // now = 2026-10-17 12:00 ⇒ Last5h 完整小时 07..11；今天 00..12。
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T09",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T11",
        "2026-10-17",
        "claude",
        "p-b",
        "openai",
        "m",
        2_000_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T12",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        999_999,
        0,
        0,
        0,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );

    let last5 = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(last5.view, CostTrendView::Total);
    assert_eq!(last5.granularity, UsageGranularity::Hour);
    assert_eq!(last5.pricing_granularity, UsageGranularity::Hour);
    assert_eq!(last5.state, CostTrendState::HasSamples);
    assert_eq!(
        last5
            .buckets
            .iter()
            .map(|b| b.key.as_str())
            .collect::<Vec<_>>(),
        vec![
            "2026-10-17T07",
            "2026-10-17T08",
            "2026-10-17T09",
            "2026-10-17T10",
            "2026-10-17T11"
        ]
    );
    assert_eq!(last5.series.len(), 0, "total 视图无系列");
    assert_eq!(
        trend_of(&last5, "2026-10-17T07", None)
            .usd
            .amount
            .as_deref(),
        Some("1")
    );
    assert_eq!(trend_of(&last5, "2026-10-17T08", None).token_usage, 0);
    assert!(!trend_of(&last5, "2026-10-17T08", None).has_samples);
    assert_eq!(
        trend_of(&last5, "2026-10-17T08", None).usd.amount,
        None,
        "空位不得造已估零"
    );
    assert_eq!(
        last5.total.usd.amount.as_deref(),
        Some("4"),
        "1+1+2 百万 × $1/M"
    );
    assert_eq!(
        parse_scaled_amount(last5.total.usd.amount.as_deref().unwrap()),
        4_000_000_000_000_000
    );

    let today = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Today),
        CostTrendView::Model,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(today.buckets.len(), 13, "00..12 共 13 桶含当前小时");
    assert_eq!(today.buckets.last().unwrap().key, "2026-10-17T12");
    assert_eq!(
        trend_of(&today, "2026-10-17T12", None)
            .usd
            .amount
            .as_deref(),
        Some("0.999999")
    );
    assert_eq!(
        today.total.usd.amount.as_deref(),
        Some("4.999999"),
        "含当前小时"
    );
}

/// 跨午夜 / 重复本地小时键只算一次：重复键不假拆两小时、不重复计价。
#[test]
fn cost_trend_duplicate_hour_keys_count_once() {
    let conn = support::open_ledger_db("cost_trend_dup_hour");
    // 同桶两行 + 一条重复 hour_key 行（模拟 DST 回拨账本合并前形态）。
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        500_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-b",
        "openai",
        "m",
        500_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T09",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );

    // 临时让 resolved 桶键含重复：用自定义 Window 无法制造，改直接插入一行同 hour_key
    // 让账本层先合并；断言桶键唯一且金额不翻倍。
    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    let keys: Vec<&str> = trend.buckets.iter().map(|b| b.key.as_str()).collect();
    let mut unique = keys.clone();
    unique.dedup();
    assert_eq!(keys, unique, "桶键必须唯一");
    assert_eq!(
        trend_of(&trend, "2026-10-17T07", None)
            .usd
            .amount
            .as_deref(),
        Some("1"),
        "同桶两行合计 1M 只算一次"
    );
    assert_eq!(trend.total.usd.amount.as_deref(), Some("2"));
}

/// 日档 Detail 有/无分时规则与 Daily 整窗回退：按日投影且不拿日价反推小时。
#[test]
fn cost_trend_day_detail_daily_fallback_and_dsh() {
    let conn = support::open_ledger_db("cost_trend_day_provenance");
    for day in ["2026-10-16", "2026-10-17"] {
        add_daily_row_in_project(&conn, day, "codex", "p-a", "openai", "m", 1_000_000, 0);
        add_detail_row_in_project(&conn, day, "codex", "p-a", "openai", "m", 1_000_000, 0);
    }
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );
    let r7 = range(UsageRangePreset::Last7d);

    let detail = cost_trend_with_conn(&conn, &r7, CostTrendView::Model, now_ms(), None).unwrap();
    assert_eq!(detail.granularity, UsageGranularity::Day);
    assert_eq!(detail.buckets.len(), 7);
    assert_eq!(detail.buckets.last().unwrap().key, "2026-10-17");
    assert_eq!(
        trend_of(&detail, "2026-10-16", None).usd.amount.as_deref(),
        Some("1")
    );
    assert_eq!(
        trend_of(&detail, "2026-10-17", None).usd.amount.as_deref(),
        Some("1")
    );
    assert_eq!(detail.total.usd.amount.as_deref(), Some("2"));

    // 任一有数日缺明细 ⇒ 整窗 Daily 回退（不按日混用）。
    conn.execute("DELETE FROM usage_detail WHERE day_key = '2026-10-16'", [])
        .unwrap();
    let fallback = cost_trend_with_conn(&conn, &r7, CostTrendView::Model, now_ms(), None).unwrap();
    assert_eq!(
        fallback.total.usd.amount.as_deref(),
        Some("2"),
        "日表全量仍可估"
    );
}

/// 分时规则：明细覆盖完整 ⇒ 计价粒度小时但展示按日；dsh 日档 output-only。
#[test]
fn cost_trend_time_rule_daily_display_and_dsh_output_only() {
    let mut conn = support::open_ledger_db("cost_trend_time_rule");
    // 2026-10-16 是工作日，分时窗口才生效（周末窗口不判高峰）。
    for hour in ["09", "11", "14", "17"] {
        add_detail_buckets(
            &conn,
            &format!("2026-10-16T{hour}"),
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    for hour in ["08", "12", "18", "23"] {
        add_detail_buckets(
            &conn,
            &format!("2026-10-16T{hour}"),
            "codex",
            "deepseek",
            "deepseek-chat",
            1_000_000,
            0,
            0,
            0,
        );
    }
    pricing::set_override_with_conn(
        &mut conn,
        &timed_override_request(
            "deepseek-chat",
            "5",
            None,
            Some("2"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00"), ("14:00", "18:00")],
        ),
        now_ms(),
    )
    .unwrap();
    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(trend.granularity, UsageGranularity::Day, "展示按日");
    assert_eq!(
        trend.pricing_granularity,
        UsageGranularity::Hour,
        "分时按小时计价"
    );
    assert_eq!(
        trend.total.usd.amount.as_deref(),
        Some("28"),
        "4M×5 + 4M×2 = 28 / 1e6"
    );

    // dsh 日档缺明细 ⇒ 整窗 Daily 回退，只有 output 可计价。
    let conn2 = support::open_ledger_db("cost_trend_dsh_day");
    conn2.execute(
        "INSERT INTO usage_daily
         (day_key, source_id, project_key, provider, provider_kind, model,
          input_fresh, cache_read, cache_write, output, request_total, requests, user_est, updated_at)
         VALUES ('2026-10-17','dsh','','','measured','m', 10, 5, 2, 30, 17, 1, NULL, 0)",
        [],
    ).unwrap();
    put_pricing(
        &conn2,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 2, "cache_read": 1, "cache_write": 3, "output": 10},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );
    let dsh = cost_trend_with_conn(
        &conn2,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        dsh.total.usd.amount.as_deref(),
        Some("0.0003"),
        "30 output × $10/M = $0.0003"
    );
    assert_eq!(dsh.total.usd.priced_tokens, 30);
    assert_eq!(
        dsh.total.usd.status,
        CostStatus::Partial,
        "input/cache 不可证 ⇒ partial"
    );
}

/// 无有效小时（全为 dsh 日键补录）/ 空表 / 关闭 / 无目录但有效覆盖价：
/// 不虚构金额；关闭态不带桶；无目录价仍有可证 Token 与覆盖分子。
#[test]
fn cost_trend_empty_closed_and_no_catalog() {
    let conn = support::open_ledger_db("cost_trend_empty");
    let empty = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(empty.state, CostTrendState::Empty);
    assert_eq!(empty.buckets.len(), 5, "空窗仍带桶骨架");
    assert!(empty
        .buckets
        .iter()
        .all(|b| !b.total.has_samples && b.total.usd.amount.is_none()));
    assert_eq!(empty.total.token_usage, 0);

    // 全 dsh 日键补录不属于任何小时桶（窗口取数已过滤），不虚构小时金额。
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('dsh','s1','','2026-10-17','2026-10-17','m','','measured',10,0,0,30,10,1,NULL,0,0)",
        [],
    ).unwrap();
    let dsh_hour = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        dsh_hour.total.token_usage, 0,
        "无有效小时键的行不落任何展示桶"
    );
    assert_eq!(dsh_hour.total.usd.amount, None, "无有效样本不造零估价");

    // 关闭总开关 ⇒ 空态不带桶。
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('usage.settings', ?1)",
        params![serde_json::to_string(
            &multi_agents_manager_lib::services::usage::model::UsageSettings {
                enabled: false,
                ..Default::default()
            }
        )
        .unwrap()],
    )
    .unwrap();
    let closed = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(closed.state, CostTrendState::Closed);
    assert!(closed.buckets.is_empty());

    // 无目录快照但有有效小时明细：仍有样本与 Token，金额 null、状态 unpriced。
    let conn2 = support::open_ledger_db("cost_trend_no_catalog");
    add_trend_detail(
        &conn2,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000,
        0,
        0,
        0,
    );
    let no_catalog = cost_trend_with_conn(
        &conn2,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Model,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(no_catalog.state, CostTrendState::HasSamples);
    assert_eq!(no_catalog.total.usd.amount, None);
    assert_eq!(no_catalog.total.usd.status, CostStatus::Unpriced);
    assert_eq!(no_catalog.total.token_usage, 1_000);
}

/// 固定同一快照：图全桶/各组与表全集按币种定点金额和可比覆盖逐项对账；
/// 币种独立（USD 全价 / CNY 缺分量、原生与换算并存）、异工具异价、缺价与免费分开。
#[test]
fn cost_trend_reconciles_grouped_costs_across_currencies() {
    let mut conn = support::open_ledger_db("cost_trend_reconcile");
    seed_identity_split_fixture(&conn); // codex/m $1 + claude/m $6 + mystery 缺价
    let by_model = grouped_costs_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Model,
        now_ms(),
        None,
    )
    .unwrap();

    // 每组的定点金额 = 表对应组；全集 = 各组之和（不用展示串累加）。
    let mut sum_usd = 0i128;
    let mut sum_cny = 0i128;
    for series in &trend.series {
        let table = group_of(&by_model, &series.key);
        assert_eq!(
            series.total.usd.amount, table.estimated_usd,
            "组 {} USD",
            series.key
        );
        assert_eq!(
            series.total.cny.amount, table.estimated_cny,
            "组 {} CNY",
            series.key
        );
        assert_eq!(series.total.usd.priced_tokens, table.priced_tokens);
        assert_eq!(series.total.usd.coverage_rate, table.coverage_rate);
        assert_eq!(series.total.cny.priced_tokens, table.priced_tokens_cny);
        if let Some(amount) = series.total.usd.amount.as_deref() {
            sum_usd += parse_scaled_amount(amount);
        }
        if let Some(amount) = series.total.cny.amount.as_deref() {
            sum_cny += parse_scaled_amount(amount);
        }
        // 图组累加 = 组全集。
        let mut bucket_usd = 0i128;
        for value in &series.values {
            if let Some(amount) = value.usd.amount.as_deref() {
                bucket_usd += parse_scaled_amount(amount);
            }
        }
        assert_eq!(
            Some(bucket_usd),
            series
                .total
                .usd
                .amount
                .as_deref()
                .map(parse_scaled_amount)
                .or(Some(0)),
            "图桶累加 = 组全集（全缺价组累加为 0 且组金额为 null）"
        );
        assert_eq!(
            series
                .values
                .iter()
                .map(|v| v.usd.priced_tokens)
                .sum::<i64>(),
            series.total.usd.priced_tokens,
            "图桶已计价 Token = 组全集"
        );
    }
    assert_eq!(
        trend.total.usd.amount.as_deref().map(parse_scaled_amount),
        Some(sum_usd),
        "全集 = 各组之和"
    );
    assert_eq!(
        trend.total.cny.amount.as_deref().map(parse_scaled_amount),
        Some(sum_cny)
    );
    assert_eq!(trend.total.usd.amount.as_deref(), Some("7"));
    assert_eq!(trend.total.usd.priced_tokens, 3_000_000);
    assert_eq!(trend.total.usd.unpriced_tokens, 500_000);
    assert!(
        trend
            .series
            .iter()
            .any(|s| s.total.usd.status == CostStatus::Unpriced && s.total.usd.amount.is_none()),
        "缺价 ≠ 免费"
    );

    // CNY 独立：为 claude/m 注入原生人民币价，USD 仍是 $6，CNY 变 ¥12，converted 不串。
    let snapshot =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &conn,
        )
        .unwrap()
        .unwrap()
        .0;
    put_native(
        &mut conn,
        &snapshot,
        "openai",
        "expensive",
        [Some(12_000_000_000), None, None, None],
    );
    let cny_trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert!(cny_trend.total.cny.amount.is_some());
    assert!(
        !cny_trend.total.usd.converted,
        "USD 不因 CNY 原生价改换算标记"
    );
    assert!(cny_trend.total.cny.converted, "CNY 原生价不标换算");

    // 免费（`0` 价）与缺价（`null`）分开。
    let mut conn2 = support::open_ledger_db("cost_trend_free");
    add_daily(
        &conn2,
        "2026-10-17",
        "codex",
        "openai",
        "measured",
        "free",
        500,
    );
    conn2.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('codex','s1','','2026-10-17T10','2026-10-17','free','openai','measured',500,0,0,0,500,1,NULL,0,0)",
        [],
    ).unwrap();
    // 显式手动零价（目录全零会被自动匹配跳过，不能冒充已定价证据）。
    pricing::set_override_with_conn(
        &mut conn2,
        &PriceOverrideRequest {
            normalized_model_id: "free".to_string(),
            currency: PriceCurrency::Usd,
            input: Some("0".to_string()),
            cache_read: None,
            cache_write: None,
            output: Some("0".to_string()),
            time_rule: None,
        },
        now_ms(),
    )
    .unwrap();
    let free = cost_trend_with_conn(
        &conn2,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        free.total.usd.amount.as_deref(),
        Some("0"),
        "真实零价必须是 \"0\""
    );
    assert_eq!(free.total.usd.status, CostStatus::Priced);
}

/// 10^-15 精度与净更正不得造负估价；分时跨日相加不丢定点。
#[test]
fn cost_trend_fixed_point_and_corrections() {
    let conn = support::open_ledger_db("cost_trend_fixed_point");
    // input=0.000000001/M，1 token ⇒ 1e-15 USD。
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1,
        0,
        0,
        0,
    );
    put_pricing(
        &conn,
        r#"{"openai":{"id":"openai","name":"OpenAI","models":{"m":{"id":"m","cost":{"input":0.000000001},"modalities":{"input":["text"],"output":["text"]}}}}}"#,
        1_000,
    );
    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(trend.total.usd.amount.as_deref(), Some("0.000000000000001"));
    assert_eq!(
        parse_scaled_amount(trend.total.usd.amount.as_deref().unwrap()),
        1
    );

    // 负 output 更正行：estimate_components 拒绝负分量，整行降级为不可估，不造负金额。
    let conn2 = support::open_ledger_db("cost_trend_negative_correction");
    conn2.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('codex','s1','','2026-10-17T07','2026-10-17','m','openai','measured',100,0,0,-50,100,1,NULL,0,0)",
        [],
    ).unwrap();
    put_pricing(
        &conn2,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 10},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );
    let corrected = cost_trend_with_conn(
        &conn2,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_ne!(
        corrected.total.usd.amount,
        Some("-0.0001".to_string()),
        "不得出现负估价"
    );
    assert!(
        corrected.total.usd.amount.is_none(),
        "负分量整行降级为不可估"
    );
}

/// 图、表同一快照时 wire 全覆盖：camelCase、无 grand total、组身份结构化且不含路径。
#[test]
fn cost_trend_wire_shape_and_projection_contract() {
    let conn = support::open_ledger_db("cost_trend_wire");
    seed_identity_split_fixture(&conn);
    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    let json = serde_json::to_value(&trend).unwrap();
    let obj = json.as_object().unwrap();
    for key in [
        "view",
        "granularity",
        "pricingGranularity",
        "state",
        "buckets",
        "series",
        "total",
        "pricing",
        "fxRate",
    ] {
        assert!(obj.contains_key(key), "camelCase 字段缺失 {key}");
    }
    assert!(
        !obj.contains_key("grandTotal") && !obj.contains_key("totalUsd"),
        "不输出全卡总额字段"
    );
    assert_eq!(obj["view"], "billingProfile");
    assert!(json.to_string().contains("pricedTokens"));
    assert_eq!(trend.buckets.len(), 7);
    assert!(trend
        .series
        .iter()
        .all(|s| s.values.len() == trend.buckets.len()));
    assert!(!json.to_string().contains("p-alpha"), "不输出项目路径/标签");
}

// ── Task 3 scoped fix：日档降级标记与覆盖可比性 ────────────────────────────────

/// Major 1（RED）：日键补录行（hour_key == day_key）在分时规则下被按低谷价计价，
/// 必须显式标 `dailyFallback`（低谷是日档假设，不是已知小时）；同额保留四维投影。
/// 真实小时（峰/谷）不得误标。
#[test]
fn cost_trend_day_key_backfill_marks_daily_fallback_but_real_hours_do_not() {
    let time_rule = || {
        timed_override_request(
            "deepseek-chat",
            "5",
            None,
            Some("2"),
            None,
            TimePriceTimezone::Local,
            &[("09:00", "12:00"), ("14:00", "18:00")],
        )
    };

    // A) 日键补录：1M × 低谷 $2/M = $2，但低谷是日档假设 ⇒ dailyFallback=true。
    let mut day_key = support::open_ledger_db("cost_trend_fix_day_key_backfill");
    add_detail_buckets(
        &day_key,
        "2026-10-16",
        "dsh",
        "",
        "deepseek-chat",
        1_000_000,
        0,
        0,
        0,
    );
    pricing::set_override_with_conn(&mut day_key, &time_rule(), now_ms()).unwrap();
    let backfill = cost_trend_with_conn(
        &day_key,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(
        backfill
            .buckets
            .iter()
            .find(|b| b.key == "2026-10-16")
            .unwrap()
            .total
            .usd
            .amount
            .as_deref(),
        Some("2")
    );
    assert!(
        backfill.daily_fallback,
        "日键补录按低谷价必须显式标 dailyFallback（不是已知小时）"
    );
    assert_eq!(backfill.pricing_granularity, UsageGranularity::Hour);

    // B) 真实高峰小时 09：1M × $5/M = $5，不标降级。
    let mut peak = support::open_ledger_db("cost_trend_fix_real_peak");
    add_detail_buckets(
        &peak,
        "2026-10-16T09",
        "codex",
        "deepseek",
        "deepseek-chat",
        1_000_000,
        0,
        0,
        0,
    );
    pricing::set_override_with_conn(&mut peak, &time_rule(), now_ms()).unwrap();
    let peak_trend = cost_trend_with_conn(
        &peak,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(peak_trend.total.usd.amount.as_deref(), Some("5"));
    assert!(!peak_trend.daily_fallback, "真实高峰小时不得标日档降级");

    // C) 真实低谷小时 08：同样是 $2/M，但有真实小时证据 ⇒ 不标降级。
    let mut offpeak = support::open_ledger_db("cost_trend_fix_real_offpeak");
    add_detail_buckets(
        &offpeak,
        "2026-10-16T08",
        "codex",
        "deepseek",
        "deepseek-chat",
        1_000_000,
        0,
        0,
        0,
    );
    pricing::set_override_with_conn(&mut offpeak, &time_rule(), now_ms()).unwrap();
    let offpeak_trend = cost_trend_with_conn(
        &offpeak,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(offpeak_trend.total.usd.amount.as_deref(), Some("2"));
    assert!(!offpeak_trend.daily_fallback, "真实低谷小时不得标日档降级");

    // D) 小时展示档：日键补录不属于任何小时柱（不伪造小时）。
    let hour_view = cost_trend_with_conn(
        &day_key,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert!(hour_view.buckets.iter().all(|b| !b.total.has_samples));
}

/// Major 2（RED）：净更正使已计价 Token 大于可比总量（100 priced + 输出 -50 ⇒ 净 50）
/// 时，coverage 必须 null，已估价金额不丢，且状态不能是「unpriced + 有金额」的矛盾。
#[test]
fn cost_trend_coverage_incomparable_keeps_amount_and_uses_partial_status() {
    let conn = support::open_ledger_db("cost_trend_fix_coverage_incomparable");
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        100,
        0,
        0,
        0,
    );
    // 净更正行：output=-50 且 request_total=0 ⇒ token_usage=-50，不产生已计价分量。
    conn.execute(
        "INSERT INTO usage_detail
         (source_id, session_id, project_key, hour_key, day_key, model, provider,
          provider_kind, input_fresh, cache_read, cache_write, output,
          request_total, requests, user_est, first_seen_at, updated_at)
         VALUES ('codex','s-correction','p-a','2026-10-17T07','2026-10-17','m','openai','measured',0,0,0,-50,0,1,NULL,0,0)",
        [],
    ).unwrap();
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 1},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );

    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(trend.total.token_usage, 50, "净更正后总量 100-50=50");
    assert_eq!(trend.total.usd.priced_tokens, 100);
    assert_eq!(
        trend.total.usd.amount.as_deref(),
        Some("0.0001"),
        "已估金额不丢"
    );
    assert_eq!(
        trend.total.usd.coverage_rate, None,
        "100/50=200% 不可比 ⇒ coverage=null"
    );
    assert_eq!(
        trend.total.usd.status,
        CostStatus::Partial,
        "有价但覆盖不可证 ⇒ Partial，不是 Unpriced"
    );
    assert_ne!(trend.total.usd.amount, None);
}

/// 覆盖空 / 零 / 单币独立：空窗 None+Unpriced；真实免费 "0"+Priced+1.0；
/// USD 全价而 CNY 无分量时两币各自 status/coverage/amount 不互相借用。
#[test]
fn cost_trend_coverage_empty_zero_and_single_currency_independent() {
    // 空窗
    let empty = support::open_ledger_db("cost_trend_fix_cov_empty");
    let empty_trend = cost_trend_with_conn(
        &empty,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(empty_trend.total.usd.coverage_rate, None);
    assert_eq!(empty_trend.total.usd.status, CostStatus::Unpriced);
    assert_eq!(empty_trend.total.usd.amount, None);

    // 真实零价（显式手动 0 覆盖）
    let mut zero = support::open_ledger_db("cost_trend_fix_cov_zero");
    add_trend_detail(
        &zero,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "free",
        500,
        0,
        0,
        0,
    );
    pricing::set_override_with_conn(
        &mut zero,
        &PriceOverrideRequest {
            normalized_model_id: "free".to_string(),
            currency: PriceCurrency::Usd,
            input: Some("0".to_string()),
            cache_read: None,
            cache_write: None,
            output: Some("0".to_string()),
            time_rule: None,
        },
        now_ms(),
    )
    .unwrap();
    let zero_trend = cost_trend_with_conn(
        &zero,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(zero_trend.total.usd.amount.as_deref(), Some("0"));
    assert_eq!(zero_trend.total.usd.coverage_rate, Some(1.0));
    assert_eq!(zero_trend.total.usd.status, CostStatus::Priced);

    // 单币独立：USD 目录全价；原生 CNY 价表全空 ⇒ CNY 无可估分量。
    let mut one = support::open_ledger_db("cost_trend_fix_cov_single_currency");
    add_trend_detail(
        &one,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000,
        0,
        0,
        0,
    );
    put_pricing(
        &one,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );
    let snapshot =
        multi_agents_manager_lib::database::dao::usage_billing::load_active_snapshot_meta_conn(
            &one,
        )
        .unwrap()
        .unwrap()
        .0;
    // 原生人民币条目只给出 output 价；本行只有 input ⇒ CNY 无可估分量，
    // 不靠「全 None 条目」（DAO 会跳过）也不改现有换算规则。
    put_native(
        &mut one,
        &snapshot,
        "openai",
        "m",
        [None, None, None, Some(10_000_000_000)],
    );
    let one_trend = cost_trend_with_conn(
        &one,
        &range(UsageRangePreset::Last5h),
        CostTrendView::Total,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(one_trend.total.usd.amount.as_deref(), Some("0.001"));
    assert_eq!(one_trend.total.usd.status, CostStatus::Priced);
    assert_eq!(one_trend.total.cny.amount, None);
    assert_eq!(one_trend.total.cny.priced_tokens, 0);
    assert_eq!(one_trend.total.cny.coverage_rate, Some(0.0));
    assert_eq!(one_trend.total.cny.status, CostStatus::Unpriced);
    assert!(!one_trend.total.cny.converted, "原生空价表不得标换算");
}

/// 真实重复小时键 + 跨午夜固定键边界：同桶只算一次、日界不串桶；
/// 与四维同窗（ChannelKind 原生合并）不丢明细证据。
#[test]
fn cost_trend_duplicate_hour_and_cross_midnight_boundary() {
    let conn = support::open_ledger_db("cost_trend_fix_dup_cross_midnight");
    // 重复小时键（两行同 hour_key 不同项目）⇒ 同桶一次累加 $2。
    add_trend_detail(
        &conn,
        "2026-10-16T23",
        "2026-10-16",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-16T23",
        "2026-10-16",
        "codex",
        "p-b",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    // 跨午夜下一小时 ⇒ 落 10-17 日桶 $1。
    add_trend_detail(
        &conn,
        "2026-10-17T00",
        "2026-10-17",
        "codex",
        "p-a",
        "openai",
        "m",
        1_000_000,
        0,
        0,
        0,
    );
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );

    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        CostTrendView::Model,
        now_ms(),
        None,
    )
    .unwrap();
    let keys: Vec<&str> = trend.buckets.iter().map(|b| b.key.as_str()).collect();
    let mut unique = keys.clone();
    unique.dedup();
    assert_eq!(keys, unique, "桶键唯一，重复小时键不拆两柱");
    assert_eq!(
        trend_of(&trend, "2026-10-16", None).usd.amount.as_deref(),
        Some("2")
    );
    assert_eq!(
        trend_of(&trend, "2026-10-17", None).usd.amount.as_deref(),
        Some("1")
    );
    assert_eq!(trend.total.usd.amount.as_deref(), Some("3"));
}

/// 小修：图表组 channelKind 沿用四维父组「别名先到 + 原生 Provider 后到 → Provider」
/// 的合并规则，不随首行证据漂移；旧 usage_costs/CSV 首行种类仍保持 alias（另有用例锁）。
#[test]
fn cost_trend_series_channel_kind_merges_native_provider_like_four_dim() {
    let conn = support::open_ledger_db("cost_trend_fix_channel_kind_merge");
    // 别名行（p-a / Zulu→Alpha）先到，原生同名 Provider 行（p-z / Alpha）后到。
    add_trend_detail(
        &conn,
        "2026-10-17T07",
        "2026-10-17",
        "codex",
        "p-a",
        "Zulu",
        "m",
        1_000,
        0,
        0,
        0,
    );
    add_trend_detail(
        &conn,
        "2026-10-17T08",
        "2026-10-17",
        "codex",
        "p-z",
        "Alpha",
        "m",
        1_000,
        0,
        0,
        0,
    );
    conn.execute(
        "INSERT INTO usage_provider_alias
         (id, kind, provider_raw, source_id, model_id, display_name, created_at, updated_at)
         VALUES ('a1', 'provider', 'Zulu', NULL, NULL, 'Alpha', 0, 0)",
        [],
    )
    .unwrap();
    put_pricing(
        &conn,
        &catalog(json!({
            "m": {"id": "m", "cost": {"input": 1, "output": 0},
                  "modalities": {"input": ["text"], "output": ["text"]}}
        })),
        1_000,
    );

    let trend = cost_trend_with_conn(
        &conn,
        &range(UsageRangePreset::Last5h),
        CostTrendView::BillingProfile,
        now_ms(),
        None,
    )
    .unwrap();
    assert_eq!(trend.series.len(), 1, "两行显示渠道合并为一组");
    assert_eq!(
        trend.series[0].channel_kind,
        Some(ChannelKind::Provider),
        "原生同名 Provider 定调"
    );
}

#[test]
fn explicit_model_names_group_after_pricing_and_preserve_original_identities() {
    use multi_agents_manager_lib::services::usage::{
        model::{UsageFilters, UsageGroupBy},
        query,
        v2::query as v2,
    };
    let conn = support::open_ledger_db("named_models");
    let window = range(UsageRangePreset::Last7d);
    let models = ["model-low", "model-high"];
    for model in models {
        add_daily(&conn, "2026-10-17", "codex", "openai", "measured", model, 5);
    }
    conn.execute(
        "UPDATE usage_daily SET cache_read=80, request_total=90 WHERE model='model-high'",
        [],
    )
    .unwrap();
    // 原始 ID 的强度后缀会被目录自动匹配归一。用精确规则分别绑定两档价格。
    put_config(
        &conn,
        json!([]),
        json!([]),
        json!([
            pricing_rule(
                "low",
                "codex",
                Some("openai"),
                models[0],
                "exact",
                "openai",
                "cheap"
            ),
            pricing_rule(
                "high",
                "codex",
                Some("openai"),
                models[1],
                "exact",
                "openai",
                "expensive"
            )
        ]),
    );
    let mut high = priced_model("expensive", true);
    high["cost"]["output"] = json!(20);
    put_pricing(
        &conn,
        &catalog(json!({"cheap":priced_model("cheap",true),"expensive": high})),
        1000,
    );
    let set = |model: &str, name: Option<&str>| {
        model_config::set_display_name_with_conn(
            &conn,
            &ModelDisplayNameRequest {
                provider_raw: Some("openai".into()),
                source_id: None,
                model_id: model.into(),
                display_name: name.map(str::to_owned),
            },
            now_ms(),
        )
        .unwrap();
    };
    let dist = || {
        v2::distribution_with_conn(&conn, &window, DistributionGroup::Model, now_ms())
            .unwrap()
            .rows
    };
    assert_eq!(dist().len(), 2);
    set(models[0], Some(models[1]));
    assert_eq!(dist().len(), 2, "显式改名不吞掉同名原始 ID");
    for model in models {
        set(model, Some("Family"));
    }
    let rows = dist();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, None);
    assert_eq!(rows[0].model_ids, ["model-high", "model-low"]);
    assert_eq!(rows[0].display_model_name.as_deref(), Some("Family"));
    assert!((rows[0].metrics.cache_hit_rate - 0.8).abs() < 1e-8);
    let trend =
        v2::grouped_trend_with_conn(&conn, &window, DistributionGroup::Model, now_ms()).unwrap();
    assert_eq!(trend.series.len(), 1);
    assert_eq!(trend.series[0].key, rows[0].key);
    assert_eq!(trend.series[0].total_tokens, 110);
    assert_eq!(trend.series[0].model_ids, rows[0].model_ids);
    let costs =
        grouped_costs_with_conn(&conn, &window, DistributionGroup::Model, now_ms(), None).unwrap();
    assert_eq!(costs.groups.len(), 1);
    let group = &costs.groups[0];
    assert_eq!(group.key, rows[0].key);
    assert_eq!(group.rows.len(), 2);
    assert_eq!(group.model_ids, rows[0].model_ids);
    assert_eq!(group.estimated_usd.as_deref(), Some("0.00027"));
    let cost_trend =
        cost_trend_with_conn(&conn, &window, CostTrendView::Model, now_ms(), None).unwrap();
    assert_eq!(cost_trend.series.len(), 1);
    assert_eq!(cost_trend.series[0].model_ids, rows[0].model_ids);
    let records = query::records_with_conn(
        &conn,
        &window,
        UsageGroupBy::Tool,
        &UsageFilters::default(),
        now_ms(),
    )
    .unwrap();
    assert_eq!(records.cards[0].rows.len(), 1);
    assert_eq!(records.cards[0].rows[0].model_identities.len(), 2);
    assert_eq!(records.cards[0].rows[0].label, "openai / Family");
    let csv = csv_records(
        &query::csv_with_conn(
            &conn,
            &window,
            UsageGroupBy::Model,
            &UsageFilters::default(),
            now_ms(),
        )
        .unwrap(),
    );
    assert_eq!(csv.len(), 2);
    assert_eq!(csv[1][1], "openai / Family");
    for model in models {
        assert!(csv[1][0].contains(model));
    }
    let csv = csv_records(&cost_csv_with_conn(&conn, &window, now_ms()).unwrap());
    assert_eq!(csv.len(), 3);
    for row in &csv[1..] {
        assert!(models.contains(&row[4].as_str()));
        assert_eq!(row[24], "Family");
    }
    set(models[0], None);
    assert_eq!(dist().len(), 2);
}

#[test]
fn named_models_keep_unassigned_tools_and_distinct_channels_separate() {
    use multi_agents_manager_lib::services::usage::{
        model::UsageSourceId, v2::query::distribution_with_conn,
    };
    let conn = support::open_ledger_db("named_model_isolation");
    for (source, provider) in [
        (UsageSourceId::Codex, ""),
        (UsageSourceId::Claude, ""),
        (UsageSourceId::Codex, "a"),
        (UsageSourceId::Codex, "b"),
    ] {
        add_daily(
            &conn,
            "2026-10-17",
            source.db_id(),
            provider,
            "measured",
            "m",
            1,
        );
        model_config::set_display_name_with_conn(
            &conn,
            &ModelDisplayNameRequest {
                provider_raw: (!provider.is_empty()).then(|| provider.into()),
                source_id: provider.is_empty().then_some(source),
                model_id: "m".into(),
                display_name: Some("Family".into()),
            },
            now_ms(),
        )
        .unwrap();
    }
    let rows = distribution_with_conn(
        &conn,
        &range(UsageRangePreset::Last7d),
        DistributionGroup::Model,
        now_ms(),
    )
    .unwrap()
    .rows;
    assert_eq!(rows.len(), 4);
    assert!(rows
        .iter()
        .all(|row| row.display_model_name.as_deref() == Some("Family")));
}

#[test]
fn provider_alias_does_not_propagate_model_name_to_unconfigured_cost_rows() {
    let conn = support::open_ledger_db("cost_partial_name_alias");
    let window = range(UsageRangePreset::Last7d);
    for p in ["P", "Q"] {
        add_daily(&conn, "2026-10-17", "codex", p, "measured", "m", 5);
    }
    put_pricing(&conn, &catalog(json!({"m":priced_model("m",true)})), 1000);
    model_config::set_display_name_with_conn(
        &conn,
        &ModelDisplayNameRequest {
            provider_raw: Some("P".into()),
            source_id: None,
            model_id: "m".into(),
            display_name: Some("Family".into()),
        },
        now_ms(),
    )
    .unwrap();
    conn.execute("INSERT INTO usage_provider_alias (id,kind,provider_raw,source_id,model_id,display_name,created_at,updated_at) VALUES ('alias','provider','Q',NULL,NULL,'P',0,0)",[]).unwrap();
    let costs = costs_with_conn(&conn, &window, now_ms(), None).unwrap();
    assert_eq!(costs.rows.len(), 2);
    assert_ne!(costs.rows[0].key, costs.rows[1].key);
    assert_eq!(costs.rows[0].channel_key, costs.rows[1].channel_key);
    let csv = csv_records(&cost_csv_with_conn(&conn, &window, now_ms()).unwrap());
    assert_eq!(csv.len(), 3);
    for (provider, name) in [("P", Some("Family")), ("Q", None)] {
        let row = costs
            .rows
            .iter()
            .find(|r| r.identity.observed_provider.as_deref() == Some(provider))
            .unwrap();
        assert_eq!(row.display_model_name.as_deref(), name);
        assert_eq!(row.token_usage, 15);
        let line = csv.iter().find(|r| r[3] == provider).unwrap();
        assert_eq!(line[4], "m");
        assert_eq!(line[24], name.unwrap_or_default());
    }
}
