use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ai_usage_protocol::{
    hash_token, host_id_from_token, is_valid_account_hash, is_valid_claim_hash, IngestRequest,
    JoinCreated, JoinPollResponse, JoinRequest, JoinStatus, JOIN_IP_LIMIT, JOIN_PENDING_MAX,
    JOIN_TTL_SECS,
};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use rand::{Rng, RngCore};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};

use crate::config::DashConfig;
use crate::db::{self, Db};
use crate::pricing::PriceBook;
use crate::query::{self, QueryFilter};

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Db>,
    pub pricing: Arc<RwLock<PriceBook>>,
    pub config: DashConfig,
    pub join_hits: Arc<Mutex<Vec<(String, Instant)>>>,
    pub data_dir: Arc<PathBuf>,
    pub pricing_override: Option<Arc<PathBuf>>,
    /// Serializes `/v1/pricing/update`; one upstream fetch at a time.
    pub pricing_busy: Arc<AtomicBool>,
}

#[derive(RustEmbed)]
#[folder = "web-dist"]
struct Assets;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/ingest", post(ingest))
        .route("/v1/public/dashboard", get(public_dashboard))
        .route("/v1/dashboard", get(dashboard))
        .route("/v1/calendar", get(calendar))
        .route("/v1/summary", get(summary))
        .route("/v1/series", get(series))
        .route("/v1/breakdown", get(breakdown))
        .route("/v1/distributions", get(distributions))
        .route("/v1/activity", get(activity))
        .route("/v1/sessions", get(sessions))
        .route("/v1/hosts", get(hosts))
        .route("/v1/hosts/{host_id}", delete(delete_host))
        .route("/v1/cursor-accounts", get(cursor_accounts))
        .route(
            "/v1/cursor-accounts/{account_hash}/archive",
            post(archive_cursor_account),
        )
        .route(
            "/v1/cursor-accounts/{account_hash}/restore",
            post(restore_cursor_account),
        )
        .route("/v1/filters", get(filters))
        .route("/v1/join", post(create_join))
        .route("/v1/join/{join_id}", get(poll_join))
        .route("/v1/joins", get(list_joins))
        .route("/v1/joins/{join_id}/approve", post(approve_join))
        .route("/v1/joins/{join_id}/deny", post(deny_join))
        .route("/v1/pricing", get(pricing_status))
        .route("/v1/pricing/update", post(update_pricing))
        .route("/v1/pricing/import", post(import_pricing))
        .route("/v1/tokens", get(list_tokens))
        .route("/v1/tokens/{host_id}", delete(revoke_token))
        .fallback(static_handler)
        .layer(middleware::from_fn(gzip_response))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn ingest(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let token = bearer(&headers).ok_or(ApiError::Unauthorized)?;
    let token_hash = hash_token(token);
    let host_id = st
        .db
        .with(|c| {
            let row = db::lookup_token(c, &token_hash)?;
            match row {
                Some(r) if !r.revoked => Ok(r.host_id),
                _ => anyhow::bail!("unauthorized"),
            }
        })
        .map_err(|_| ApiError::Unauthorized)?;

    let raw = decode_body(&headers, &body).map_err(|e| ApiError::Bad(e))?;
    let req: IngestRequest =
        serde_json::from_slice(&raw).map_err(|e| ApiError::Bad(e.to_string()))?;
    let hostname = req
        .hostname
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unknown".into());
    let agent_version = req.agent_version.clone();
    let timezone = req.timezone.clone();
    let resp = st
        .db
        .with(|c| {
            crate::ingest::ingest(
                c,
                &host_id,
                &hostname,
                agent_version.as_deref(),
                timezone.as_deref(),
                req,
            )
        })
        .map_err(ApiError::internal)?;
    Ok(Json(serde_json::to_value(resp).unwrap()))
}

#[derive(Debug, Deserialize)]
struct CommonQuery {
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    host: Option<String>,
    source: Option<String>,
    model: Option<String>,
    project: Option<String>,
    by: Option<String>,
    limit: Option<i64>,
    hide_projects: Option<bool>,
    daily: Option<bool>,
    calendar: Option<bool>,
    days: Option<i64>,
    tz_offset: Option<i32>,
}

