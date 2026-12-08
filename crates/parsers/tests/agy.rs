use std::io::Write;
use std::path::{Path, PathBuf};

use ai_usage_parsers::{parse_adapters, AgyAdapter, ParseCtx, ParseResult, UsageAdapter};
use ai_usage_protocol::{session_hash_from_id, UsageBucket, UsageSession};
use rusqlite::Connection;
use serde_json::{json, Value};

fn ctx(tmp: &tempfile::TempDir) -> ParseCtx {
    let mut ctx = ParseCtx::new(tmp.path().join("home"), tmp.path().join("cache"));
    ctx.env.agy_home = Some(ctx.home.join(".gemini/antigravity-cli"));
    ctx
}

fn transcript_path(root: &Path, conv_id: &str) -> PathBuf {
    root.join("brain")
        .join(conv_id)
        .join(".system_generated/logs/transcript.jsonl")
}

fn user(step: i64, ts: &str) -> Value {
    json!({
        "step_index": step,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": ts,
        "content": "<USER_REQUEST>\nsecret prompt\n</USER_REQUEST>"
    })
}

fn planner(step: i64, ts: &str, model: &str, input: i64, cache_read: i64, output: i64) -> Value {
    json!({
        "step_index": step,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts,
        "model": model,
        "input_tokens": input,
        "cache_read_tokens": cache_read,
        "output_tokens": output,
        "thinking": "secret thought",
        "content": "secret completion",
        "tool_calls": [{"name": "read_file", "args": {"Path": "/private/secret/file"}}]
    })
}

fn encode(entries: &[Value]) -> Vec<u8> {
    entries
        .iter()
        .flat_map(|e| {
            let mut line = serde_json::to_vec(e).unwrap();
            line.push(b'\n');
            line
        })
        .collect()
}

fn write_log(path: &Path, entries: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, encode(entries)).unwrap();
}

fn append(path: &Path, bytes: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn parse(ctx: &ParseCtx) -> ParseResult {
    let result = AgyAdapter.parse(ctx);
    assert!(!result.skipped);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    result
}

fn total(result: &ParseResult) -> i64 {
    result.buckets.iter().map(|b| b.total_tokens).sum()
}

fn snapshot(mut result: ParseResult) -> (Vec<UsageBucket>, Vec<UsageSession>) {
    result.buckets.sort_by_key(UsageBucket::client_key);
    result.sessions.sort_by_key(UsageSession::client_key);
    (result.buckets, result.sessions)
}

fn cache_file(ctx: &ParseCtx) -> PathBuf {
    let files: Vec<_> = std::fs::read_dir(ctx.cache_dir.join("agy"))
        .unwrap()
        .collect();
    assert_eq!(files.len(), 1);
    files[0].as_ref().unwrap().path()
}

#[test]
fn fixture_covers_rewinds_canceled_subagents_and_forks() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    ctx.home = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/home");
    ctx.env.agy_home = Some(ctx.home.join(".gemini/antigravity-cli"));
    assert_eq!(AgyAdapter.id(), "agy");
    assert_eq!(AgyAdapter.detect(&ctx).len(), 1);

    let r = parse(&ctx);
    assert_eq!(r.buckets.len(), 3);
    assert_eq!(total(&r), 705);

    let h4 = r
        .buckets
        .iter()
        .find(|b| b.model == "gemini-4-hydrogen-xhigh")
        .unwrap();
    assert_eq!(h4.source, "agy");
    assert_eq!(h4.project, "demo");
    assert_eq!(h4.bucket_start.to_rfc3339(), "2026-01-15T10:00:00+00:00");
    assert_eq!(h4.input_tokens, 260);
    assert_eq!(h4.cache_read_input_tokens, 120);
    assert_eq!(h4.output_tokens, 65);
    assert_eq!(h4.total_tokens, 445);

    let flash = r
        .buckets
        .iter()
        .find(|b| b.model == "gemini-3.8-flash-high")
        .unwrap();
    assert_eq!(flash.bucket_start.to_rfc3339(), "2026-01-15T10:30:00+00:00");
    assert_eq!(flash.total_tokens, 100);

    let sub_bucket = r
        .buckets
        .iter()
        .find(|b| b.model == "gemini-3.5-flash-lite")
        .unwrap();
    assert_eq!(sub_bucket.project, "demo");
    assert_eq!(sub_bucket.total_tokens, 160);

    assert_eq!(r.sessions.len(), 3);
    let main = r
        .sessions
        .iter()
        .find(|s| s.session_hash == session_hash_from_id("agy-main"))
        .unwrap();
    assert_eq!(main.project, "demo");
    assert_eq!(main.total_tokens, 545);
    assert_eq!(main.message_count, 7);
    assert_eq!(main.user_message_count, 2);
    assert_eq!(main.duration_seconds, 31 * 60);
    assert_eq!(main.active_seconds, 28 * 60);

    let sub = r
        .sessions
        .iter()
        .find(|s| s.session_hash == session_hash_from_id("agy-sub"))
        .unwrap();
    assert_eq!(sub.project, "demo");
    assert_eq!(sub.total_tokens, 160);
    assert_eq!(sub.message_count, 3);
    assert_eq!(sub.user_message_count, 0);

    let fork = r
        .sessions
        .iter()
        .find(|s| s.session_hash == session_hash_from_id("agy-fork"))
        .unwrap();
    assert_eq!(fork.project, "demo");
    assert_eq!(fork.total_tokens, 0);
    assert_eq!(fork.message_count, 4);
    assert_eq!(fork.user_message_count, 2);

    assert_eq!(snapshot(r), snapshot(parse(&ctx)));
}

