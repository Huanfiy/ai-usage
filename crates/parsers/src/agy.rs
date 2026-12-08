use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agg::extract_sessions;
use crate::cache;
use crate::util::{
    entries_to_buckets, expand_home, file_sig, guard_hash, parse_ts, project_from_path,
    read_json_value, sqlite_ro_uri, to_count_opt, FileSig, TimingEvent, UsageEntry,
};
use crate::{ParseCtx, ParseResult, UsageAdapter};

const SOURCE: &str = ai_usage_protocol::SOURCE_AGY;
const CACHE_VERSION: u32 = 2;

pub struct AgyAdapter;

impl UsageAdapter for AgyAdapter {
    fn id(&self) -> &'static str {
        SOURCE
    }

    fn detect(&self, ctx: &ParseCtx) -> Vec<PathBuf> {
        agy_roots(ctx)
            .into_iter()
            .filter(|root| root.join("brain").is_dir())
            .collect()
    }

    fn parse(&self, ctx: &ParseCtx) -> ParseResult {
        let mut warnings = Vec::new();
        let roots = self.detect(ctx);
        let root_metas: Vec<RootMeta> = roots.iter().map(|r| load_root_meta(r)).collect();

        let mut groups: BTreeMap<String, Vec<FileJob>> = BTreeMap::new();
        let mut seen = HashSet::new();
        for (root_idx, root) in roots.iter().enumerate() {
            collect_files(root, root_idx, &mut groups, &mut seen, &mut warnings);
        }

        let mut entries = Vec::new();
        let mut events = Vec::new();
        for (conv_id, mut files) in groups {
            files.sort_by(|a, b| {
                b.sig
                    .size
                    .cmp(&a.sig.size)
                    .then(b.sig.mtime_ms.cmp(&a.sig.mtime_ms))
                    .then(a.path.cmp(&b.path))
            });
            let Some(job) = files.into_iter().next() else {
                continue;
            };
            match parse_file(&job, &conv_id, &root_metas, &ctx.cache_dir) {
                Ok(parsed) => {
                    if parsed.malformed_lines > 0 {
                        warnings.push(format!(
                            "Agy: {}: 跳过 {} 条损坏记录",
                            job.path.display(),
                            parsed.malformed_lines
                        ));
                    }
                    for record in parsed.records.into_values() {
                        if !parsed.is_fork {
                            if let Some(mut u) = record.usage {
                                u.session_id = conv_id.clone();
                                entries.push(u);
                            }
                        }
                        if let Some(mut e) = record.event {
                            e.session_id = conv_id.clone();
                            events.push(e);
                        }
                    }
                }
                Err(err) => warnings.push(format!("Agy: {}: {err}", job.path.display())),
            }
        }

        ParseResult {
            buckets: entries_to_buckets(&entries),
            sessions: extract_sessions(&events, &entries),
            warnings,
            ..ParseResult::default()
        }
    }
}

fn agy_roots(ctx: &ParseCtx) -> Vec<PathBuf> {
    resolve_roots(
        ctx,
        std::env::var("AGY_HOME").ok().as_deref(),
        std::env::var("ANTIGRAVITY_APP_DATA_DIR").ok().as_deref(),
        std::env::var("ANTIGRAVITY_AGENT").ok().as_deref(),
    )
}

fn resolve_roots(
    ctx: &ParseCtx,
    env_agy_home: Option<&str>,
    env_app_data_dir: Option<&str>,
    env_agent: Option<&str>,
) -> Vec<PathBuf> {
    let raw_roots = if !ctx.env.agy_dirs.is_empty() {
        ctx.env
            .agy_dirs
            .iter()
            .map(|p| expand_home(&p.to_string_lossy(), &ctx.home))
            .collect()
    } else if let Some(home) = &ctx.env.agy_home {
        vec![expand_home(&home.to_string_lossy(), &ctx.home)]
    } else if let Some(home) = env_agy_home.filter(|s| !s.trim().is_empty()) {
        vec![expand_home(home, &ctx.home)]
    } else {
        let gemini = ctx.home.join(".gemini");
        let mut roots = vec![
            gemini.join("antigravity-cli"),
            gemini.join("antigravity"),
            gemini.join("antigravity-ide"),
        ];
        if let Ok(entries) = std::fs::read_dir(&gemini) {
            let mut extra = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("antigravity-") {
                    extra.push(gemini.join(name.as_ref()));
                }
            }
            extra.sort();
            roots.extend(extra);
        }
        // Inside an active agy subshell, ANTIGRAVITY_AGENT=1 and ANTIGRAVITY_APP_DATA_DIR
        // are auto-injected; ignore the auto-injected var so tests stay isolated.
        let inside_agent = env_agent.is_some_and(|v| !v.trim().is_empty());
        if !inside_agent {
            if let Some(dir) = env_app_data_dir.filter(|s| !s.trim().is_empty()) {
                roots.push(expand_home(dir, &ctx.home));
            }
        }
        roots
    };

    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for root in raw_roots {
        let key = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        if seen.insert(key) {
            unique.push(root);
        }
    }
    unique
}