fn filter_from(st: &AppState, q: &CommonQuery) -> QueryFilter {
    QueryFilter::from_params(
        q.from,
        q.to,
        q.host.clone(),
        q.source.clone(),
        q.model.clone(),
        q.project.clone(),
        q.hide_projects.unwrap_or(st.config.hide_projects),
    )
    .with_tz_offset(q.tz_offset)
}

async fn run_blocking<T, F>(f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

#[derive(Debug, Deserialize)]
struct PublicQuery {
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    source: Option<String>,
    model: Option<String>,
    daily: Option<bool>,
    calendar: Option<bool>,
    days: Option<i64>,
    tz_offset: Option<i32>,
}

async fn public_dashboard(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PublicQuery>,
) -> Result<Json<Value>, ApiError> {
    if !st.config.public_enabled {
        require_ui(&st, &headers)?;
    }
    let f = QueryFilter::from_params(q.from, q.to, None, q.source, q.model, None, true)
        .with_tz_offset(q.tz_offset);
    let opts = query::PublicDashboardOpts {
        force_daily: q.daily,
        include_calendar: q.calendar.unwrap_or(true),
        calendar_days: q.days.unwrap_or(365),
    };
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::public_dashboard(c, &book, &f, opts))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn dashboard(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let opts = query::DashboardOpts {
        session_limit: q.limit.unwrap_or(200).clamp(1, 500),
        force_daily: q.daily,
        include_calendar: q.calendar.unwrap_or(true),
        calendar_days: q.days.unwrap_or(365),
    };
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::dashboard(c, &book, &f, opts))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn calendar(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let days = q.days.unwrap_or(365);
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::calendar(c, &book, &f, days))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn summary(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::summary(c, &book, &f))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn series(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let force_daily = q.daily.unwrap_or(false);
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| {
            if force_daily {
                query::series_daily(c, &book, &f)
            } else {
                query::series(c, &book, &f)
            }
        })
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn breakdown(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let by = q.by.clone().unwrap_or_else(|| "tool".into());
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::breakdown(c, &book, &f, &by))
    })
    .await?;
    Ok(Json(json!({ "items": out })))
}

async fn distributions(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::distributions(c, &book, &f))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn activity(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let db = st.db.clone();
    let pricing = st.pricing.clone();
    let out = run_blocking(move || {
        let book = pricing.read().expect("pricing lock");
        db.with(|c| query::activity(c, &book, &f))
    })
    .await?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn sessions(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let db = st.db.clone();
    let out = run_blocking(move || db.with(|c| query::sessions(c, &f, limit))).await?;
    Ok(Json(json!({ "items": out })))
}

async fn hosts(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let out = st.db.with(query::hosts).map_err(ApiError::internal)?;
    Ok(Json(json!({ "items": out })))
}

async fn cursor_accounts(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let stale_days = st.config.cursor_stale_days;
    let out = st
        .db
        .with(|c| db::list_cursor_accounts(c, stale_days))
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "items": out, "stale_days": stale_days })))
}

