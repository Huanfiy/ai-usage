use ai_usage_protocol::{
    account_host_id, is_account_scoped, is_known_source, is_valid_account_hash, normalize_timezone,
    utc_day, CursorAccountUsage, IngestRequest, IngestResponse, UsageBucket, UsageSession,
};
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone, Default)]
struct OldBucket {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_input_tokens: i64,
    cache_creation_input_tokens: i64,
    reasoning_output_tokens: i64,
    total_tokens: i64,
}

impl OldBucket {
    fn score(&self) -> i64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_input_tokens
            + self.cache_creation_input_tokens
            + self.reasoning_output_tokens
    }

    fn same_tokens(&self, b: &UsageBucket) -> bool {
        self.input_tokens == b.input_tokens
            && self.output_tokens == b.output_tokens
            && self.cache_read_input_tokens == b.cache_read_input_tokens
            && self.cache_creation_input_tokens == b.cache_creation_input_tokens
            && self.reasoning_output_tokens == b.reasoning_output_tokens
    }
}

pub fn ingest(
    conn: &Connection,
    host_id: &str,
    hostname: &str,
    agent_version: Option<&str>,
    timezone: Option<&str>,
    req: IngestRequest,
) -> Result<IngestResponse> {
    let now = Utc::now().to_rfc3339();
    let timezone = timezone.and_then(normalize_timezone);
    conn.execute(
        "INSERT INTO hosts(host_id, hostname, last_seen, agent_version, timezone)
         VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(host_id) DO UPDATE SET
           hostname=excluded.hostname,
           last_seen=excluded.last_seen,
           agent_version=COALESCE(excluded.agent_version, hosts.agent_version),
           timezone=COALESCE(excluded.timezone, hosts.timezone)",
        params![host_id, hostname, now, agent_version, timezone],
    )?;

    let mut resp = IngestResponse::default();
    let mut unknown = Vec::new();
    let tx = conn.unchecked_transaction()?;

    for bucket in req.buckets {
        let bucket = bucket.normalize();
        if !is_known_source(&bucket.source) {
            resp.dropped.buckets += 1;
            if !unknown.contains(&bucket.source) {
                unknown.push(bucket.source);
            }
            continue;
        }
        let Some(hid) = bucket_host_id(host_id, &bucket) else {
            resp.dropped.buckets += 1;
            continue;
        };
        if is_account_scoped(&bucket.source) {
            upsert_account_host(&*tx, &hid, &bucket.account_label, &now)?;
            unarchive_on_activity(
                &*tx,
                &bucket.account_hash,
                &bucket.bucket_start.to_rfc3339(),
            )?;
        }
        match upsert_bucket(&*tx, &hid, &bucket, &now)? {
            Upsert::Inserted | Upsert::Replaced => resp.ingested += 1,
            Upsert::Protected => resp.protected.buckets += 1,
        }
    }
    for session in req.sessions {
        let session = session.normalize();
        if !is_known_source(&session.source) {
            continue;
        }
        upsert_session(&*tx, host_id, &session, &now)?;
        resp.sessions += 1;
    }
    for usage in req.cursor_accounts {
        let usage = usage.normalize();
        if !is_valid_account_hash(&usage.account_hash) {
            continue;
        }
        upsert_cursor_usage(&*tx, &usage, &now)?;
    }
    tx.commit()?;
    resp.dropped.unknown_sources = unknown;
    Ok(resp)
}

/// 账号套餐快照按 `fetched_at` 新者胜：多机上报同一账号自动收敛到最新一份。
fn upsert_cursor_usage(conn: &Connection, u: &CursorAccountUsage, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO cursor_account_usage(
            account_hash, account_label, membership, billing_cycle_start, billing_cycle_end,
            api_percent, auto_percent, bot_percent, bot_period_start, bot_next_reset,
            bot_available, total_used_cents, fetched_at, updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
         ON CONFLICT(account_hash) DO UPDATE SET
            account_label=excluded.account_label,
            membership=excluded.membership,
            billing_cycle_start=excluded.billing_cycle_start,
            billing_cycle_end=excluded.billing_cycle_end,
            api_percent=excluded.api_percent,
            auto_percent=excluded.auto_percent,
            bot_percent=excluded.bot_percent,
            bot_period_start=excluded.bot_period_start,
            bot_next_reset=excluded.bot_next_reset,
            bot_available=excluded.bot_available,
            total_used_cents=excluded.total_used_cents,
            fetched_at=excluded.fetched_at,
            updated_at=excluded.updated_at
         WHERE excluded.fetched_at >= cursor_account_usage.fetched_at",
        params![
            u.account_hash,
            u.account_label,
            u.membership,
            u.billing_cycle_start,
            u.billing_cycle_end,
            u.api_percent,
            u.auto_percent,
            u.bot_percent,
            u.bot_period_start,
            u.bot_next_reset,
            u.bot_available.map(|b| b as i64),
            u.total_used_cents,
            u.fetched_at.to_rfc3339(),
            now,
        ],
    )?;
    Ok(())
}

