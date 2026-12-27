//! Agent ↔ dash contract: ingest (`schema_version = 1`) and join enrollment.
//!
//! Both are agent-initiated. Dash never opens a connection to a host.
//!
//! `cache_read` and `cache_creation` stay in separate fields. Merging them would
//! make cost estimates unrecoverable (Anthropic `cache_creation` is 12.5× `cache_read`).

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u32 = 1;
pub const BUCKET_BATCH: usize = 100;
pub const SESSION_BATCH: usize = 500;

/// Join request lifetime. After this the row is expired; an approved-but-unclaimed
/// token is revoked.
pub const JOIN_TTL_SECS: u64 = 600;
/// Max rows in `pending` at once (not expired).
pub const JOIN_PENDING_MAX: usize = 32;
/// Per-IP create cap inside one TTL window.
pub const JOIN_IP_LIMIT: usize = 10;

pub const SOURCE_CLAUDE_CODE: &str = "claude-code";
pub const SOURCE_CODEX: &str = "codex";
pub const SOURCE_GROK: &str = "grok";
pub const SOURCE_PI: &str = "pi";
pub const SOURCE_AGY: &str = "agy";
pub const SOURCE_CURSOR: &str = "cursor";

pub const KNOWN_SOURCES: &[&str] = &[
    SOURCE_CLAUDE_CODE,
    SOURCE_CODEX,
    SOURCE_GROK,
    SOURCE_PI,
    SOURCE_AGY,
    SOURCE_CURSOR,
];

pub fn is_known_source(source: &str) -> bool {
    KNOWN_SOURCES.contains(&source)
}

/// Account-scoped sources rewrite ingest identity to `acct:<hash>` so the same
/// login on two machines is one row, not two.
pub fn is_account_scoped(source: &str) -> bool {
    source == SOURCE_CURSOR
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestRequest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub agent_version: Option<String>,
    /// Agent local UTC offset at ingest time, e.g. `+08:00`. Display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default)]
    pub buckets: Vec<UsageBucket>,
    #[serde(default)]
    pub sessions: Vec<UsageSession>,
    /// Cursor 账号套餐快照（additive，可选）：agent 拉取并归一化后的数字，
    /// 不含凭证与原始响应。旧 dash 忽略该字段，旧 agent 不发送。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cursor_accounts: Vec<CursorAccountUsage>,
}

/// 某个 Cursor 账号在 `fetched_at` 时刻的套餐用量快照。
/// 百分比与账期字段保持服务端原始数值，不做换算。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CursorAccountUsage {
    pub account_hash: String,
    #[serde(default)]
    pub account_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub membership: Option<String>,
    /// 当前账期起止（服务端原值）。`billing_cycle_start` 为后加字段，旧 agent 不发送。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_cycle_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_cycle_end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_percent: Option<f64>,
    /// Bot/Sand 配额：服务端 `usagePercent` 原始数值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_period_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_next_reset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_available: Option<bool>,
    /// 本账期总消耗（cents）：`plan.used` + `breakdown.bonus`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_used_cents: Option<i64>,
    pub fetched_at: DateTime<Utc>,
}

impl CursorAccountUsage {
    pub fn normalize(mut self) -> Self {
        self.account_hash = clamp(&self.account_hash, 64);
        self.account_label = clamp(&self.account_label, 200);
        self
    }
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Fixed lower-bound context-length thresholds (in tokens) tracked by
/// single-request parsers. Request context is `input + cache_read + cache_creation`:
/// `(200_000, 272_000]` -> `200_000`; `> 272_000` -> `272_000`.
pub const CONTEXT_TIER_THRESHOLDS: &[i64] = &[200_000, 272_000];

/// Returns the highest configured tier threshold strictly exceeded by `context_tokens`.
pub fn context_tier_for(context_tokens: i64) -> Option<i64> {
    CONTEXT_TIER_THRESHOLDS
        .iter()
        .rev()
        .copied()
        .find(|&threshold| context_tokens > threshold)
}

/// Subset of a bucket's tokens originating from requests whose context size
/// exceeded `min_context_tokens` (and stayed at or below the next higher tier).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextTierTokens {
    pub min_context_tokens: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
    #[serde(default)]
    pub reasoning_output_tokens: i64,
}

