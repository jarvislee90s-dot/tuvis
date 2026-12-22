//! 模型级等价费用查询与 CSV（Task 10 / Task 5）。
//!
//! 只读账本 + 当前配置 + 当前价格快照；不扫描、不联网、不写库。
//! * 费用行按**显示渠道 + 原始模型**拆分（不同渠道同模型分行、同渠道跨工具合并）；
//! * 定价顺序：手动覆盖 > 用户 `PricingRule` > 归一化自动匹配（含安全前缀回退）；
//! * 行键为长度前缀 tuple，明确渠道 / 未知上下文的模型不会被错误合并；
//! * 没有 total/小计字段——金额只在每行内表达。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use rusqlite::Connection;

use crate::database::connection::DB;
use crate::services::usage::model::{SourceKind, UsageBuckets, UsageSourceId};
use crate::services::usage::query::LedgerRow;
use crate::services::usage::range::{
    day_label, granularity_of, hour_label, resolve_range, RangeGranularity,
};
use crate::services::usage::v2::billing;
use crate::services::usage::v2::channel::{
    self, join_key, resolve_channel, ChannelResolver, ResolvedChannel,
};
use crate::services::usage::v2::cost::{
    basis_trusted, cny_string, estimate_components, safe_components, safe_components_output_only,
    usd_string, Estimate,
};
use crate::services::usage::v2::currency::{
    currency_view, merge_override_views, resolve_fx_with_conn, CurrencyRates, FxRate, NativePrices,
};
use crate::services::usage::v2::model::{
    AttributionKind, BillingConfig, ChannelKind, CostComponent, CostComponents, CostRow,
    CostStatus, CostTrendBucket, CostTrendCurrency, CostTrendProvenance, CostTrendSeries,
    CostTrendState, CostTrendValue, CostTrendView, DistributionGroup, IdentityKey, PriceCurrency,
    PriceRuleKind, PricingBasis, PricingReference, RuleMatch, TimePriceBreakdown, UsageCostGroup,
    UsageCostTrend, UsageCosts, UsageGranularity, UsageGroupedCosts, UsageRange,
};
use crate::services::usage::v2::model_config::RowConfigIndex;
use crate::services::usage::v2::pricing::{
    self, match_model_scoped, normalize_model_id, EffectiveOverride, MatchScope, NormalizedQuote,
    PriceCatalog,
};
use crate::services::usage::v2::query::{
    attribute_rows, distribution_slot, AttributedRow, DistributionSlot,
};
use crate::services::usage::v2::time_price;
use crate::services::usage::UsageError;

const CSV_HEADER: &str = "billing_profile_id,billing_profile_name,source_ids,observed_provider,model_id,attribution_kind,token_usage,estimated_usd,status,priced_tokens,unpriced_tokens,coverage_rate,pricing_provider,pricing_model,pricing_snapshot_id,pricing_basis,price_updated_at,channel_key,channel_kind,display_provider,normalized_model_id,pricing_release_date,price_override,price_rule_kind,display_model_name";

/// 费用查询取数来源（2026-10-20 计划 §3.4）。
///
/// * `Detail`：7d/30d/自定义窗口内 usage_daily 的每个有数天都被 usage_detail 覆盖
///   ⇒ 按**小时明细按日聚合**取数（dsh 全量计价，四桶可信）；
/// * `Daily`：任一天明细缺失 ⇒ **整段回退**日聚合（dsh output-only，不做逐日混合）。
///
/// 5h/当日（Hour 粒度）恒走逐行明细 ⇒ `Detail`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CostBucketProvenance {
    Detail,
    Daily,
}

/// 明细覆盖检测（计划 §3.4）：两个索引上的 `DISTINCT day_key` 范围查询，O(天数)。
/// usage_daily 有数的天集 ⊆ usage_detail 天集 ⇒ `Detail`；否则（含 usage_detail 全空）
/// `Daily`。空 daily 天集 ⊆ 任意 ⇒ `Detail`（明细是权威数据，直接读明细）。
fn detail_provenance(
    conn: &Connection,
    first_day: &str,
    last_day: &str,
) -> Result<CostBucketProvenance, UsageError> {
    let distinct_days = |sql: &str| -> Result<Vec<String>, UsageError> {
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| internal(format!("cost query: coverage probe failed: {e}")))?;
        let rows = stmt
            .query_map([first_day, last_day], |row| row.get::<_, String>(0))
            .map_err(|e| internal(format!("cost query: coverage probe failed: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| internal(format!("cost query: coverage probe failed: {e}")))
    };
    let daily_days =
        distinct_days("SELECT DISTINCT day_key FROM usage_daily WHERE day_key BETWEEN ?1 AND ?2")?;
    if daily_days.is_empty() {
        return Ok(CostBucketProvenance::Detail);
    }
    let detail_days =
        distinct_days("SELECT DISTINCT day_key FROM usage_detail WHERE day_key BETWEEN ?1 AND ?2")?;
    let covered = daily_days.iter().all(|day| detail_days.contains(day));
    Ok(if covered {
        CostBucketProvenance::Detail
    } else {
        CostBucketProvenance::Daily
    })
}

/// 明细按日聚合取数（计划 §3.4 的 Detail 路径）：**旧 SQL 原样保留**——
/// `GROUP BY day_key, source_id, provider, model`（不含项目）。
///
/// 旧 `usage_costs`/CSV 的聚合粒度必须发生在 `safe_components` 之前且与历史完全一致：
/// 合并桶的缓存写重叠推导会因分组基数改变而变（见用例
/// `legacy_loader_aggregates_before_safe_components`）。新四维查询需要项目归属时
/// 走独立的 [`load_detail_daily_rows_by_project`] 投影，绝不复用本函数。
fn load_detail_daily_rows(
    conn: &Connection,
    first_day: &str,
    last_day: &str,
) -> Result<Vec<LedgerRow>, UsageError> {
    let mut stmt = conn
        .prepare(
            "SELECT day_key, source_id, provider, MIN(provider_kind), model,
                    SUM(input_fresh), SUM(cache_read), SUM(cache_write), SUM(output),
                    SUM(request_total), SUM(requests)
             FROM usage_detail
             WHERE day_key BETWEEN ?1 AND ?2
             GROUP BY day_key, source_id, provider, model",
        )
        .map_err(|e| internal(format!("cost query: detail aggregation failed: {e}")))?;
    let rows = stmt
        .query_map([first_day, last_day], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
            ))
        })
        .map_err(|e| internal(format!("cost query: detail aggregation failed: {e}")))?;
    let mut out = Vec::new();
    for row in rows {
        let (
            day_key,
            source_id,
            provider,
            provider_kind,
            model,
            input_fresh,
            cache_read,
            cache_write,
            output,
            request_total,
            requests,
        ) = row.map_err(|e| internal(format!("cost query: detail row read failed: {e}")))?;
        out.push(LedgerRow {
            cache_read_incomplete: false,
            cache_write_incomplete: false,
            bucket_key: day_key,
            source_id,
            // 费用行不消费会话/项目/用户估算维度；置空是安全降维（聚合键里没有它们）。
            session_id: String::new(),
            project_key: String::new(),
            project_label: String::new(),
            provider,
            provider_kind: match provider_kind.as_str() {
                "inferred" => SourceKind::Inferred,
                "unknown" => SourceKind::Unknown,
                _ => SourceKind::Measured,
            },
            model,
            buckets: UsageBuckets {
                input_fresh,
                cache_read,
                cache_write,
                output,
            },
            request_total,
            requests,
            user_est: None,
        });
    }
    Ok(out)
}

/// 明细按小时取数（分时价格专用）：**旧 SQL 原样保留**（不含项目），
/// 保留 `hour_key` 供峰谷判定，旧行键合并仍在 `costs_with_conn` 内完成。
fn load_detail_hourly_rows(
    conn: &Connection,
    first_day: &str,
    last_day: &str,
) -> Result<Vec<LedgerRow>, UsageError> {
    let mut stmt = conn
        .prepare(
            "SELECT hour_key, source_id, provider, MIN(provider_kind), model,
                    SUM(input_fresh), SUM(cache_read), SUM(cache_write), SUM(output),
                    SUM(request_total), SUM(requests)
             FROM usage_detail
             WHERE day_key BETWEEN ?1 AND ?2
             GROUP BY hour_key, source_id, provider, model",
        )
        .map_err(|e| internal(format!("cost query: hourly detail aggregation failed: {e}")))?;
    let rows = stmt
        .query_map([first_day, last_day], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
            ))
        })
        .map_err(|e| internal(format!("cost query: hourly detail aggregation failed: {e}")))?;
    let mut out = Vec::new();
    for row in rows {
        let (
            hour_key,
            source_id,
            provider,
            provider_kind,
            model,
            input_fresh,
            cache_read,
            cache_write,
            output,
            request_total,
            requests,
        ) = row.map_err(|e| internal(format!("cost query: hourly detail row read failed: {e}")))?;
        out.push(LedgerRow {
            cache_read_incomplete: false,
            cache_write_incomplete: false,
            bucket_key: hour_key,
            source_id,
            session_id: String::new(),
            project_key: String::new(),
            project_label: String::new(),
            provider,
            provider_kind: match provider_kind.as_str() {
                "inferred" => SourceKind::Inferred,
                "unknown" => SourceKind::Unknown,
                _ => SourceKind::Measured,
            },
            model,
            buckets: UsageBuckets {
                input_fresh,
                cache_read,
                cache_write,
                output,
            },
            request_total,
            requests,
            user_est: None,
        });
    }
    Ok(out)
}

/// **新四维查询专用**的明细按日聚合投影：`GROUP BY day_key, source_id, project_key,
/// provider, model`，记录级 `project_key` 与展示标签随行返回。
///
/// 与旧 [`load_detail_daily_rows`] 分开：旧路径的聚合粒度与行顺序是冻结契约
/// （`safe_components` 之前的合并桶语义 + 首行证据顺序），新查询需要项目归属，
/// 只能另走本投影。
fn load_detail_daily_rows_by_project(
    conn: &Connection,
    first_day: &str,
    last_day: &str,
) -> Result<Vec<LedgerRow>, UsageError> {
    let labels = crate::services::usage::query::key_label_dict(conn);
    let mut stmt = conn
        .prepare(
            "SELECT day_key, source_id, project_key, provider, MIN(provider_kind), model,
                    SUM(input_fresh), SUM(cache_read), SUM(cache_write), SUM(output),
                    SUM(request_total), SUM(requests)
             FROM usage_detail
             WHERE day_key BETWEEN ?1 AND ?2
             GROUP BY day_key, source_id, project_key, provider, model",
        )
        .map_err(|e| {
            internal(format!(
                "cost query: detail project aggregation failed: {e}"
            ))
        })?;
    let rows = stmt
        .query_map([first_day, last_day], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, i64>(11)?,
            ))
        })
        .map_err(|e| {
            internal(format!(
                "cost query: detail project aggregation failed: {e}"
            ))
        })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            day_key,
            source_id,
            project_key,
            provider,
            provider_kind,
            model,
            input_fresh,
            cache_read,
            cache_write,
            output,
            request_total,
            requests,
        ) =
            row.map_err(|e| internal(format!("cost query: project detail row read failed: {e}")))?;
        let project_label = labels.get(&project_key).cloned().unwrap_or_default();
        out.push(LedgerRow {
            cache_read_incomplete: false,
            cache_write_incomplete: false,
            bucket_key: day_key,
            source_id,
            session_id: String::new(),
            project_key,
            project_label,
            provider,
            provider_kind: match provider_kind.as_str() {
                "inferred" => SourceKind::Inferred,
                "unknown" => SourceKind::Unknown,
                _ => SourceKind::Measured,
            },
            model,
            buckets: UsageBuckets {
                input_fresh,
                cache_read,
                cache_write,
                output,
            },
            request_total,
            requests,
            user_est: None,
        });
    }
    Ok(out)
}

