use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use rusqlite::{params_from_iter, Connection};
use serde::Serialize;

use crate::model::display_model;
use crate::pricing::{ModelPrice, PriceBook, TokenSlice};

/// Per-query local memoization over `PriceBook` to avoid taking the book's
/// `RwLock` on every row in tight aggregation loops.
struct PriceResolver<'a> {
    book: &'a PriceBook,
    cache: HashMap<String, Option<ModelPrice>>,
}

impl<'a> PriceResolver<'a> {
    fn new(book: &'a PriceBook) -> Self {
        Self {
            book,
            cache: HashMap::new(),
        }
    }

    fn lookup(&mut self, model: &str) -> Option<&ModelPrice> {
        if !self.cache.contains_key(model) {
            let resolved = self.book.lookup(model);
            self.cache.insert(model.to_string(), resolved);
        }
        self.cache.get(model).and_then(|v| v.as_ref())
    }

    fn cost_and_savings(&mut self, model: &str, tokens: TokenSlice) -> Option<(f64, f64)> {
        let p = self.lookup(model)?;
        Some((p.cost_usd(tokens), p.cache_savings_usd(tokens)))
    }

    fn row_cost(&mut self, model: &str, min_context_tokens: i64, tokens: TokenSlice) -> Option<f64> {
        let p = self.lookup(model)?;
        Some(if min_context_tokens > 0 {
            p.tier_cost_delta_usd(min_context_tokens, tokens)
        } else {
            p.cost_usd(tokens)
        })
    }
}

fn wanted_models(models: &[String]) -> Option<HashSet<String>> {
    if models.is_empty() {
        return None;
    }
    Some(
        models
            .iter()
            .map(|m| display_model(m).to_ascii_lowercase())
            .collect(),
    )
}

fn model_matches(wanted: &Option<HashSet<String>>, display_name: &str) -> bool {
    match wanted {
        None => true,
        Some(set) => set.contains(&display_name.to_ascii_lowercase()),
    }
}

#[derive(Debug, Clone)]
pub struct QueryFilter {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub host_id: Option<String>,
    pub sources: Vec<String>,
    pub models: Vec<String>,
    pub projects: Vec<String>,
    pub hide_projects: bool,
    /// Display timezone offset east of UTC in minutes (e.g. +480 for CST).
    /// Aligns daily series bins and calendar cells with UI drill-down day bounds.
    pub tz_offset_minutes: i32,
}

impl QueryFilter {
    pub fn from_params(
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
        host: Option<String>,
        source: Option<String>,
        model: Option<String>,
        project: Option<String>,
        hide_projects: bool,
    ) -> Self {
        let to = to.unwrap_or_else(Utc::now);
        let from = from.unwrap_or(to - Duration::days(7));
        Self {
            from,
            to,
            host_id: host.filter(|s| !s.is_empty() && s != "all"),
            sources: split_csv(source),
            models: split_csv(model),
            projects: split_csv(project),
            hide_projects,
            tz_offset_minutes: 0,
        }
    }

    pub fn with_tz_offset(mut self, minutes: Option<i32>) -> Self {
        self.tz_offset_minutes = minutes.unwrap_or(0).clamp(-840, 840);
        self
    }

    fn use_rollups(&self) -> bool {
        (self.to - self.from) > Duration::days(2)
    }

    /// Whole UTC days inside `[from, to)` that `daily_rollups` can answer, as
    /// half-open `[first, end)`. Whatever is left on either edge (a window
    /// starting or ending mid-day) is read from `usage_buckets`, so no bucket
    /// outside the window is ever counted. None when no whole day fits.
    fn full_rollup_days(&self) -> Option<(NaiveDate, NaiveDate)> {
        let first = ceil_day(self.from);
        let end = self.to.date_naive();
        (first < end).then_some((first, end))
    }
}

/// First UTC midnight at or after `t`, as a date.
fn ceil_day(t: DateTime<Utc>) -> NaiveDate {
    let d = t.date_naive();
    if t.time() == NaiveTime::MIN {
        d
    } else {
        d.succ_opt().unwrap_or(d)
    }
}

fn day_start(d: NaiveDate) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(d.and_time(NaiveTime::MIN), Utc)
}

fn split_csv(v: Option<String>) -> Vec<String> {
    v.unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TokenTotals {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub reasoning: i64,
    pub total: i64,
}

impl TokenTotals {
    fn add_row(&mut self, r: &TokenRow) {
        self.input += r.input;
        self.output += r.output;
        self.cache_read += r.cache_read;
        self.cache_creation += r.cache_write;
        self.reasoning += r.reasoning;
        self.total += r.total;
    }
}

#[derive(Debug, Clone)]
struct TokenRow {
    host_id: String,
    source: String,
    /// Folded display name for grouping and filters.
    model: String,
    /// Raw ingested slug; pricing reads this only.
    billed_model: String,
    project: String,
    /// `0` for base rows; `> 0` for sparse tier-surcharge delta rows (`total == 0`).
    min_context_tokens: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    reasoning: i64,
    total: i64,
}

fn token_slice(r: &TokenRow) -> TokenSlice {
    TokenSlice {
        input: r.input,
        output: r.output,
        cache_read: r.cache_read,
        cache_write: r.cache_write,
        reasoning: r.reasoning,
    }
}

fn push_in(sql: &mut String, params: &mut Vec<String>, col: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    sql.push_str(" AND ");
    sql.push_str(col);
    sql.push_str(" IN (");
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            sql.push(',');
        }
        sql.push('?');
        params.push(v.clone());
    }
    sql.push(')');
}

fn scan_grouped_dims(conn: &Connection, f: &QueryFilter) -> Result<Vec<TokenRow>> {
    let mut rows = if let Some((first, end)) = f.full_rollup_days().filter(|_| f.use_rollups()) {
        let mut out = scan_table_grouped_dims(
            conn,
            f,
            "daily_rollups",
            "day",
            &first.to_string(),
            &end.to_string(),
        )?;
        let head_end = day_start(first);
        if f.from < head_end {
            out.extend(scan_table_grouped_dims(
                conn,
                f,
                "usage_buckets",
                "bucket_start",
                &f.from.to_rfc3339(),
                &head_end.to_rfc3339(),
            )?);
        }
        let tail_start = day_start(end);
        if tail_start < f.to {
            out.extend(scan_table_grouped_dims(
                conn,
                f,
                "usage_buckets",
                "bucket_start",
                &tail_start.to_rfc3339(),
                &f.to.to_rfc3339(),
            )?);
        }
        out
    } else {
        scan_table_grouped_dims(
            conn,
            f,
            "usage_buckets",
            "bucket_start",
            &f.from.to_rfc3339(),
            &f.to.to_rfc3339(),
        )?
    };
    rows.extend(scan_tier_dims(conn, f)?);
    Ok(rows)
}

fn scan_tier_dims(conn: &Connection, f: &QueryFilter) -> Result<Vec<TokenRow>> {
    let project_select = if f.hide_projects {
        "'unknown'"
    } else {
        "project"
    };
    let group_by = if f.hide_projects {
        "host_id, source, model, min_context_tokens"
    } else {
        "host_id, source, model, project, min_context_tokens"
    };
    let mut sql = format!(
        "SELECT host_id, source, model, {project_select}, min_context_tokens,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens)
         FROM usage_bucket_tiers WHERE bucket_start >= ? AND bucket_start < ?"
    );
    let mut params: Vec<String> = vec![f.from.to_rfc3339(), f.to.to_rfc3339()];
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(" GROUP BY ");
    sql.push_str(group_by);
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        let billed_model: String = r.get(2)?;
        Ok(TokenRow {
            host_id: r.get(0)?,
            source: r.get(1)?,
            model: display_model(&billed_model),
            billed_model,
            project: r.get(3)?,
            min_context_tokens: r.get(4)?,
            input: r.get(5)?,
            output: r.get(6)?,
            cache_read: r.get(7)?,
            cache_write: r.get(8)?,
            reasoning: r.get(9)?,
            total: 0,
        })
    })?;
    for row in iter {
        let r = row?;
        if model_matches(&wanted, &r.model) {
            out.push(r);
        }
    }
    Ok(out)
}

fn scan_table_grouped_dims(
    conn: &Connection,
    f: &QueryFilter,
    table: &str,
    time_col: &str,
    lo: &str,
    hi: &str,
) -> Result<Vec<TokenRow>> {
    let project_select = if f.hide_projects {
        "'unknown'"
    } else {
        "project"
    };
    let group_by = if f.hide_projects {
        "host_id, source, model"
    } else {
        "host_id, source, model, project"
    };
    let mut sql = format!(
        "SELECT host_id, source, model, {project_select},
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
         FROM {table} WHERE {time_col} >= ? AND {time_col} < ?"
    );
    let mut params: Vec<String> = vec![lo.to_string(), hi.to_string()];
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(" GROUP BY ");
    sql.push_str(group_by);
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        let billed_model: String = r.get(2)?;
        Ok(TokenRow {
            host_id: r.get(0)?,
            source: r.get(1)?,
            model: display_model(&billed_model),
            billed_model,
            project: r.get(3)?,
            min_context_tokens: 0,
            input: r.get(4)?,
            output: r.get(5)?,
            cache_read: r.get(6)?,
            cache_write: r.get(7)?,
            reasoning: r.get(8)?,
            total: r.get(9)?,
        })
    })?;
    for row in iter {
        let r = row?;
        if model_matches(&wanted, &r.model) {
            out.push(r);
        }
    }
    Ok(out)
}