#[test]
fn running_pending_zero_and_missing_model_behave_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    let path = transcript_path(root, "s1");

    let mut running = planner(
        1,
        "2026-01-15T10:01:00Z",
        "gemini-4-hydrogen-xhigh",
        99,
        0,
        1,
    );
    running["status"] = json!("RUNNING");

    let mut pending = planner(
        2,
        "2026-01-15T10:02:00Z",
        "gemini-4-hydrogen-xhigh",
        99,
        0,
        1,
    );
    pending["status"] = json!("PENDING");

    let mut canceled = planner(
        3,
        "2026-01-15T10:03:00Z",
        "gemini-4-hydrogen-xhigh",
        10,
        0,
        2,
    );
    canceled["status"] = json!("CANCELED");

    let zero = planner(
        4,
        "2026-01-15T10:04:00Z",
        "gemini-4-hydrogen-xhigh",
        0,
        0,
        0,
    );

    let mut no_model = planner(5, "2026-01-15T10:05:00Z", "", 7, 3, 2);
    no_model.as_object_mut().unwrap().remove("model");

    let mut with_optional = planner(6, "2026-01-15T10:06:00Z", "claude-sonnet-4-5", 10, 20, 8);
    with_optional["cache_write_tokens"] = json!(4);
    with_optional["thinking_tokens"] = json!(3);

    write_log(
        &path,
        &[
            user(0, "2026-01-15T10:00:00Z"),
            running,
            pending,
            canceled,
            zero,
            no_model,
            with_optional,
        ],
    );

    let r = parse(&ctx);
    assert_eq!(r.buckets.len(), 3);
    assert_eq!(total(&r), 12 + 12 + 42);
    let unk = r.buckets.iter().find(|b| b.model == "unknown").unwrap();
    assert_eq!(unk.input_tokens, 7);
    assert_eq!(unk.cache_read_input_tokens, 3);
    assert_eq!(unk.output_tokens, 2);
    let claude = r
        .buckets
        .iter()
        .find(|b| b.model == "claude-sonnet-4-5")
        .unwrap();
    assert_eq!(claude.cache_creation_input_tokens, 4);
    assert_eq!(claude.reasoning_output_tokens, 3);
    assert_eq!(claude.output_tokens, 5);
    assert_eq!(r.sessions[0].message_count, 7);
    assert_eq!(r.sessions[0].user_message_count, 1);
}

#[test]
fn fork_notice_in_tool_output_or_user_prompt_does_not_suppress_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    let path = transcript_path(root, "discuss-fork");
    write_log(
        &path,
        &[
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": "2026-01-15T10:00:00Z",
                "content": "<USER_REQUEST>\nPlease explain <fork_notice> and Branched from conversation `abc`\n</USER_REQUEST>"
            }),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                30,
                0,
                5,
            ),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-01-15T10:01:10Z",
                "content": "Branched from conversation `abc` found in binary strings"
            }),
        ],
    );
    let mut subagent_msg = planner(
        1,
        "2026-01-15T10:01:00Z",
        "gemini-4-hydrogen-xhigh",
        30,
        0,
        5,
    );
    let mut sub_sys = json!({
        "step_index": 0,
        "source": "SYSTEM",
        "type": "SYSTEM_MESSAGE",
        "status": "DONE",
        "created_at": "2026-01-15T10:00:00Z",
        "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-01-15T10:00:00Z sender=agy-main priority=HIGH content=Investigate <fork_notice> and Branched from conversation `abc`"
    });
    let sub_path = transcript_path(root, "sub-discussing-fork");
    write_log(&sub_path, &[sub_sys.take(), subagent_msg.take()]);
    let r = parse(&ctx);
    assert_eq!(total(&r), 35 + 35);
}