/// 手动归档后出现更新的真实用量（桶时刻晚于归档时刻）即自动恢复；
/// 全量重传旧桶不触发。快照上报（`upsert_cursor_usage`）从不解归档。
fn unarchive_on_activity(conn: &Connection, account_hash: &str, bucket_start: &str) -> Result<()> {
    conn.execute(
        "UPDATE cursor_account_usage SET archived_at = NULL
         WHERE account_hash = ?1 AND archived_at IS NOT NULL AND archived_at < ?2",
        params![account_hash, bucket_start],
    )?;
    Ok(())
}

fn bucket_host_id(machine_host_id: &str, bucket: &UsageBucket) -> Option<String> {
    if !is_account_scoped(&bucket.source) {
        return Some(machine_host_id.to_string());
    }
    if is_valid_account_hash(&bucket.account_hash) {
        Some(account_host_id(&bucket.account_hash))
    } else {
        None
    }
}

fn upsert_account_host(conn: &Connection, host_id: &str, label: &str, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO hosts(host_id, hostname, last_seen, agent_version)
         VALUES(?1, ?2, ?3, NULL)
         ON CONFLICT(host_id) DO UPDATE SET
           last_seen = excluded.last_seen,
           hostname = CASE
             WHEN excluded.hostname LIKE '%@%' THEN excluded.hostname
             WHEN hosts.hostname = '' THEN excluded.hostname
             ELSE hosts.hostname
           END",
        params![host_id, label, now],
    )?;
    Ok(())
}

enum Upsert {
    Inserted,
    Replaced,
    Protected,
}

fn upsert_bucket(conn: &Connection, host_id: &str, b: &UsageBucket, now: &str) -> Result<Upsert> {
    let start = b.bucket_start.to_rfc3339();
    let old: Option<OldBucket> = conn
        .query_row(
            "SELECT input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
                    reasoning_output_tokens, total_tokens
             FROM usage_buckets
             WHERE host_id=?1 AND source=?2 AND model=?3 AND project=?4 AND bucket_start=?5",
            params![host_id, b.source, b.model, b.project, start],
            |r| {
                Ok(OldBucket {
                    input_tokens: r.get(0)?,
                    output_tokens: r.get(1)?,
                    cache_read_input_tokens: r.get(2)?,
                    cache_creation_input_tokens: r.get(3)?,
                    reasoning_output_tokens: r.get(4)?,
                    total_tokens: r.get(5)?,
                })
            },
        )
        .optional()?;

    let preserve_tiers =
        old.as_ref().is_some_and(|o| o.same_tokens(b)) && b.context_tiers.is_empty();
    if let Some(old) = &old {
        if old.score() > b.token_score() {
            return Ok(Upsert::Protected);
        }
        apply_rollup(conn, host_id, b, -1, old)?;
    }

    conn.execute(
        "INSERT INTO usage_buckets(
            host_id, source, model, project, bucket_start,
            input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
            reasoning_output_tokens, total_tokens, updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(host_id, source, model, project, bucket_start) DO UPDATE SET
            input_tokens=excluded.input_tokens,
            output_tokens=excluded.output_tokens,
            cache_read_input_tokens=excluded.cache_read_input_tokens,
            cache_creation_input_tokens=excluded.cache_creation_input_tokens,
            reasoning_output_tokens=excluded.reasoning_output_tokens,
            total_tokens=excluded.total_tokens,
            updated_at=excluded.updated_at",
        params![
            host_id,
            b.source,
            b.model,
            b.project,
            start,
            b.input_tokens,
            b.output_tokens,
            b.cache_read_input_tokens,
            b.cache_creation_input_tokens,
            b.reasoning_output_tokens,
            b.total_tokens,
            now
        ],
    )?;
    let fresh = OldBucket {
        input_tokens: b.input_tokens,
        output_tokens: b.output_tokens,
        cache_read_input_tokens: b.cache_read_input_tokens,
        cache_creation_input_tokens: b.cache_creation_input_tokens,
        reasoning_output_tokens: b.reasoning_output_tokens,
        total_tokens: b.total_tokens,
    };
    apply_rollup(conn, host_id, b, 1, &fresh)?;
    if !preserve_tiers {
        replace_bucket_tiers(conn, host_id, b, &start, old.is_some())?;
    }
    Ok(if old.is_some() {
        Upsert::Replaced
    } else {
        Upsert::Inserted
    })
}