fn append_common_where(sql: &mut String, params: &mut Vec<String>, f: &QueryFilter) {
    if let Some(host) = &f.host_id {
        sql.push_str(" AND host_id = ?");
        params.push(host.clone());
    }
    push_in(sql, params, "source", &f.sources);
    if !f.hide_projects {
        push_in(sql, params, "project", &f.projects);
    }
}

struct TimeModelRow {
    bucket_start: String,
    billed_model: String,
    min_context_tokens: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    reasoning: i64,
    total: i64,
}

impl TimeModelRow {
    fn tokens(&self) -> TokenSlice {
        TokenSlice {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            reasoning: self.reasoning,
        }
    }
}

fn scan_time_model_table(
    conn: &Connection,
    f: &QueryFilter,
    table: &str,
    time_col: &str,
    lo: &str,
    hi: &str,
) -> Result<Vec<TimeModelRow>> {
    let mut sql = format!(
        "SELECT {time_col}, model,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
         FROM {table} WHERE {time_col} >= ? AND {time_col} < ?"
    );
    let mut params: Vec<String> = vec![lo.to_string(), hi.to_string()];
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(&format!(" GROUP BY {time_col}, model"));
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok(TimeModelRow {
            bucket_start: r.get(0)?,
            billed_model: r.get(1)?,
            min_context_tokens: 0,
            input: r.get(2)?,
            output: r.get(3)?,
            cache_read: r.get(4)?,
            cache_write: r.get(5)?,
            reasoning: r.get(6)?,
            total: r.get(7)?,
        })
    })?;
    for row in iter {
        let r = row?;
        if wanted.is_none() || model_matches(&wanted, &display_model(&r.billed_model)) {
            out.push(r);
        }
    }
    Ok(out)
}

fn scan_daily_time_model(conn: &Connection, f: &QueryFilter) -> Result<Vec<TimeModelRow>> {
    let Some((first, end)) = f.full_rollup_days().filter(|_| f.use_rollups()) else {
        let mut rows = scan_time_model_table(
            conn,
            f,
            "usage_buckets",
            "bucket_start",
            &f.from.to_rfc3339(),
            &f.to.to_rfc3339(),
        )?;
        for r in &mut rows {
            if let Ok(dt) = DateTime::parse_from_rfc3339(&r.bucket_start) {
                r.bucket_start = dt.with_timezone(&Utc).date_naive().to_string();
            }
        }
        return Ok(rows);
    };
    let mut rows = scan_time_model_table(
        conn,
        f,
        "daily_rollups",
        "day",
        &first.to_string(),
        &end.to_string(),
    )?;
    let head_end = day_start(first);
    if f.from < head_end {
        let day = f.from.date_naive().to_string();
        let mut head = scan_time_model_table(
            conn,
            f,
            "usage_buckets",
            "bucket_start",
            &f.from.to_rfc3339(),
            &head_end.to_rfc3339(),
        )?;
        for r in &mut head {
            r.bucket_start = day.clone();
        }
        rows.extend(head);
    }
    let tail_start = day_start(end);
    if tail_start < f.to {
        let day = end.to_string();
        let mut tail = scan_time_model_table(
            conn,
            f,
            "usage_buckets",
            "bucket_start",
            &tail_start.to_rfc3339(),
            &f.to.to_rfc3339(),
        )?;
        for r in &mut tail {
            r.bucket_start = day.clone();
        }
        rows.extend(tail);
    }
    Ok(rows)
}

#[derive(Serialize)]
pub struct Summary {
    pub from: String,
    pub to: String,
    pub tokens: TokenTotals,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub cost_coverage: f64,
    pub cache_hit_rate: f64,
    pub sessions: i64,
    pub message_count: i64,
    pub user_message_count: i64,
    pub duration_seconds: i64,
    pub active_seconds: i64,
    pub hosts: i64,
    pub sources: i64,
}

pub fn summary(conn: &Connection, book: &PriceBook, f: &QueryFilter) -> Result<Summary> {
    let rows = scan_grouped_dims(conn, f)?;
    let mut prices = PriceResolver::new(book);
    summary_from_rows(conn, &rows, &mut prices, f)
}

fn summary_from_rows(
    conn: &Connection,
    rows: &[TokenRow],
    prices: &mut PriceResolver<'_>,
    f: &QueryFilter,
) -> Result<Summary> {
    let mut tokens = TokenTotals::default();
    let mut priced = 0i64;
    let mut cost = 0.0;
    let mut cache_savings = 0.0;
    let mut hosts = HashSet::new();
    let mut sources = HashSet::new();
    for r in rows {
        if r.min_context_tokens > 0 {
            if let Some(dc) =
                prices.row_cost(&r.billed_model, r.min_context_tokens, token_slice(r))
            {
                cost += dc;
            }
            continue;
        }
        tokens.add_row(r);
        hosts.insert(r.host_id.as_str());
        sources.insert(r.source.as_str());
        if let Some((c, s)) = prices.cost_and_savings(&r.billed_model, token_slice(r)) {
            cost += c;
            cache_savings += s;
            priced += r.total;
        }
    }
    let denom = tokens.input + tokens.cache_read + tokens.cache_creation;
    let cache_hit_rate = if denom > 0 {
        tokens.cache_read as f64 / denom as f64
    } else {
        0.0
    };
    let sess = session_totals(conn, f)?;
    Ok(Summary {
        from: f.from.to_rfc3339(),
        to: f.to.to_rfc3339(),
        cost_coverage: if tokens.total > 0 {
            priced as f64 / tokens.total as f64
        } else {
            1.0
        },
        tokens,
        cost_usd: cost,
        cache_savings_usd: cache_savings,
        cache_hit_rate,
        sessions: sess.sessions,
        message_count: sess.message_count,
        user_message_count: sess.user_message_count,
        duration_seconds: sess.duration_seconds,
        active_seconds: sess.active_seconds,
        hosts: hosts.len() as i64,
        sources: sources.len() as i64,
    })
}

fn prev_window_summary(
    conn: &Connection,
    prices: &mut PriceResolver<'_>,
    f: &QueryFilter,
) -> Result<Option<Summary>> {
    let span = f.to - f.from;
    if span <= Duration::zero() || span > Duration::days(366) {
        return Ok(None);
    }
    let mut prev = f.clone();
    prev.to = f.from;
    prev.from = f.from - span;
    let rows = scan_grouped_dims(conn, &prev)?;
    Ok(Some(summary_from_rows(conn, &rows, prices, &prev)?))
}

struct SessionTotals {
    sessions: i64,
    message_count: i64,
    user_message_count: i64,
    duration_seconds: i64,
    active_seconds: i64,
}

fn session_totals(conn: &Connection, f: &QueryFilter) -> Result<SessionTotals> {
    let mut sql = String::from(
        "SELECT COUNT(*), COALESCE(SUM(message_count),0), COALESCE(SUM(user_message_count),0),
                COALESCE(SUM(duration_seconds),0), COALESCE(SUM(active_seconds),0)
         FROM usage_sessions WHERE last_message_at >= ? AND last_message_at < ?",
    );
    let mut params = vec![f.from.to_rfc3339(), f.to.to_rfc3339()];
    if let Some(host) = &f.host_id {
        sql.push_str(" AND host_id = ?");
        params.push(host.clone());
    }
    push_in(&mut sql, &mut params, "source", &f.sources);
    if !f.hide_projects {
        push_in(&mut sql, &mut params, "project", &f.projects);
    }
    let row = conn.query_row(&sql, params_from_iter(params.iter()), |r| {
        Ok(SessionTotals {
            sessions: r.get(0)?,
            message_count: r.get(1)?,
            user_message_count: r.get(2)?,
            duration_seconds: r.get(3)?,
            active_seconds: r.get(4)?,
        })
    })?;
    Ok(row)
}

#[derive(Serialize)]
pub struct SeriesPoint {
    pub t: String,
    pub tokens: i64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub cost_usd: f64,
}

const SERIES_MAX_POINTS: usize = 1024;
const BUCKET_SECONDS: i64 = 30 * 60;

#[derive(Serialize)]
pub struct Series {
    pub from: String,
    pub to: String,
    pub interval_seconds: i64,
    pub points: Vec<SeriesPoint>,
}

fn sqlite_tz_modifier(offset_minutes: i32) -> String {
    format!("{offset_minutes:+} minutes")
}

fn scan_local_daily_time_model(conn: &Connection, f: &QueryFilter) -> Result<Vec<TimeModelRow>> {
    let modifier = sqlite_tz_modifier(f.tz_offset_minutes);
    let mut sql = String::from(
        "SELECT date(bucket_start, ?) AS day, model,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
         FROM usage_buckets WHERE bucket_start >= ? AND bucket_start < ?",
    );
    let mut params: Vec<String> = vec![modifier, f.from.to_rfc3339(), f.to.to_rfc3339()];
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(" GROUP BY day, model");
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, i64>(7)?,
        ))
    })?;
    for row in iter {
        let (day, billed_model, input, output, cache_read, cache_write, reasoning, total) = row?;
        let Some(day) = day else {
            continue;
        };
        if wanted.is_none() || model_matches(&wanted, &display_model(&billed_model)) {
            out.push(TimeModelRow {
                bucket_start: day,
                billed_model,
                min_context_tokens: 0,
                input,
                output,
                cache_read,
                cache_write,
                reasoning,
                total,
            });
        }
    }
    Ok(out)
}