/// **新四维查询专用**的明细按小时聚合投影：保留 `hour_key`（峰谷判定）与记录级
/// `project_key`（项目归属）；旧 [hourly] 路径不受影响。
fn load_detail_hourly_rows_by_project(
    conn: &Connection,
    first_day: &str,
    last_day: &str,
) -> Result<Vec<LedgerRow>, UsageError> {
    let labels = crate::services::usage::query::key_label_dict(conn);
    let mut stmt = conn
        .prepare(
            "SELECT hour_key, source_id, project_key, provider, MIN(provider_kind), model,
                    SUM(input_fresh), SUM(cache_read), SUM(cache_write), SUM(output),
                    SUM(request_total), SUM(requests)
             FROM usage_detail
             WHERE day_key BETWEEN ?1 AND ?2
             GROUP BY hour_key, source_id, project_key, provider, model",
        )
        .map_err(|e| {
            internal(format!(
                "cost query: hourly project aggregation failed: {e}"
            ))
        })?;
    let rows = stmt
        .query_map([first_day, last_day], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, i64>(11)?,
            ))
        })
        .map_err(|e| {
            internal(format!(
                "cost query: hourly project aggregation failed: {e}"
            ))
        })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            hour_key,
            source_id,
            project_key,
            provider,
            provider_kind,
            model,
            input_fresh,
            cache_read,
            cache_write,
            output,
            request_total,
            requests,
        ) =
            row.map_err(|e| internal(format!("cost query: project hourly row read failed: {e}")))?;
        let project_label = labels.get(&project_key).cloned().unwrap_or_default();
        out.push(LedgerRow {
            cache_read_incomplete: false,
            cache_write_incomplete: false,
            bucket_key: hour_key,
            source_id,
            session_id: String::new(),
            project_key,
            project_label,
            provider,
            provider_kind: match provider_kind.as_str() {
                "inferred" => SourceKind::Inferred,
                "unknown" => SourceKind::Unknown,
                _ => SourceKind::Measured,
            },
            model,
            buckets: UsageBuckets {
                input_fresh,
                cache_read,
                cache_write,
                output,
            },
            request_total,
            requests,
            user_est: None,
        });
    }
    Ok(out)
}

/// 本函数是费用域专用；billing preview 走 billing.rs 的直连归因路径
/// （`attribute_rows` + `load_ledger_rows_with`），不经本函数、也不经 `snapshot_with_conn`。
/// 费用查询取数（§3.4）：返回归因行、本次取数的 provenance，以及实际计价粒度。
///
/// 分时价格必须保留小时桶：Day 档在明细覆盖完整时改为按小时取数（`Hour` 粒度），
/// 否则无法区分高峰/低谷。日聚合回退保持 `Day`，由计价层按低谷价估算并标注。
pub(crate) fn cost_snapshot_with_conn(
    conn: &Connection,
    range: &UsageRange,
    now_ms: i64,
) -> Result<(Vec<AttributedRow>, CostBucketProvenance, RangeGranularity), UsageError> {
    if !crate::services::usage::settings::load_from_conn(conn).enabled {
        return Ok((
            Vec::new(),
            CostBucketProvenance::Daily,
            granularity_of(range.preset),
        ));
    }
    let resolved = resolve_range(range, now_ms)?;
    let config = crate::services::usage::v2::billing::load_with_conn(conn)?;
    let first_day = resolved
        .cur
        .keys
        .first()
        .map(String::as_str)
        .unwrap_or_default();
    let last_day = resolved
        .cur
        .keys
        .last()
        .map(String::as_str)
        .unwrap_or_default();
    let provenance = match resolved.cur.granularity {
        // 5h/当日：现路径逐行明细 ⇒ Detail。
        RangeGranularity::Hour => CostBucketProvenance::Detail,
        RangeGranularity::Day => detail_provenance(conn, first_day, last_day)?,
    };
    let has_time_rules = pricing::has_time_price_rules_with_conn(conn)?;
    let effective_granularity = if resolved.cur.granularity == RangeGranularity::Day
        && provenance == CostBucketProvenance::Detail
        && has_time_rules
    {
        RangeGranularity::Hour
    } else {
        resolved.cur.granularity
    };
    let mut rows = match provenance {
        CostBucketProvenance::Detail => {
            if effective_granularity == RangeGranularity::Hour
                && resolved.cur.granularity == RangeGranularity::Day
            {
                load_detail_hourly_rows(conn, first_day, last_day)?
            } else if resolved.cur.granularity == RangeGranularity::Day {
                load_detail_daily_rows(conn, first_day, last_day)?
            } else {
                crate::services::usage::query::load_ledger_rows_with(conn, &resolved)
            }
        }
        CostBucketProvenance::Daily => {
            crate::services::usage::query::load_ledger_rows_with(conn, &resolved)
        }
    };
    if provenance == CostBucketProvenance::Detail
        && resolved.cur.granularity == RangeGranularity::Day
    {
        crate::services::usage::query::apply_cache_coverage(conn, &mut rows);
    }
    let attributed = attribute_rows(rows, effective_granularity, &config)?;
    Ok((attributed, provenance, effective_granularity))
}

/// 新四维费用查询专用的取数：与 [`cost_snapshot_with_conn`] **同一套**覆盖判定、
/// 分时规则与粒度选择，但明细投影额外保留记录级 `project_key`。
///
/// 旧 `costs_with_conn`/CSV 绝不经本函数（旧聚合粒度与首行证据顺序是冻结契约）。
pub(crate) fn cost_snapshot_by_project_with_conn(
    conn: &Connection,
    range: &UsageRange,
    now_ms: i64,
) -> Result<(Vec<AttributedRow>, CostBucketProvenance, RangeGranularity), UsageError> {
    if !crate::services::usage::settings::load_from_conn(conn).enabled {
        return Ok((
            Vec::new(),
            CostBucketProvenance::Daily,
            granularity_of(range.preset),
        ));
    }
    let resolved = resolve_range(range, now_ms)?;
    let config = crate::services::usage::v2::billing::load_with_conn(conn)?;
    let first_day = resolved
        .cur
        .keys
        .first()
        .map(String::as_str)
        .unwrap_or_default();
    let last_day = resolved
        .cur
        .keys
        .last()
        .map(String::as_str)
        .unwrap_or_default();
    let provenance = match resolved.cur.granularity {
        RangeGranularity::Hour => CostBucketProvenance::Detail,
        RangeGranularity::Day => detail_provenance(conn, first_day, last_day)?,
    };
    let has_time_rules = pricing::has_time_price_rules_with_conn(conn)?;
    let effective_granularity = if resolved.cur.granularity == RangeGranularity::Day
        && provenance == CostBucketProvenance::Detail
        && has_time_rules
    {
        RangeGranularity::Hour
    } else {
        resolved.cur.granularity
    };
    let mut rows = match provenance {
        CostBucketProvenance::Detail => {
            if effective_granularity == RangeGranularity::Hour
                && resolved.cur.granularity == RangeGranularity::Day
            {
                load_detail_hourly_rows_by_project(conn, first_day, last_day)?
            } else if resolved.cur.granularity == RangeGranularity::Day {
                load_detail_daily_rows_by_project(conn, first_day, last_day)?
            } else {
                // 小时档（5h/当日）：`load_ledger_rows_with` 本来就带记录级项目键。
                crate::services::usage::query::load_ledger_rows_with(conn, &resolved)
            }
        }
        CostBucketProvenance::Daily => {
            crate::services::usage::query::load_ledger_rows_with(conn, &resolved)
        }
    };
    if provenance == CostBucketProvenance::Detail
        && resolved.cur.granularity == RangeGranularity::Day
    {
        crate::services::usage::query::apply_cache_coverage(conn, &mut rows);
    }
    let attributed = attribute_rows(rows, effective_granularity, &config)?;
    Ok((attributed, provenance, effective_granularity))
}

fn internal(detail: impl Into<String>) -> UsageError {
    UsageError::internal(detail.into())
}

fn kind_str(kind: AttributionKind) -> &'static str {
    match kind {
        AttributionKind::Observed => "observed",
        AttributionKind::UserAssigned => "userAssigned",
        AttributionKind::Unknown => "unknown",
        AttributionKind::Ambiguous => "ambiguous",
    }
}

fn channel_kind_str(kind: ChannelKind) -> &'static str {
    match kind {
        ChannelKind::BillingProfile => "billingProfile",
        ChannelKind::Alias => "alias",
        ChannelKind::Provider => "provider",
        ChannelKind::Unassigned => "unassigned",
        ChannelKind::Ambiguous => "ambiguous",
    }
}

fn status_str(status: CostStatus) -> &'static str {
    match status {
        CostStatus::Priced => "priced",
        CostStatus::Partial => "partial",
        CostStatus::Unpriced => "unpriced",
    }
}

fn basis_str(basis: PricingBasis) -> &'static str {
    match basis {
        PricingBasis::BaseCurrent => "baseCurrent",
        PricingBasis::Insufficient => "insufficient",
        PricingBasis::UserOverride => "userOverride",
    }
}

fn pricing_rule_matches(
    identity: &IdentityKey,
    rule: &crate::services::usage::v2::model::PricingRule,
) -> bool {
    if identity.source_id != rule.identity.source_id
        || identity.observed_provider != rule.identity.observed_provider
    {
        return false;
    }
    match rule.match_kind {
        RuleMatch::Exact => identity.model_id == rule.identity.model_id,
        RuleMatch::Prefix => {
            !rule.identity.model_id.is_empty()
                && identity.model_id.starts_with(&rule.identity.model_id)
        }
    }
}

/// 用户 `PricingRule` 的选定结果；`Conflict` = 同级参考价冲突。
enum UserSelection {
    Reference(PricingReference),
    Conflict,
    None,
}

/// 精确 > 最长前缀；同级不同 reference ⇒ `Conflict`（不得猜价）。
fn select_user_reference(identity: &IdentityKey, config: &BillingConfig) -> UserSelection {
    let matching: Vec<&crate::services::usage::v2::model::PricingRule> = config
        .pricing_rules
        .iter()
        .filter(|rule| pricing_rule_matches(identity, rule))
        .collect();
    let exact: Vec<&crate::services::usage::v2::model::PricingRule> = matching
        .iter()
        .copied()
        .filter(|rule| rule.match_kind == RuleMatch::Exact)
        .collect();
    let chosen: Vec<&crate::services::usage::v2::model::PricingRule> = if !exact.is_empty() {
        exact
    } else {
        let longest = matching
            .iter()
            .filter(|rule| rule.match_kind == RuleMatch::Prefix)
            .map(|rule| rule.identity.model_id.chars().count())
            .max();
        match longest {
            Some(length) => matching
                .iter()
                .copied()
                .filter(|rule| {
                    rule.match_kind == RuleMatch::Prefix
                        && rule.identity.model_id.chars().count() == length
                })
                .collect(),
            None => Vec::new(),
        }
    };

    let references: BTreeSet<(String, String)> = chosen
        .iter()
        .map(|rule| {
            (
                rule.reference.provider_id.clone(),
                rule.reference.model_id.clone(),
            )
        })
        .collect();
    if references.len() > 1 {
        return UserSelection::Conflict;
    }
    match references.into_iter().next() {
        Some((provider_id, model_id)) => UserSelection::Reference(PricingReference {
            provider_id,
            model_id,
        }),
        None => UserSelection::None,
    }
}

/// 自动匹配结果（按原始模型缓存，避免逐行扫描归一化目录）。
#[derive(Clone)]
struct AutoMatch {
    quote: Option<NormalizedQuote>,
    prefix_ambiguous: bool,
}

fn cached_auto_match(
    identity: &IdentityKey,
    catalog: Option<&(String, i64, Arc<PriceCatalog>)>,
    cache: &mut HashMap<String, AutoMatch>,
) -> AutoMatch {
    let Some((_, _, catalog)) = catalog else {
        return AutoMatch {
            quote: None,
            prefix_ambiguous: false,
        };
    };
    if let Some(cached) = cache.get(&identity.model_id) {
        return cached.clone();
    }
    // 自动匹配**恒为精选作用域**（直营官方 > Ollama Cloud > OpenRouter；2026-10-20 计划 §3.2）。
    let matched = match_model_scoped(catalog, &identity.model_id, MatchScope::Curated);
    let resolved = AutoMatch {
        quote: matched.quote.cloned(),
        prefix_ambiguous: matched.prefix_ambiguous,
    };
    cache.insert(identity.model_id.clone(), resolved.clone());
    resolved
}

/// 目录报价的查询期视图（用户规则走精确键，自动匹配走归一化索引）。
#[derive(Clone)]
struct QuoteView {
    reference: PricingReference,
    rates: [Option<i128>; 4],
    conditional: bool,
    release_date: Option<String>,
    normalized_model_id: Option<String>,
}