struct FileJob {
    root_idx: usize,
    path: PathBuf,
    sig: FileSig,
}

fn collect_files(
    root: &Path,
    root_idx: usize,
    groups: &mut BTreeMap<String, Vec<FileJob>>,
    seen: &mut HashSet<PathBuf>,
    warnings: &mut Vec<String>,
) {
    let brain = root.join("brain");
    let entries = match std::fs::read_dir(&brain) {
        Ok(e) => e,
        Err(err) => {
            warnings.push(format!("Agy: cannot scan {}: {err}", brain.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let conv_dir = entry.path();
        if !conv_dir.is_dir() {
            continue;
        }
        let transcript = conv_dir.join(".system_generated/logs/transcript.jsonl");
        if !transcript.is_file() {
            continue;
        }
        let conv_id = entry.file_name().to_string_lossy().to_string();
        if conv_id.is_empty() {
            continue;
        }
        let path = std::fs::canonicalize(&transcript).unwrap_or(transcript);
        if !seen.insert(path.clone()) {
            continue;
        }
        let Some(sig) = file_sig(&path) else {
            warnings.push(format!("Agy: cannot stat {}", path.display()));
            continue;
        };
        groups.entry(conv_id).or_default().push(FileJob {
            root_idx,
            path,
            sig,
        });
    }
}

#[derive(Default)]
struct RootMeta {
    projects: HashMap<String, String>,
    parents: HashMap<String, String>,
}

fn load_root_meta(root: &Path) -> RootMeta {
    let mut meta = RootMeta::default();
    if let Some(v) = read_json_value(&root.join("cache/conversation_metadata.json")) {
        if let Some(convs) = v.get("conversations").and_then(Value::as_object) {
            for (cid, entry) in convs {
                if let Some(project) = entry
                    .pointer("/summary/WorkspaceURIs")
                    .and_then(first_project_from_uris)
                {
                    meta.projects.insert(cid.clone(), project);
                }
            }
        }
    }

    load_summaries_db(root, &mut meta);

    let history = root.join("history.jsonl");
    if history.is_file() {
        let size = std::fs::metadata(&history).map(|m| m.len()).ok();
        crate::util::read_jsonl_limited(&history, size.filter(|s| *s > 0), 0, &mut |obj| {
            let Some(cid) = nonempty(obj.get("conversationId")) else {
                return;
            };
            if meta.projects.contains_key(cid) {
                return;
            }
            if let Some(project) = nonempty(obj.get("workspace")).and_then(project_from_uri) {
                meta.projects.insert(cid.to_string(), project);
            }
        });
    }
    meta
}

fn load_summaries_db(root: &Path, meta: &mut RootMeta) {
    let db = root.join("conversation_summaries.db");
    if !db.is_file() {
        return;
    }
    // Zero-write guarantee: SQLite updates read-mark slots inside `-shm` even under
    // `?mode=ro` on a live WAL DB. Skip SQLite whenever `-wal` or `-shm` exists and
    // rely on JSON metadata instead; open cleanly closed DBs with `immutable=1`.
    if root.join("conversation_summaries.db-wal").exists()
        || root.join("conversation_summaries.db-shm").exists()
    {
        return;
    }
    let Ok(conn) = Connection::open_with_flags(
        sqlite_ro_uri(&db, true),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    ) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris, parent_conversation_id FROM conversation_summaries",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let cid: String = row.get(0)?;
        let ws: String = row.get(1)?;
        let parent: String = row.get(2)?;
        Ok((cid, ws, parent))
    }) else {
        return;
    };
    for row in rows.flatten() {
        let (cid, ws_raw, parent) = row;
        if !meta.projects.contains_key(&cid) {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&ws_raw) {
                if let Some(project) = first_project_from_uris(&Value::Array(arr)) {
                    meta.projects.insert(cid.clone(), project);
                }
            }
        }
        let parent = parent.trim();
        if !parent.is_empty() && parent != cid {
            meta.parents.insert(cid, parent.to_string());
        }
    }
}