fn scan_time_tiers(
    conn: &Connection,
    f: &QueryFilter,
    daily: bool,
    local_tz: bool,
) -> Result<Vec<TimeModelRow>> {
    let mut params: Vec<String> = Vec::new();
    let time_expr = if daily && local_tz {
        params.push(sqlite_tz_modifier(f.tz_offset_minutes));
        "date(bucket_start, ?)"
    } else if daily {
        "date(bucket_start)"
    } else {
        "bucket_start"
    };
    let mut sql = format!(
        "SELECT {time_expr} AS t, model, min_context_tokens,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens)
         FROM usage_bucket_tiers WHERE bucket_start >= ? AND bucket_start < ?"
    );
    params.push(f.from.to_rfc3339());
    params.push(f.to.to_rfc3339());
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(" GROUP BY t, model, min_context_tokens");
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, i64>(7)?,
        ))
    })?;
    for row in iter {
        let (t, billed_model, min_context_tokens, input, output, cache_read, cache_write, reasoning) =
            row?;
        let Some(bucket_start) = t else { continue };
        if wanted.is_none() || model_matches(&wanted, &display_model(&billed_model)) {
            out.push(TimeModelRow {
                bucket_start,
                billed_model,
                min_context_tokens,
                input,
                output,
                cache_read,
                cache_write,
                reasoning,
                total: 0,
            });
        }
    }
    Ok(out)
}

fn series_grid_with_min_step(f: &QueryFilter, min_step: i64) -> (i64, i64, usize) {
    if f.to <= f.from {
        return (min_step.max(BUCKET_SECONDS), f.from.timestamp(), 0);
    }
    let mut step = min_step.max(BUCKET_SECONDS);
    let last = (f.to - Duration::nanoseconds(1)).timestamp();
    loop {
        let tz_sec = if step >= 86400 {
            i64::from(f.tz_offset_minutes) * 60
        } else {
            0
        };
        let first_bin = (f.from.timestamp() + tz_sec).div_euclid(step);
        let count = (last + tz_sec).div_euclid(step) - first_bin + 1;
        if count <= SERIES_MAX_POINTS as i64 {
            return (step, first_bin * step - tz_sec, count as usize);
        }
        step = match step {
            1800 => 3600,
            3600 => 7200,
            7200 => 10800,
            10800 => 21600,
            // Beyond 12h, use whole days so daily aggregation remains usable.
            _ => step * 2,
        };
    }
}

/// Choose the finest supported clock-aligned interval that fits the entire
/// window, including empty and partial edge bins. Never go finer than ingest.
#[cfg(test)]
fn series_grid(f: &QueryFilter) -> (i64, i64, usize) {
    series_grid_with_min_step(f, BUCKET_SECONDS)
}

pub fn series(conn: &Connection, book: &PriceBook, f: &QueryFilter) -> Result<Series> {
    let mut prices = PriceResolver::new(book);
    series_with_mode(conn, &mut prices, f, false)
}

pub fn series_daily(conn: &Connection, book: &PriceBook, f: &QueryFilter) -> Result<Series> {
    let mut prices = PriceResolver::new(book);
    series_with_mode(conn, &mut prices, f, true)
}

fn series_with_mode(
    conn: &Connection,
    prices: &mut PriceResolver<'_>,
    f: &QueryFilter,
    force_daily: bool,
) -> Result<Series> {
    let min_step = if force_daily { 86400 } else { BUCKET_SECONDS };
    let (step, first, count) = series_grid_with_min_step(f, min_step);
    let mut out = Series {
        from: f.from.to_rfc3339(),
        to: f.to.to_rfc3339(),
        interval_seconds: step,
        points: (0..count)
            .map(|i| SeriesPoint {
                t: DateTime::from_timestamp(first + i as i64 * step, 0)
                    .unwrap_or(f.from)
                    .to_rfc3339(),
                tokens: 0,
                input: 0,
                output: 0,
                cache_read: 0,
                cache_creation: 0,
                cost_usd: 0.0,
            })
            .collect(),
    };
    if count == 0 {
        return Ok(out);
    }
    let tz_sec = if step >= 86400 {
        i64::from(f.tz_offset_minutes) * 60
    } else {
        0
    };
    let mut rows = if step >= 86400 {
        if tz_sec != 0 {
            scan_local_daily_time_model(conn, f)?
        } else {
            scan_daily_time_model(conn, f)?
        }
    } else {
        scan_time_model_table(
            conn,
            f,
            "usage_buckets",
            "bucket_start",
            &f.from.to_rfc3339(),
            &f.to.to_rfc3339(),
        )?
    };
    rows.extend(scan_time_tiers(conn, f, step >= 86400, tz_sec != 0)?);
    let first_bin = (first + tz_sec).div_euclid(step);
    for r in rows {
        let ts = if step >= 86400 {
            day_start(NaiveDate::parse_from_str(&r.bucket_start, "%Y-%m-%d")?).timestamp() - tz_sec
        } else {
            DateTime::parse_from_rfc3339(&r.bucket_start)?
                .with_timezone(&Utc)
                .timestamp()
        };
        let idx_signed = (ts + tz_sec).div_euclid(step) - first_bin;
        if idx_signed < 0 || (idx_signed as usize) >= out.points.len() {
            continue;
        }
        let e = &mut out.points[idx_signed as usize];
        if r.min_context_tokens == 0 {
            e.tokens += r.total;
            e.input += r.input;
            e.output += r.output;
            e.cache_read += r.cache_read;
            e.cache_creation += r.cache_write;
        }
        e.cost_usd += prices
            .row_cost(&r.billed_model, r.min_context_tokens, r.tokens())
            .unwrap_or(0.0);
    }
    // Empty bins mean no received usage, not evidence of collector uptime.
    Ok(out)
}

#[derive(Serialize)]
pub struct BreakdownItem {
    pub key: String,
    pub tokens: i64,
    pub cost_usd: f64,
    pub share: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPrice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<i64>,
}

pub fn breakdown(
    conn: &Connection,
    book: &PriceBook,
    f: &QueryFilter,
    by: &str,
) -> Result<Vec<BreakdownItem>> {
    let rows = scan_grouped_dims(conn, f)?;
    let mut prices = PriceResolver::new(book);
    let by_model = by == "model";
    Ok(group_items(
        &rows,
        &mut prices,
        |r| match by {
            "model" => r.model.as_str(),
            "project" => r.project.as_str(),
            "host" => r.host_id.as_str(),
            _ => r.source.as_str(),
        },
        by_model,
    ))
}

#[derive(Default)]
struct GroupAcc {
    tokens: i64,
    cost_usd: f64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_creation: i64,
    reasoning: i64,
    billed: Vec<String>,
}

impl GroupAcc {
    fn add(&mut self, r: &TokenRow, cost: f64, track_detail: bool) {
        self.cost_usd += cost;
        if r.min_context_tokens > 0 {
            return;
        }
        self.tokens += r.total;
        if track_detail {
            self.input += r.input;
            self.output += r.output;
            self.cache_read += r.cache_read;
            self.cache_creation += r.cache_write;
            self.reasoning += r.reasoning;
            if !self.billed.iter().any(|m| m == &r.billed_model) {
                self.billed.push(r.billed_model.clone());
            }
        }
    }
}

fn finalize_group(
    map: BTreeMap<String, GroupAcc>,
    total: i64,
    prices: &mut PriceResolver<'_>,
    attach_detail: bool,
) -> Vec<BreakdownItem> {
    let mut items: Vec<_> = map
        .into_iter()
        .map(|(key, acc)| BreakdownItem {
            key,
            tokens: acc.tokens,
            cost_usd: acc.cost_usd,
            share: if total > 0 {
                acc.tokens as f64 / total as f64
            } else {
                0.0
            },
            pricing: if attach_detail {
                consensus_price(prices, &acc.billed)
            } else {
                None
            },
            input: attach_detail.then_some(acc.input),
            output: attach_detail.then_some(acc.output),
            cache_read: attach_detail.then_some(acc.cache_read),
            cache_creation: attach_detail.then_some(acc.cache_creation),
            reasoning: attach_detail.then_some(acc.reasoning),
        })
        .collect();
    items.sort_by(|a, b| b.tokens.cmp(&a.tokens));
    items
}

fn group_items<'a>(
    rows: &'a [TokenRow],
    prices: &mut PriceResolver<'_>,
    key_of: impl Fn(&'a TokenRow) -> &'a str,
    attach_detail: bool,
) -> Vec<BreakdownItem> {
    let mut map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut total = 0i64;
    for r in rows {
        let cost = prices
            .row_cost(&r.billed_model, r.min_context_tokens, token_slice(r))
            .unwrap_or(0.0);
        let key = key_of(r);
        let e = if let Some(existing) = map.get_mut(key) {
            existing
        } else {
            map.entry(key.to_string()).or_default()
        };
        e.add(r, cost, attach_detail);
        if r.min_context_tokens == 0 {
            total += r.total;
        }
    }
    finalize_group(map, total, prices, attach_detail)
}

fn consensus_price(prices: &mut PriceResolver<'_>, billed: &[String]) -> Option<ModelPrice> {
    let mut found: Option<ModelPrice> = None;
    for m in billed {
        let Some(p) = prices.lookup(m).cloned() else {
            continue;
        };
        match &found {
            None => found = Some(p),
            Some(prev) if *prev == p => {}
            Some(_) => return None,
        }
    }
    found
}

#[derive(Serialize)]
pub struct Distributions {
    pub host: Vec<BreakdownItem>,
    pub source: Vec<BreakdownItem>,
    pub model: Vec<BreakdownItem>,
    pub project: Vec<BreakdownItem>,
}

pub fn distributions(
    conn: &Connection,
    book: &PriceBook,
    f: &QueryFilter,
) -> Result<Distributions> {
    let rows = scan_grouped_dims(conn, f)?;
    let mut prices = PriceResolver::new(book);
    Ok(distributions_from_rows(&rows, &mut prices))
}