impl ContextTierTokens {
    pub fn total_tokens(&self) -> i64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_input_tokens
            + self.cache_creation_input_tokens
            + self.reasoning_output_tokens
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageBucket {
    pub source: String,
    pub model: String,
    pub project: String,
    pub bucket_start: DateTime<Utc>,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
    #[serde(default)]
    pub reasoning_output_tokens: i64,
    #[serde(default)]
    pub total_tokens: i64,
    /// SHA-256 prefix of the cloud account id. Empty means a machine-scoped source.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_hash: String,
    /// Display label for the account row (email, else a short hash).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_label: String,
    /// Optional breakdown of tokens from requests above long-context thresholds.
    /// Strictly a subset of the top-level bucket totals; empty for standard-only buckets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_tiers: Vec<ContextTierTokens>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageSession {
    pub source: String,
    pub project: String,
    pub session_hash: String,
    pub first_message_at: DateTime<Utc>,
    pub last_message_at: DateTime<Utc>,
    #[serde(default)]
    pub duration_seconds: i64,
    #[serde(default)]
    pub active_seconds: i64,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub user_message_count: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
    #[serde(default)]
    pub reasoning_output_tokens: i64,
    #[serde(default)]
    pub total_tokens: i64,
}

impl UsageBucket {
    pub fn normalize(mut self) -> Self {
        self.source = clamp(&self.source, 64);
        self.model = clamp_nonempty(&self.model, 100);
        self.project = clamp_nonempty(&self.project, 200);
        self.account_hash = clamp(&self.account_hash, 64);
        self.account_label = clamp(&self.account_label, 200);
        self.input_tokens = self.input_tokens.max(0);
        self.output_tokens = self.output_tokens.max(0);
        self.cache_read_input_tokens = self.cache_read_input_tokens.max(0);
        self.cache_creation_input_tokens = self.cache_creation_input_tokens.max(0);
        self.reasoning_output_tokens = self.reasoning_output_tokens.max(0);
        self.total_tokens = self.token_score();
        self.bucket_start = round_to_half_hour(self.bucket_start);
        self.context_tiers = normalize_context_tiers(
            std::mem::take(&mut self.context_tiers),
            self.input_tokens,
            self.output_tokens,
            self.cache_read_input_tokens,
            self.cache_creation_input_tokens,
            self.reasoning_output_tokens,
        );
        self
    }

    pub fn token_score(&self) -> i64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_input_tokens
            + self.cache_creation_input_tokens
            + self.reasoning_output_tokens
    }

    /// Client-side identity (host is assigned by the server from the token).
    ///
    /// Account-scoped buckets include `account_hash` so switching logins on one
    /// machine does not collide incremental state.
    pub fn client_key(&self) -> String {
        if self.account_hash.is_empty() {
            format!(
                "{}|{}|{}|{}",
                self.source,
                self.model,
                self.project,
                self.bucket_start.to_rfc3339()
            )
        } else {
            format!(
                "{}|{}|{}|{}|{}",
                self.source,
                self.account_hash,
                self.model,
                self.project,
                self.bucket_start.to_rfc3339()
            )
        }
    }

    pub fn content_hash(&self) -> String {
        let base = [
            self.input_tokens.to_string(),
            self.output_tokens.to_string(),
            self.cache_read_input_tokens.to_string(),
            self.cache_creation_input_tokens.to_string(),
            self.reasoning_output_tokens.to_string(),
            self.total_tokens.to_string(),
        ];
        if self.context_tiers.is_empty() {
            let refs: Vec<&str> = base.iter().map(String::as_str).collect();
            return hash_parts(&refs);
        }
        let mut parts: Vec<String> = base.into_iter().collect();
        for t in &self.context_tiers {
            parts.push(format!(
                "tier:{}:{}:{}:{}:{}:{}",
                t.min_context_tokens,
                t.input_tokens,
                t.output_tokens,
                t.cache_read_input_tokens,
                t.cache_creation_input_tokens,
                t.reasoning_output_tokens,
            ));
        }
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        hash_parts(&refs)
    }
}

impl UsageSession {
    pub fn normalize(mut self) -> Self {
        self.source = clamp(&self.source, 64);
        self.project = clamp_nonempty(&self.project, 200);
        self.session_hash = clamp(&self.session_hash, 64);
        self.duration_seconds = self.duration_seconds.max(0);
        self.active_seconds = self.active_seconds.max(0);
        self.message_count = self.message_count.max(0);
        self.user_message_count = self.user_message_count.max(0);
        self.input_tokens = self.input_tokens.max(0);
        self.output_tokens = self.output_tokens.max(0);
        self.cache_read_input_tokens = self.cache_read_input_tokens.max(0);
        self.cache_creation_input_tokens = self.cache_creation_input_tokens.max(0);
        self.reasoning_output_tokens = self.reasoning_output_tokens.max(0);
        self.total_tokens = self.token_score();
        self
    }