async fn archive_cursor_account(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(account_hash): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    if !is_valid_account_hash(&account_hash) {
        return Err(ApiError::Bad("invalid account hash".into()));
    }
    let ok = st
        .db
        .with(|c| db::archive_cursor_account(c, &account_hash))
        .map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::Bad("account not found".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn restore_cursor_account(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(account_hash): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    if !is_valid_account_hash(&account_hash) {
        return Err(ApiError::Bad("invalid account hash".into()));
    }
    let ok = st
        .db
        .with(|c| db::restore_cursor_account(c, &account_hash))
        .map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::Bad("account not found".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn filters(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let f = filter_from(&st, &q);
    let out = st
        .db
        .with(|c| query::filter_options(c, &f))
        .map_err(ApiError::internal)?;
    Ok(Json(serde_json::to_value(out).unwrap()))
}

async fn create_join(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<JoinRequest>,
) -> Result<Json<JoinCreated>, ApiError> {
    let hostname = body.hostname.trim();
    if hostname.is_empty() {
        return Err(ApiError::Bad("hostname required".into()));
    }
    if !is_valid_claim_hash(&body.claim_hash) {
        return Err(ApiError::Bad("invalid claim_hash".into()));
    }
    if !allow_join_ip(&st, &client_ip(&headers)) {
        return Err(ApiError::Bad("too many join requests".into()));
    }
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let expires_at = (now + chrono::Duration::seconds(JOIN_TTL_SECS as i64)).to_rfc3339();
    let join_id = random_hex(16);
    let confirm_pin = format!("{:04}", rand::thread_rng().gen_range(0..10000));
    let hostname = hostname.to_string();
    let agent_version = body
        .agent_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    st.db
        .with(|c| {
            db::expire_stale_joins(c, &now_s)?;
            let n = db::pending_join_count(c, &now_s)?;
            if n >= JOIN_PENDING_MAX as i64 {
                anyhow::bail!("too many pending joins");
            }
            db::insert_join(
                c,
                &join_id,
                &body.claim_hash,
                &confirm_pin,
                &hostname,
                agent_version.as_deref(),
                &now_s,
                &expires_at,
            )
        })
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("too many pending") {
                ApiError::Bad(msg)
            } else {
                ApiError::internal(e)
            }
        })?;
    Ok(Json(JoinCreated {
        join_id,
        confirm_pin,
        expires_in: JOIN_TTL_SECS,
    }))
}

async fn poll_join(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(join_id): Path<String>,
) -> Result<Json<JoinPollResponse>, ApiError> {
    let secret = bearer(&headers).ok_or(ApiError::Unauthorized)?;
    let claim_hash = hash_token(secret);
    let now = Utc::now().to_rfc3339();
    let out = st
        .db
        .with(|c| {
            db::expire_stale_joins(c, &now)?;
            let row = db::get_join(c, &join_id)?.ok_or_else(|| anyhow::anyhow!("not found"))?;
            if row.claim_hash != claim_hash {
                anyhow::bail!("unauthorized");
            }
            let resp = match row.status.as_str() {
                "pending" => JoinPollResponse {
                    status: JoinStatus::Pending,
                    token: None,
                    host_id: None,
                    confirm_pin: Some(row.confirm_pin),
                },
                "approved" => match db::claim_join(c, &join_id)? {
                    Some((token, host_id)) => JoinPollResponse {
                        status: JoinStatus::Approved,
                        token: Some(token),
                        host_id: Some(host_id),
                        confirm_pin: None,
                    },
                    None => JoinPollResponse {
                        status: JoinStatus::Expired,
                        token: None,
                        host_id: None,
                        confirm_pin: None,
                    },
                },
                "denied" => JoinPollResponse {
                    status: JoinStatus::Denied,
                    token: None,
                    host_id: None,
                    confirm_pin: None,
                },
                _ => JoinPollResponse {
                    status: JoinStatus::Expired,
                    token: None,
                    host_id: None,
                    confirm_pin: None,
                },
            };
            Ok(resp)
        })
        .map_err(|e| {
            let msg = e.to_string();
            if msg == "unauthorized" {
                ApiError::Unauthorized
            } else if msg == "not found" {
                ApiError::Bad("join not found".into())
            } else {
                ApiError::internal(e)
            }
        })?;
    Ok(Json(out))
}

async fn list_joins(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let now = Utc::now().to_rfc3339();
    let items = st
        .db
        .with(|c| {
            db::expire_stale_joins(c, &now)?;
            db::list_pending_joins(c, &now)
        })
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "items": items })))
}