#[test]
fn resolves_project_from_summaries_db_and_history_with_zero_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    std::fs::create_dir_all(root).unwrap();

    // 1. Subagent & root conversation in conversation_summaries.db (WAL mode, closed cleanly -> no -wal/-shm).
    let db_path = root.join("conversation_summaries.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE conversation_summaries (
                 conversation_id TEXT PRIMARY KEY,
                 workspace_uris TEXT NOT NULL,
                 parent_conversation_id TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO conversation_summaries VALUES ('c-db', '[\"file:///work/alpha%20repo\"]', '');
             INSERT INTO conversation_summaries VALUES ('c-sub', '[]', 'c-db');",
        )
        .unwrap();
    }
    // 2. Fallback via history.jsonl
    std::fs::write(
        root.join("history.jsonl"),
        concat!(
            "{\"conversationId\":\"c-hist\",\"workspace\":\"/work/beta-proj\"}\n",
            "{\"conversationId\":\"c-db\",\"workspace\":\"/work/ignored-override\"}\n"
        ),
    )
    .unwrap();

    write_log(
        &transcript_path(root, "c-db"),
        &[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            10,
            0,
            1,
        )],
    );
    write_log(
        &transcript_path(root, "c-sub"),
        &[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            20,
            0,
            2,
        )],
    );
    write_log(
        &transcript_path(root, "c-hist"),
        &[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            30,
            0,
            3,
        )],
    );

    #[cfg(unix)]
    let _ro_guard = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o555)).unwrap();
        struct Restore<'a>(&'a Path, &'a Path);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
                let _ = std::fs::set_permissions(self.1, std::fs::Permissions::from_mode(0o644));
            }
        }
        Restore(root, &db_path)
    };

    let r = parse(&ctx);
    assert!(!root.join("conversation_summaries.db-shm").exists());
    let by_proj = |proj: &str| {
        r.buckets
            .iter()
            .find(|b| b.project == proj)
            .map(|b| b.total_tokens)
    };
    assert_eq!(by_proj("alpha repo"), Some(33));
    assert_eq!(by_proj("beta-proj"), Some(33));
}

#[test]
fn skips_active_wal_database_without_modifying_shm_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    std::fs::create_dir_all(root).unwrap();

    let db_path = root.join("conversation_summaries.db");
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE conversation_summaries (
                 conversation_id TEXT PRIMARY KEY,
                 workspace_uris TEXT NOT NULL,
                 parent_conversation_id TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO conversation_summaries VALUES ('c-live', '[\"file:///work/from-db\"]', '');",
        )
        .unwrap();
    let _reader_keep_shm = Connection::open(&db_path).unwrap();
    let _: i64 = _reader_keep_shm
        .query_row("SELECT COUNT(*) FROM conversation_summaries", [], |r| {
            r.get(0)
        })
        .unwrap();

    let shm_path = root.join("conversation_summaries.db-shm");
    assert!(shm_path.exists());
    let shm_before = std::fs::read(&shm_path).unwrap();

    std::fs::write(
        root.join("history.jsonl"),
        "{\"conversationId\":\"c-live\",\"workspace\":\"/data/100%done/live-proj\"}\n",
    )
    .unwrap();
    write_log(
        &transcript_path(root, "c-live"),
        &[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            20,
            0,
            5,
        )],
    );

    let r = parse(&ctx);
    assert_eq!(std::fs::read(&shm_path).unwrap(), shm_before);
    assert_eq!(r.buckets.len(), 1);
    assert_eq!(r.buckets[0].project, "live-proj");
    assert_eq!(r.buckets[0].total_tokens, 25);
}