fn first_project_from_uris(val: &Value) -> Option<String> {
    let arr = val.as_array()?;
    for item in arr {
        if let Some(raw) = item.as_str() {
            if let Some(p) = project_from_uri(raw) {
                return Some(p);
            }
        }
    }
    None
}

fn project_from_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let project = if let Some(rest) = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))
    {
        let decoded = decode_uri_bytes(rest);
        project_from_path(&decoded)
    } else {
        project_from_path(trimmed)
    };
    if project.is_empty() || project == "unknown" {
        None
    } else {
        Some(project)
    }
}

fn decode_uri_bytes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_project(
    conv_id: &str,
    root_idx: usize,
    sender_parent: Option<&str>,
    root_metas: &[RootMeta],
) -> String {
    if let Some(meta) = root_metas.get(root_idx) {
        if let Some(p) = lookup_project_with_parents(conv_id, sender_parent, meta) {
            return p;
        }
    }
    for meta in root_metas {
        if let Some(p) = lookup_project_with_parents(conv_id, sender_parent, meta) {
            return p;
        }
    }
    "unknown".into()
}

fn lookup_project_with_parents(
    conv_id: &str,
    sender_parent: Option<&str>,
    meta: &RootMeta,
) -> Option<String> {
    if let Some(p) = meta.projects.get(conv_id) {
        return Some(p.clone());
    }
    let mut visited = HashSet::new();
    visited.insert(conv_id.to_string());
    let mut cur = meta
        .parents
        .get(conv_id)
        .map(String::as_str)
        .or(sender_parent);
    while let Some(pid) = cur {
        if !visited.insert(pid.to_string()) {
            break;
        }
        if let Some(p) = meta.projects.get(pid) {
            return Some(p.clone());
        }
        cur = meta.parents.get(pid).map(String::as_str);
    }
    None
}

#[derive(Serialize, Deserialize)]
struct FileCache {
    #[serde(default)]
    algorithm_version: u32,
    sig: FileSig,
    /// Committed LF-delimited prefix only; a partially written tail is retried.
    parsed_bytes: u64,
    guard_hash: String,
    malformed_lines: usize,
    is_fork: bool,
    sender_parent: Option<String>,
    records: BTreeMap<String, Record>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    usage: Option<UsageEntry>,
    event: Option<TimingEvent>,
}

impl Record {
    fn score(&self) -> i64 {
        self.usage.as_ref().map_or(0, |u| {
            u.input_tokens
                + u.output_tokens
                + u.cache_read_input_tokens
                + u.cache_creation_input_tokens
                + u.reasoning_output_tokens
        })
    }
}

fn parse_file(
    job: &FileJob,
    conv_id: &str,
    root_metas: &[RootMeta],
    cache_dir: &Path,
) -> Result<FileCache, String> {
    let cache_file = cache::cache_path(cache_dir, SOURCE, &job.path);
    let prior = cache::load::<FileCache>(&cache_file)
        .filter(|h| h.algorithm_version == CACHE_VERSION && h.parsed_bytes <= h.sig.size);
    if let Some(hit) = prior.as_ref() {
        if cache::sig_unchanged(&hit.sig, &job.sig) {
            return Ok(prior.unwrap());
        }
    }
    let mut state = prior
        .filter(|h| {
            cache::can_append(&h.sig, &job.sig)
                && guard_hash(&job.path, h.parsed_bytes)
                    .is_some_and(|(hash, nl)| nl && hash == h.guard_hash)
        })
        .unwrap_or_else(|| FileCache {
            algorithm_version: CACHE_VERSION,
            sig: job.sig.clone(),
            parsed_bytes: 0,
            guard_hash: String::new(),
            malformed_lines: 0,
            is_fork: false,
            sender_parent: None,
            records: BTreeMap::new(),
        });

    read_tail(job, conv_id, root_metas, &mut state).map_err(|e| e.to_string())?;
    let (hash, _) = guard_hash(&job.path, state.parsed_bytes)
        .ok_or_else(|| "file changed while reading".to_string())?;
    state.guard_hash = hash;
    state.sig = job.sig.clone();
    cache::save(&cache_file, &state);
    Ok(state)
}