impl QuoteView {
    fn from_normalized(quote: &NormalizedQuote) -> Self {
        Self {
            reference: quote.reference.clone(),
            rates: quote.rates,
            conditional: quote.conditional,
            release_date: quote.release_date.clone(),
            normalized_model_id: non_empty(&quote.normalized_model_id),
        }
    }
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeSlot {
    Peak,
    Offpeak,
    DailyFallback,
}

struct RowPricing {
    reference: Option<PricingReference>,
    usd: CurrencyRates,
    cny: CurrencyRates,
    basis: PricingBasis,
    snapshot_id: Option<String>,
    fetched_at: Option<i64>,
    normalized_model_id: Option<String>,
    release_date: Option<String>,
    price_override: bool,
    time_slot: Option<TimeSlot>,
    reasons: Vec<String>,
}

fn insufficient_pricing(reference: Option<PricingReference>) -> RowPricing {
    RowPricing {
        reference,
        usd: CurrencyRates::default(),
        cny: CurrencyRates::default(),
        basis: PricingBasis::Insufficient,
        snapshot_id: None,
        fetched_at: None,
        normalized_model_id: None,
        release_date: None,
        price_override: false,
        time_slot: None,
        reasons: Vec::new(),
    }
}

/// 目录报价的双币种视图：USD 用目录原生；CNY 优先用 `usage_pricing_native`，
/// 没有明确人民币价时按当日汇率换算并逐分量标记 `converted`。
fn catalog_currency_views(
    quote: &QuoteView,
    native: &NativePrices,
    fx: &FxRate,
) -> Result<(CurrencyRates, CurrencyRates), UsageError> {
    let usd = CurrencyRates {
        rates: quote.rates,
        converted: [false; 4],
    };
    let cny = match quote
        .normalized_model_id
        .as_deref()
        .and_then(|normalized| native.rates_for(normalized, &quote.reference.provider_id))
    {
        Some(rates) => CurrencyRates {
            rates,
            converted: [false; 4],
        },
        None => currency_view(quote.rates, PriceCurrency::Usd, PriceCurrency::Cny, fx)?,
    };
    Ok((usd, cny))
}

/// 解析一行的参考价与双币种费率（计划 §3.5 / §4.3 / §4.4；2026-10-20 币种扩展）。
#[allow(clippy::too_many_arguments)] // 四级定价链 + 原生人民币/汇率注入；拆结构体会掩盖调用面
fn resolve_row_pricing(
    identity: &IdentityKey,
    config: &BillingConfig,
    catalog: Option<&(String, i64, Arc<PriceCatalog>)>,
    overrides: &BTreeMap<String, EffectiveOverride>,
    native: &NativePrices,
    fx: &FxRate,
    model_config: &RowConfigIndex,
    auto_cache: &mut HashMap<String, AutoMatch>,
    bucket_key: &str,
    daily_fallback: bool,
) -> Result<RowPricing, UsageError> {
    let mut reasons: Vec<String> = Vec::new();
    let mut reference: Option<PricingReference> = None;
    let mut quote: Option<QuoteView> = None;
    let mut auto_normalized: Option<String> = None;
    let mut user_conflict = false;

    match select_user_reference(identity, config) {
        UserSelection::Reference(selected) => reference = Some(selected),
        UserSelection::Conflict => user_conflict = true,
        UserSelection::None => {
            // 第 3 级：计价身份覆盖（usage_model_config.pricing_*，2026-10-20 计划 §3.3）——
            // 目录有该精确键 ⇒ 直接取价（**不再做**自动匹配与前缀回退）；
            // 目录无该条目 ⇒ noPrice 但保留候选 reference（不静默回退自动匹配）。
            if let Some((pricing_provider, pricing_model)) = model_config.pricing_identity(identity)
            {
                let selected = PricingReference {
                    provider_id: pricing_provider,
                    model_id: pricing_model,
                };
                let found = catalog.and_then(|(_, _, catalog)| {
                    catalog
                        .quotes
                        .get(&(selected.provider_id.clone(), selected.model_id.clone()))
                });
                match found {
                    Some(found) => {
                        quote = Some(QuoteView {
                            reference: selected.clone(),
                            rates: found.rates,
                            conditional: found.conditional,
                            release_date: found.release_date.clone(),
                            normalized_model_id: non_empty(&found.normalized_model_id),
                        });
                        reference = Some(selected);
                    }
                    None => {
                        reference = Some(selected);
                        reasons.push("noPrice".to_string());
                    }
                }
            } else {
                // 第 4 级：自动匹配（**恒为精选作用域**，见 `cached_auto_match`）。
                let matched = cached_auto_match(identity, catalog, auto_cache);
                if matched.prefix_ambiguous {
                    reasons.push("pricingPrefixAmbiguous".to_string());
                } else if let Some(matched_quote) = matched.quote.as_ref() {
                    auto_normalized = non_empty(&matched_quote.normalized_model_id);
                    reference = Some(matched_quote.reference.clone());
                    quote = Some(QuoteView::from_normalized(matched_quote));
                } else {
                    reasons.push("noPrice".to_string());
                }
            }
        }
    }

    // 用户规则走精确目录键；找不到目录条目时保留候选 reference（noPrice）。
    if quote.is_none() {
        if let (Some(selected), Some((_, _, catalog))) = (reference.as_ref(), catalog) {
            if let Some(found) = catalog
                .quotes
                .get(&(selected.provider_id.clone(), selected.model_id.clone()))
            {
                quote = Some(QuoteView {
                    reference: selected.clone(),
                    rates: found.rates,
                    conditional: found.conditional,
                    release_date: found.release_date.clone(),
                    normalized_model_id: non_empty(&found.normalized_model_id),
                });
            }
        }
    }

    // 手动覆盖：先按原始模型的归一化 ID，再按自动匹配选中的目录归一化 ID。
    let normalized_raw = normalize_model_id(&identity.model_id);
    let effective_override = non_empty(&normalized_raw)
        .and_then(|key| overrides.get(&key))
        .or_else(|| {
            auto_normalized
                .as_deref()
                .and_then(|key| overrides.get(key))
        })
        .filter(|rule| rule.rates.iter().any(Option::is_some) || rule.time_rule.is_some());

    if let Some(effective_override) = effective_override {
        // 覆盖价是最优先来源：它能把规则冲突/前缀歧义下无法确定的行按覆盖价计价。
        reasons.retain(|reason| reason != "noPrice");
        let (override_rates, time_slot) = match effective_override.time_rule.as_ref() {
            None => (effective_override.rates, None),
            Some(rule) => {
                let slot = if daily_fallback {
                    TimeSlot::DailyFallback
                } else if time_price::is_peak(bucket_key, rule.timezone, &rule.windows) {
                    TimeSlot::Peak
                } else {
                    TimeSlot::Offpeak
                };
                let rates = if slot == TimeSlot::Peak {
                    effective_override.rates
                } else {
                    rule.offpeak_rates
                };
                (rates, Some(slot))
            }
        };
        if time_slot == Some(TimeSlot::DailyFallback) {
            reasons.push("timePriceDailyFallback".to_string());
        }
        let (catalog_usd, catalog_cny) = match quote.as_ref() {
            Some(quote) => catalog_currency_views(quote, native, fx)?,
            None => (CurrencyRates::default(), CurrencyRates::default()),
        };
        let uses_catalog = (0..4).any(|index| {
            override_rates[index].is_none()
                && (catalog_usd.rates[index].is_some() || catalog_cny.rates[index].is_some())
        });
        let (usd, cny) = merge_override_views(
            override_rates,
            effective_override.currency,
            catalog_usd,
            catalog_cny,
            fx,
        )?;
        let basis = if !usd.has_rates() && !cny.has_rates() {
            PricingBasis::Insufficient
        } else {
            PricingBasis::UserOverride
        };
        if uses_catalog && quote.as_ref().is_some_and(|quote| quote.conditional) {
            reasons.push("conditionalBaseRate".to_string());
        }
        return Ok(RowPricing {
            // 纯覆盖价（没有任何分量采用目录参考）不得冒充目录来源。
            reference: if uses_catalog {
                quote
                    .as_ref()
                    .map(|quote| quote.reference.clone())
                    .or_else(|| reference.clone())
            } else {
                None
            },
            usd,
            cny,
            basis,
            snapshot_id: if uses_catalog {
                catalog.map(|(snapshot_id, _, _)| snapshot_id.clone())
            } else {
                None
            },
            fetched_at: if uses_catalog {
                catalog.map(|(_, fetched_at, _)| *fetched_at)
            } else {
                None
            },
            normalized_model_id: if uses_catalog {
                quote
                    .as_ref()
                    .and_then(|quote| quote.normalized_model_id.clone())
                    .or_else(|| auto_normalized.clone())
            } else {
                // 纯覆盖价没有目录来源，但覆盖键本身来自原始模型的归一化 ID；
                // 保留它供展示/核对，不冒充目录 reference。
                auto_normalized
                    .clone()
                    .or_else(|| non_empty(&normalized_raw))
            },
            release_date: uses_catalog
                .then(|| quote.as_ref().and_then(|quote| quote.release_date.clone()))
                .flatten(),
            price_override: true,
            time_slot,
            reasons,
        });
    }

    if user_conflict {
        reasons.push("pricingReferenceAmbiguous".to_string());
        let mut out = insufficient_pricing(None);
        out.reasons = reasons;
        return Ok(out);
    }

    let Some(quote) = quote else {
        if reference.is_some() {
            reasons.push("noPrice".to_string());
        }
        let mut out = insufficient_pricing(reference);
        out.reasons = reasons;
        return Ok(out);
    };

    let (snapshot_id, fetched_at) = catalog
        .map(|(snapshot_id, fetched_at, _)| (Some(snapshot_id.clone()), Some(*fetched_at)))
        .unwrap_or((None, None));
    let (usd, cny) = catalog_currency_views(&quote, native, fx)?;
    let mut out = RowPricing {
        reference: Some(quote.reference.clone()),
        usd,
        cny,
        basis: PricingBasis::Insufficient,
        snapshot_id: None,
        fetched_at: None,
        normalized_model_id: quote.normalized_model_id.clone(),
        release_date: quote.release_date.clone(),
        price_override: false,
        time_slot: None,
        reasons,
    };
    if out.usd.has_rates() || out.cny.has_rates() {
        // 只有真正拿到至少一项费率才宣称 baseCurrent。条件价（多模态/阶梯）也按
        // 基础文本价估算，但显式标注（2026-10-20 用户裁决）。
        out.basis = PricingBasis::BaseCurrent;
        out.snapshot_id = snapshot_id;
        out.fetched_at = fetched_at;
        if quote.conditional {
            out.reasons.push("conditionalBaseRate".to_string());
        }
    } else {
        // quote 存在但全缺价：不是“使用了基准价”，只能 Insufficient。
        out.reasons.push("noPrice".to_string());
    }
    Ok(out)
}

fn row_key(
    channel: &ResolvedChannel,
    identity: &IdentityKey,
    normalized_model_id: Option<&str>,
    reference: Option<&PricingReference>,
    basis: PricingBasis,
    snapshot_id: Option<&str>,
    price_override: bool,
) -> String {
    // 未指定渠道/可能混合必须附加工具上下文；其他渠道跨工具合并。
    let (context_source, context_provider) = match channel.kind {
        ChannelKind::Unassigned | ChannelKind::Ambiguous => (
            identity.source_id.db_id(),
            identity.observed_provider.as_deref().unwrap_or(""),
        ),
        ChannelKind::BillingProfile | ChannelKind::Alias | ChannelKind::Provider => ("", ""),
    };
    let (provider, model) = reference
        .map(|reference| (reference.provider_id.as_str(), reference.model_id.as_str()))
        .unwrap_or(("", ""));
    join_key(&[
        channel.key.as_str(),
        context_source,
        context_provider,
        identity.model_id.as_str(),
        normalized_model_id.unwrap_or(""),
        provider,
        model,
        basis_str(basis),
        snapshot_id.unwrap_or(""),
        if price_override { "1" } else { "0" },
        "USD",
    ])
}

struct RowCalc {
    key: String,
    attributed: AttributedRow,
    channel: ResolvedChannel,
    token_usage: i64,
    request_total: i64,
    cache_read: i64,
    pricing: RowPricing,
    estimate_usd: Estimate,
    estimate_cny: Estimate,
    reasons: Vec<String>,
}

fn degraded_estimate(token_usage: i64) -> Estimate {
    let token_usage = token_usage.max(0);
    Estimate {
        components: [None; 4],
        amount_scaled: None,
        priced_tokens: 0,
        unpriced_tokens: token_usage,
        coverage_rate: (token_usage > 0).then_some(0.0),
        status: CostStatus::Unpriced,
    }
}

#[allow(clippy::too_many_arguments)] // 四级定价链的显式依赖注入；拆结构体会掩盖调用面
fn calculate_row(
    attributed: AttributedRow,
    granularity: crate::services::usage::range::RangeGranularity,
    provenance: CostBucketProvenance,
    config: &BillingConfig,
    resolver: &ChannelResolver<'_>,
    catalog: Option<&(String, i64, Arc<PriceCatalog>)>,
    overrides: &BTreeMap<String, EffectiveOverride>,
    native: &NativePrices,
    fx: &FxRate,
    model_config: &RowConfigIndex,
    auto_cache: &mut HashMap<String, AutoMatch>,
) -> Result<RowCalc, UsageError> {
    let identity = &attributed.identity;
    let row = &attributed.row;
    // 可信判据（§3.4）：明细四桶是归一化后的互斥规范桶（落库前已消化语义差异，
    // 与 Hour 档同源同口径）⇒ Detail 下全部源（含 dsh）trusted；
    // Daily 回退维持 basis_trusted（dsh 日聚合 output-only）。
    let trusted = provenance == CostBucketProvenance::Detail
        || basis_trusted(identity.source_id, granularity);
    // dsh 日档：日聚合无法区分逐请求缓存语义 ⇒ 输入/缓存桶不可信；
    // output 与缓存语义无关，仍单独计价（其余 untrusted 形态整行未估价）。
    let dsh_day_output_only = !trusted
        && identity.source_id == UsageSourceId::Dsh
        && granularity == RangeGranularity::Day;
    let mut safe = if trusted {
        safe_components(&row.buckets, row.request_total, true)
    } else if dsh_day_output_only {
        safe_components_output_only(&row.buckets)
    } else {
        [None; 4]
    };
    // 缺字段与实测零不同。已知的正数部分仍可单独计价。
    if row.cache_read_incomplete && row.buckets.cache_read == 0 {
        safe[1] = None;
    }
    if row.cache_write_incomplete && row.buckets.cache_write == 0 {
        safe[2] = None;
    }
    let pricing = resolve_row_pricing(
        identity,
        config,
        catalog,
        overrides,
        native,
        fx,
        model_config,
        auto_cache,
        &row.bucket_key,
        provenance == CostBucketProvenance::Daily,
    )?;
    let channel = resolve_channel(identity, &attributed.attribution, resolver);

    let checked_usage = row.request_total.checked_add(row.buckets.output);
    let token_usage =
        checked_usage.unwrap_or_else(|| row.request_total.saturating_add(row.buckets.output));
    let mut estimate_overflow = checked_usage.is_none();
    let mut estimate_for = |rates: [Option<i128>; 4]| -> Estimate {
        match estimate_components(&row.buckets, row.request_total, safe, rates) {
            Ok(estimate) => estimate,
            Err(_) => {
                estimate_overflow = true;
                degraded_estimate(token_usage)
            }
        }
    };
    let estimate_usd = estimate_for(pricing.usd.rates);
    let estimate_cny = estimate_for(pricing.cny.rates);

    let mut reasons = pricing.reasons.clone();
    if estimate_overflow {
        reasons.push("estimateOverflow".to_string());
    }
    if !trusted {
        reasons.push("untrustedSource".to_string());
        if dsh_day_output_only {
            // 输入/缓存桶仍无可靠性证据；output 已按与缓存语义无关的部分单独计价。
            reasons.push("untrustedInputBuckets".to_string());
        }
    } else if safe.iter().all(Option::is_none) {
        reasons.push("overlapOrUnrecoverable".to_string());
    } else if row.buckets.cache_write > 0 && safe[0].is_none() && safe[2].is_none() {
        reasons.push("cacheWriteOverlap".to_string());
    }
    if estimate_usd.unpriced_tokens > 0 || estimate_cny.unpriced_tokens > 0 {
        reasons.push("unpricedComponent".to_string());
    }
    reasons.sort_unstable();
    reasons.dedup();

    let key = row_key(
        &channel,
        identity,
        pricing.normalized_model_id.as_deref(),
        pricing.reference.as_ref(),
        pricing.basis,
        pricing.snapshot_id.as_deref(),
        pricing.price_override,
    );
    Ok(RowCalc {
        key,
        token_usage,
        request_total: row.request_total,
        cache_read: row.buckets.cache_read,
        pricing,
        estimate_usd,
        estimate_cny,
        reasons,
        attributed,
        channel,
    })
}

#[derive(Default, Clone)]
struct ComponentAcc {
    tokens: i64,
    amount_scaled: i128,
    rate_scaled: i128,
    converted: bool,
    /// 该分量的费率按小时变化（分时价），单价需用金额/Token 加权。
    time_priced: bool,
}

#[derive(Default, Clone)]
struct CurrencyAcc {
    amount_scaled: i128,
    priced_tokens: i64,
    unpriced_tokens: i64,
    components: [Option<ComponentAcc>; 4],
    any_converted: bool,
}

struct GroupAcc {
    key: String,
    identity: IdentityKey,
    source_ids: BTreeSet<String>,
    billing_profile_id: Option<String>,
    attribution_kind: AttributionKind,
    channel_key: String,
    channel_kind: ChannelKind,
    display_provider: Option<String>,
    observed_providers: BTreeSet<String>,
    has_empty_provider: bool,
    normalized_model_id: Option<String>,
    release_date: Option<String>,
    price_override: bool,
    time_rule_seen: bool,
    time_peak_tokens: i64,
    time_offpeak_tokens: i64,
    time_fallback_tokens: i64,
    /// 成员身份在 `usage_model_config` 里配置的自定义模型名（非空才收）；
    /// 输出时恰有一个不同值 ⇒ 生效，无人配置或分歧 ⇒ null（§3.5 诚实降级）。
    display_model_names: BTreeSet<String>,
    token_usage: i64,
    request_total: i64,
    cache_read: i64,
    cache_read_incomplete: bool,
    usd: CurrencyAcc,
    cny: CurrencyAcc,
    reasons: BTreeSet<String>,
    reference: Option<PricingReference>,
    snapshot_id: Option<String>,
    basis: PricingBasis,
    price_updated_at: Option<i64>,
}

fn add_signed(value: i64, delta: i64, what: &str) -> Result<i64, UsageError> {
    value
        .checked_add(delta)
        .ok_or_else(|| internal(format!("cost query: {what} overflow")))
}

/// **新父组专用**的渠道种类合并：真实同名 provider（Provider）与别名（Alias）
/// 落到同一显示渠道组时，组级种类取 Provider，不因别名行先到而翻成 Alias。
///
/// 只允许新四维父组调用；旧 `usage_costs`/CSV 的共享累加器**不得**改写首行种类
/// （10/15 别名先到 + 10/16 原生后到的合组必须保持 alias）。
fn merge_parent_native_provider_kind(total: &mut GroupAcc, channel: &ResolvedChannel) {
    if total.channel_kind == ChannelKind::Alias && channel.kind == ChannelKind::Provider {
        total.channel_kind = ChannelKind::Provider;
    }
}

fn accumulate_currency(
    acc: &mut CurrencyAcc,
    estimate: &Estimate,
    converted: [bool; 4],
    time_priced: bool,
) -> Result<(), UsageError> {
    acc.priced_tokens = add_signed(acc.priced_tokens, estimate.priced_tokens, "priced tokens")?;
    acc.unpriced_tokens = add_signed(
        acc.unpriced_tokens,
        estimate.unpriced_tokens,
        "unpriced tokens",
    )?;
    if let Some(amount) = estimate.amount_scaled {
        acc.amount_scaled = acc
            .amount_scaled
            .checked_add(amount)
            .ok_or_else(|| internal("cost query: amount overflow"))?;
    }
    for (index, component) in estimate.components.iter().enumerate() {
        let Some(component) = component else {
            continue;
        };
        let entry = acc.components[index].get_or_insert_with(ComponentAcc::default);
        entry.tokens = add_signed(entry.tokens, component.tokens, "component tokens")?;
        entry.amount_scaled = entry
            .amount_scaled
            .checked_add(component.amount_scaled)
            .ok_or_else(|| internal("cost query: component amount overflow"))?;
        entry.rate_scaled = component.rate_scaled;
        entry.time_priced |= time_priced;
        entry.converted |= converted[index];
        acc.any_converted |= converted[index];
    }
    Ok(())
}

/// 用一条已计价行初始化组累加器（旧查询按 row_key 合并、新分组查询按父组合并共用）。
fn new_group_acc(calculated: &RowCalc) -> GroupAcc {
    let attribution = &calculated.attributed.attribution;
    GroupAcc {
        key: calculated.key.clone(),
        identity: calculated.attributed.identity.clone(),
        source_ids: BTreeSet::new(),
        billing_profile_id: attribution.billing_profile_id.clone(),
        attribution_kind: attribution.attribution_kind,
        channel_key: calculated.channel.key.clone(),
        channel_kind: calculated.channel.kind,
        display_provider: calculated.channel.display_provider.clone(),
        observed_providers: BTreeSet::new(),
        has_empty_provider: false,
        normalized_model_id: calculated.pricing.normalized_model_id.clone(),
        release_date: calculated.pricing.release_date.clone(),
        price_override: calculated.pricing.price_override,
        time_rule_seen: calculated.pricing.time_slot.is_some(),
        time_peak_tokens: 0,
        time_offpeak_tokens: 0,
        time_fallback_tokens: 0,
        display_model_names: BTreeSet::new(),
        token_usage: 0,
        request_total: 0,
        cache_read: 0,
        cache_read_incomplete: false,
        usd: CurrencyAcc::default(),
        cny: CurrencyAcc::default(),
        reasons: BTreeSet::new(),
        reference: calculated.pricing.reference.clone(),
        snapshot_id: calculated.pricing.snapshot_id.clone(),
        basis: calculated.pricing.basis,
        price_updated_at: calculated.pricing.fetched_at,
    }
}

/// 把一条已计价行累加进组（Token / 金额 / 覆盖 / provider 证据 / 分时分布）。
fn accumulate_into_group(
    group: &mut GroupAcc,
    calculated: &RowCalc,
    model_config: &RowConfigIndex,
) -> Result<(), UsageError> {
    let source = calculated.attributed.identity.source_id.db_id().to_string();
    group.source_ids.insert(source);
    match calculated.attributed.identity.observed_provider.as_deref() {
        Some(observed) if !observed.is_empty() => {
            group.observed_providers.insert(observed.to_string());
        }
        _ => group.has_empty_provider = true,
    }
    if let Some(name) = model_config.display_name(&calculated.attributed.identity) {
        group.display_model_names.insert(name);
    }
    group.token_usage = add_signed(group.token_usage, calculated.token_usage, "token usage")?;
    group.price_override |= calculated.pricing.price_override;
    match calculated.pricing.time_slot {
        Some(TimeSlot::Peak) => {
            group.time_peak_tokens = add_signed(
                group.time_peak_tokens,
                calculated.token_usage,
                "peak tokens",
            )?;
        }
        Some(TimeSlot::Offpeak) => {
            group.time_offpeak_tokens = add_signed(
                group.time_offpeak_tokens,
                calculated.token_usage,
                "offpeak tokens",
            )?;
        }
        Some(TimeSlot::DailyFallback) => {
            group.time_fallback_tokens = add_signed(
                group.time_fallback_tokens,
                calculated.token_usage,
                "time fallback tokens",
            )?;
        }
        None => {}
    }
    group.time_rule_seen |= calculated.pricing.time_slot.is_some();
    group.request_total = add_signed(
        group.request_total,
        calculated.request_total,
        "request total",
    )?;
    group.cache_read_incomplete |= calculated.attributed.row.cache_read_incomplete;
    group.cache_read = add_signed(group.cache_read, calculated.cache_read, "cache read")?;
    let time_priced = calculated.pricing.time_slot.is_some();
    accumulate_currency(
        &mut group.usd,
        &calculated.estimate_usd,
        calculated.pricing.usd.converted,
        time_priced,
    )?;
    accumulate_currency(
        &mut group.cny,
        &calculated.estimate_cny,
        calculated.pricing.cny.converted,
        time_priced,
    )?;
    group.reasons.extend(calculated.reasons.iter().cloned());
    Ok(())
}

/// 组累加器 → wire `CostRow`（旧查询按 row_key 分组、新分组查询按父组逐成员/
/// 逐父组两种粒度共用；金额只在**固定点累加后**格式化一次）。
fn finish_cost_row(group: GroupAcc) -> Result<CostRow, UsageError> {
    let CurrencyAcc {
        amount_scaled: usd_amount,
        priced_tokens: usd_priced,
        unpriced_tokens: usd_unpriced_acc,
        components: mut usd_components,
        any_converted: usd_converted,
    } = group.usd;
    let CurrencyAcc {
        amount_scaled: cny_amount,
        priced_tokens: cny_priced,
        unpriced_tokens: cny_unpriced_acc,
        components: mut cny_components,
        any_converted: cny_converted,
    } = group.cny;

    let usd_unpriced = group
        .token_usage
        .checked_sub(usd_priced)
        .ok_or_else(|| internal("cost query: unpriced token overflow"))?;
    let cny_unpriced = group
        .token_usage
        .checked_sub(cny_priced)
        .ok_or_else(|| internal("cost query: unpriced token overflow"))?;
    if usd_unpriced < 0 || cny_unpriced < 0 {
        return Err(internal("cost query: priced tokens exceed total"));
    }
    if usd_unpriced != usd_unpriced_acc || cny_unpriced != cny_unpriced_acc {
        return Err(internal(
            "cost query: per-row and aggregate unpriced tokens diverged",
        ));
    }
    let coverage_rate = coverage_of(group.token_usage, usd_priced);
    let coverage_rate_cny = coverage_of(group.token_usage, cny_priced);
    let status = cost_status_of(group.token_usage, usd_priced);
    let status_cny = cost_status_of(group.token_usage, cny_priced);
    let estimated_usd = (usd_priced > 0).then(|| usd_string(usd_amount));
    let estimated_cny = (cny_priced > 0).then(|| cny_string(cny_amount));
    let mut components: [Option<CostComponent>; 4] = [None, None, None, None];
    for index in 0..4 {
        let usd_component = usd_components[index].take();
        let cny_component = cny_components[index].take();
        let tokens = match (&usd_component, &cny_component) {
            (Some(usd), Some(cny)) if usd.tokens != cny.tokens => {
                return Err(internal(
                    "cost query: USD/CNY component token counts diverged",
                ));
            }
            (Some(usd), _) => usd.tokens,
            (_, Some(cny)) => cny.tokens,
            (None, None) => continue,
        };
        let unit = |component: &ComponentAcc| -> Result<String, UsageError> {
            // 分时价同一分量跨小时费率不同：用金额/Token 反推加权单价，
            // 避免拿最后一个小时的费率冒充整行单价。
            let scaled = if component.time_priced && component.tokens != 0 {
                component
                    .amount_scaled
                    .checked_mul(1_000_000)
                    .ok_or_else(|| internal("cost query: unit overflow"))?
                    / i128::from(component.tokens)
            } else {
                component
                    .rate_scaled
                    .checked_mul(1_000_000)
                    .ok_or_else(|| internal("cost query: unit overflow"))?
            };
            Ok(usd_string(scaled))
        };
        components[index] = Some(CostComponent {
            tokens,
            unit_usd_per_million: usd_component.as_ref().map(unit).transpose()?,
            estimated_usd: usd_component
                .as_ref()
                .map(|component| usd_string(component.amount_scaled)),
            unit_cny_per_million: cny_component.as_ref().map(unit).transpose()?,
            estimated_cny: cny_component
                .as_ref()
                .map(|component| cny_string(component.amount_scaled)),
            usd_converted: usd_component
                .as_ref()
                .is_some_and(|component| component.converted),
            cny_converted: cny_component
                .as_ref()
                .is_some_and(|component| component.converted),
        });
    }
    let [input, cache_read, cache_write, output] = components;
    // displayModelName：恰有一个不同值 ⇒ 生效；无人配置或分歧 ⇒ null（§3.5）。
    let display_model_name = (group.display_model_names.len() == 1)
        .then(|| group.display_model_names.iter().next().cloned())
        .flatten();
    let observed_providers: Vec<String> = group.observed_providers.into_iter().collect();
    let has_empty_provider = group.has_empty_provider;
    // 与分布侧对齐：仅当恰好一个非空 provider 且无空 provider 行时保留单值证据。
    let mut identity = group.identity;
    identity.observed_provider = (!has_empty_provider && observed_providers.len() == 1)
        .then(|| observed_providers[0].clone());
    Ok(CostRow {
        key: group.key,
        identity,
        source_ids: group
            .source_ids
            .iter()
            .filter_map(|source| {
                UsageSourceId::ALL
                    .into_iter()
                    .find(|candidate| candidate.db_id() == source)
            })
            .collect(),
        billing_profile_id: group.billing_profile_id,
        attribution_kind: group.attribution_kind,
        token_usage: group.token_usage,
        cache_hit_rate: (group.request_total > 0 && !group.cache_read_incomplete)
            .then(|| group.cache_read as f64 / group.request_total as f64),
        estimated_usd,
        estimated_cny,
        usd_converted,
        cny_converted,
        status,
        status_cny,
        priced_tokens: usd_priced,
        unpriced_tokens: usd_unpriced,
        coverage_rate,
        priced_tokens_cny: cny_priced,
        unpriced_tokens_cny: cny_unpriced,
        coverage_rate_cny,
        pricing_reference: group.reference,
        pricing_snapshot_id: group.snapshot_id,
        pricing_basis: group.basis,
        price_updated_at: group.price_updated_at,
        reasons: group.reasons.into_iter().collect(),
        components: CostComponents {
            input,
            cache_read,
            cache_write,
            output,
        },
        channel_key: group.channel_key,
        channel_kind: group.channel_kind,
        display_provider: group.display_provider,
        observed_providers,
        has_empty_provider,
        normalized_model_id: group.normalized_model_id,
        pricing_release_date: group.release_date,
        price_override: group.price_override,
        price_rule_kind: if group.time_rule_seen {
            PriceRuleKind::Time
        } else if group.price_override {
            PriceRuleKind::Fixed
        } else {
            PriceRuleKind::None
        },
        time_breakdown: group.time_rule_seen.then_some(TimePriceBreakdown {
            peak_tokens: group.time_peak_tokens,
            offpeak_tokens: group.time_offpeak_tokens,
            daily_fallback_tokens: group.time_fallback_tokens,
        }),
        display_model_name,
    })
}

pub fn costs_with_conn(
    conn: &Connection,
    range: &UsageRange,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageCosts, UsageError> {
    let pricing_status = pricing::status_with_conn(conn, now_ms)?;
    let config = billing::load_with_conn(conn)?;
    let aliases = channel::load_with_conn(conn)?;
    let resolver = ChannelResolver::new(&config, &aliases);
    let catalog = pricing::load_active_catalog_with_conn(conn)?;
    let snapshot_id = catalog.as_ref().map(|(id, _, _)| id.as_str());
    let native = NativePrices::load_with_conn(conn, snapshot_id)?;
    let fx = resolve_fx_with_conn(conn, snapshot_id, fallback_rate)?;
    // 配置一次性加载，避免逐行查库；自动匹配按原始模型缓存。
    let overrides = pricing::load_effective_overrides_with_conn(conn)?;
    // 行级模型配置一次性加载（计价身份覆盖 + displayModelName 解析）。
    let model_config = RowConfigIndex::load_with_conn(conn)?;
    let mut auto_cache: HashMap<String, AutoMatch> = HashMap::new();
    // 费用域专用取数：Detail（明细，可能按小时）/ Daily（日聚合回退）+ provenance + 实际粒度。
    // billing preview 走 billing.rs 直连路径（`attribute_rows` + `load_ledger_rows_with`），不经本函数。
    let (attributed, provenance, granularity) = cost_snapshot_with_conn(conn, range, now_ms)?;

    let mut groups: BTreeMap<String, GroupAcc> = BTreeMap::new();
    for attributed_row in attributed {
        let mut calculated = calculate_row(
            attributed_row,
            granularity,
            provenance,
            &config,
            &resolver,
            catalog.as_ref(),
            &overrides,
            &native,
            &fx,
            &model_config,
            &mut auto_cache,
        )?;
        // 旧费用导出与分享也必须先隔离改名状态，避免同渠道同价的未改名行继承别人的名称。
        if let Some(name) = model_config.display_name(&calculated.attributed.identity) {
            calculated.key = join_key(&["namedModel", &name, &calculated.key]);
        }
        let group = groups
            .entry(calculated.key.clone())
            .or_insert_with(|| new_group_acc(&calculated));
        accumulate_into_group(group, &calculated, &model_config)?;
    }

    let mut rows: Vec<CostRow> = groups
        .into_values()
        .map(finish_cost_row)
        .collect::<Result<Vec<_>, UsageError>>()?;
    rows.sort_by_key(|row| (std::cmp::Reverse(row.token_usage), row.key.clone()));

    Ok(UsageCosts {
        range: range.clone(),
        rows,
        pricing: pricing_status,
        fx_rate: Some(fx.rate_text),
        fx_fetched_at: fx.fetched_at,
        fx_source: Some(fx.source.to_string()),
        fx_fallback: fx.fallback,
    })
}

/// 四维分组费用（Task 2）：先按**原身份 / 原计价上下文**逐条估价，再按展示维度聚合。
///
/// 纪律：
/// * 取数完全复用 `cost_snapshot_with_conn`（Detail/Daily 全覆盖策略、分时小时取数、
///   dsh 日回退 output-only 均不变）；不为对齐趋势改变费用取数；
/// * 每条 `RowCalc` 以自己的参考价/快照/费率/可信分量估价；组金额 = **同币种定点金额**
///   相加后格式化一次，绝不拿合并 Token 乘某条单价；
/// * 工具取 `AttributedRow.identity.source_id`（计价前身份），不从合并 `sourceIds` 倒推；
///   项目取记录级 `project_key`（标签只供展示，空键归未知项目）；
/// * 组 key 与趋势/分布共用 `distribution_slot(..., Some(&resolved_channel))`；
/// * 明细行 key = 父组 key + 原计价上下文 key 隔离（`group_key` + 旧 `row_key` 复合），
///   费率/币种/快照/证据不一致的身份不会因「同父组」被合并成一个单价证据；
/// * 只做一次按窗口取数与一次配置加载，不逐组查库。
pub fn grouped_costs_with_conn(
    conn: &Connection,
    range: &UsageRange,
    group_by: DistributionGroup,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageGroupedCosts, UsageError> {
    let pricing_status = pricing::status_with_conn(conn, now_ms)?;
    let config = billing::load_with_conn(conn)?;
    let aliases = channel::load_with_conn(conn)?;
    let resolver = ChannelResolver::new(&config, &aliases);
    let catalog = pricing::load_active_catalog_with_conn(conn)?;
    let snapshot_id = catalog.as_ref().map(|(id, _, _)| id.as_str());
    let native = NativePrices::load_with_conn(conn, snapshot_id)?;
    let fx = resolve_fx_with_conn(conn, snapshot_id, fallback_rate)?;
    let overrides = pricing::load_effective_overrides_with_conn(conn)?;
    let model_config = RowConfigIndex::load_with_conn(conn)?;
    let mut auto_cache: HashMap<String, AutoMatch> = HashMap::new();
    // 新查询专用投影：保留记录级 project_key；旧 costs/CSV 仍走 cost_snapshot_with_conn。
    let (attributed, provenance, granularity) =
        cost_snapshot_by_project_with_conn(conn, range, now_ms)?;

    // 第一遍：逐条按原身份估价，同时按「父组 key + 明细隔离 key」二级聚合。
    // 明细组保留自己的计价证据；父组只累加同一币种定点金额与 Token/覆盖。
    let mut parents: BTreeMap<String, ParentCostAcc> = BTreeMap::new();
    for attributed_row in attributed {
        let calculated = calculate_row(
            attributed_row,
            granularity,
            provenance,
            &config,
            &resolver,
            catalog.as_ref(),
            &overrides,
            &native,
            &fx,
            &model_config,
            &mut auto_cache,
        )?;
        let slot = distribution_slot(
            group_by,
            &calculated.attributed,
            &resolver,
            Some(&calculated.channel),
            &model_config,
        );
        // 明细隔离键 = 父组 + 原身份 + 实际生效费率/换算来源/分时上下文。
        // 旧 `row_key` 不区分峰谷（time_slot）与 USD/CNY 的实际费率来源，
        // 同参考价同快照的峰谷两笔会被错误合并，故新查询不复用它。
        let detail_key = join_key(&[slot.key.as_str(), pricing_context_key(&calculated).as_str()]);
        let parent = parents
            .entry(slot.key.clone())
            .or_insert_with(|| ParentCostAcc::from_slot(&slot, group_by, &calculated));
        parent
            .attributions
            .push(calculated.attributed.attribution.clone());
        let detail = parent
            .details
            .entry(detail_key)
            .or_insert_with(|| new_group_acc(&calculated));
        // 父组 Token/金额/覆盖与明细组同源累加（两条累加路径共用同一函数，
        // 保证父组 = 明细之和的恒等式不会因字段分叉而漂移）。
        accumulate_into_group(&mut parent.total, &calculated, &model_config)?;
        merge_parent_native_provider_kind(&mut parent.total, &calculated.channel);
        accumulate_into_group(detail, &calculated, &model_config)?;
    }

    let mut groups: Vec<UsageCostGroup> = parents
        .into_values()
        .map(|parent| {
            let ParentCostAcc {
                slot,
                group_by,
                attributions,
                total,
                details,
            } = parent;
            // 渠道/模型维沿用槽的归因分类（不随末行证据漂移）。
            let group_profile = total.billing_profile_id.clone();
            let group_kind = total.attribution_kind;
            // 父组按币种**各自**收敛：USD/CNY 的可用分量集合可能不同
            // （如 CNY 原生缺 cacheWrite），不能借用逐行组件的跨币种 token 对拍，
            // 否则一个分量差异会让整组失败。
            let summary = finish_parent_group(&total)?;
            let mut rows: Vec<CostRow> = details
                .into_iter()
                .map(|(detail_key, detail)| {
                    let mut detail_row = finish_cost_row(detail)?;
                    // 明细 key 必须与父组 key 及同窗其他父组的明细隔离：同一原始计价
                    // 上下文（如跨工具同渠道）可能出现在不同父组，裸 row_key 会撞键。
                    detail_row.key = detail_key;
                    Ok(detail_row)
                })
                .collect::<Result<Vec<_>, UsageError>>()?;
            rows.sort_by_key(|row| (std::cmp::Reverse(row.token_usage), row.key.clone()));
            let display_model_name = summary.display_model_name.clone();
            // 工具/项目维沿用分布语义：组内归因全一致才声称归属，否则 unknown/ambiguous。
            let (billing_profile_id, attribution_kind) = if matches!(
                group_by,
                DistributionGroup::Tool | DistributionGroup::Project
            ) {
                fold_attributions(&attributions)
            } else {
                (group_profile.clone(), group_kind)
            };
            // 与分布/趋势对齐：工具/项目维不声明渠道，兼容单值字段恒为 null；
            // 完整原始 provider 证据仍保留在 `observed_providers`。
            let (channel_key, channel_kind, observed_provider) = if matches!(
                group_by,
                DistributionGroup::Tool | DistributionGroup::Project
            ) {
                (None, None, None)
            } else {
                // 渠道种类取**组内合并后**的证据（动态别名合组时由 Provider 行定调）。
                (
                    Some(total.channel_key.clone()).filter(|key| !key.is_empty()),
                    Some(total.channel_kind),
                    (!summary.has_empty_provider && summary.observed_providers.len() == 1)
                        .then(|| summary.observed_providers[0].clone()),
                )
            };
            let model_ids = if slot.display_model_name.is_some() {
                rows.iter()
                    .map(|r| r.identity.model_id.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            Ok(UsageCostGroup {
                key: summary.key,
                label: slot.label,
                source_ids: summary.source_ids,
                billing_profile_id,
                attribution_kind,
                channel_key,
                channel_kind,
                display_provider: slot.display_provider,
                observed_provider,
                observed_providers: summary.observed_providers,
                has_empty_provider: summary.has_empty_provider,
                model_id: slot.model_id.filter(|_| model_ids.len() <= 1),
                model_ids,
                token_usage: summary.token_usage,
                cache_hit_rate: summary.cache_hit_rate,
                estimated_usd: summary.estimated_usd,
                estimated_cny: summary.estimated_cny,
                usd_converted: summary.usd_converted,
                cny_converted: summary.cny_converted,
                status: summary.status,
                status_cny: summary.status_cny,
                priced_tokens: summary.priced_tokens,
                unpriced_tokens: summary.unpriced_tokens,
                coverage_rate: summary.coverage_rate,
                priced_tokens_cny: summary.priced_tokens_cny,
                unpriced_tokens_cny: summary.unpriced_tokens_cny,
                coverage_rate_cny: summary.coverage_rate_cny,
                display_model_name,
                rows,
            })
        })
        .collect::<Result<Vec<_>, UsageError>>()?;
    groups.sort_by_key(|group| (std::cmp::Reverse(group.token_usage), group.key.clone()));

    Ok(UsageGroupedCosts {
        group_by,
        groups,
        pricing: pricing_status,
        fx_rate: Some(fx.rate_text),
        fx_fetched_at: fx.fetched_at,
        fx_source: Some(fx.source.to_string()),
        fx_fallback: fx.fallback,
    })
}

/// 费用时序投影的单个单元累加器。**先按原身份计价，再按 `(展示桶, 组槽)` 定点累加**；
/// USD/CNY 各自独立，金额不在中间格式化，不拿展示串或 Token 乘某条单价。
#[derive(Default, Clone)]
struct TrendCellAcc {
    has_samples: bool,
    token_usage: i64,
    usd: CurrencyAcc,
    cny: CurrencyAcc,
}

impl TrendCellAcc {
    /// 把一条已计价行累加进本单元（checked；不格式化、不查库）。
    fn add(&mut self, calculated: &RowCalc) -> Result<(), UsageError> {
        self.has_samples = true;
        self.token_usage = add_signed(self.token_usage, calculated.token_usage, "trend token")?;
        accumulate_currency(
            &mut self.usd,
            &calculated.estimate_usd,
            calculated.pricing.usd.converted,
            calculated.pricing.time_slot.is_some(),
        )?;
        accumulate_currency(
            &mut self.cny,
            &calculated.estimate_cny,
            calculated.pricing.cny.converted,
            calculated.pricing.time_slot.is_some(),
        )?;
        Ok(())
    }

    fn finish(&self) -> Result<CostTrendValue, UsageError> {
        let currency = |acc: &CurrencyAcc| -> Result<CostTrendCurrency, UsageError> {
            // 金额只在有已计价 Token 时输出（免费价 ⇒ "0"，全缺价 ⇒ null）。
            let amount = (acc.priced_tokens > 0).then(|| usd_string(acc.amount_scaled));
            // 覆盖率的分子（已计价 Token）与分母（本单元规范 Token）必须可比：
            // 净更正等异常会让 priced > total，此时覆盖率不可证（null），不能报 200%；
            // 已计价金额照常保留，不伪造退款/负估价。
            let comparable = self.token_usage >= 0 && acc.priced_tokens <= self.token_usage;
            let (unpriced, coverage, status) = if comparable {
                (
                    self.token_usage - acc.priced_tokens,
                    coverage_of(self.token_usage, acc.priced_tokens),
                    cost_status_of(self.token_usage, acc.priced_tokens),
                )
            } else {
                (
                    0,
                    None,
                    if amount.is_some() {
                        // 有已估价分量但分母不可比：Partial（不是「未估价却有金额」的矛盾态）。
                        CostStatus::Partial
                    } else {
                        CostStatus::Unpriced
                    },
                )
            };
            Ok(CostTrendCurrency {
                amount,
                priced_tokens: acc.priced_tokens,
                unpriced_tokens: unpriced,
                coverage_rate: coverage,
                status,
                converted: acc.any_converted,
            })
        };
        Ok(CostTrendValue {
            has_samples: self.has_samples,
            token_usage: self.token_usage,
            usd: currency(&self.usd)?,
            cny: currency(&self.cny)?,
        })
    }
}

/// 费用时序投影（Task 3）：一次取数 + 一次配置加载，**不逐桶/逐组查库**。
///
/// 取数与计价完全复用 [`cost_snapshot_by_project_with_conn`] 与 [`calculate_row`]（含
/// Detail/Daily 覆盖判定、分时小时粒度、dsh output-only 与双币定点计价），只把结果按
/// `resolved.cur.keys` 的展示桶与 `distribution_slot` 的稳定组键聚合，供图表与下表对账。
/// 不改旧 `costs_with_conn`/CSV/分组费用与账本。
#[allow(clippy::too_many_arguments)]
fn cost_trend_of(
    cur: &crate::services::usage::range::TimeBuckets,
    view: CostTrendView,
    attributed: Vec<AttributedRow>,
    provenance: Option<CostBucketProvenance>,
    resolved_granularity: RangeGranularity,
    effective_granularity: RangeGranularity,
    config: &BillingConfig,
    resolver: &ChannelResolver<'_>,
    catalog: Option<&(String, i64, Arc<PriceCatalog>)>,
    overrides: &BTreeMap<String, EffectiveOverride>,
    native: &NativePrices,
    fx: &FxRate,
    model_config: &RowConfigIndex,
    auto_cache: &mut HashMap<String, AutoMatch>,
) -> Result<UsageCostTrend, UsageError> {
    let display_granularity = match resolved_granularity {
        RangeGranularity::Hour => UsageGranularity::Hour,
        RangeGranularity::Day => UsageGranularity::Day,
    };
    let pricing_granularity = match effective_granularity {
        RangeGranularity::Hour => UsageGranularity::Hour,
        RangeGranularity::Day => UsageGranularity::Day,
    };

    // 桶键去重（首次顺序）：DST 重复本地小时键只算一次；空桶保留。
    let mut bucket_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut bucket_labels: Vec<String> = Vec::with_capacity(cur.keys.len());
    for key in &cur.keys {
        if bucket_index.contains_key(key) {
            continue;
        }
        let label = match cur.granularity {
            RangeGranularity::Hour => hour_label(key),
            RangeGranularity::Day => day_label(key),
        };
        bucket_index.insert(key.clone(), bucket_labels.len());
        bucket_labels.push(label);
    }
    let bucket_count = bucket_labels.len();

    let group_by = match view {
        CostTrendView::Tool => DistributionGroup::Tool,
        CostTrendView::BillingProfile => DistributionGroup::BillingProfile,
        CostTrendView::Model => DistributionGroup::Model,
        // 全部不分组：无系列，只有一个汇总单元。
        CostTrendView::Total => DistributionGroup::Model,
    };
    let with_series = view != CostTrendView::Total;

    struct TrendSeriesAcc {
        slot: DistributionSlot,
        model_ids: BTreeSet<String>,
        source_ids: BTreeSet<String>,
        observed_providers: BTreeSet<String>,
        has_empty_provider: bool,
        total: TrendCellAcc,
        buckets: Vec<TrendCellAcc>,
    }

    let mut series_accs: Vec<TrendSeriesAcc> = Vec::new();
    let mut series_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_acc = TrendCellAcc::default();
    let mut bucket_accs: Vec<TrendCellAcc> = vec![TrendCellAcc::default(); bucket_count];
    let mut no_usable_hours = false;
    let mut unplaceable_tokens = 0i64;
    let mut daily_fallback = false;

    for attributed_row in attributed {
        let calculated = calculate_row(
            attributed_row,
            effective_granularity,
            provenance.unwrap_or(CostBucketProvenance::Detail),
            config,
            resolver,
            catalog,
            overrides,
            native,
            fx,
            model_config,
            auto_cache,
        )?;
        let bucket_key = calculated.attributed.row.bucket_key.as_str();
        // 日档整窗回退（低谷价 + timePriceDailyFallback）显式标记。
        if calculated.pricing.time_slot == Some(TimeSlot::DailyFallback) {
            daily_fallback = true;
        }
        // 分时按小时计价但账本行只有日键（dsh 补录等，hour_key == day_key）：
        // 没有真实小时证据，峰谷判定只能是日档假设 ⇒ 显式标记降级，
        // 不能把这条按低谷价估价的金额伪称「已知小时」。
        if effective_granularity == RangeGranularity::Hour
            && !bucket_key.contains('T')
            && calculated.pricing.time_slot.is_some()
        {
            daily_fallback = true;
        }
        // 展示桶键可能比计价桶更粗（分时按小时计价、展示按日）：
        // 用账本日键把小时行归到所属展示日，不拿客户端时区或日汇总反推小时。
        let projection_key = if resolved_granularity == RangeGranularity::Day
            && effective_granularity == RangeGranularity::Hour
        {
            calculated
                .attributed
                .row
                .bucket_key
                .chars()
                .take(10)
                .collect::<String>()
        } else {
            calculated.attributed.row.bucket_key.clone()
        };
        let Some(&position) = bucket_index.get(&projection_key) else {
            // 日键补录（dsh）/脏数据等无法证明落桶的行：如实记账，不向任何柱补差。
            unplaceable_tokens = add_signed(
                unplaceable_tokens,
                calculated.token_usage,
                "cost trend unplaceable tokens",
            )?;
            if effective_granularity == RangeGranularity::Hour {
                no_usable_hours = true;
            }
            continue;
        };

        let series_position = if with_series {
            let slot = distribution_slot(
                group_by,
                &calculated.attributed,
                resolver,
                Some(&calculated.channel),
                model_config,
            );
            let index = if let Some(&index) = series_index.get(&slot.key) {
                index
            } else {
                let index = series_accs.len();
                series_index.insert(slot.key.clone(), index);
                series_accs.push(TrendSeriesAcc {
                    slot,
                    model_ids: BTreeSet::new(),
                    source_ids: BTreeSet::new(),
                    observed_providers: BTreeSet::new(),
                    has_empty_provider: false,
                    total: TrendCellAcc::default(),
                    buckets: vec![TrendCellAcc::default(); bucket_count],
                });
                index
            };
            Some(index)
        } else {
            None
        };

        if let Some(index) = series_position {
            let acc = &mut series_accs[index];
            if acc.slot.display_model_name.is_some() {
                acc.model_ids
                    .insert(calculated.attributed.identity.model_id.clone());
            }
            // 与四维父组同规则：别名先到、原生同名 Provider 后到时，组的
            // channelKind 由 Provider 定调（不随首行证据漂移）。
            if acc.slot.channel_kind == Some(ChannelKind::Alias)
                && calculated.channel.kind == ChannelKind::Provider
            {
                acc.slot.channel_kind = Some(ChannelKind::Provider);
            }
            acc.source_ids
                .insert(calculated.attributed.identity.source_id.db_id().to_string());
            match calculated.attributed.identity.observed_provider.as_deref() {
                Some(observed) if !observed.is_empty() => {
                    acc.observed_providers.insert(observed.to_string());
                }
                _ => acc.has_empty_provider = true,
            }
        }

        // 同一行定点累加进三处：窗口全集、所属展示桶、所属组（组再按桶展开）。
        // 三处各自独立 checked 累加，不借用彼此金额、不格式化中间结果。
        total_acc.add(&calculated)?;
        bucket_accs[position].add(&calculated)?;
        if let Some(index) = series_position {
            series_accs[index].total.add(&calculated)?;
            series_accs[index].buckets[position].add(&calculated)?;
        }
    }

    let total = total_acc.finish()?;
    let buckets = bucket_labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            let key = cur
                .keys
                .iter()
                .find(|key| bucket_index.get(key.as_str()) == Some(&index))
                .cloned()
                .unwrap_or_default();
            Ok(CostTrendBucket {
                key,
                label,
                total: bucket_accs[index].finish()?,
            })
        })
        .collect::<Result<Vec<_>, UsageError>>()?;

    let mut series: Vec<CostTrendSeries> = series_accs
        .into_iter()
        .map(|acc| {
            let slot = acc.slot;
            let observed_providers: Vec<String> = acc.observed_providers.into_iter().collect();
            let observed_provider = (!acc.has_empty_provider && observed_providers.len() == 1)
                .then(|| observed_providers[0].clone());
            let source_ids = acc
                .source_ids
                .iter()
                .filter_map(|source| {
                    UsageSourceId::ALL
                        .into_iter()
                        .find(|candidate| candidate.db_id() == source)
                })
                .collect();
            Ok(CostTrendSeries {
                key: slot.key.clone(),
                label: slot.label,
                source_ids,
                billing_profile_id: slot.profile,
                attribution_kind: slot.kind,
                channel_key: slot.channel_key,
                channel_kind: slot.channel_kind,
                display_provider: slot.display_provider,
                observed_provider,
                observed_providers,
                has_empty_provider: acc.has_empty_provider,
                model_id: slot.model_id.filter(|_| acc.model_ids.len() <= 1),
                model_ids: acc.model_ids.into_iter().collect(),
                display_model_name: slot.display_model_name,
                total: acc.total.finish()?,
                values: acc
                    .buckets
                    .iter()
                    .map(TrendCellAcc::finish)
                    .collect::<Result<Vec<_>, UsageError>>()?,
            })
        })
        .collect::<Result<Vec<_>, UsageError>>()?;
    // 按窗口 USD 定点金额降序、key 升序（前端按所选币种重排；这里不按展示舍入）。
    series.sort_by(|a, b| {
        let amount = |value: &CostTrendValue| -> i128 {
            value
                .usd
                .amount
                .as_deref()
                .map(|text| {
                    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
                    let scaled = whole.parse::<i128>().unwrap_or(0) * 1_000_000_000_000_000;
                    let mut fraction = fraction.to_string();
                    while fraction.len() < 15 {
                        fraction.push('0');
                    }
                    scaled + fraction.parse::<i128>().unwrap_or(0)
                })
                .unwrap_or(0)
        };
        amount(&b.total)
            .cmp(&amount(&a.total))
            .then_with(|| a.key.cmp(&b.key))
    });

    let state = if provenance.is_none() {
        CostTrendState::Closed
    } else if total.has_samples {
        CostTrendState::HasSamples
    } else {
        CostTrendState::Empty
    };

    // 关闭态：不造桶骨架，返回纯空形状（与 grouped_trend 的禁用态一致）。
    let (buckets, series) = if provenance.is_none() {
        (Vec::new(), Vec::new())
    } else {
        (buckets, series)
    };

    Ok(UsageCostTrend {
        view,
        granularity: display_granularity,
        pricing_granularity,
        provenance: provenance.map(|value| match value {
            CostBucketProvenance::Detail => CostTrendProvenance::Detail,
            CostBucketProvenance::Daily => CostTrendProvenance::Daily,
        }),
        state,
        buckets,
        series,
        total,
        no_usable_hours,
        unplaceable_tokens,
        daily_fallback,
        // 由调用方填价格状态/汇率元数据（同一快照，避免重复读取）。
        pricing: crate::services::usage::v2::model::PricingStatus {
            enabled: true,
            snapshot_id: None,
            fetched_at: None,
            stale: false,
            refreshing: false,
            last_error: None,
            fx_rate: None,
            fx_fetched_at: None,
            fx_source: None,
            fx_fallback: false,
        },
        fx_rate: Some(fx.rate_text.clone()),
        fx_fetched_at: fx.fetched_at,
        fx_source: Some(fx.source.to_string()),
        fx_fallback: fx.fallback,
    })
}

/// 费用时序投影的本地只读入口（连接注入）。
///
/// 一次按窗口取数（`cost_snapshot_by_project_with_conn`）+ 一次配置/快照/汇率加载，
/// 按展示桶投影双币定点金额与覆盖；不触发采集、联网或写库，不改旧费用查询与 CSV。
pub fn cost_trend_with_conn(
    conn: &Connection,
    range: &UsageRange,
    view: CostTrendView,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageCostTrend, UsageError> {
    let pricing_status = pricing::status_with_conn(conn, now_ms)?;
    let enabled = crate::services::usage::settings::load_from_conn(conn).enabled;
    let resolved = resolve_range(range, now_ms)?;
    let config = billing::load_with_conn(conn)?;
    let aliases = channel::load_with_conn(conn)?;
    let resolver = ChannelResolver::new(&config, &aliases);
    let catalog = pricing::load_active_catalog_with_conn(conn)?;
    let snapshot_id = catalog.as_ref().map(|(id, _, _)| id.as_str());
    let native = NativePrices::load_with_conn(conn, snapshot_id)?;
    let fx = resolve_fx_with_conn(conn, snapshot_id, fallback_rate)?;
    let overrides = pricing::load_effective_overrides_with_conn(conn)?;
    let model_config = RowConfigIndex::load_with_conn(conn)?;
    let mut auto_cache: HashMap<String, AutoMatch> = HashMap::new();

    // 关闭态：不取账本、不造桶，但保留价格/汇率元数据与窗口粒度。
    let (attributed, provenance) = if enabled {
        let (rows, prov, _) = cost_snapshot_by_project_with_conn(conn, range, now_ms)?;
        (rows, Some(prov))
    } else {
        (Vec::new(), None)
    };
    let effective_granularity = if resolved.cur.granularity == RangeGranularity::Day
        && provenance == Some(CostBucketProvenance::Detail)
        && pricing::has_time_price_rules_with_conn(conn)?
    {
        RangeGranularity::Hour
    } else {
        resolved.cur.granularity
    };

    let mut trend = cost_trend_of(
        &resolved.cur,
        view,
        attributed,
        provenance,
        resolved.cur.granularity,
        effective_granularity,
        &config,
        &resolver,
        catalog.as_ref(),
        &overrides,
        &native,
        &fx,
        &model_config,
        &mut auto_cache,
    )?;
    trend.pricing = pricing_status;
    Ok(trend)
}

/// 新明细的计价上下文隔离键：**实际生效费率**（USD/CNY 各自四分量）、
/// 换算来源标记、分时时段、快照与参考价、覆盖标记与归一化模型。
///
/// 不复用旧 `row_key`：旧键不含 `time_slot`（峰谷两笔同参考价会合并，导致
/// 无法区分峰谷的实际费率），也不区分 USD/CNY 费率来源（原生/换算）。
/// 长度前缀 `join_key` 保证无碰撞；费率取 `i128` 十进制文本。
fn pricing_context_key(calculated: &RowCalc) -> String {
    let rates = |values: [Option<i128>; 4]| -> String {
        values
            .iter()
            .map(|value| value.map(|value| value.to_string()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(",")
    };
    let converted = |values: [bool; 4]| -> String {
        values
            .iter()
            .map(|value| if *value { "1" } else { "0" })
            .collect::<String>()
    };
    let reference = calculated
        .pricing
        .reference
        .as_ref()
        .map(|reference| format!("{}::{}", reference.provider_id, reference.model_id))
        .unwrap_or_default();
    // 已解析渠道身份（参考旧 row_key composite）：channel key 与绑定 profile 必须
    // 进隔离键，不能以展示 label 代替；未指定/可能混合额外保留工具/原始 provider 上下文。
    let (context_source, context_provider) = match calculated.channel.kind {
        ChannelKind::Unassigned | ChannelKind::Ambiguous => (
            calculated.attributed.identity.source_id.db_id(),
            calculated
                .attributed
                .identity
                .observed_provider
                .as_deref()
                .unwrap_or(""),
        ),
        ChannelKind::BillingProfile | ChannelKind::Alias | ChannelKind::Provider => ("", ""),
    };
    join_key(&[
        calculated.channel.key.as_str(),
        calculated
            .channel
            .billing_profile_id
            .as_deref()
            .unwrap_or(""),
        context_source,
        context_provider,
        calculated.attributed.identity.source_id.db_id(),
        calculated
            .attributed
            .identity
            .observed_provider
            .as_deref()
            .unwrap_or(""),
        calculated.attributed.identity.model_id.as_str(),
        rates(calculated.pricing.usd.rates).as_str(),
        converted(calculated.pricing.usd.converted).as_str(),
        rates(calculated.pricing.cny.rates).as_str(),
        converted(calculated.pricing.cny.converted).as_str(),
        match calculated.pricing.time_slot {
            Some(TimeSlot::Peak) => "peak",
            Some(TimeSlot::Offpeak) => "offpeak",
            Some(TimeSlot::DailyFallback) => "dailyFallback",
            None => "none",
        },
        basis_str(calculated.pricing.basis),
        calculated.pricing.snapshot_id.as_deref().unwrap_or(""),
        reference.as_str(),
        if calculated.pricing.price_override {
            "1"
        } else {
            "0"
        },
        calculated
            .pricing
            .normalized_model_id
            .as_deref()
            .unwrap_or(""),
    ])
}

/// 工具/项目维的组内归因折叠（与分布/趋势同语义）：
/// 全部用户指派且唯一 profile ⇒ userAssigned；否则含 ambiguous ⇒ ambiguous；否则 unknown。
fn fold_attributions(
    attributions: &[crate::services::usage::v2::model::Attribution],
) -> (Option<String>, AttributionKind) {
    let all_assigned = !attributions.is_empty()
        && attributions
            .iter()
            .all(|attribution| attribution.attribution_kind == AttributionKind::UserAssigned);
    if all_assigned {
        let mut profiles: Vec<&str> = attributions
            .iter()
            .filter_map(|attribution| attribution.billing_profile_id.as_deref())
            .collect();
        profiles.sort_unstable();
        profiles.dedup();
        if profiles.len() == 1 {
            return (
                profiles.first().map(|id| (*id).to_string()),
                AttributionKind::UserAssigned,
            );
        }
        return (None, AttributionKind::Ambiguous);
    }
    if attributions
        .iter()
        .any(|attribution| attribution.attribution_kind == AttributionKind::Ambiguous)
    {
        return (None, AttributionKind::Ambiguous);
    }
    (None, AttributionKind::Unknown)
}

/// 父组摘要（不使用 [`finish_cost_row`]）：USD 与 CNY 两个币种**各自**收敛
/// 定点金额、已计价/缺价 Token、状态、覆盖率与换算标记。
///
/// 为什么不能复用 `finish_cost_row`：它要求同一分量在 USD/CNY 下 token 数一致，
/// 而原生人民币价可能缺某个分量（例：CNY 缺 cacheWrite 价）——逐行组件
/// 本来允许两侧 token 集合不同，父组汇总不能因此让整组失败。
struct ParentGroupSummary {
    key: String,
    source_ids: Vec<UsageSourceId>,
    observed_providers: Vec<String>,
    has_empty_provider: bool,
    display_model_name: Option<String>,
    token_usage: i64,
    cache_hit_rate: Option<f64>,
    estimated_usd: Option<String>,
    estimated_cny: Option<String>,
    usd_converted: bool,
    cny_converted: bool,
    status: CostStatus,
    status_cny: CostStatus,
    priced_tokens: i64,
    unpriced_tokens: i64,
    coverage_rate: Option<f64>,
    priced_tokens_cny: i64,
    unpriced_tokens_cny: i64,
    coverage_rate_cny: Option<f64>,
}

fn finish_parent_group(group: &GroupAcc) -> Result<ParentGroupSummary, UsageError> {
    let usd = &group.usd;
    let cny = &group.cny;
    let usd_unpriced = group
        .token_usage
        .checked_sub(usd.priced_tokens)
        .ok_or_else(|| internal("cost query: unpriced token overflow"))?;
    let cny_unpriced = group
        .token_usage
        .checked_sub(cny.priced_tokens)
        .ok_or_else(|| internal("cost query: unpriced token overflow"))?;
    if usd_unpriced < 0 || cny_unpriced < 0 {
        return Err(internal("cost query: priced tokens exceed total"));
    }
    let display_model_name = (group.display_model_names.len() == 1)
        .then(|| group.display_model_names.iter().next().cloned())
        .flatten();
    Ok(ParentGroupSummary {
        key: group.key.clone(),
        source_ids: group
            .source_ids
            .iter()
            .filter_map(|source| {
                UsageSourceId::ALL
                    .into_iter()
                    .find(|candidate| candidate.db_id() == source)
            })
            .collect(),
        observed_providers: group.observed_providers.iter().cloned().collect(),
        has_empty_provider: group.has_empty_provider,
        display_model_name,
        token_usage: group.token_usage,
        cache_hit_rate: (group.request_total > 0 && !group.cache_read_incomplete)
            .then(|| group.cache_read as f64 / group.request_total as f64),
        estimated_usd: (usd.priced_tokens > 0).then(|| usd_string(usd.amount_scaled)),
        estimated_cny: (cny.priced_tokens > 0).then(|| cny_string(cny.amount_scaled)),
        usd_converted: usd.any_converted,
        cny_converted: cny.any_converted,
        status: cost_status_of(group.token_usage, usd.priced_tokens),
        status_cny: cost_status_of(group.token_usage, cny.priced_tokens),
        priced_tokens: usd.priced_tokens,
        unpriced_tokens: usd_unpriced,
        coverage_rate: coverage_of(group.token_usage, usd.priced_tokens),
        priced_tokens_cny: cny.priced_tokens,
        unpriced_tokens_cny: cny_unpriced,
        coverage_rate_cny: coverage_of(group.token_usage, cny.priced_tokens),
    })
}

/// 分组费用的父组累加器：展示槽 + 窗口总量 + 按原始计价上下文的明细组 + 归因证据。
struct ParentCostAcc {
    slot: DistributionSlot,
    group_by: DistributionGroup,
    attributions: Vec<crate::services::usage::v2::model::Attribution>,
    total: GroupAcc,
    details: BTreeMap<String, GroupAcc>,
}

impl ParentCostAcc {
    /// 父组累加器以**首条成员**的身份/计价证据为种子；后续成员由 `accumulate_into_group`
    /// 累加 Token/金额/覆盖，展示身份字段以分组槽为准。
    fn from_slot(slot: &DistributionSlot, group_by: DistributionGroup, seed: &RowCalc) -> Self {
        let mut total = GroupAcc {
            key: String::new(),
            identity: seed.attributed.identity.clone(),
            source_ids: BTreeSet::new(),
            billing_profile_id: slot.profile.clone(),
            attribution_kind: slot.kind,
            channel_key: slot.channel_key.clone().unwrap_or_default(),
            channel_kind: slot.channel_kind.unwrap_or(ChannelKind::Unassigned),
            display_provider: slot.display_provider.clone(),
            observed_providers: BTreeSet::new(),
            has_empty_provider: false,
            normalized_model_id: None,
            release_date: None,
            price_override: false,
            time_rule_seen: false,
            time_peak_tokens: 0,
            time_offpeak_tokens: 0,
            time_fallback_tokens: 0,
            display_model_names: BTreeSet::new(),
            token_usage: 0,
            request_total: 0,
            cache_read: 0,
            cache_read_incomplete: false,
            usd: CurrencyAcc::default(),
            cny: CurrencyAcc::default(),
            reasons: BTreeSet::new(),
            reference: None,
            snapshot_id: None,
            basis: PricingBasis::Insufficient,
            price_updated_at: None,
        };
        // 父组 key 由槽决定；`finish_cost_row` 输出时直接使用它。
        total.key = slot.key.clone();
        Self {
            slot: slot.clone(),
            group_by,
            attributions: Vec::new(),
            total,
            details: BTreeMap::new(),
        }
    }
}

fn coverage_of(token_usage: i64, priced_tokens: i64) -> Option<f64> {
    (token_usage > 0).then(|| priced_tokens as f64 / token_usage as f64)
}

fn cost_status_of(token_usage: i64, priced_tokens: i64) -> CostStatus {
    if token_usage > 0 && priced_tokens == token_usage {
        CostStatus::Priced
    } else if priced_tokens > 0 && priced_tokens < token_usage {
        CostStatus::Partial
    } else {
        CostStatus::Unpriced
    }
}

fn csv_cell(value: &str) -> String {
    let needs_neutralizing = matches!(
        value.chars().next(),
        Some('=' | '+' | '-' | '@' | '\t' | '\r' | '\n')
    );
    let value = if needs_neutralizing {
        format!("'{value}")
    } else {
        value.to_string()
    };
    format!("\"{}\"", value.replace('"', "\"\""))
}

pub fn cost_csv_with_conn(
    conn: &Connection,
    range: &UsageRange,
    now_ms: i64,
) -> Result<String, UsageError> {
    let costs = costs_with_conn(conn, range, now_ms, None)?;
    let config = billing::load_with_conn(conn)?;
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for row in &costs.rows {
        let profile_name = row
            .billing_profile_id
            .as_deref()
            .and_then(|id| config.profiles.iter().find(|profile| profile.id == id))
            .map(|profile| profile.name.clone())
            .unwrap_or_default();
        let source_ids = row
            .source_ids
            .iter()
            .map(|source| source.db_id())
            .collect::<Vec<_>>()
            .join(",");
        let (pricing_provider, pricing_model) = row
            .pricing_reference
            .as_ref()
            .map(|reference| (reference.provider_id.as_str(), reference.model_id.as_str()))
            .unwrap_or(("", ""));
        // 单值证据列只在「恰好一个非空 provider 且无未标注行」时填写；
        // 完整证据仍由 `observedProviders` 字段（非 CSV 列）承载。
        let observed_provider = if row.has_empty_provider || row.observed_providers.len() != 1 {
            String::new()
        } else {
            row.observed_providers[0].clone()
        };
        let cells = [
            row.billing_profile_id.clone().unwrap_or_default(),
            profile_name,
            source_ids,
            observed_provider,
            row.identity.model_id.clone(),
            kind_str(row.attribution_kind).to_string(),
            row.token_usage.to_string(),
            row.estimated_usd.clone().unwrap_or_default(),
            status_str(row.status).to_string(),
            row.priced_tokens.to_string(),
            row.unpriced_tokens.to_string(),
            row.coverage_rate
                .map(|rate| format!("{rate:.6}"))
                .unwrap_or_default(),
            pricing_provider.to_string(),
            pricing_model.to_string(),
            row.pricing_snapshot_id.clone().unwrap_or_default(),
            basis_str(row.pricing_basis).to_string(),
            row.price_updated_at
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.channel_key.clone(),
            channel_kind_str(row.channel_kind).to_string(),
            row.display_provider.clone().unwrap_or_default(),
            row.normalized_model_id.clone().unwrap_or_default(),
            row.pricing_release_date.clone().unwrap_or_default(),
            row.price_override.to_string(),
            row.price_rule_kind.as_str().to_string(),
            row.display_model_name.clone().unwrap_or_default(),
        ];
        out.push_str(
            &cells
                .iter()
                .map(|cell| csv_cell(cell))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }
    Ok(out)
}

// ── 生产入口（IPC 用）：只取 DB 锁，业务走 `*_with_conn` ─────────────────────

fn poisoned() -> UsageError {
    UsageError::new("usage-db-failed", "db poisoned lock")
}

pub fn costs(
    range: &UsageRange,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageCosts, UsageError> {
    let conn = DB.lock().map_err(|_| poisoned())?;
    costs_with_conn(&conn, range, now_ms, fallback_rate)
}

/// 四维分组费用的生产入口（Task 2；IPC 注册归 Task 3）：只取 DB 锁，
/// 业务走 [`grouped_costs_with_conn`]。
pub fn grouped_costs(
    range: &UsageRange,
    group_by: DistributionGroup,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageGroupedCosts, UsageError> {
    let conn = DB.lock().map_err(|_| poisoned())?;
    grouped_costs_with_conn(&conn, range, group_by, now_ms, fallback_rate)
}

pub fn cost_csv(range: &UsageRange, now_ms: i64) -> Result<String, UsageError> {
    let conn = DB.lock().map_err(|_| poisoned())?;
    cost_csv_with_conn(&conn, range, now_ms)
}

/// 费用时序的生产入口（IPC 用 Task 4）：只取 DB 锁，业务走 [`cost_trend_with_conn`]。
pub fn cost_trend(
    range: &UsageRange,
    view: CostTrendView,
    now_ms: i64,
    fallback_rate: Option<&str>,
) -> Result<UsageCostTrend, UsageError> {
    let conn = DB.lock().map_err(|_| poisoned())?;
    cost_trend_with_conn(&conn, range, view, now_ms, fallback_rate)
}

// ==== usage 自省锁：以下为排除区（测试代码），勿删勿复制 ====
#[cfg(test)]
mod tests {
    use super::*;

    fn channel(key: &str, kind: ChannelKind) -> ResolvedChannel {
        ResolvedChannel {
            key: key.to_string(),
            kind,
            display_provider: None,
            billing_profile_id: None,
        }
    }

    #[test]
    fn row_key_separates_pricing_basis_and_snapshot() {
        let identity = IdentityKey {
            source_id: UsageSourceId::Codex,
            observed_provider: None,
            model_id: "m".to_string(),
        };
        let bp = channel("bp:A", ChannelKind::BillingProfile);
        let base = row_key(
            &bp,
            &identity,
            None,
            None,
            PricingBasis::BaseCurrent,
            Some("snap:1"),
            false,
        );
        let insufficient = row_key(
            &bp,
            &identity,
            None,
            None,
            PricingBasis::Insufficient,
            Some("snap:1"),
            false,
        );
        let other_snapshot = row_key(
            &bp,
            &identity,
            None,
            None,
            PricingBasis::BaseCurrent,
            Some("snap:2"),
            false,
        );
        assert_ne!(base, insufficient, "同 key 不同 pricingBasis 不得合并");
        assert_ne!(base, other_snapshot, "不同快照不得合并");
    }

    #[test]
    fn row_key_only_adds_tool_context_for_unassigned_and_ambiguous() {
        let codex = IdentityKey {
            source_id: UsageSourceId::Codex,
            observed_provider: None,
            model_id: "m".to_string(),
        };
        let claude = IdentityKey {
            source_id: UsageSourceId::Claude,
            observed_provider: None,
            model_id: "m".to_string(),
        };
        let provider = channel("provider:openai", ChannelKind::Provider);
        assert_eq!(
            row_key(
                &provider,
                &codex,
                None,
                None,
                PricingBasis::Insufficient,
                None,
                false
            ),
            row_key(
                &provider,
                &claude,
                None,
                None,
                PricingBasis::Insufficient,
                None,
                false
            ),
            "明确渠道跨工具必须合并"
        );
        let unassigned = channel("unassigned", ChannelKind::Unassigned);
        assert_ne!(
            row_key(
                &unassigned,
                &codex,
                None,
                None,
                PricingBasis::Insufficient,
                None,
                false
            ),
            row_key(
                &unassigned,
                &claude,
                None,
                None,
                PricingBasis::Insufficient,
                None,
                false
            ),
            "未指定渠道必须保留工具上下文"
        );
    }
}
// ==== usage 自省锁：排除区结束，勿删勿复制 ====