#[test]
fn incremental_tail_truncation_rewrite_and_duplicate_dedupe() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    let path = transcript_path(root, "inc");

    write_log(
        &path,
        &[
            user(0, "2026-01-15T10:00:00Z"),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                10,
                0,
                2,
            ),
        ],
    );
    let initial_size = std::fs::metadata(&path).unwrap().len();
    assert_eq!(total(&parse(&ctx)), 12);

    // Partial line without trailing newline is held back.
    let next = serde_json::to_vec(&planner(
        2,
        "2026-01-15T10:02:00Z",
        "gemini-4-hydrogen-xhigh",
        4,
        0,
        1,
    ))
    .unwrap();
    let split = next.len() / 2;
    append(&path, &next[..split]);
    assert_eq!(total(&parse(&ctx)), 12);
    let cached: Value = serde_json::from_slice(&std::fs::read(cache_file(&ctx)).unwrap()).unwrap();
    assert_eq!(cached["parsed_bytes"], initial_size);

    append(&path, &next[split..]);
    assert_eq!(total(&parse(&ctx)), 12);
    append(&path, b"\n");
    assert_eq!(total(&parse(&ctx)), 17);

    // Identical (type, step_index, created_at) retains max score even across
    // intervening steps; rewind increments timestamp and counts separately.
    append(
        &path,
        &encode(&[
            planner(
                2,
                "2026-01-15T10:02:00Z",
                "gemini-4-hydrogen-xhigh",
                8,
                0,
                2,
            ),
            json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-01-15T10:02:30Z",
                "content": "tool step between duplicate flushes"
            }),
            planner(
                2,
                "2026-01-15T10:02:00Z",
                "gemini-4-hydrogen-xhigh",
                1,
                0,
                1,
            ),
            planner(
                1,
                "2026-01-15T10:03:00Z",
                "gemini-4-hydrogen-xhigh",
                3,
                10,
                1,
            ),
        ]),
    );
    let warm = parse(&ctx);
    assert_eq!(total(&warm), 12 + 10 + 14);
    let mut cold_ctx = ctx.clone();
    cold_ctx.cache_dir = tmp.path().join("cold-cache");
    assert_eq!(snapshot(parse(&ctx)), snapshot(parse(&cold_ctx)));

    // Truncation / rewrite / replacement rebuilds cleanly.
    write_log(&path, &[user(0, "2026-01-15T10:00:00Z")]);
    let truncated = parse(&ctx);
    assert!(truncated.buckets.is_empty());
    assert_eq!(truncated.sessions.len(), 1);
    assert_eq!(truncated.sessions[0].total_tokens, 0);

    write_log(
        &path,
        &[
            user(0, "2026-01-15T10:00:00Z"),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                9,
                0,
                1,
            ),
            planner(
                2,
                "2026-01-15T10:02:00Z",
                "gemini-4-hydrogen-xhigh",
                4,
                0,
                0,
            ),
        ],
    );
    assert_eq!(total(&parse(&ctx)), 14);

    let replacement = path.with_extension("replacement");
    write_log(
        &replacement,
        &[
            user(0, "2026-01-15T10:00:00Z"),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                1,
                0,
                0,
            ),
            planner(
                2,
                "2026-01-15T10:02:00Z",
                "gemini-4-hydrogen-xhigh",
                2,
                0,
                0,
            ),
        ],
    );
    std::fs::rename(replacement, &path).unwrap();
    assert_eq!(total(&parse(&ctx)), 3);

    // Cache version bump triggers rebuild.
    let cpath = cache_file(&ctx);
    let mut cached: Value = serde_json::from_slice(&std::fs::read(&cpath).unwrap()).unwrap();
    cached["algorithm_version"] = json!(0);
    cached["records"] = json!({});
    std::fs::write(&cpath, serde_json::to_vec(&cached).unwrap()).unwrap();
    assert_eq!(total(&parse(&ctx)), 3);
}

#[test]
fn cache_contains_only_accounting_metadata_not_prompts_or_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    std::fs::create_dir_all(root.join("cache")).unwrap();
    std::fs::write(
        root.join("cache/conversation_metadata.json"),
        json!({
            "conversations": {
                "priv": { "summary": { "WorkspaceURIs": ["file:///private/workspace/secret-proj"] } }
            }
        })
        .to_string(),
    )
    .unwrap();
    write_log(
        &transcript_path(root, "priv"),
        &[
            user(0, "2026-01-15T10:00:00Z"),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                7,
                0,
                1,
            ),
        ],
    );
    let r = parse(&ctx);
    assert_eq!(r.buckets[0].project, "secret-proj");
    let cache = std::fs::read_to_string(cache_file(&ctx)).unwrap();
    for secret in [
        "secret prompt",
        "secret completion",
        "secret thought",
        "/private/workspace",
        "/private/secret/file",
        "\"content\"",
        "\"tool_calls\"",
    ] {
        assert!(!cache.contains(secret), "cached private data: {secret}");
    }
}