    pub fn token_score(&self) -> i64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_input_tokens
            + self.cache_creation_input_tokens
            + self.reasoning_output_tokens
    }

    pub fn client_key(&self) -> String {
        format!("{}|{}", self.source, self.session_hash)
    }

    pub fn content_hash(&self) -> String {
        hash_parts(&[
            &self.project,
            &self.first_message_at.to_rfc3339(),
            &self.last_message_at.to_rfc3339(),
            &self.duration_seconds.to_string(),
            &self.active_seconds.to_string(),
            &self.message_count.to_string(),
            &self.user_message_count.to_string(),
            &self.input_tokens.to_string(),
            &self.output_tokens.to_string(),
            &self.cache_read_input_tokens.to_string(),
            &self.cache_creation_input_tokens.to_string(),
            &self.reasoning_output_tokens.to_string(),
            &self.total_tokens.to_string(),
        ])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IngestResponse {
    #[serde(default)]
    pub ingested: u64,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default)]
    pub dropped: DroppedStats,
    #[serde(default)]
    pub protected: ProtectedStats,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DroppedStats {
    #[serde(default)]
    pub buckets: u64,
    #[serde(default)]
    pub unknown_sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProtectedStats {
    #[serde(default)]
    pub buckets: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// SHA-256 hex of the agent-held claim secret.
    pub claim_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinCreated {
    pub join_id: String,
    pub confirm_pin: String,
    pub expires_in: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinStatus {
    Pending,
    Approved,
    Denied,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinPollResponse {
    pub status: JoinStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_pin: Option<String>,
}

/// SHA-256 hex (64 lowercase chars). Same width as [`hash_token`].
pub fn is_valid_claim_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn round_to_half_hour(ts: DateTime<Utc>) -> DateTime<Utc> {
    let minute = if ts.minute() < 30 { 0 } else { 30 };
    ts.with_minute(minute)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(ts)
}

pub fn utc_day(ts: DateTime<Utc>) -> String {
    format!("{:04}-{:02}-{:02}", ts.year(), ts.month(), ts.day())
}

pub fn session_hash_from_id(session_id: &str) -> String {
    hash_parts(&[session_id])
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Stable host identity derived from the ingest token. Payload hostnames are display-only.
pub fn host_id_from_token(token: &str) -> String {
    hex::encode(&Sha256::digest(token.as_bytes())[..16])
}

/// Account identity stored as `hosts.host_id`. `hash` must already be validated.
pub fn account_host_id(hash: &str) -> String {
    format!("acct:{hash}")
}

/// SHA-256 prefix of the cloud subject, same width as [`host_id_from_token`].
pub fn account_hash_from_sub(sub: &str) -> String {
    hex::encode(&Sha256::digest(sub.as_bytes())[..16])
}

/// Exactly 32 lowercase hex chars. Dash must not concatenate untrusted text into `host_id`.
pub fn is_valid_account_hash(hash: &str) -> bool {
    hash.len() == 32 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hash_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update([0u8]);
        }
        hasher.update(p.as_bytes());
    }
    hex::encode(&hasher.finalize()[..8])
}

fn clamp(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        t.chars().take(max).collect()
    }
}

/// Accept `+HH:MM` / `-HH:MM`. Anything else is dropped.
pub fn normalize_timezone(raw: &str) -> Option<String> {
    let t = raw.trim();
    let b = t.as_bytes();
    if t.len() != 6 || (b[0] != b'+' && b[0] != b'-') || b[3] != b':' {
        return None;
    }
    if !t[1..3].bytes().all(|c| c.is_ascii_digit()) || !t[4..6].bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let h: i32 = t[1..3].parse().ok()?;
    let m: i32 = t[4..6].parse().ok()?;
    if h > 14 || m > 59 {
        return None;
    }
    Some(t.to_string())
}

fn normalize_context_tiers(
    tiers: Vec<ContextTierTokens>,
    mut rem_input: i64,
    mut rem_output: i64,
    mut rem_cache_read: i64,
    mut rem_cache_creation: i64,
    mut rem_reasoning: i64,
) -> Vec<ContextTierTokens> {
    if tiers.is_empty() {
        return Vec::new();
    }
    let mut merged: std::collections::BTreeMap<i64, ContextTierTokens> =
        std::collections::BTreeMap::new();
    for t in tiers {
        if t.min_context_tokens <= 0 {
            continue;
        }
        let e = merged
            .entry(t.min_context_tokens)
            .or_insert_with(|| ContextTierTokens {
                min_context_tokens: t.min_context_tokens,
                ..ContextTierTokens::default()
            });
        e.input_tokens = e.input_tokens.saturating_add(t.input_tokens.max(0));
        e.output_tokens = e.output_tokens.saturating_add(t.output_tokens.max(0));
        e.cache_read_input_tokens = e
            .cache_read_input_tokens
            .saturating_add(t.cache_read_input_tokens.max(0));
        e.cache_creation_input_tokens = e
            .cache_creation_input_tokens
            .saturating_add(t.cache_creation_input_tokens.max(0));
        e.reasoning_output_tokens = e
            .reasoning_output_tokens
            .saturating_add(t.reasoning_output_tokens.max(0));
    }
    // Clamp from highest tier down so tier sums never exceed the bucket totals.
    let mut out = Vec::with_capacity(merged.len());
    for (_, mut t) in merged.into_iter().rev() {
        t.input_tokens = t.input_tokens.min(rem_input);
        rem_input -= t.input_tokens;
        t.output_tokens = t.output_tokens.min(rem_output);
        rem_output -= t.output_tokens;
        t.cache_read_input_tokens = t.cache_read_input_tokens.min(rem_cache_read);
        rem_cache_read -= t.cache_read_input_tokens;
        t.cache_creation_input_tokens = t.cache_creation_input_tokens.min(rem_cache_creation);
        rem_cache_creation -= t.cache_creation_input_tokens;
        t.reasoning_output_tokens = t.reasoning_output_tokens.min(rem_reasoning);
        rem_reasoning -= t.reasoning_output_tokens;
        if t.total_tokens() > 0 {
            out.push(t);
        }
    }
    out.reverse();
    out
}

fn clamp_nonempty(s: &str, max: usize) -> String {
    let t = clamp(s, max);
    if t.is_empty() {
        "unknown".into()
    } else {
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_hour_rounding() {
        let ts = DateTime::parse_from_rfc3339("2026-01-15T10:17:42Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            round_to_half_hour(ts).to_rfc3339(),
            "2026-01-15T10:00:00+00:00"
        );
        let ts = DateTime::parse_from_rfc3339("2026-01-15T10:30:01Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            round_to_half_hour(ts).to_rfc3339(),
            "2026-01-15T10:30:00+00:00"
        );
    }

    #[test]
    fn content_hash_stable() {
        let b = UsageBucket {
            source: "codex".into(),
            model: "gpt-5.4".into(),
            project: "demo".into(),
            bucket_start: round_to_half_hour(Utc::now()),
            input_tokens: 1,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 4,
            total_tokens: 0,
            account_hash: String::new(),
            account_label: String::new(),
            context_tiers: Vec::new(),
        }
        .normalize();
        assert_eq!(b.content_hash(), b.clone().content_hash());
        assert_eq!(b.total_tokens, 10);
    }

    #[test]
    fn session_token_fields_default_and_hash() {
        let json = r#"{
            "source":"codex",
            "project":"demo",
            "session_hash":"abc",
            "first_message_at":"2026-01-15T10:00:00Z",
            "last_message_at":"2026-01-15T10:01:00Z"
        }"#;
        let s: UsageSession = serde_json::from_str(json).unwrap();
        assert_eq!(s.total_tokens, 0);
        let hashed = s.clone().normalize();
        assert_eq!(hashed.content_hash(), hashed.clone().content_hash());
        let mut with_tokens = hashed.clone();
        with_tokens.input_tokens = 10;
        with_tokens = with_tokens.normalize();
        assert_eq!(with_tokens.total_tokens, 10);
        assert_ne!(hashed.content_hash(), with_tokens.content_hash());
    }

    #[test]
    fn timezone_offset_is_validated() {
        assert_eq!(normalize_timezone("+08:00").as_deref(), Some("+08:00"));
        assert_eq!(normalize_timezone(" -05:30 ").as_deref(), Some("-05:30"));
        assert_eq!(normalize_timezone("UTC+8"), None);
        assert_eq!(normalize_timezone("+25:00"), None);
        let json = r#"{"schema_version":1}"#;
        let req: IngestRequest = serde_json::from_str(json).unwrap();
        assert!(req.timezone.is_none());
    }

    #[test]
    fn missing_account_fields_default_empty() {
        let json = r#"{
            "source":"codex",
            "model":"gpt-5.4",
            "project":"demo",
            "bucket_start":"2026-01-15T10:00:00Z"
        }"#;
        let b: UsageBucket = serde_json::from_str(json).unwrap();
        assert!(b.account_hash.is_empty());
        assert!(b.account_label.is_empty());
    }

    #[test]
    fn account_hash_helpers() {
        let hash = account_hash_from_sub("user_abc");
        assert!(is_valid_account_hash(&hash));
        assert_eq!(hash.len(), 32);
        assert_eq!(account_host_id(&hash), format!("acct:{hash}"));
        assert!(!is_valid_account_hash(""));
        assert!(!is_valid_account_hash(&hash.to_uppercase()));
        assert!(!is_valid_account_hash("gggggggggggggggggggggggggggggggg"));
        assert!(!is_valid_account_hash("abc"));
    }

    #[test]
    fn client_key_includes_account_hash() {
        let ts = DateTime::parse_from_rfc3339("2026-01-15T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut b = UsageBucket {
            source: SOURCE_CURSOR.into(),
            model: "composer-1".into(),
            project: "unknown".into(),
            bucket_start: ts,
            input_tokens: 1,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            total_tokens: 0,
            account_hash: String::new(),
            account_label: String::new(),
            context_tiers: Vec::new(),
        };
        let machine = b.client_key();
        b.account_hash = account_hash_from_sub("acct-a");
        let a = b.client_key();
        b.account_hash = account_hash_from_sub("acct-b");
        let c = b.client_key();
        assert_ne!(machine, a);
        assert_ne!(a, c);
        assert!(a.contains(&account_hash_from_sub("acct-a")));
    }

    #[test]
    fn join_types_roundtrip() {
        let req = JoinRequest {
            hostname: "box".into(),
            agent_version: Some("0.1.0".into()),
            claim_hash: hash_token("secret"),
        };
        assert!(is_valid_claim_hash(&req.claim_hash));
        assert!(!is_valid_claim_hash("abc"));
        let created = JoinCreated {
            join_id: "ab".repeat(16),
            confirm_pin: "4821".into(),
            expires_in: JOIN_TTL_SECS,
        };
        let raw = serde_json::to_string(&created).unwrap();
        let back: JoinCreated = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.confirm_pin, "4821");
        let poll = JoinPollResponse {
            status: JoinStatus::Approved,
            token: Some("aiu_x".into()),
            host_id: Some("h".into()),
            confirm_pin: None,
        };
        let v = serde_json::to_value(&poll).unwrap();
        assert_eq!(v["status"], "approved");
        assert_eq!(v["token"], "aiu_x");
    }

    #[test]
    fn account_label_is_clamped() {
        let ts = DateTime::parse_from_rfc3339("2026-01-15T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let b = UsageBucket {
            source: SOURCE_CURSOR.into(),
            model: "m".into(),
            project: "p".into(),
            bucket_start: ts,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            total_tokens: 0,
            account_hash: "x".repeat(80),
            account_label: "y".repeat(250),
            context_tiers: Vec::new(),
        }
        .normalize();
        assert_eq!(b.account_hash.chars().count(), 64);
        assert_eq!(b.account_label.chars().count(), 200);
    }

    #[test]
    fn context_tiers_normalize_clamp_and_hash() {
        assert_eq!(context_tier_for(200_000), None);
        assert_eq!(context_tier_for(200_001), Some(200_000));
        assert_eq!(context_tier_for(272_000), Some(200_000));
        assert_eq!(context_tier_for(272_001), Some(272_000));

        let ts = DateTime::parse_from_rfc3339("2026-01-15T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let base = UsageBucket {
            source: SOURCE_PI.into(),
            model: "gpt-6.3-astra".into(),
            project: "demo".into(),
            bucket_start: ts,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_input_tokens: 500_000,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 10,
            total_tokens: 0,
            account_hash: String::new(),
            account_label: String::new(),
            context_tiers: Vec::new(),
        }
        .normalize();
        let mut with_tiers = base.clone();
        with_tiers.context_tiers = vec![
            ContextTierTokens {
                min_context_tokens: 272_000,
                input_tokens: 80,
                output_tokens: 40,
                cache_read_input_tokens: 400_000,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 5,
            },
            // Duplicate threshold merges; excess over bucket total is clamped.
            ContextTierTokens {
                min_context_tokens: 200_000,
                input_tokens: 999,
                output_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
            },
        ];
        with_tiers = with_tiers.normalize();
        assert_eq!(with_tiers.context_tiers.len(), 2);
        assert_eq!(with_tiers.context_tiers[0].min_context_tokens, 200_000);
        assert_eq!(with_tiers.context_tiers[0].input_tokens, 20);
        assert_eq!(with_tiers.context_tiers[1].min_context_tokens, 272_000);
        assert_eq!(with_tiers.context_tiers[1].input_tokens, 80);
        assert_ne!(base.content_hash(), with_tiers.content_hash());

        // Standard-only buckets omit `context_tiers` on the wire.
        let json = serde_json::to_string(&base).unwrap();
        assert!(!json.contains("context_tiers"));
    }
}