fn distributions_from_rows(rows: &[TokenRow], prices: &mut PriceResolver<'_>) -> Distributions {
    let mut host_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut source_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut model_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut project_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut total = 0i64;

    for r in rows {
        let cost = prices
            .row_cost(&r.billed_model, r.min_context_tokens, token_slice(r))
            .unwrap_or(0.0);
        if r.min_context_tokens == 0 {
            total += r.total;
        }

        host_map
            .entry(r.host_id.clone())
            .or_default()
            .add(r, cost, false);
        source_map
            .entry(r.source.clone())
            .or_default()
            .add(r, cost, false);
        model_map
            .entry(r.model.clone())
            .or_default()
            .add(r, cost, true);
        project_map
            .entry(r.project.clone())
            .or_default()
            .add(r, cost, false);
    }

    Distributions {
        host: finalize_group(host_map, total, prices, false),
        source: finalize_group(source_map, total, prices, false),
        model: finalize_group(model_map, total, prices, true),
        project: finalize_group(project_map, total, prices, false),
    }
}

#[derive(Serialize)]
pub struct ActivityCell {
    pub dow: u8,
    pub hour: u8,
    pub tokens: i64,
    pub cost_usd: f64,
}

#[derive(Serialize)]
pub struct Activity {
    pub cells: Vec<ActivityCell>,
}

pub fn activity(conn: &Connection, book: &PriceBook, f: &QueryFilter) -> Result<Activity> {
    let mut prices = PriceResolver::new(book);
    activity_with_prices(conn, &mut prices, f)
}

fn activity_with_prices(
    conn: &Connection,
    prices: &mut PriceResolver<'_>,
    f: &QueryFilter,
) -> Result<Activity> {
    let lo = f.from.to_rfc3339();
    let hi = f.to.to_rfc3339();
    let mut sql = String::from(
        "SELECT CAST(strftime('%w', bucket_start) AS INTEGER) AS dow,
                CAST(strftime('%H', bucket_start) AS INTEGER) AS hour,
                model, 0 AS min_ctx,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
         FROM usage_buckets
         WHERE bucket_start >= ? AND bucket_start < ?",
    );
    let mut params = vec![lo.clone(), hi.clone()];
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(
        " GROUP BY dow, hour, model
         UNION ALL
         SELECT CAST(strftime('%w', bucket_start) AS INTEGER) AS dow,
                CAST(strftime('%H', bucket_start) AS INTEGER) AS hour,
                model, min_context_tokens AS min_ctx,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), 0 AS total_tokens
         FROM usage_bucket_tiers
         WHERE bucket_start >= ? AND bucket_start < ?",
    );
    params.push(lo);
    params.push(hi);
    append_common_where(&mut sql, &mut params, f);
    sql.push_str(" GROUP BY dow, hour, model, min_context_tokens");
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut cells = vec![(0i64, 0.0f64); 168];
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, Option<i64>>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            TokenSlice {
                input: r.get(4)?,
                output: r.get(5)?,
                cache_read: r.get(6)?,
                cache_write: r.get(7)?,
                reasoning: r.get(8)?,
            },
            r.get::<_, i64>(9)?,
        ))
    })?;
    for row in iter {
        let (dow, hour, billed_model, min_ctx, slice, total) = row?;
        let (Some(d), Some(h)) = (dow, hour) else {
            continue;
        };
        if !(0..7).contains(&d) || !(0..24).contains(&h) {
            continue;
        }
        if wanted.is_some() && !model_matches(&wanted, &display_model(&billed_model)) {
            continue;
        }
        let idx = (d as usize) * 24 + (h as usize);
        if min_ctx == 0 {
            cells[idx].0 += total;
        }
        cells[idx].1 += prices
            .row_cost(&billed_model, min_ctx, slice)
            .unwrap_or(0.0);
    }
    Ok(Activity {
        cells: (0..168)
            .map(|i| ActivityCell {
                dow: (i / 24) as u8,
                hour: (i % 24) as u8,
                tokens: cells[i].0,
                cost_usd: cells[i].1,
            })
            .collect(),
    })
}

#[derive(Serialize)]
pub struct CalendarDay {
    pub day: String,
    pub tokens: i64,
    pub cost_usd: f64,
}

#[derive(Serialize)]
pub struct Calendar {
    pub days: Vec<CalendarDay>,
}

/// Daily totals over the trailing `span_days` (in `f.tz_offset_minutes`),
/// filtered by host/source/model/project. Powers the contribution calendar.
pub fn calendar(
    conn: &Connection,
    book: &PriceBook,
    f: &QueryFilter,
    span_days: i64,
) -> Result<Calendar> {
    let mut prices = PriceResolver::new(book);
    calendar_with_prices(conn, &mut prices, f, span_days, Utc::now())
}

fn calendar_with_prices(
    conn: &Connection,
    prices: &mut PriceResolver<'_>,
    f: &QueryFilter,
    span_days: i64,
    now: DateTime<Utc>,
) -> Result<Calendar> {
    let days = span_days.clamp(30, 366);
    let mut sql: String;
    let mut params: Vec<String>;
    if f.tz_offset_minutes != 0 {
        let tz_dur = Duration::minutes(i64::from(f.tz_offset_minutes));
        let local_today = (now + tz_dur).date_naive();
        let local_end_day = local_today.succ_opt().unwrap_or(local_today);
        let local_start_day = local_end_day - Duration::days(days);
        let lo_utc = (day_start(local_start_day) - tz_dur).to_rfc3339();
        let hi_utc = (day_start(local_end_day) - tz_dur).to_rfc3339();
        let modifier = sqlite_tz_modifier(f.tz_offset_minutes);
        sql = String::from(
            "SELECT date(bucket_start, ?) AS day, model, 0 AS min_ctx,
                    SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                    SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
             FROM usage_buckets
             WHERE bucket_start >= ? AND bucket_start < ?",
        );
        params = vec![modifier.clone(), lo_utc.clone(), hi_utc.clone()];
        append_common_where(&mut sql, &mut params, f);
        sql.push_str(
            " GROUP BY day, model
             UNION ALL
             SELECT date(bucket_start, ?) AS day, model, min_context_tokens AS min_ctx,
                    SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                    SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), 0 AS total_tokens
             FROM usage_bucket_tiers
             WHERE bucket_start >= ? AND bucket_start < ?",
        );
        params.extend([modifier, lo_utc, hi_utc]);
        append_common_where(&mut sql, &mut params, f);
        sql.push_str(" GROUP BY day, model, min_context_tokens");
    } else {
        let end_day = now
            .date_naive()
            .succ_opt()
            .unwrap_or_else(|| now.date_naive());
        let start_day = end_day - Duration::days(days);
        let lo_utc = day_start(start_day).to_rfc3339();
        let hi_utc = day_start(end_day).to_rfc3339();
        sql = String::from(
            "SELECT day, model, 0 AS min_ctx,
                    SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                    SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), SUM(total_tokens)
             FROM daily_rollups
             WHERE day >= ? AND day < ?",
        );
        params = vec![start_day.to_string(), end_day.to_string()];
        append_common_where(&mut sql, &mut params, f);
        sql.push_str(
            " GROUP BY day, model
             UNION ALL
             SELECT date(bucket_start) AS day, model, min_context_tokens AS min_ctx,
                    SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens),
                    SUM(cache_creation_input_tokens), SUM(reasoning_output_tokens), 0 AS total_tokens
             FROM usage_bucket_tiers
             WHERE bucket_start >= ? AND bucket_start < ?",
        );
        params.extend([lo_utc, hi_utc]);
        append_common_where(&mut sql, &mut params, f);
        sql.push_str(" GROUP BY day, model, min_context_tokens");
    }
    let wanted = wanted_models(&f.models);
    let mut stmt = conn.prepare(&sql)?;
    let mut by_day: BTreeMap<String, (i64, f64)> = BTreeMap::new();
    let iter = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            TokenSlice {
                input: r.get(3)?,
                output: r.get(4)?,
                cache_read: r.get(5)?,
                cache_write: r.get(6)?,
                reasoning: r.get(7)?,
            },
            r.get::<_, i64>(8)?,
        ))
    })?;
    for row in iter {
        let (day, billed_model, min_ctx, slice, total) = row?;
        let Some(day) = day else {
            continue;
        };
        if min_ctx == 0 && total <= 0 {
            continue;
        }
        if wanted.is_some() && !model_matches(&wanted, &display_model(&billed_model)) {
            continue;
        }
        let cost = prices
            .row_cost(&billed_model, min_ctx, slice)
            .unwrap_or(0.0);
        if min_ctx == 0 {
            let e = by_day.entry(day).or_insert((0, 0.0));
            e.0 += total;
            e.1 += cost;
        } else if let Some(e) = by_day.get_mut(&day) {
            e.1 += cost;
        }
    }
    Ok(Calendar {
        days: by_day
            .into_iter()
            .map(|(day, (tokens, cost_usd))| CalendarDay {
                day,
                tokens,
                cost_usd,
            })
            .collect(),
    })
}

#[derive(Serialize)]
pub struct SessionRow {
    pub host_id: String,
    pub source: String,
    pub project: String,
    pub session_hash: String,
    pub first_message_at: String,
    pub last_message_at: String,
    pub duration_seconds: i64,
    pub active_seconds: i64,
    pub message_count: i64,
    pub user_message_count: i64,
    pub tokens: TokenTotals,
}