fn read_tail(
    job: &FileJob,
    conv_id: &str,
    root_metas: &[RootMeta],
    state: &mut FileCache,
) -> std::io::Result<()> {
    let mut file = std::fs::File::open(&job.path)?;
    file.seek(SeekFrom::Start(state.parsed_bytes))?;
    let mut reader = BufReader::new(file.take(job.sig.size - state.parsed_bytes));
    let mut line = Vec::new();
    let mut batch_project: Option<String> = None;
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        let start = state.parsed_bytes;
        state.parsed_bytes += line.len() as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let obj: Value = match serde_json::from_slice(&line) {
            Ok(obj) => obj,
            Err(_) => {
                state.malformed_lines += 1;
                continue;
            }
        };
        apply_line(
            &obj,
            start,
            conv_id,
            job.root_idx,
            root_metas,
            &mut batch_project,
            state,
        );
    }
    Ok(())
}

fn apply_line(
    obj: &Value,
    start: u64,
    conv_id: &str,
    root_idx: usize,
    root_metas: &[RootMeta],
    batch_project: &mut Option<String>,
    state: &mut FileCache,
) {
    let Some(ty) = obj.get("type").and_then(Value::as_str) else {
        return;
    };
    let source = obj.get("source").and_then(Value::as_str).unwrap_or("");
    if ty == "SYSTEM_MESSAGE" && source != "USER_EXPLICIT" {
        if let Some(content) = obj.get("content").and_then(Value::as_str) {
            if is_fork_notice(content) {
                state.is_fork = true;
            }
            if state.sender_parent.is_none() {
                if let Some(parent) = extract_sender_parent(content) {
                    state.sender_parent = Some(parent);
                    *batch_project = None;
                }
            }
        }
        return;
    }
    if ty == "USER_INPUT" {
        if let Some(content) = obj.get("content").and_then(Value::as_str) {
            let prefix = content.split("<USER_REQUEST>").next().unwrap_or("");
            if !prefix.is_empty() && is_fork_notice(prefix) {
                state.is_fork = true;
            }
        }
    }

    let Some(timestamp) = obj.get("created_at").and_then(parse_ts) else {
        return;
    };
    let created_at_raw = obj.get("created_at").and_then(Value::as_str).unwrap_or("");
    let key = match obj.get("step_index").and_then(Value::as_i64) {
        Some(si) => format!("{ty}:{si}:{created_at_raw}"),
        None => format!("@{start}"),
    };

    let role = match ty {
        "USER_INPUT" => Some("user"),
        "PLANNER_RESPONSE" => Some("assistant"),
        "GENERIC" => Some("toolResult"),
        _ => None,
    };
    if role.is_none() {
        return;
    }

    let project = batch_project.get_or_insert_with(|| {
        resolve_project(
            conv_id,
            root_idx,
            state.sender_parent.as_deref(),
            root_metas,
        )
    });

    let event = role.map(|r| TimingEvent {
        session_id: String::new(),
        source: SOURCE.into(),
        project: project.clone(),
        timestamp,
        role: r.into(),
    });

    let usage = if ty == "PLANNER_RESPONSE" {
        parse_planner_usage(obj, timestamp, project)
    } else {
        None
    };

    let record = Record { usage, event };
    state
        .records
        .entry(key)
        .and_modify(|prev| {
            if record.score() > prev.score() {
                if let Some(mut u) = record.usage.clone() {
                    if let Some(old) = &prev.usage {
                        u.project = old.project.clone();
                    }
                    prev.usage = Some(u);
                }
            }
        })
        .or_insert(record);
}

fn parse_planner_usage(
    obj: &Value,
    timestamp: chrono::DateTime<chrono::Utc>,
    project: &str,
) -> Option<UsageEntry> {
    let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
    if matches!(status, "RUNNING" | "PENDING") {
        return None;
    }
    let input = to_count_opt(obj.get("input_tokens"));
    let output = to_count_opt(obj.get("output_tokens"));
    let cache_read = to_count_opt(
        obj.get("cache_read_tokens")
            .or_else(|| obj.get("cache_read_input_tokens")),
    );
    let cache_creation = to_count_opt(
        obj.get("cache_creation_tokens")
            .or_else(|| obj.get("cache_write_tokens"))
            .or_else(|| obj.get("cache_creation_input_tokens")),
    );
    let reasoning = to_count_opt(
        obj.get("reasoning_tokens")
            .or_else(|| obj.get("thinking_tokens")),
    )
    .min(output);
    let total = input
        .checked_add(output)?
        .checked_add(cache_read)?
        .checked_add(cache_creation)?;
    if total == 0 {
        return None;
    }
    let model = nonempty(obj.get("model")).unwrap_or("unknown").to_string();
    Some(UsageEntry {
        source: SOURCE.into(),
        model,
        project: project.to_string(),
        timestamp,
        input_tokens: input,
        output_tokens: output - reasoning,
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_creation,
        reasoning_output_tokens: reasoning,
        session_id: String::new(),
    })
}