fn replace_bucket_tiers(
    conn: &Connection,
    host_id: &str,
    b: &UsageBucket,
    start: &str,
    had_old: bool,
) -> Result<()> {
    if had_old {
        conn.execute(
            "DELETE FROM usage_bucket_tiers
             WHERE host_id=?1 AND source=?2 AND model=?3 AND project=?4 AND bucket_start=?5",
            params![host_id, b.source, b.model, b.project, start],
        )?;
    }
    if b.context_tiers.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT INTO usage_bucket_tiers(
            host_id, source, model, project, bucket_start, min_context_tokens,
            input_tokens, output_tokens, cache_read_input_tokens,
            cache_creation_input_tokens, reasoning_output_tokens)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
    )?;
    for t in &b.context_tiers {
        stmt.execute(params![
            host_id,
            b.source,
            b.model,
            b.project,
            start,
            t.min_context_tokens,
            t.input_tokens,
            t.output_tokens,
            t.cache_read_input_tokens,
            t.cache_creation_input_tokens,
            t.reasoning_output_tokens,
        ])?;
    }
    Ok(())
}

fn apply_rollup(
    conn: &Connection,
    host_id: &str,
    b: &UsageBucket,
    sign: i64,
    tokens: &OldBucket,
) -> Result<()> {
    let day = utc_day(b.bucket_start);
    conn.execute(
        "INSERT INTO daily_rollups(day, host_id, source, model, project,
            input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
            reasoning_output_tokens, total_tokens)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(day, host_id, source, model, project) DO UPDATE SET
            input_tokens = daily_rollups.input_tokens + excluded.input_tokens,
            output_tokens = daily_rollups.output_tokens + excluded.output_tokens,
            cache_read_input_tokens = daily_rollups.cache_read_input_tokens + excluded.cache_read_input_tokens,
            cache_creation_input_tokens = daily_rollups.cache_creation_input_tokens + excluded.cache_creation_input_tokens,
            reasoning_output_tokens = daily_rollups.reasoning_output_tokens + excluded.reasoning_output_tokens,
            total_tokens = daily_rollups.total_tokens + excluded.total_tokens",
        params![
            day,
            host_id,
            b.source,
            b.model,
            b.project,
            sign * tokens.input_tokens,
            sign * tokens.output_tokens,
            sign * tokens.cache_read_input_tokens,
            sign * tokens.cache_creation_input_tokens,
            sign * tokens.reasoning_output_tokens,
            sign * tokens.total_tokens
        ],
    )?;
    Ok(())
}