pub fn sessions(conn: &Connection, f: &QueryFilter, limit: i64) -> Result<Vec<SessionRow>> {
    let mut sql = String::from(
        "SELECT host_id, source, project, session_hash, first_message_at, last_message_at,
                duration_seconds, active_seconds, message_count, user_message_count,
                input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
                reasoning_output_tokens, total_tokens
         FROM usage_sessions
         WHERE last_message_at >= ? AND last_message_at < ?",
    );
    let mut params = vec![f.from.to_rfc3339(), f.to.to_rfc3339()];
    if let Some(host) = &f.host_id {
        sql.push_str(" AND host_id = ?");
        params.push(host.clone());
    }
    push_in(&mut sql, &mut params, "source", &f.sources);
    if !f.hide_projects {
        push_in(&mut sql, &mut params, "project", &f.projects);
    }
    sql.push_str(" ORDER BY last_message_at DESC LIMIT ?");
    params.push(limit.to_string());
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(params.iter()), |r| {
            Ok(SessionRow {
                host_id: r.get(0)?,
                source: r.get(1)?,
                project: if f.hide_projects {
                    "unknown".into()
                } else {
                    r.get(2)?
                },
                session_hash: r.get(3)?,
                first_message_at: r.get(4)?,
                last_message_at: r.get(5)?,
                duration_seconds: r.get(6)?,
                active_seconds: r.get(7)?,
                message_count: r.get(8)?,
                user_message_count: r.get(9)?,
                tokens: TokenTotals {
                    input: r.get(10)?,
                    output: r.get(11)?,
                    cache_read: r.get(12)?,
                    cache_creation: r.get(13)?,
                    reasoning: r.get(14)?,
                    total: r.get(15)?,
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Serialize)]
pub struct HostRow {
    pub host_id: String,
    pub hostname: String,
    pub last_seen: String,
    pub agent_version: Option<String>,
    pub timezone: Option<String>,
}

pub fn hosts(conn: &Connection) -> Result<Vec<HostRow>> {
    let mut stmt = conn.prepare(
        "SELECT host_id, hostname, last_seen, agent_version, timezone FROM hosts ORDER BY last_seen DESC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(HostRow {
                host_id: r.get(0)?,
                hostname: r.get(1)?,
                last_seen: r.get(2)?,
                agent_version: r.get(3)?,
                timezone: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Serialize)]
pub struct FilterOptions {
    pub sources: Vec<String>,
    pub models: Vec<String>,
    pub projects: Vec<String>,
}

pub fn filter_options(conn: &Connection, f: &QueryFilter) -> Result<FilterOptions> {
    let rows = scan_grouped_dims(conn, f)?;
    Ok(filter_options_from_rows(&rows, f.hide_projects))
}

fn filter_options_from_rows(rows: &[TokenRow], hide_projects: bool) -> FilterOptions {
    let mut sources = BTreeSet::new();
    let mut models = BTreeSet::new();
    let mut projects = BTreeSet::new();
    for r in rows {
        if r.min_context_tokens > 0 {
            continue;
        }
        sources.insert(r.source.clone());
        models.insert(r.model.clone());
        if !hide_projects {
            projects.insert(r.project.clone());
        }
    }
    FilterOptions {
        sources: sources.into_iter().collect(),
        models: models.into_iter().collect(),
        projects: projects.into_iter().collect(),
    }
}

#[derive(Serialize)]
pub struct PublicSummary {
    pub from: String,
    pub to: String,
    pub tokens: TokenTotals,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub cost_coverage: f64,
    pub cache_hit_rate: f64,
    pub sessions: i64,
    pub message_count: i64,
    pub user_message_count: i64,
    pub duration_seconds: i64,
    pub active_seconds: i64,
    pub sources: i64,
}

impl From<Summary> for PublicSummary {
    fn from(s: Summary) -> Self {
        Self {
            from: s.from,
            to: s.to,
            tokens: s.tokens,
            cost_usd: s.cost_usd,
            cache_savings_usd: s.cache_savings_usd,
            cost_coverage: s.cost_coverage,
            cache_hit_rate: s.cache_hit_rate,
            sessions: s.sessions,
            message_count: s.message_count,
            user_message_count: s.user_message_count,
            duration_seconds: s.duration_seconds,
            active_seconds: s.active_seconds,
            sources: s.sources,
        }
    }
}

#[derive(Serialize)]
pub struct PublicDistributions {
    pub source: Vec<BreakdownItem>,
    pub model: Vec<BreakdownItem>,
}

#[derive(Serialize)]
pub struct PublicFilterOptions {
    pub sources: Vec<String>,
    pub models: Vec<String>,
}

#[derive(Serialize)]
pub struct PublicDashboardPayload {
    pub summary: PublicSummary,
    pub prev_summary: Option<PublicSummary>,
    pub series: Series,
    pub distributions: PublicDistributions,
    pub activity: Activity,
    pub filters: PublicFilterOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar: Option<Calendar>,
}

pub struct PublicDashboardOpts {
    pub force_daily: Option<bool>,
    pub include_calendar: bool,
    pub calendar_days: i64,
}

fn public_distributions_from_rows(
    rows: &[TokenRow],
    prices: &mut PriceResolver<'_>,
) -> PublicDistributions {
    let mut source_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut model_map: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut total = 0i64;

    for r in rows {
        let cost = prices
            .row_cost(&r.billed_model, r.min_context_tokens, token_slice(r))
            .unwrap_or(0.0);
        if r.min_context_tokens == 0 {
            total += r.total;
        }
        source_map
            .entry(r.source.clone())
            .or_default()
            .add(r, cost, false);
        model_map
            .entry(r.model.clone())
            .or_default()
            .add(r, cost, true);
    }

    PublicDistributions {
        source: finalize_group(source_map, total, prices, false),
        model: finalize_group(model_map, total, prices, true),
    }
}

fn public_filter_options_from_rows(rows: &[TokenRow]) -> PublicFilterOptions {
    let mut sources = BTreeSet::new();
    let mut models = BTreeSet::new();
    for r in rows {
        if r.min_context_tokens > 0 {
            continue;
        }
        sources.insert(r.source.clone());
        models.insert(r.model.clone());
    }
    PublicFilterOptions {
        sources: sources.into_iter().collect(),
        models: models.into_iter().collect(),
    }
}

/// Public showcase view: strips host/project dimensions and individual sessions,
/// ignoring any host/project filter input.
pub fn public_dashboard(
    conn: &Connection,
    book: &PriceBook,
    f: &QueryFilter,
    opts: PublicDashboardOpts,
) -> Result<PublicDashboardPayload> {
    let sanitized = QueryFilter {
        from: f.from,
        to: f.to,
        host_id: None,
        sources: f.sources.clone(),
        models: f.models.clone(),
        projects: Vec::new(),
        hide_projects: true,
        tz_offset_minutes: f.tz_offset_minutes,
    };
    let mut prices = PriceResolver::new(book);
    let dims = scan_grouped_dims(conn, &sanitized)?;
    let sum = PublicSummary::from(summary_from_rows(conn, &dims, &mut prices, &sanitized)?);
    let dist = public_distributions_from_rows(&dims, &mut prices);
    let filt = public_filter_options_from_rows(&dims);
    let prev = prev_window_summary(conn, &mut prices, &sanitized)?.map(PublicSummary::from);
    let daily = opts
        .force_daily
        .unwrap_or_else(|| (sanitized.to - sanitized.from) > Duration::days(14));
    let ser = series_with_mode(conn, &mut prices, &sanitized, daily)?;
    let act = activity_with_prices(conn, &mut prices, &sanitized)?;
    let cal = if opts.include_calendar {
        Some(calendar_with_prices(
            conn,
            &mut prices,
            &sanitized,
            opts.calendar_days,
            Utc::now(),
        )?)
    } else {
        None
    };
    Ok(PublicDashboardPayload {
        summary: sum,
        prev_summary: prev,
        series: ser,
        distributions: dist,
        activity: act,
        filters: filt,
        calendar: cal,
    })
}

#[derive(Serialize)]
pub struct DashboardPayload {
    pub summary: Summary,
    pub prev_summary: Option<Summary>,
    pub series: Series,
    pub distributions: Distributions,
    pub activity: Activity,
    pub sessions: Vec<SessionRow>,
    pub hosts: Vec<HostRow>,
    pub filters: FilterOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar: Option<Calendar>,
}

pub struct DashboardOpts {
    pub session_limit: i64,
    pub force_daily: Option<bool>,
    pub include_calendar: bool,
    pub calendar_days: i64,
}

/// Fetches the entire dashboard view in a single SQLite lock acquisition,
/// sharing one grouped dimension scan across summary, distributions, and filters.
pub fn dashboard(
    conn: &Connection,
    book: &PriceBook,
    f: &QueryFilter,
    opts: DashboardOpts,
) -> Result<DashboardPayload> {
    let mut prices = PriceResolver::new(book);
    let dims = scan_grouped_dims(conn, f)?;
    let sum = summary_from_rows(conn, &dims, &mut prices, f)?;
    let dist = distributions_from_rows(&dims, &mut prices);
    let filt = filter_options_from_rows(&dims, f.hide_projects);
    let prev = prev_window_summary(conn, &mut prices, f)?;
    let daily = opts
        .force_daily
        .unwrap_or_else(|| (f.to - f.from) > Duration::days(14));
    let ser = series_with_mode(conn, &mut prices, f, daily)?;
    let act = activity_with_prices(conn, &mut prices, f)?;
    let sess = sessions(conn, f, opts.session_limit)?;
    let hs = hosts(conn)?;
    let cal = if opts.include_calendar {
        Some(calendar_with_prices(
            conn,
            &mut prices,
            f,
            opts.calendar_days,
            Utc::now(),
        )?)
    } else {
        None
    };
    Ok(DashboardPayload {
        summary: sum,
        prev_summary: prev,
        series: ser,
        distributions: dist,
        activity: act,
        sessions: sess,
        hosts: hs,
        filters: filt,
        calendar: cal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use ai_usage_protocol::{round_to_half_hour, IngestRequest, UsageBucket, UsageSession};
    use chrono::{Datelike, TimeZone, Timelike};

    use crate::db::Db;
    use crate::ingest::ingest;

    fn book() -> PriceBook {
        PriceBook::load(Path::new("/tmp/does-not-exist-ai-usage"), None).unwrap()
    }

    #[test]
    fn full_rollup_days_exclude_partial_edges() {
        let q = |from: DateTime<Utc>, to: DateTime<Utc>| {
            QueryFilter::from_params(Some(from), Some(to), None, None, None, None, false)
        };
        let at = |m, d, h, min| Utc.with_ymd_and_hms(2026, m, d, h, min, 0).unwrap();
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        // 整日对齐：全部走日汇总
        assert_eq!(
            q(at(8, 14, 0, 0), at(8, 21, 0, 0)).full_rollup_days(),
            Some((day(8, 14), day(8, 21)))
        );
        // UI 7D 窗口终点在当天中途：当天交给小时桶
        assert_eq!(
            q(at(8, 14, 0, 0), at(8, 21, 9, 47)).full_rollup_days(),
            Some((day(8, 14), day(8, 21)))
        );
        // 起点在当天中途（如 Cursor 账期起点）：首日交给小时桶
        assert_eq!(
            q(at(8, 13, 19, 0), at(8, 21, 9, 47)).full_rollup_days(),
            Some((day(8, 14), day(8, 21)))
        );
        // 超过 2 天但只夹着一个整日
        let f = q(at(8, 13, 19, 0), at(8, 15, 20, 0));
        assert!(f.use_rollups());
        assert_eq!(f.full_rollup_days(), Some((day(8, 14), day(8, 15))));
    }

    fn bucket_on(day: u32, hour: u32, tokens: i64) -> UsageBucket {
        let mut b = sample_bucket(hour, tokens, 0, 0, 0);
        b.bucket_start =
            round_to_half_hour(Utc.with_ymd_and_hms(2026, 1, day, hour, 17, 0).unwrap());
        b
    }

    #[test]
    fn rollup_window_edges_read_hourly_buckets() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![
                    bucket_on(13, 5, 1),      // 首日、窗口起点之前：不计
                    bucket_on(13, 20, 10),    // 首日、起点之后：计
                    bucket_on(14, 12, 100),   // 整日：走日汇总
                    bucket_on(16, 3, 1000),   // 尾日、终点之前：计
                    bucket_on(16, 14, 10000), // 尾日、终点之后：不计
                ],
                vec![],
            );
            let f = QueryFilter::from_params(
                Some(Utc.with_ymd_and_hms(2026, 1, 13, 12, 0, 0).unwrap()),
                Some(Utc.with_ymd_and_hms(2026, 1, 16, 10, 0, 0).unwrap()),
                None,
                None,
                None,
                None,
                false,
            );
            assert!(f.use_rollups());
            // 首尾各一条小时桶 + 整日一条汇总；整日不会同时从两张表计入
            assert_eq!(scan_grouped_dims(c, &f)?.len(), 3);
            assert_eq!(summary(c, &book(), &f)?.tokens.total, 1110);
            // 趋势不再复用日汇总：保留窗口内半小时明细，空档补零。
            let trend = series(c, &book(), &f)?;
            assert_eq!(trend.interval_seconds, 1800);
            assert_eq!(trend.points.len(), 140);
            let pts: Vec<(String, i64)> = trend
                .points
                .into_iter()
                .filter(|p| p.tokens != 0)
                .map(|p| (p.t, p.tokens))
                .collect();
            assert_eq!(
                pts,
                vec![
                    ("2026-01-13T20:00:00+00:00".to_string(), 10),
                    ("2026-01-14T12:00:00+00:00".to_string(), 100),
                    ("2026-01-16T03:00:00+00:00".to_string(), 1000),
                ]
            );
            Ok(())
        })
        .unwrap();
    }

    fn window() -> QueryFilter {
        QueryFilter::from_params(
            Some(Utc.with_ymd_and_hms(2026, 1, 14, 0, 0, 0).unwrap()),
            Some(Utc.with_ymd_and_hms(2026, 1, 16, 0, 0, 0).unwrap()),
            None,
            None,
            None,
            None,
            false,
        )
    }

    fn sample_bucket(
        hour: u32,
        input: i64,
        output: i64,
        cache_read: i64,
        cache_write: i64,
    ) -> UsageBucket {
        let ts = Utc.with_ymd_and_hms(2026, 1, 15, hour, 17, 0).unwrap();
        UsageBucket {
            source: "codex".into(),
            model: "gpt-5.4".into(),
            project: "demo".into(),
            bucket_start: round_to_half_hour(ts),
            input_tokens: input,
            output_tokens: output,
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: cache_write,
            reasoning_output_tokens: 0,
            total_tokens: input + output + cache_read + cache_write,
            account_hash: String::new(),
            account_label: String::new(),
            context_tiers: Vec::new(),
        }
    }

    fn sample_session(
        hash: &str,
        messages: i64,
        user: i64,
        duration: i64,
        active: i64,
    ) -> UsageSession {
        let at = Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap();
        UsageSession {
            source: "codex".into(),
            project: "demo".into(),
            session_hash: hash.into(),
            first_message_at: at,
            last_message_at: at,
            duration_seconds: duration,
            active_seconds: active,
            message_count: messages,
            user_message_count: user,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            total_tokens: 0,
        }
    }

    fn seed(c: &Connection, buckets: Vec<UsageBucket>, sessions: Vec<UsageSession>) {
        let req = IngestRequest {
            schema_version: 1,
            hostname: Some("a".into()),
            agent_version: Some("0.1.0".into()),
            timezone: None,
            buckets,
            sessions,
            cursor_accounts: vec![],
        };
        ingest(c, "host1", "a", Some("0.1.0"), None, req).unwrap();
    }

    #[test]
    fn summary_sums_session_messages_and_duration() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![],
                vec![
                    sample_session("s1", 10, 3, 100, 40),
                    sample_session("s2", 5, 2, 50, 20),
                    {
                        let mut outside = sample_session("s3", 99, 99, 999, 999);
                        outside.last_message_at =
                            Utc.with_ymd_and_hms(2026, 1, 10, 0, 0, 0).unwrap();
                        outside
                    },
                ],
            );
            let s = summary(c, &book(), &window())?;
            assert_eq!(s.sessions, 2);
            assert_eq!(s.message_count, 15);
            assert_eq!(s.user_message_count, 5);
            assert_eq!(s.duration_seconds, 150);
            assert_eq!(s.active_seconds, 60);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn summary_session_totals_ignore_model_filter() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(c, vec![], vec![sample_session("s1", 10, 3, 100, 40)]);
            let mut f = window();
            f.models = vec!["does-not-exist".into()];
            let s = summary(c, &book(), &f)?;
            assert_eq!(s.sessions, 1);
            assert_eq!(s.message_count, 10);
            assert_eq!(s.user_message_count, 3);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn sessions_include_token_totals() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let mut s = sample_session("s1", 10, 3, 100, 40);
            s.input_tokens = 12;
            s.output_tokens = 5;
            s.cache_read_input_tokens = 3;
            seed(c, vec![], vec![s]);
            let rows = sessions(c, &window(), 10)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].tokens.input, 12);
            assert_eq!(rows[0].tokens.output, 5);
            assert_eq!(rows[0].tokens.cache_read, 3);
            assert_eq!(rows[0].tokens.total, 20);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn series_points_include_token_parts() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(c, vec![sample_bucket(10, 100, 20, 30, 10)], vec![]);
            let trend = series(c, &book(), &window())?;
            assert_eq!(trend.points.len(), 96);
            let p = trend.points.iter().find(|p| p.tokens != 0).unwrap();
            assert_eq!(p.input, 100);
            assert_eq!(p.output, 20);
            assert_eq!(p.cache_read, 30);
            assert_eq!(p.cache_creation, 10);
            assert_eq!(p.tokens, 160);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn series_grid_preserves_detail_up_to_1024_points() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        for (days, step, count) in [
            (1, 1800, 48),
            (7, 1800, 336),
            (30, 3600, 720),
            (90, 10800, 720),
        ] {
            let mut f = window();
            f.from = start;
            f.to = start + Duration::days(days);
            assert_eq!(
                series_grid(&f),
                (step, start.timestamp().div_euclid(step) * step, count)
            );
        }
        let mut f = window();
        f.from = start;
        f.to = start + Duration::seconds(1800 * 1024);
        assert_eq!(series_grid(&f).2, 1024);
        // Count partial edge bins as well, including sub-second boundaries.
        f.from += Duration::nanoseconds(1);
        f.to += Duration::nanoseconds(1);
        assert_eq!(series_grid(&f).0, 3600);
        assert_eq!(series_grid(&f).2, 513);
        f.to = f.from;
        assert_eq!(series_grid(&f).2, 0);
        f.to -= Duration::seconds(1);
        assert_eq!(series_grid(&f).2, 0);
    }

    #[test]
    fn series_grid_is_aligned_and_bounded_for_custom_windows() {
        for year in [1960, 2026] {
            for days in [1, 7, 21, 22, 30, 90, 365, 1024, 3650, 36500] {
                for minutes in [0, 1, 29, 30, 59, 181] {
                    let mut f = window();
                    f.from = Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap()
                        + Duration::minutes(minutes);
                    f.to = f.from + Duration::days(days) + Duration::nanoseconds(1);
                    let (step, first, count) = series_grid(&f);
                    assert!(count > 0 && count <= SERIES_MAX_POINTS);
                    assert_eq!(step % BUCKET_SECONDS, 0);
                    assert_eq!(first.rem_euclid(step), 0);
                    assert!(first <= f.from.timestamp());
                    assert!(first + step > f.from.timestamp());
                    assert!(first + count as i64 * step > f.to.timestamp());
                    assert!(first + (count as i64 - 1) * step <= f.to.timestamp());
                }
            }
        }
    }

    #[test]
    fn series_fills_leading_internal_and_trailing_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![
                    sample_bucket(10, 100, 0, 0, 0),
                    sample_bucket(15, 50, 0, 0, 0),
                ],
                vec![],
            );
            let trend = series(c, &book(), &window())?;
            assert_eq!(trend.points.len(), 96);
            assert_eq!(trend.points.first().unwrap().tokens, 0);
            assert_eq!(trend.points.last().unwrap().tokens, 0);
            assert_eq!(trend.points.iter().filter(|p| p.tokens == 0).count(), 94);
            for pair in trend.points.windows(2) {
                let a = DateTime::parse_from_rfc3339(&pair[0].t)?;
                let b = DateTime::parse_from_rfc3339(&pair[1].t)?;
                assert_eq!((b - a).num_seconds(), 1800);
            }
            let mut f = window();
            f.host_id = Some("no-such-host".into());
            let empty = series(c, &book(), &f)?;
            assert_eq!(empty.points.len(), 96);
            assert!(empty
                .points
                .iter()
                .all(|p| p.tokens == 0 && p.cost_usd == 0.0));
            f.to = f.from;
            assert!(series(c, &book(), &f)?.points.is_empty());
            f.to = f.from + Duration::seconds(1);
            assert_eq!(series(c, &book(), &f)?.points.len(), 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn series_aggregation_preserves_totals_pricing_filters_and_edges() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let first = sample_bucket(10, 100, 20, 30, 10);
            let mut second = first.clone();
            second.bucket_start += Duration::minutes(30);
            second.reasoning_output_tokens = 5;
            let mut other_project = first.clone();
            other_project.project = "other".into();
            let mut other_source = first.clone();
            other_source.source = "pi".into();
            let mut unknown_model = first.clone();
            unknown_model.model = "unknown-model".into();
            seed(
                c,
                vec![
                    first.clone(),
                    second,
                    other_project,
                    other_source,
                    unknown_model,
                ],
                vec![],
            );
            let mut f = window();
            f.from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
            f.to = f.from + Duration::days(30);
            f.host_id = Some("host1".into());
            f.sources = vec!["codex".into()];
            f.models = vec!["gpt-5.4".into()];
            f.projects = vec!["demo".into()];
            let prices = book();
            let trend = series(c, &prices, &f)?;
            assert_eq!(trend.interval_seconds, 3600);
            let nonzero: Vec<_> = trend.points.iter().filter(|p| p.tokens != 0).collect();
            assert_eq!(nonzero.len(), 1);
            let p = nonzero[0];
            assert_eq!(p.t, first.bucket_start.to_rfc3339());
            assert_eq!(
                (p.input, p.output, p.cache_read, p.cache_creation, p.tokens),
                (200, 40, 60, 20, 325)
            );
            // Unknown models remain in tokens but not cost; hidden projects ignore the filter.
            for hide_projects in [false, true] {
                f.hide_projects = hide_projects;
                f.models.clear();
                for days in [30, 90, 800, 2000] {
                    f.to = f.from + Duration::days(days);
                    let trend = series(c, &prices, &f)?;
                    let total = summary(c, &prices, &f)?;
                    assert_eq!(
                        trend.points.iter().map(|p| p.tokens).sum::<i64>(),
                        total.tokens.total
                    );
                    assert!(
                        (trend.points.iter().map(|p| p.cost_usd).sum::<f64>() - total.cost_usd)
                            .abs()
                            < 1e-9
                    );
                }
            }
            // A partial first day in a long rollup-based series must exclude earlier buckets.
            f.hide_projects = false;
            f.models = vec!["gpt-5.4".into()];
            f.from = first.bucket_start + Duration::minutes(15);
            f.to = f.from + Duration::days(800);
            let trend = series(c, &prices, &f)?;
            assert!(trend.interval_seconds >= 86400);
            assert_eq!(trend.points.iter().map(|p| p.tokens).sum::<i64>(), 165);
            // The same half-open edge semantics apply to hourly series.
            f.to = f.from + Duration::days(30);
            let trend = series(c, &prices, &f)?;
            assert_eq!(trend.points.iter().map(|p| p.tokens).sum::<i64>(), 165);
            f.to = first.bucket_start + Duration::minutes(30);
            f.from = f.to - Duration::days(30);
            assert_eq!(
                series(c, &prices, &f)?
                    .points
                    .iter()
                    .map(|p| p.tokens)
                    .sum::<i64>(),
                160
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn activity_splits_cross_hour_buckets() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![
                    sample_bucket(10, 40, 0, 0, 0),
                    sample_bucket(22, 25, 0, 0, 0),
                ],
                vec![],
            );
            let wide = QueryFilter::from_params(
                Some(Utc.with_ymd_and_hms(2026, 1, 10, 0, 0, 0).unwrap()),
                Some(Utc.with_ymd_and_hms(2026, 1, 20, 0, 0, 0).unwrap()),
                None,
                None,
                None,
                None,
                false,
            );
            assert!(wide.use_rollups());
            let act = activity(c, &book(), &wide)?;
            assert_eq!(act.cells.len(), 168);
            let t10 = Utc.with_ymd_and_hms(2026, 1, 15, 10, 0, 0).unwrap();
            let t22 = Utc.with_ymd_and_hms(2026, 1, 15, 22, 0, 0).unwrap();
            let cell = |t: DateTime<Utc>| -> (u8, u8) {
                (t.weekday().num_days_from_sunday() as u8, t.hour() as u8)
            };
            let (d10, h10) = cell(t10);
            let (d22, h22) = cell(t22);
            assert_ne!((d10, h10), (d22, h22));
            let find = |dow: u8, hour: u8| {
                act.cells
                    .iter()
                    .find(|c| c.dow == dow && c.hour == hour)
                    .unwrap()
            };
            assert_eq!(find(d10, h10).tokens, 40);
            assert_eq!(find(d22, h22).tokens, 25);
            assert_eq!(act.cells.iter().map(|c| c.tokens).sum::<i64>(), 65);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn distributions_group_four_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(c, vec![sample_bucket(10, 100, 0, 0, 0)], vec![]);
            let d = distributions(c, &book(), &window())?;
            assert_eq!(d.host.len(), 1);
            assert_eq!(d.host[0].key, "host1");
            assert_eq!(d.host[0].tokens, 100);
            assert_eq!(d.source[0].key, "codex");
            assert_eq!(d.model[0].key, "gpt-5.4");
            assert_eq!(d.project[0].key, "demo");
            assert!((d.host[0].share - 1.0).abs() < f64::EPSILON);
            assert!(d.model[0].pricing.is_some());
            assert!(d.host[0].pricing.is_none());
            assert!(d.source[0].pricing.is_none());
            Ok(())
        })
        .unwrap();
    }

    fn bucket_model(model: &str, input: i64) -> UsageBucket {
        let mut b = sample_bucket(10, input, 0, 0, 0);
        b.model = model.into();
        b
    }

    #[test]
    fn distributions_fold_effort_keep_fast() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![
                    bucket_model("cursor-grok-4.6-xhigh-fast", 100),
                    bucket_model("cursor-grok-4.6-high-fast", 40),
                    bucket_model("cursor-grok-4.6-high", 20),
                    bucket_model("cursor-grok-4.6-xhigh", 30),
                    bucket_model("grok-4.6-build", 15),
                    bucket_model("gpt-5.6-sol-max", 6),
                    bucket_model("gpt-5.6-sol", 4),
                    bucket_model("claude-fable-5-thinking-max", 8),
                ],
                vec![],
            );
            let d = distributions(c, &book(), &window())?;
            let keys: Vec<&str> = d.model.iter().map(|i| i.key.as_str()).collect();
            assert_eq!(
                keys,
                vec!["grok-4.6-fast", "grok-4.6", "gpt-5.6-sol", "claude-fable-5"]
            );
            assert_eq!(d.model[0].tokens, 140);
            assert_eq!(d.model[1].tokens, 65);
            assert_eq!(d.model[2].tokens, 10);
            assert_eq!(d.model[3].tokens, 8);
            let prices = book();
            let fast = prices.lookup("cursor-grok-4.6-xhigh-fast").unwrap();
            assert_eq!(
                d.model[0].pricing.as_ref().map(|p| p.input),
                Some(fast.input)
            );
            assert_eq!(
                d.model[0].pricing.as_ref().map(|p| p.output),
                Some(fast.output)
            );
            assert!(d.host[0].pricing.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn model_filter_matches_folded_and_raw_slugs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![
                    bucket_model("cursor-grok-4.6-xhigh-fast", 100),
                    bucket_model("cursor-grok-4.6-high", 50),
                ],
                vec![],
            );
            let mut folded = window();
            folded.models = vec!["cursor-grok-4.6-fast".into()];
            let d = distributions(c, &book(), &folded)?;
            assert_eq!(d.model.len(), 1);
            assert_eq!(d.model[0].key, "grok-4.6-fast");
            assert_eq!(d.model[0].tokens, 100);

            let mut raw = window();
            raw.models = vec!["cursor-grok-4.6-xhigh-fast".into()];
            let d = distributions(c, &book(), &raw)?;
            assert_eq!(d.model[0].tokens, 100);

            let mut family = window();
            family.models = vec!["grok-4.6".into()];
            let d = distributions(c, &book(), &family)?;
            assert_eq!(d.model[0].key, "grok-4.6");
            assert_eq!(d.model[0].tokens, 50);

            let opts = filter_options(c, &window())?;
            assert_eq!(
                opts.models,
                vec!["grok-4.6".to_string(), "grok-4.6-fast".into()]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn cost_follows_raw_slug_not_display_name() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            seed(
                c,
                vec![bucket_model("cursor-grok-4.6-xhigh-fast", 1_000_000)],
                vec![],
            );
            let s = summary(c, &book(), &window())?;
            let tokens = TokenSlice {
                input: 1_000_000,
                ..TokenSlice::default()
            };
            let fast = book()
                .cost_usd("cursor-grok-4.6-xhigh-fast", tokens)
                .unwrap();
            let std = book().cost_usd("grok-4.6", tokens).unwrap();
            assert!((s.cost_usd - fast).abs() < 1e-9);
            assert!(fast > std);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn dashboard_returns_prev_summary_daily_series_and_model_mix() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let mut prev_bucket = sample_bucket(10, 500, 100, 1000, 100);
            prev_bucket.bucket_start =
                round_to_half_hour(Utc.with_ymd_and_hms(2026, 1, 5, 10, 0, 0).unwrap());
            let mut cur_bucket = sample_bucket(10, 1000, 200, 4000, 200);
            cur_bucket.bucket_start =
                round_to_half_hour(Utc.with_ymd_and_hms(2026, 2, 10, 10, 0, 0).unwrap());
            seed(c, vec![prev_bucket, cur_bucket], vec![]);

            let mut f = window();
            f.from = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
            f.to = Utc.with_ymd_and_hms(2026, 3, 3, 0, 0, 0).unwrap(); // 30 days
            let dash = dashboard(
                c,
                &book(),
                &f,
                DashboardOpts {
                    session_limit: 50,
                    force_daily: None,
                    include_calendar: true,
                    calendar_days: 365,
                },
            )?;
            assert_eq!(dash.summary.tokens.total, 5400);
            assert!(dash.summary.cache_savings_usd > 0.0);
            let prev = dash.prev_summary.expect("prev_summary");
            assert_eq!(prev.tokens.total, 1700);
            // 30-day dashboard automatically switches trend series to daily granularity (86400s).
            assert_eq!(dash.series.interval_seconds, 86400);
            assert_eq!(dash.series.points.len(), 30);
            assert_eq!(dash.distributions.model.len(), 1);
            assert_eq!(dash.distributions.model[0].cache_read, Some(4000));
            assert_eq!(dash.distributions.model[0].output, Some(200));
            assert!(dash.calendar.is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn cst_daily_series_and_calendar_align_with_cst_drilldown() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            // 2026-12-04 22:00 UTC == 2026-12-05 06:00 CST (+08:00)
            let mut b = sample_bucket(22, 1000, 0, 0, 0);
            b.bucket_start =
                round_to_half_hour(Utc.with_ymd_and_hms(2026, 12, 4, 22, 0, 0).unwrap());
            seed(c, vec![b], vec![]);

            let mut f = window();
            f.from = Utc.with_ymd_and_hms(2026, 11, 20, 16, 0, 0).unwrap();
            f.to = Utc.with_ymd_and_hms(2026, 12, 10, 16, 0, 0).unwrap();
            let cst_filter = f.clone().with_tz_offset(Some(480));

            let daily = series_daily(c, &book(), &cst_filter)?;
            let nonzero: Vec<_> = daily.points.iter().filter(|p| p.tokens > 0).collect();
            assert_eq!(nonzero.len(), 1);
            // CST 2026-12-05 midnight is 2026-12-04T16:00:00+00:00
            assert_eq!(nonzero[0].t, "2026-12-04T16:00:00+00:00");
            assert_eq!(nonzero[0].tokens, 1000);

            // Calendar under CST must bucket 2026-12-04T22:00Z into 2026-12-05.
            let ref_now = Utc.with_ymd_and_hms(2026, 12, 9, 0, 0, 0).unwrap();
            let prices = book();
            let mut resolver = PriceResolver::new(&prices);
            let cal_cst = calendar_with_prices(c, &mut resolver, &cst_filter, 365, ref_now)?;
            let day_cst = cal_cst.days.iter().find(|d| d.day == "2026-12-05");
            assert_eq!(day_cst.map(|d| d.tokens), Some(1000));
            assert!(cal_cst.days.iter().all(|d| d.day != "2026-12-04"));

            // Clicking 2026-12-05 in CST drills into [2026-12-04T16:00Z, 2026-12-05T16:00Z)
            let mut drill = cst_filter.clone();
            drill.from = Utc.with_ymd_and_hms(2026, 12, 4, 16, 0, 0).unwrap();
            drill.to = Utc.with_ymd_and_hms(2026, 12, 5, 16, 0, 0).unwrap();
            assert_eq!(summary(c, &prices, &drill)?.tokens.total, 1000);

            // Under UTC (tz_offset = 0), the same record belongs to UTC day 2026-12-04.
            let cal_utc = calendar_with_prices(c, &mut resolver, &f, 365, ref_now)?;
            assert_eq!(
                cal_utc
                    .days
                    .iter()
                    .find(|d| d.day == "2026-12-04")
                    .map(|d| d.tokens),
                Some(1000)
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn context_tiers_apply_consistently_across_all_query_paths() {
        use ai_usage_protocol::ContextTierTokens;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        let prices = book();
        let astra = prices.lookup("gpt-6.3-astra").unwrap();
        assert!(
            !astra.tiers.is_empty(),
            "embedded snapshot must include gpt-6.3-astra >272k tier"
        );

        db.with(|c| {
            // 1 bucket on 2026-01-15 10:00Z with std (<=200k), mid (200k..272k), and long (>272k).
            // gpt-6.3-astra base: $8/M in, $40/M out, $0.4/M cache_read.
            // gpt-6.3-astra >272k: $16/M in, $60/M out, $0.8/M cache_read.
            let mut b = sample_bucket(10, 300_000, 30_000, 1_500_000, 0);
            b.source = "pi".into();
            b.model = "gpt-6.3-astra".into();
            b.context_tiers = vec![
                ContextTierTokens {
                    min_context_tokens: 200_000,
                    input_tokens: 100_000,
                    output_tokens: 10_000,
                    cache_read_input_tokens: 500_000,
                    cache_creation_input_tokens: 0,
                    reasoning_output_tokens: 0,
                },
                ContextTierTokens {
                    min_context_tokens: 272_000,
                    input_tokens: 100_000,
                    output_tokens: 10_000,
                    cache_read_input_tokens: 500_000,
                    cache_creation_input_tokens: 0,
                    reasoning_output_tokens: 0,
                },
            ];
            seed(c, vec![b], vec![]);

            // Expected: $5.40 (flat $4.20 + $1.20 >272k surcharge; 200k band adds $0).
            let expected = 5.40;
            let eps = 1e-9;

            let short_f = window();
            assert!(!short_f.use_rollups());
            let sum_short = summary(c, &prices, &short_f)?;
            assert!((sum_short.cost_usd - expected).abs() < eps, "got {}", sum_short.cost_usd);
            assert_eq!(sum_short.tokens.total, 1_830_000);

            let dist = distributions(c, &prices, &short_f)?;
            assert!((dist.model[0].cost_usd - expected).abs() < eps);
            assert!((dist.source[0].cost_usd - expected).abs() < eps);
            assert!((dist.project[0].cost_usd - expected).abs() < eps);
            assert!((dist.host[0].cost_usd - expected).abs() < eps);

            let ser_30m = series(c, &prices, &short_f)?;
            let ser_30m_cost: f64 = ser_30m.points.iter().map(|p| p.cost_usd).sum();
            assert!((ser_30m_cost - expected).abs() < eps);

            let act = activity(c, &prices, &short_f)?;
            let act_cost: f64 = act.cells.iter().map(|c| c.cost_usd).sum();
            assert!((act_cost - expected).abs() < eps);

            // Wide window (>2 days): base uses daily_rollups, tiers read usage_bucket_tiers directly.
            let mut wide_f = window();
            wide_f.from = Utc.with_ymd_and_hms(2026, 1, 10, 0, 0, 0).unwrap();
            wide_f.to = Utc.with_ymd_and_hms(2026, 1, 20, 0, 0, 0).unwrap();
            assert!(wide_f.use_rollups());
            assert!((summary(c, &prices, &wide_f)?.cost_usd - expected).abs() < eps);

            let ser_daily_utc_cost: f64 = series_daily(c, &prices, &wide_f)?
                .points
                .iter()
                .map(|p| p.cost_usd)
                .sum();
            assert!((ser_daily_utc_cost - expected).abs() < eps);

            let cst_f = wide_f.clone().with_tz_offset(Some(480));
            let ser_daily_cst_cost: f64 = series_daily(c, &prices, &cst_f)?
                .points
                .iter()
                .map(|p| p.cost_usd)
                .sum();
            assert!((ser_daily_cst_cost - expected).abs() < eps);

            let ref_now = Utc.with_ymd_and_hms(2026, 1, 20, 0, 0, 0).unwrap();
            let mut resolver = PriceResolver::new(&prices);
            let cal_utc_cost: f64 = calendar_with_prices(c, &mut resolver, &wide_f, 30, ref_now)?
                .days
                .iter()
                .map(|d| d.cost_usd)
                .sum();
            assert!((cal_utc_cost - expected).abs() < eps);

            let cal_cst_cost: f64 = calendar_with_prices(c, &mut resolver, &cst_f, 30, ref_now)?
                .days
                .iter()
                .map(|d| d.cost_usd)
                .sum();
            assert!((cal_cst_cost - expected).abs() < eps);

            Ok(())
        })
        .unwrap();
    }
}