#[test]
fn late_project_metadata_does_not_rewrite_cached_records() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    let path = transcript_path(root, "late-proj");

    write_log(
        &path,
        &[
            user(0, "2026-01-15T10:00:00Z"),
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                100,
                0,
                0,
            ),
        ],
    );
    let r1 = parse(&ctx);
    assert_eq!(r1.buckets.len(), 1);
    assert_eq!(r1.buckets[0].project, "unknown");
    assert_eq!(total(&r1), 100);

    std::fs::create_dir_all(root.join("cache")).unwrap();
    std::fs::write(
        root.join("cache/conversation_metadata.json"),
        json!({
            "conversations": {
                "late-proj": { "summary": { "WorkspaceURIs": ["file:///work/demo"] } }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Unchanged file keeps its cached bucket project so dash never double-counts.
    let r2 = parse(&ctx);
    assert_eq!(r2.buckets.len(), 1);
    assert_eq!(r2.buckets[0].project, "unknown");
    assert_eq!(total(&r2), 100);

    // Newly appended records pick up the new project without altering earlier buckets.
    append(
        &path,
        &encode(&[planner(
            2,
            "2026-01-15T10:02:00Z",
            "gemini-4-hydrogen-xhigh",
            50,
            0,
            0,
        )]),
    );
    let r3 = parse(&ctx);
    assert_eq!(r3.buckets.len(), 2);
    assert_eq!(total(&r3), 150);
    assert!(r3
        .buckets
        .iter()
        .any(|b| b.project == "unknown" && b.total_tokens == 100));
    assert!(r3
        .buckets
        .iter()
        .any(|b| b.project == "demo" && b.total_tokens == 50));
}

#[test]
fn corrupt_complete_line_warns_without_leaking_content_and_missing_dir_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    assert!(AgyAdapter.detect(&ctx).is_empty());
    assert!(parse(&ctx).sessions.is_empty());

    let root = ctx.env.agy_home.as_ref().unwrap();
    let path = transcript_path(root, "corrupt");
    write_log(&path, &[user(0, "2026-01-15T10:00:00Z")]);
    append(&path, b"not-json secret-invalid-record\n");
    append(
        &path,
        &encode(&[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            7,
            0,
            2,
        )]),
    );

    let r = AgyAdapter.parse(&ctx);
    assert_eq!(total(&r), 9);
    assert_eq!(r.sessions[0].message_count, 2);
    assert_eq!(r.warnings.len(), 1);
    assert!(!r.warnings[0].contains("secret-invalid-record"));
    assert_eq!(r.warnings, AgyAdapter.parse(&ctx).warnings);
}

#[test]
fn deduplicates_identical_conversation_across_roots_by_size() {
    let tmp = tempfile::tempdir().unwrap();
    let r1 = tmp.path().join("root1");
    let r2 = tmp.path().join("root2");
    write_log(
        &transcript_path(&r1, "shared"),
        &[planner(
            1,
            "2026-01-15T10:01:00Z",
            "gemini-4-hydrogen-xhigh",
            10,
            0,
            1,
        )],
    );
    write_log(
        &transcript_path(&r2, "shared"),
        &[
            planner(
                1,
                "2026-01-15T10:01:00Z",
                "gemini-4-hydrogen-xhigh",
                10,
                0,
                1,
            ),
            planner(
                2,
                "2026-01-15T10:02:00Z",
                "gemini-4-hydrogen-xhigh",
                20,
                0,
                2,
            ),
        ],
    );
    let mut ctx = ParseCtx::new(tmp.path().join("home"), tmp.path().join("cache"));
    ctx.env.agy_dirs = vec![r1, r2];
    let r = parse(&ctx);
    assert_eq!(r.sessions.len(), 1);
    assert_eq!(total(&r), 33);
}

#[test]
fn unreadable_brain_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ctx(&tmp);
    let root = ctx.env.agy_home.as_ref().unwrap();
    let brain = root.join("brain");
    std::fs::create_dir_all(&brain).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&brain, std::fs::Permissions::from_mode(0o000)).unwrap();
        let adapters: Vec<Box<dyn UsageAdapter>> = vec![Box::new(AgyAdapter)];
        let out = parse_adapters(&ctx, &adapters, 1);
        std::fs::set_permissions(&brain, std::fs::Permissions::from_mode(0o755)).unwrap();
        // If running as non-root, chmod 000 triggers unreadable brain -> fail closed.
        if unsafe { libc_euid_nonzero() } {
            assert!(out[0].1.skipped);
            assert!(!out[0].1.warnings.is_empty());
        }
    }
}

#[cfg(unix)]
unsafe fn libc_euid_nonzero() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2))
                .and_then(|u| u.parse::<u32>().ok())
        })
        .unwrap_or(1)
        != 0
}