fn is_fork_notice(content: &str) -> bool {
    let body = content
        .split("<SYSTEM_MESSAGE>\n")
        .last()
        .unwrap_or(content)
        .trim_start();
    if body.starts_with("[Message]") {
        return false;
    }
    body.starts_with("<fork_notice>\nThis conversation was branched from a previous conversation")
        || body.starts_with("Branched from conversation `")
}

fn extract_sender_parent(content: &str) -> Option<String> {
    let rest = content.split("sender=").nth(1)?;
    let id = rest.split_whitespace().next()?.trim();
    if id.is_empty() || id == "system" || id.contains('/') {
        None
    } else {
        Some(id.to_string())
    }
}

fn nonempty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_resolution_respects_overrides_and_agent_isolation() {
        let mut ctx = ParseCtx::new("/home/test".into(), "/cache".into());
        let default = resolve_roots(&ctx, None, None, None);
        assert_eq!(
            default,
            vec![
                ctx.home.join(".gemini/antigravity-cli"),
                ctx.home.join(".gemini/antigravity"),
                ctx.home.join(".gemini/antigravity-ide"),
            ]
        );

        // Inside an active agy shell, auto-injected ANTIGRAVITY_APP_DATA_DIR is ignored.
        let inside = resolve_roots(&ctx, None, Some("/real/.gemini/antigravity-cli"), Some("1"));
        assert_eq!(inside, default);

        // Outside agy, ANTIGRAVITY_APP_DATA_DIR is appended.
        let outside = resolve_roots(&ctx, None, Some("~/custom-agy"), None);
        assert!(outside.contains(&ctx.home.join("custom-agy")));

        // AGY_HOME overrides defaults and ANTIGRAVITY_APP_DATA_DIR.
        assert_eq!(
            resolve_roots(&ctx, Some("~/agy-only"), Some("/ignored"), None),
            vec![ctx.home.join("agy-only")]
        );

        // Explicit AdapterEnv wins over process env vars.
        ctx.env.agy_home = Some("~/env-agy".into());
        assert_eq!(
            resolve_roots(&ctx, Some("/ignored"), Some("/ignored2"), None),
            vec![ctx.home.join("env-agy")]
        );

        ctx.env.agy_dirs = vec!["~/a".into(), "~/b".into()];
        assert_eq!(
            resolve_roots(&ctx, Some("/ignored"), None, None),
            vec![ctx.home.join("a"), ctx.home.join("b")]
        );
    }

    #[test]
    fn extracts_project_from_workspace_uris_and_paths_safely() {
        assert_eq!(
            project_from_uri("file:///home/huan/workspace/ai-usage").as_deref(),
            Some("ai-usage")
        );
        assert_eq!(
            project_from_uri("file:///home/huan/my%20repo/").as_deref(),
            Some("my repo")
        );
        assert_eq!(
            project_from_uri("file:///home/huan/%E9%A1%B9%E7%9B%AE").as_deref(),
            Some("项目")
        );
        assert_eq!(
            project_from_uri("file://localhost/tmp/demo").as_deref(),
            Some("demo")
        );
        assert_eq!(
            project_from_uri("/data/100%done/private-project").as_deref(),
            Some("private-project")
        );
        assert_eq!(
            project_from_uri("file:///data/100%done/private-project").as_deref(),
            Some("private-project")
        );
        assert_eq!(project_from_uri("file:///"), None);
        assert_eq!(project_from_uri(""), None);
    }

    #[test]
    fn extracts_sender_parent_without_tasks_or_system() {
        assert_eq!(
            extract_sender_parent("[Message] sender=6697e616-1ea2 priority=HIGH").as_deref(),
            Some("6697e616-1ea2")
        );
        assert_eq!(
            extract_sender_parent("[Message] sender=system priority=LOW"),
            None
        );
        assert_eq!(
            extract_sender_parent("[Message] sender=abc/task-1 priority=HIGH"),
            None
        );
    }

    #[test]
    fn fork_notice_matching_ignores_subagent_message_payloads() {
        assert!(is_fork_notice(
            "<fork_notice>\nThis conversation was branched from a previous conversation (ID: abc)."
        ));
        assert!(is_fork_notice(
            "The following is a <SYSTEM_MESSAGE>...\n\n<SYSTEM_MESSAGE>\nBranched from conversation `abc`."
        ));
        assert!(!is_fork_notice(
            "The following is a <SYSTEM_MESSAGE>...\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-01-15T10:00:00Z sender=parent content=Investigate <fork_notice> and Branched from conversation `abc`"
        ));
    }
}