async fn approve_join(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(join_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let now = Utc::now().to_rfc3339();
    st.db
        .with(|c| {
            db::expire_stale_joins(c, &now)?;
            let row = db::get_join(c, &join_id)?.ok_or_else(|| anyhow::anyhow!("not found"))?;
            if row.status != "pending" {
                anyhow::bail!("not pending");
            }
            if row.expires_at <= now {
                anyhow::bail!("expired");
            }
            let token = new_token();
            let token_hash = hash_token(&token);
            let host_id = host_id_from_token(&token);
            let prefix: String = token.chars().take(12).collect();
            db::insert_token(c, &token_hash, &host_id, &prefix, None, &row.hostname)?;
            if !db::approve_join(c, &join_id, &token, &host_id)? {
                let _ = db::revoke_token(c, &host_id);
                anyhow::bail!("not pending");
            }
            Ok(())
        })
        .map_err(|e| {
            let msg = e.to_string();
            if msg == "not found" || msg == "not pending" || msg == "expired" {
                ApiError::Bad(msg)
            } else {
                ApiError::internal(e)
            }
        })?;
    Ok(Json(json!({ "ok": true })))
}

async fn deny_join(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(join_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let now = Utc::now().to_rfc3339();
    let ok = st
        .db
        .with(|c| {
            db::expire_stale_joins(c, &now)?;
            db::deny_join(c, &join_id)
        })
        .map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::Bad("join not found".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn list_tokens(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let items = st.db.with(db::list_tokens).map_err(ApiError::internal)?;
    Ok(Json(json!({ "items": items })))
}

async fn revoke_token(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let ok = st
        .db
        .with(|c| db::revoke_token(c, &host_id))
        .map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::Bad("token not found".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_host(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(host_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let outcome = st
        .db
        .with(|c| db::delete_host(c, &host_id))
        .map_err(ApiError::internal)?;
    match outcome {
        db::DeleteHostOutcome::Deleted => Ok(Json(json!({ "ok": true }))),
        db::DeleteHostOutcome::NotFound => Err(ApiError::Bad("host not found".into())),
        db::DeleteHostOutcome::NotRevoked => {
            Err(ApiError::Bad("revoke token before deleting host".into()))
        }
        db::DeleteHostOutcome::AccountScoped => Err(ApiError::Bad(
            "account-scoped host cannot be deleted".into(),
        )),
    }
}

async fn static_handler(uri: Uri) -> Response {
    if uri.path().starts_with("/v1/") {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            json!({"error": "not found"}).to_string(),
        )
            .into_response();
    }
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    if let Some(file) = Assets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            [(header::CONTENT_TYPE, mime.essence_str().to_string())],
            file.data,
        )
            .into_response();
    }
    if let Some(file) = Assets::get("index.html") {
        return (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            file.data,
        )
            .into_response();
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    v.strip_prefix("Bearer ").map(str::trim)
}

async fn pricing_status(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    Ok(Json(price_book_status(&st)))
}

/// Pulls the upstream LiteLLM table into the data dir, then swaps the in-memory
/// book. Costs are computed per query, so history is re-priced without restart.
async fn update_pricing(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let guard = BusyGuard::acquire(&st.pricing_busy)
        .ok_or_else(|| ApiError::Bad("价目表正在更新，请稍候".into()))?;
    let data_dir = st.data_dir.clone();
    let fetched = tokio::task::spawn_blocking(move || crate::pricing::fetch_and_store(&data_dir))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::Bad(format!("拉取上游价目表失败：{e}")))?;
    reload_price_book(&st)?;
    drop(guard);
    let mut out = price_book_status(&st);
    out["ok"] = json!(true);
    out["fetched"] = json!(fetched);
    Ok(Json(out))
}

/// Takes a price table uploaded by the operator (raw LiteLLM JSON or the
/// condensed snapshot) for a dash host that cannot reach upstream itself.
/// Same cache file and hot swap as `update_pricing`.
async fn import_pricing(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    require_ui(&st, &headers)?;
    let guard = BusyGuard::acquire(&st.pricing_busy)
        .ok_or_else(|| ApiError::Bad("价目表正在更新，请稍候".into()))?;
    let raw = decode_body(&headers, &body).map_err(ApiError::Bad)?;
    let data_dir = st.data_dir.clone();
    let imported =
        tokio::task::spawn_blocking(move || crate::pricing::import_and_store(&data_dir, &raw))
            .await
            .map_err(ApiError::internal)?
            .map_err(|e| ApiError::Bad(format!("导入价目表失败：{e}")))?;
    reload_price_book(&st)?;
    drop(guard);
    let mut out = price_book_status(&st);
    out["ok"] = json!(true);
    out["imported"] = json!(imported);
    Ok(Json(out))
}

/// Rebuilds the book from snapshot + cache + override and swaps it in.
fn reload_price_book(st: &AppState) -> Result<(), ApiError> {
    let book = PriceBook::load(
        &st.data_dir,
        st.pricing_override.as_ref().map(|p| p.as_path()),
    )
    .map_err(ApiError::internal)?;
    let mut w = st.pricing.write().expect("pricing lock");
    *w = book;
    Ok(())
}

fn price_book_status(st: &AppState) -> Value {
    let book = st.pricing.read().expect("pricing lock");
    json!({
        "updated_at": book.updated_at,
        "models": book.model_count(),
        "cached": book.cache_applied,
        "updating": st.pricing_busy.load(Ordering::SeqCst),
    })
}

/// Clears the in-flight flag on every exit path, error and panic alike.
struct BusyGuard(Arc<AtomicBool>);

impl BusyGuard {
    fn acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self(flag.clone()))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn require_ui(st: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if st.config.ui_token.is_empty() {
        return Ok(());
    }
    match bearer(headers) {
        Some(t) if t == st.config.ui_token => Ok(()),
        _ => Err(ApiError::Unauthorized),
    }
}

async fn gzip_response(req: Request, next: Next) -> Response {
    let accepts_gzip = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
    let resp = next.run(req).await;
    if !accepts_gzip || resp.headers().contains_key(header::CONTENT_ENCODING) {
        return resp;
    }
    let compressible = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.starts_with("application/json")
                || ct.starts_with("text/")
                || ct.contains("javascript")
                || ct.contains("svg")
        });
    if !compressible {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 32 * 1024 * 1024).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if bytes.len() < 512 {
        return Response::from_parts(parts, Body::from(bytes));
    }
    let mut enc = GzEncoder::new(Vec::with_capacity(bytes.len() / 3), Compression::fast());
    if enc.write_all(&bytes).is_err() {
        return Response::from_parts(parts, Body::from(bytes));
    }
    let Ok(gz) = enc.finish() else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts
        .headers
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    Response::from_parts(parts, Body::from(gz))
}

fn decode_body(headers: &HeaderMap, body: &Bytes) -> Result<Vec<u8>, String> {
    let enc = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if enc.eq_ignore_ascii_case("gzip") {
        let mut dec = GzDecoder::new(body.as_ref());
        let mut out = Vec::new();
        dec.read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    } else {
        Ok(body.to_vec())
    }
}

pub fn new_token() -> String {
    format!("aiu_{}", random_hex(32))
}

fn random_hex(nbytes: usize) -> String {
    let mut bytes = vec![0u8; nbytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

fn allow_join_ip(st: &AppState, ip: &str) -> bool {
    let now = Instant::now();
    let window = Duration::from_secs(JOIN_TTL_SECS);
    let mut hits = st.join_hits.lock().expect("join hits");
    hits.retain(|(_, t)| now.duration_since(*t) < window);
    if hits.iter().filter(|(k, _)| k == ip).count() >= JOIN_IP_LIMIT {
        return false;
    }
    hits.push((ip.to_string(), now));
    true
}

enum ApiError {
    Unauthorized,
    Bad(String),
    Internal(String),
}

impl ApiError {
    fn internal(err: impl std::fmt::Display) -> Self {
        Self::Internal(err.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"unauthorized"})),
            )
                .into_response(),
            Self::Bad(msg) => {
                (StatusCode::BAD_REQUEST, Json(json!({"error": msg}))).into_response()
            }
            Self::Internal(msg) => {
                tracing::error!("{msg}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":"internal"})),
                )
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DashConfig;
    use crate::pricing::PriceBook;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn app() -> (Router, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        let book = PriceBook::load(dir.path(), None).unwrap();
        let state = AppState {
            db: Arc::new(db),
            pricing: Arc::new(RwLock::new(book)),
            config: DashConfig::default(),
            join_hits: Arc::new(Mutex::new(Vec::new())),
            data_dir: Arc::new(dir.path().to_path_buf()),
            pricing_override: None,
            pricing_busy: Arc::new(AtomicBool::new(false)),
        };
        (router(state), dir)
    }

    async fn post_json(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(json!({}));
        (status, body)
    }

    async fn get_auth(app: Router, uri: &str, bearer: &str) -> (StatusCode, Value) {
        let res = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(json!({}));
        (status, body)
    }

    async fn get_json(app: Router, uri: &str) -> (StatusCode, Value) {
        let res = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        (status, body)
    }

    #[tokio::test]
    async fn unknown_v1_is_json_404() {
        let (app, _dir) = app();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/v1/nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "not found");
    }

    #[tokio::test]
    async fn pricing_status_reports_embedded_snapshot() {
        let (app, _dir) = app();
        let (status, body) = get_json(app, "/v1/pricing").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["models"].as_u64().unwrap() > 0);
        assert!(body["updated_at"].is_string());
        // Temp data dir holds no refreshed cache yet.
        assert_eq!(body["cached"], json!(false));
        assert_eq!(body["updating"], json!(false));
    }

    #[tokio::test]
    async fn pricing_update_rejects_concurrent_runs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        let state = AppState {
            db: Arc::new(db),
            pricing: Arc::new(RwLock::new(PriceBook::load(dir.path(), None).unwrap())),
            config: DashConfig::default(),
            join_hits: Arc::new(Mutex::new(Vec::new())),
            data_dir: Arc::new(dir.path().to_path_buf()),
            pricing_override: None,
            pricing_busy: Arc::new(AtomicBool::new(true)),
        };
        let (status, body) = post_json(router(state), "/v1/pricing/update", json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("正在更新"));
    }

    #[tokio::test]
    async fn pricing_import_accepts_uploaded_table() {
        let (app, _dir) = app();
        let table = json!({
            "test-import-model": {"input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6}
        });
        let (status, body) = post_json(app.clone(), "/v1/pricing/import", table).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["imported"], 1);
        assert_eq!(body["cached"], json!(true));
        let (status, body) = post_json(app, "/v1/pricing/import", json!({"foo": 1})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("导入价目表失败"));
    }

    #[tokio::test]
    async fn distributions_route_shape() {
        let (app, _dir) = app();
        let (status, body) = get_json(app, "/v1/distributions").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["host"].is_array());
        assert!(body["source"].is_array());
        assert!(body["model"].is_array());
        assert!(body["project"].is_array());
    }

    #[tokio::test]
    async fn series_route_reports_grid_and_fills_empty_bins() {
        let (app, _dir) = app();
        let (status, body) = get_json(
            app,
            "/v1/series?from=2026-01-01T00:00:00Z&to=2026-01-31T00:00:00Z",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["from"], "2026-01-01T00:00:00+00:00");
        assert_eq!(body["to"], "2026-01-31T00:00:00+00:00");
        assert_eq!(body["interval_seconds"], 3600);
        let points = body["points"].as_array().unwrap();
        assert_eq!(points.len(), 720);
        assert!(points
            .iter()
            .all(|p| p["tokens"] == 0 && p["cost_usd"] == 0.0));
    }

    #[tokio::test]
    async fn activity_route_has_168_cells() {
        let (app, _dir) = app();
        let (status, body) = get_json(app, "/v1/activity").await;
        assert_eq!(status, StatusCode::OK);
        let cells = body["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 168);
        assert_eq!(cells[0]["dow"], 0);
        assert_eq!(cells[0]["hour"], 0);
        assert_eq!(cells[167]["dow"], 6);
        assert_eq!(cells[167]["hour"], 23);
        assert_eq!(cells[0]["tokens"], 0);
        assert!(cells[0]["cost_usd"].is_number());
    }

    fn join_body(secret: &str) -> Value {
        json!({
            "hostname": "box",
            "agent_version": "0.1.0",
            "claim_hash": hash_token(secret),
        })
    }

    #[tokio::test]
    async fn join_approve_claim_once() {
        let (app, _dir) = app();
        let secret = "claim-secret-one";
        let (st, created) = post_json(app.clone(), "/v1/join", join_body(secret)).await;
        assert_eq!(st, StatusCode::OK, "{created}");
        let join_id = created["join_id"].as_str().unwrap().to_string();
        let pin = created["confirm_pin"].as_str().unwrap().to_string();
        assert_eq!(pin.len(), 4);
        assert_eq!(created["expires_in"], JOIN_TTL_SECS);

        let (st, poll) = get_auth(app.clone(), &format!("/v1/join/{join_id}"), secret).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(poll["status"], "pending");
        assert_eq!(poll["confirm_pin"], pin);

        let (st, listed) = get_json(app.clone(), "/v1/joins").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        assert_eq!(listed["items"][0]["confirm_pin"], pin);

        let (st, _) = post_json(
            app.clone(),
            &format!("/v1/joins/{join_id}/approve"),
            json!({}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, claimed) = get_auth(app.clone(), &format!("/v1/join/{join_id}"), secret).await;
        assert_eq!(st, StatusCode::OK, "{claimed}");
        assert_eq!(claimed["status"], "approved");
        let token = claimed["token"].as_str().unwrap();
        assert!(token.starts_with("aiu_"));
        assert!(claimed["host_id"].as_str().unwrap().len() == 32);

        let (st, again) = get_auth(app.clone(), &format!("/v1/join/{join_id}"), secret).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(again["status"], "expired");
        assert!(again.get("token").is_none() || again["token"].is_null());

        let (st, listed) = get_json(app, "/v1/joins").await;
        assert_eq!(st, StatusCode::OK);
        assert!(listed["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn join_wrong_secret_is_401() {
        let (app, _dir) = app();
        let (st, created) = post_json(app.clone(), "/v1/join", join_body("right")).await;
        assert_eq!(st, StatusCode::OK);
        let join_id = created["join_id"].as_str().unwrap();
        let (st, _) = get_auth(app, &format!("/v1/join/{join_id}"), "wrong").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn join_deny_then_poll() {
        let (app, _dir) = app();
        let secret = "deny-me";
        let (st, created) = post_json(app.clone(), "/v1/join", join_body(secret)).await;
        assert_eq!(st, StatusCode::OK);
        let join_id = created["join_id"].as_str().unwrap();
        let (st, _) = post_json(app.clone(), &format!("/v1/joins/{join_id}/deny"), json!({})).await;
        assert_eq!(st, StatusCode::OK);
        let (st, poll) = get_auth(app, &format!("/v1/join/{join_id}"), secret).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(poll["status"], "denied");
        assert!(poll.get("token").is_none() || poll["token"].is_null());
    }

    #[tokio::test]
    async fn join_rejects_bad_claim_hash() {
        let (app, _dir) = app();
        let (st, _) = post_json(
            app,
            "/v1/join",
            json!({"hostname": "box", "claim_hash": "nope"}),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn dashboard_route_and_gzip_compression() {
        let (app, _dir) = app();
        let req = Request::builder()
            .uri("/v1/dashboard?from=2026-01-01T00:00:00Z&to=2026-01-31T00:00:00Z")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("gzip")
        );
        let raw = resp.into_body().collect().await.unwrap().to_bytes();
        let mut dec = GzDecoder::new(raw.as_ref());
        let mut json_str = String::new();
        dec.read_to_string(&mut json_str).unwrap();
        let body: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(body["series"]["interval_seconds"], 86400);
        assert_eq!(body["series"]["points"].as_array().unwrap().len(), 30);
        assert_eq!(body["activity"]["cells"].as_array().unwrap().len(), 168);
        assert!(body["prev_summary"].is_object());
        assert!(body["calendar"]["days"].is_array());
    }

    #[tokio::test]
    async fn public_dashboard_strips_sensitive_fields_and_ignores_host_project_filters() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        let bucket_time = chrono::DateTime::parse_from_rfc3339("2026-01-15T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let req = IngestRequest {
            schema_version: 1,
            hostname: Some("secret-host".into()),
            agent_version: Some("0.10.0".into()),
            timezone: Some("+08:00".into()),
            buckets: vec![ai_usage_protocol::UsageBucket {
                source: "codex".into(),
                model: "gpt-5.4".into(),
                project: "secret-project".into(),
                bucket_start: bucket_time,
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_input_tokens: 200,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 100,
                total_tokens: 1800,
                account_hash: String::new(),
                account_label: String::new(),
                context_tiers: Vec::new(),
            }],
            sessions: vec![ai_usage_protocol::UsageSession {
                source: "codex".into(),
                project: "secret-project".into(),
                session_hash: "sess_secret_123".into(),
                first_message_at: bucket_time,
                last_message_at: bucket_time,
                duration_seconds: 120,
                active_seconds: 45,
                message_count: 10,
                user_message_count: 4,
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_input_tokens: 200,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 100,
                total_tokens: 1800,
            }],
            cursor_accounts: Vec::new(),
        };
        db.with(|c| {
            crate::ingest::ingest(c, "host_secret_1", "secret-host", Some("0.10.0"), Some("+08:00"), req)
        })
        .unwrap();

        let state = AppState {
            db: Arc::new(db),
            pricing: Arc::new(RwLock::new(PriceBook::load(dir.path(), None).unwrap())),
            config: DashConfig::default(),
            join_hits: Arc::new(Mutex::new(Vec::new())),
            data_dir: Arc::new(dir.path().to_path_buf()),
            pricing_override: None,
            pricing_busy: Arc::new(AtomicBool::new(false)),
        };
        let app = router(state);

        // Even when host/project filters are supplied, public endpoint ignores them and leaks nothing.
        let (status, body) = get_json(
            app,
            "/v1/public/dashboard?from=2026-01-01T00:00:00Z&to=2026-01-31T00:00:00Z&host=other&project=other",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["summary"]["tokens"]["total"], 1800);
        assert_eq!(body["summary"]["sessions"], 1);
        assert!(body["summary"].get("hosts").is_none());
        assert!(body["prev_summary"].get("hosts").is_none());
        assert!(body.get("hosts").is_none());
        assert!(body.get("sessions").is_none());
        assert!(body["distributions"].get("host").is_none());
        assert!(body["distributions"].get("project").is_none());
        assert!(body["filters"].get("projects").is_none());
        assert_eq!(body["distributions"]["source"][0]["key"], "codex");
        assert_eq!(body["distributions"]["model"][0]["key"], "gpt-5.4");
        assert_eq!(body["filters"]["sources"], json!(["codex"]));
        assert_eq!(body["filters"]["models"], json!(["gpt-5.4"]));
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(!serialized.contains("secret-host"));
        assert!(!serialized.contains("secret-project"));
        assert!(!serialized.contains("host_secret_1"));
        assert!(!serialized.contains("sess_secret_123"));
    }

    #[tokio::test]
    async fn public_dashboard_respects_ui_token_and_public_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(&dir.path().join("t.sqlite")).unwrap());
        let pricing = Arc::new(RwLock::new(PriceBook::load(dir.path(), None).unwrap()));

        let make_app = |public_enabled: bool| {
            let mut cfg = DashConfig::default();
            cfg.ui_token = "top-secret".into();
            cfg.public_enabled = public_enabled;
            router(AppState {
                db: db.clone(),
                pricing: pricing.clone(),
                config: cfg,
                join_hits: Arc::new(Mutex::new(Vec::new())),
                data_dir: Arc::new(dir.path().to_path_buf()),
                pricing_override: None,
                pricing_busy: Arc::new(AtomicBool::new(false)),
            })
        };

        // Default (public_enabled = false): still gated by ui_token.
        let (st, _) = get_json(make_app(false), "/v1/public/dashboard").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Opt-in (public_enabled = true): public route is open, private routes stay gated.
        let (st, _) = get_json(make_app(true), "/v1/public/dashboard").await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = get_json(make_app(true), "/v1/dashboard").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _) = get_json(make_app(true), "/v1/hosts").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
}