fn upsert_session(conn: &Connection, host_id: &str, s: &UsageSession, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO usage_sessions(
            host_id, source, session_hash, project, first_message_at, last_message_at,
            duration_seconds, active_seconds, message_count, user_message_count,
            input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
            reasoning_output_tokens, total_tokens, updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
         ON CONFLICT(host_id, source, session_hash) DO UPDATE SET
            project=excluded.project,
            first_message_at=excluded.first_message_at,
            last_message_at=excluded.last_message_at,
            duration_seconds=excluded.duration_seconds,
            active_seconds=excluded.active_seconds,
            message_count=excluded.message_count,
            user_message_count=excluded.user_message_count,
            input_tokens=excluded.input_tokens,
            output_tokens=excluded.output_tokens,
            cache_read_input_tokens=excluded.cache_read_input_tokens,
            cache_creation_input_tokens=excluded.cache_creation_input_tokens,
            reasoning_output_tokens=excluded.reasoning_output_tokens,
            total_tokens=excluded.total_tokens,
            updated_at=excluded.updated_at",
        params![
            host_id,
            s.source,
            s.session_hash,
            s.project,
            s.first_message_at.to_rfc3339(),
            s.last_message_at.to_rfc3339(),
            s.duration_seconds,
            s.active_seconds,
            s.message_count,
            s.user_message_count,
            s.input_tokens,
            s.output_tokens,
            s.cache_read_input_tokens,
            s.cache_creation_input_tokens,
            s.reasoning_output_tokens,
            s.total_tokens,
            now
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use ai_usage_protocol::round_to_half_hour;
    use chrono::TimeZone;

    fn sample_bucket(tokens: i64) -> UsageBucket {
        let ts = Utc.with_ymd_and_hms(2026, 1, 15, 10, 17, 0).unwrap();
        UsageBucket {
            source: "codex".into(),
            model: "gpt-5.4".into(),
            project: "demo".into(),
            bucket_start: round_to_half_hour(ts),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            total_tokens: tokens,
            account_hash: String::new(),
            account_label: String::new(),
            context_tiers: Vec::new(),
        }
    }

    #[test]
    fn live_window_keeps_larger_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("a".into()),
                agent_version: Some("0.1.0".into()),
                timezone: None,
                buckets: vec![sample_bucket(100)],
                sessions: vec![],
                cursor_accounts: vec![],
            };
            let r1 = ingest(c, "host1", "a", Some("0.1.0"), None, req)?;
            assert_eq!(r1.ingested, 1);
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("a".into()),
                agent_version: Some("0.1.0".into()),
                timezone: None,
                buckets: vec![sample_bucket(40)],
                sessions: vec![],
                cursor_accounts: vec![],
            };
            let r2 = ingest(c, "host1", "a", Some("0.1.0"), None, req)?;
            assert_eq!(r2.protected.buckets, 1);
            let n: i64 = c.query_row("SELECT input_tokens FROM usage_buckets", [], |r| r.get(0))?;
            assert_eq!(n, 100);
            Ok(())
        })
        .unwrap();
    }

    fn assert_machine_source_idempotent(source: &str) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let mut bucket = sample_bucket(100);
            bucket.source = source.into();
            bucket.output_tokens = 30;
            bucket.cache_read_input_tokens = 50;
            bucket.cache_creation_input_tokens = 20;
            bucket.reasoning_output_tokens = 10;
            let session: UsageSession = serde_json::from_value(serde_json::json!({
                "source": source, "project": "demo", "session_hash": format!("{source}-session"),
                "first_message_at": "2026-01-15T10:00:00Z",
                "last_message_at": "2026-01-15T10:01:00Z",
                "message_count": 2, "user_message_count": 1,
                "input_tokens": 100, "output_tokens": 30,
                "cache_read_input_tokens": 50, "cache_creation_input_tokens": 20,
                "reasoning_output_tokens": 10
            }))?;
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("a".into()),
                agent_version: None,
                timezone: None,
                buckets: vec![bucket],
                sessions: vec![session],
                cursor_accounts: vec![],
            };
            for _ in 0..2 {
                let resp = ingest(c, "host1", "a", None, None, req.clone())?;
                assert_eq!(resp.dropped.buckets, 0);
                assert!(resp.dropped.unknown_sources.is_empty());
                assert_eq!(resp.sessions, 1);
            }
            for table in ["usage_buckets", "usage_sessions"] {
                let (rows, tokens, reasoning): (i64, i64, i64) = c.query_row(
                    &format!("SELECT COUNT(*), SUM(total_tokens), SUM(reasoning_output_tokens) FROM {table} WHERE host_id = 'host1' AND source = ?1"),
                    [source],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!((rows, tokens, reasoning), (1, 210, 10));
            }
            ingest(c, "host2", "b", None, None, req)?;
            let hosts: i64 = c.query_row(
                "SELECT COUNT(DISTINCT host_id) FROM usage_buckets WHERE source = ?1",
                [source],
                |r| r.get(0),
            )?;
            assert_eq!(hosts, 2, "{source} is machine-scoped, not Cursor account-scoped");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn pi_buckets_and_sessions_are_machine_scoped_and_idempotent() {
        assert_machine_source_idempotent(ai_usage_protocol::SOURCE_PI);
    }

    #[test]
    fn agy_buckets_and_sessions_are_machine_scoped_and_idempotent() {
        assert_machine_source_idempotent(ai_usage_protocol::SOURCE_AGY);
    }

    #[test]
    fn agy_two_round_late_metadata_does_not_double_count_in_dash() {
        use ai_usage_parsers::{AgyAdapter, ParseCtx, UsageAdapter};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let root = home.join(".gemini/antigravity-cli");
        let log_path = root.join("brain/conv-1/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        let line1 = serde_json::json!({
            "step_index": 0,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-01-15T10:01:00Z",
            "model": "gemini-4-hydrogen-xhigh",
            "input_tokens": 100,
            "cache_read_tokens": 0,
            "output_tokens": 0
        });
        std::fs::write(&log_path, format!("{line1}\n")).unwrap();

        let mut ctx = ParseCtx::new(home, tmp.path().join("cache"));
        ctx.env.agy_home = Some(root.clone());

        let db = Db::open(&tmp.path().join("dash.sqlite")).unwrap();
        let r1 = AgyAdapter.parse(&ctx);
        assert!(r1.warnings.is_empty());
        db.with(|c| {
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("h".into()),
                agent_version: None,
                timezone: None,
                buckets: r1.buckets,
                sessions: r1.sessions,
                cursor_accounts: vec![],
            };
            ingest(c, "host1", "h", None, None, req)
        })
        .unwrap();

        // Round 2: metadata arrives and a second turn is appended.
        std::fs::create_dir_all(root.join("cache")).unwrap();
        std::fs::write(
            root.join("cache/conversation_metadata.json"),
            serde_json::json!({
                "conversations": {
                    "conv-1": { "summary": { "WorkspaceURIs": ["file:///work/demo"] } }
                }
            })
            .to_string(),
        )
        .unwrap();
        let line2 = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-01-15T10:02:00Z",
            "model": "gemini-4-hydrogen-xhigh",
            "input_tokens": 50,
            "cache_read_tokens": 0,
            "output_tokens": 0
        });
        let existing = std::fs::read_to_string(&log_path).unwrap();
        std::fs::write(&log_path, format!("{existing}{line2}\n")).unwrap();

        let r2 = AgyAdapter.parse(&ctx);
        assert!(r2.warnings.is_empty());
        db.with(|c| {
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("h".into()),
                agent_version: None,
                timezone: None,
                buckets: r2.buckets,
                sessions: r2.sessions,
                cursor_accounts: vec![],
            };
            ingest(c, "host1", "h", None, None, req)?;
            let bucket_sum: i64 = c.query_row(
                "SELECT SUM(total_tokens) FROM usage_buckets WHERE host_id = 'host1' AND source = 'agy'",
                [],
                |r| r.get(0),
            )?;
            let sess_sum: i64 = c.query_row(
                "SELECT SUM(total_tokens) FROM usage_sessions WHERE host_id = 'host1' AND source = 'agy'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(bucket_sum, 150);
            assert_eq!(sess_sum, 150);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unknown_source_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let mut b = sample_bucket(10);
            b.source = "not-a-source".into();
            let req = IngestRequest {
                schema_version: 1,
                hostname: Some("a".into()),
                agent_version: None,
                timezone: None,
                buckets: vec![b],
                sessions: vec![],
                cursor_accounts: vec![],
            };
            let r = ingest(c, "host1", "a", None, None, req)?;
            assert_eq!(r.dropped.buckets, 1);
            assert_eq!(r.dropped.unknown_sources, vec!["not-a-source".to_string()]);
            Ok(())
        })
        .unwrap();
    }

    fn cursor_bucket(hash: &str, label: &str, tokens: i64) -> UsageBucket {
        let ts = Utc.with_ymd_and_hms(2026, 1, 15, 10, 17, 0).unwrap();
        UsageBucket {
            source: ai_usage_protocol::SOURCE_CURSOR.into(),
            model: "composer-1".into(),
            project: "unknown".into(),
            bucket_start: round_to_half_hour(ts),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            total_tokens: tokens,
            account_hash: hash.into(),
            account_label: label.into(),
            context_tiers: Vec::new(),
        }
    }

    fn hash_a() -> String {
        ai_usage_protocol::account_hash_from_sub("acct-alpha")
    }

    fn hash_b() -> String {
        ai_usage_protocol::account_hash_from_sub("acct-beta")
    }

    fn ingest_one(
        c: &Connection,
        host: &str,
        hostname: &str,
        buckets: Vec<UsageBucket>,
    ) -> IngestResponse {
        ingest(
            c,
            host,
            hostname,
            Some("0.1.0"),
            None,
            IngestRequest {
                schema_version: 1,
                hostname: Some(hostname.into()),
                agent_version: Some("0.1.0".into()),
                timezone: None,
                buckets,
                sessions: vec![],
                cursor_accounts: vec![],
            },
        )
        .unwrap()
    }

    #[test]
    fn same_account_from_two_machines_is_one_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let h = hash_a();
            let r1 = ingest_one(c, "hostA", "pc1", vec![cursor_bucket(&h, "a@x.com", 100)]);
            let r2 = ingest_one(c, "hostB", "pc2", vec![cursor_bucket(&h, "a@x.com", 100)]);
            assert_eq!(r1.ingested, 1);
            assert_eq!(r2.ingested, 1);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM usage_buckets", [], |r| r.get(0))?;
            let sum: i64 = c.query_row("SELECT SUM(input_tokens) FROM usage_buckets", [], |r| {
                r.get(0)
            })?;
            assert_eq!(n, 1);
            assert_eq!(sum, 100);
            let hid: String = c.query_row("SELECT host_id FROM usage_buckets", [], |r| r.get(0))?;
            assert_eq!(hid, ai_usage_protocol::account_host_id(&h));
            let hosts: i64 = c.query_row("SELECT COUNT(*) FROM hosts", [], |r| r.get(0))?;
            assert_eq!(hosts, 3);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn two_accounts_are_not_merged() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            ingest_one(
                c,
                "hostA",
                "pc1",
                vec![cursor_bucket(&hash_a(), "a@x.com", 10)],
            );
            ingest_one(
                c,
                "hostB",
                "pc2",
                vec![cursor_bucket(&hash_b(), "b@y.com", 20)],
            );
            let n: i64 = c.query_row("SELECT COUNT(*) FROM usage_buckets", [], |r| r.get(0))?;
            let sum: i64 = c.query_row("SELECT SUM(input_tokens) FROM usage_buckets", [], |r| {
                r.get(0)
            })?;
            assert_eq!(n, 2);
            assert_eq!(sum, 30);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn cursor_without_valid_hash_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let cases = [
                "",
                "abc",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "gggggggggggggggggggggggggggggggg",
            ];
            for hash in cases {
                let r = ingest_one(c, "host1", "a", vec![cursor_bucket(hash, "a@x.com", 5)]);
                assert_eq!(r.dropped.buckets, 1, "hash={hash:?}");
                assert!(r.dropped.unknown_sources.is_empty());
            }
            let n: i64 = c.query_row("SELECT COUNT(*) FROM usage_buckets", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn machine_source_ignores_account_hash() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let mut b = sample_bucket(7);
            b.account_hash = hash_a();
            b.account_label = "a@x.com".into();
            ingest_one(c, "host1", "a", vec![b]);
            let hid: String = c.query_row("SELECT host_id FROM usage_buckets", [], |r| r.get(0))?;
            assert_eq!(hid, "host1");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn account_live_window_keeps_larger_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let h = hash_a();
            assert_eq!(
                ingest_one(c, "hostA", "pc1", vec![cursor_bucket(&h, "a@x.com", 100)]).ingested,
                1
            );
            let r = ingest_one(c, "hostB", "pc2", vec![cursor_bucket(&h, "a@x.com", 40)]);
            assert_eq!(r.protected.buckets, 1);
            let n: i64 = c.query_row("SELECT input_tokens FROM usage_buckets", [], |r| r.get(0))?;
            assert_eq!(n, 100);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn cursor_account_usage_latest_fetched_at_wins() {
        use ai_usage_protocol::CursorAccountUsage;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let h = hash_a();
            let mk = |pct: f64, fetched: &str| CursorAccountUsage {
                account_hash: h.clone(),
                account_label: "a@x.com".into(),
                billing_cycle_start: Some("2026-08-12T13:47:51.000Z".into()),
                billing_cycle_end: Some("2026-09-12T13:47:51.000Z".into()),
                api_percent: Some(pct),
                bot_percent: Some(0.5),
                bot_available: Some(true),
                total_used_cents: Some(100990),
                fetched_at: chrono::DateTime::parse_from_rfc3339(fetched)
                    .unwrap()
                    .with_timezone(&Utc),
                ..CursorAccountUsage::default()
            };
            let send = |c: &Connection, usage: CursorAccountUsage| {
                ingest(
                    c,
                    "hostA",
                    "pc1",
                    Some("0.1.0"),
                    None,
                    IngestRequest {
                        schema_version: 1,
                        hostname: Some("pc1".into()),
                        agent_version: Some("0.1.0".into()),
                        timezone: None,
                        buckets: vec![],
                        sessions: vec![],
                        cursor_accounts: vec![usage],
                    },
                )
                .unwrap()
            };
            send(c, mk(10.0, "2026-08-29T10:00:00Z"));
            // 更旧的快照（另一台机器时钟滞后）不覆盖
            send(c, mk(5.0, "2026-08-29T09:00:00Z"));
            let pct: f64 = c.query_row(
                "SELECT api_percent FROM cursor_account_usage WHERE account_hash=?1",
                params![h],
                |r| r.get(0),
            )?;
            assert_eq!(pct, 10.0);
            // 更新的快照覆盖
            send(c, mk(20.0, "2026-08-29T11:00:00Z"));
            let pct: f64 = c.query_row(
                "SELECT api_percent FROM cursor_account_usage WHERE account_hash=?1",
                params![h],
                |r| r.get(0),
            )?;
            assert_eq!(pct, 20.0);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM cursor_account_usage", [], |r| {
                r.get(0)
            })?;
            assert_eq!(n, 1);
            // 非法 hash 丢弃
            let mut bad = mk(1.0, "2026-08-29T12:00:00Z");
            bad.account_hash = "not-hex".into();
            send(c, bad);
            let n: i64 = c.query_row("SELECT COUNT(*) FROM cursor_account_usage", [], |r| {
                r.get(0)
            })?;
            assert_eq!(n, 1);
            let rows = crate::db::list_cursor_accounts(c, 7)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["bot_available"], true);
            assert_eq!(rows[0]["bot_percent"], 0.5);
            assert_eq!(rows[0]["total_used_cents"], 100990);
            assert_eq!(rows[0]["billing_cycle_start"], "2026-08-12T13:47:51.000Z");
            assert_eq!(rows[0]["billing_cycle_end"], "2026-09-12T13:47:51.000Z");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn archived_account_restores_only_on_new_activity() {
        use ai_usage_protocol::CursorAccountUsage;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let h = hash_a();
            let archived_at = |c: &Connection| -> Option<String> {
                c.query_row(
                    "SELECT archived_at FROM cursor_account_usage WHERE account_hash=?1",
                    params![h],
                    |r| r.get(0),
                )
                .unwrap()
            };
            let snap = |fetched: chrono::DateTime<Utc>| CursorAccountUsage {
                account_hash: h.clone(),
                account_label: "a@x.com".into(),
                api_percent: Some(10.0),
                fetched_at: fetched,
                ..CursorAccountUsage::default()
            };
            let send_snap = |c: &Connection, usage: CursorAccountUsage| {
                ingest(
                    c,
                    "hostA",
                    "pc1",
                    Some("0.1.0"),
                    None,
                    IngestRequest {
                        schema_version: 1,
                        hostname: Some("pc1".into()),
                        agent_version: Some("0.1.0".into()),
                        timezone: None,
                        buckets: vec![],
                        sessions: vec![],
                        cursor_accounts: vec![usage],
                    },
                )
                .unwrap()
            };
            send_snap(c, snap(Utc::now()));
            assert!(crate::db::archive_cursor_account(c, &h)?);

            // 新快照到达只刷新数字，不解归档（账号还挂在采集端 ≠ 在用）
            send_snap(c, snap(Utc::now() + chrono::Duration::minutes(1)));
            assert!(archived_at(c).is_some());

            // 重传旧桶（bucket_start 早于归档时刻）不恢复
            ingest_one(c, "hostA", "pc1", vec![cursor_bucket(&h, "a@x.com", 5)]);
            assert!(archived_at(c).is_some());

            // 归档之后的真实用量自动恢复
            let mut fresh = cursor_bucket(&h, "a@x.com", 5);
            fresh.bucket_start = round_to_half_hour(Utc::now() + chrono::Duration::hours(2));
            ingest_one(c, "hostA", "pc1", vec![fresh]);
            assert!(archived_at(c).is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn account_label_email_wins_over_short_hash() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            let h = hash_a();
            let hid = ai_usage_protocol::account_host_id(&h);
            ingest_one(c, "hostA", "pc1", vec![cursor_bucket(&h, "a@x.com", 1)]);
            ingest_one(c, "hostB", "pc2", vec![cursor_bucket(&h, &h[..8], 1)]);
            let name: String = c.query_row(
                "SELECT hostname FROM hosts WHERE host_id=?1",
                params![hid],
                |r| r.get(0),
            )?;
            assert_eq!(name, "a@x.com");

            let h2 = hash_b();
            let hid2 = ai_usage_protocol::account_host_id(&h2);
            ingest_one(c, "hostA", "pc1", vec![cursor_bucket(&h2, &h2[..8], 1)]);
            ingest_one(c, "hostB", "pc2", vec![cursor_bucket(&h2, "b@y.com", 1)]);
            let name2: String = c.query_row(
                "SELECT hostname FROM hosts WHERE host_id=?1",
                params![hid2],
                |r| r.get(0),
            )?;
            assert_eq!(name2, "b@y.com");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn context_tiers_backfill_preserve_and_replace_cleanly() {
        use ai_usage_protocol::ContextTierTokens;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.sqlite")).unwrap();
        db.with(|c| {
            // Round 1: legacy agent uploads flat bucket without tiers.
            let mut b = sample_bucket(500_000);
            b.output_tokens = 10_000;
            b.total_tokens = 510_000;
            let r1 = ingest_one(c, "host1", "pc", vec![b.clone()]);
            assert_eq!(r1.ingested, 1);

            // Round 2: upgraded agent re-uploads same total_tokens WITH >272k tier.
            b.context_tiers = vec![ContextTierTokens {
                min_context_tokens: 272_000,
                input_tokens: 300_000,
                output_tokens: 6_000,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
            }];
            let r2 = ingest_one(c, "host1", "pc", vec![b.clone()]);
            assert_eq!(r2.ingested, 1);
            assert_eq!(r2.protected.buckets, 0);

            // Round 3: mixed-version peer (e.g. old agent on shared Cursor account)
            // re-uploads identical 5 token counts with empty context_tiers -> keeps tiers!
            let mut old_peer = b.clone();
            old_peer.context_tiers.clear();
            let r3 = ingest_one(c, "host1", "pc", vec![old_peer]);
            assert_eq!(r3.ingested, 1);
            let preserved_in: i64 = c.query_row(
                "SELECT SUM(input_tokens) FROM usage_bucket_tiers",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(preserved_in, 300_000);

            // Round 4: live bucket grows; tiers replace cleanly.
            b.input_tokens = 900_000;
            b.output_tokens = 20_000;
            b.total_tokens = 920_000;
            b.context_tiers[0].input_tokens = 700_000;
            b.context_tiers[0].output_tokens = 16_000;
            ingest_one(c, "host1", "pc", vec![b.clone()]);

            // Round 5: stale smaller snapshot is rejected by live-window protection.
            let mut stale = sample_bucket(100_000);
            stale.context_tiers = vec![ContextTierTokens {
                min_context_tokens: 272_000,
                input_tokens: 50_000,
                ..ContextTierTokens::default()
            }];
            let r5 = ingest_one(c, "host1", "pc", vec![stale]);
            assert_eq!(r5.protected.buckets, 1);

            let bucket_tier_in: i64 = c.query_row(
                "SELECT SUM(input_tokens) FROM usage_bucket_tiers",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(bucket_tier_in, 700_000);
            Ok(())
        })
        .unwrap();
    }
}
