use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const SNAPSHOT: &[u8] = include_bytes!("../pricing/litellm-snapshot.json");
/// Cursor first-party list prices. Not refreshed by `pricing update`.
const CURSOR_MODELS: &[u8] = include_bytes!("../pricing/cursor-models.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceBookFile {
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub models: HashMap<String, ModelPrice>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ContextTierPrice {
    pub min_context_tokens: i64,
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
}

impl ContextTierPrice {
    fn cost_usd(&self, tokens: TokenSlice) -> f64 {
        rates_cost_usd(
            self.input,
            self.output,
            self.cache_read,
            self.cache_write,
            self.reasoning,
            tokens,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ModelPrice {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub reasoning: Option<f64>,
    /// Context-length tiered rates sorted ascending by `min_context_tokens`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<ContextTierPrice>,
}

fn rates_cost_usd(
    input: f64,
    output: f64,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    reasoning: Option<f64>,
    tokens: TokenSlice,
) -> f64 {
    let cache_read = cache_read.unwrap_or(input * 0.1);
    let cache_write = cache_write.unwrap_or(input * 1.25);
    let reasoning = reasoning.unwrap_or(output);
    tokens.input as f64 * input
        + tokens.output as f64 * output
        + tokens.cache_read as f64 * cache_read
        + tokens.cache_write as f64 * cache_write
        + tokens.reasoning as f64 * reasoning
}

impl ModelPrice {
    pub fn cost_usd(&self, tokens: TokenSlice) -> f64 {
        rates_cost_usd(
            self.input,
            self.output,
            self.cache_read,
            self.cache_write,
            self.reasoning,
            tokens,
        )
    }

    /// Net USD saved by prompt caching compared to billing cached input at base input rate.
    pub fn cache_savings_usd(&self, tokens: TokenSlice) -> f64 {
        if self.input <= 0.0 || (tokens.cache_read == 0 && tokens.cache_write == 0) {
            return 0.0;
        }
        let cache_read = self.cache_read.unwrap_or(self.input * 0.1);
        let cache_write = self.cache_write.unwrap_or(self.input * 1.25);
        tokens.cache_read as f64 * (self.input - cache_read)
            - tokens.cache_write as f64 * (cache_write - self.input)
    }

    /// Highest tier whose `min_context_tokens <= band`, if any.
    pub fn tier_for(&self, min_context_tokens: i64) -> Option<&ContextTierPrice> {
        self.tiers
            .iter()
            .filter(|t| t.min_context_tokens <= min_context_tokens)
            .max_by_key(|t| t.min_context_tokens)
    }

    /// Incremental USD surcharge above base rate for tokens billed in `min_context_tokens` band.
    pub fn tier_cost_delta_usd(&self, min_context_tokens: i64, tokens: TokenSlice) -> f64 {
        let Some(tier) = self.tier_for(min_context_tokens) else {
            return 0.0;
        };
        tier.cost_usd(tokens) - self.cost_usd(tokens)
    }
}

const LOOKUP_CACHE_LIMIT: usize = 4096;

#[derive(Debug)]
pub struct PriceBook {
    pub updated_at: Option<String>,
    /// Data-dir `pricing.json` was newer than the embedded snapshot and is in effect.
    pub cache_applied: bool,
    index: HashMap<String, ModelPrice>,
    /// Memoizes raw model slug -> resolved ModelPrice so non-exact prefix scans
    /// only run once per distinct slug instead of per SQLite row.
    lookup_cache: RwLock<HashMap<String, Option<ModelPrice>>>,
}

impl Clone for PriceBook {
    fn clone(&self) -> Self {
        Self {
            updated_at: self.updated_at.clone(),
            cache_applied: self.cache_applied,
            index: self.index.clone(),
            lookup_cache: RwLock::new(HashMap::new()),
        }
    }
}

impl PriceBook {
    pub fn load(data_dir: &Path, override_path: Option<&Path>) -> Result<Self> {
        let snapshot: PriceBookFile =
            serde_json::from_slice(SNAPSHOT).context("嵌入报价快照损坏")?;
        let mut merged = snapshot.models;
        let mut updated_at = snapshot.updated_at;
        // A cache older than the snapshot is left alone: otherwise one click of
        // "更新价目表" would pin a host to that table across every later release.
        let cache = read_cache(&data_dir.join("pricing.json"))
            .filter(|c| !older_than(c.updated_at.as_deref(), updated_at.as_deref()));
        let cache_applied = cache.is_some();
        if let Some(cache) = cache {
            merged.extend(cache.models);
            if cache.updated_at.is_some() {
                updated_at = cache.updated_at;
            }
        }
        let cursor: PriceBookFile =
            serde_json::from_slice(CURSOR_MODELS).context("嵌入 Cursor 报价损坏")?;
        for (k, v) in cursor.models {
            merged.entry(k).or_insert(v);
        }
        if let Some(over) = override_path {
            if over.is_file() {
                apply_override(&mut merged, over)?;
            }
        }
        let default_over = crate::paths::config_dir().join("pricing.override.json");
        if override_path.is_none() && default_over.is_file() {
            apply_override(&mut merged, &default_over)?;
        }
        Ok(Self {
            updated_at,
            cache_applied,
            index: build_index(merged),
            lookup_cache: RwLock::new(HashMap::new()),
        })
    }

    /// Distinct normalized models carrying a price.
    pub fn model_count(&self) -> usize {
        self.index.len()
    }

    pub fn lookup(&self, model: &str) -> Option<ModelPrice> {
        if let Ok(cache) = self.lookup_cache.read() {
            if let Some(hit) = cache.get(model) {
                return hit.clone();
            }
        }
        let resolved = self.lookup_uncached(model).cloned();
        if let Ok(mut cache) = self.lookup_cache.write() {
            if cache.len() < LOOKUP_CACHE_LIMIT {
                cache.insert(model.to_string(), resolved.clone());
            }
        }
        resolved
    }

    fn lookup_uncached(&self, model: &str) -> Option<&ModelPrice> {
        let n = normalize_model(model);
        if let Some(p) = self.lookup_exact(&n) {
            return Some(p);
        }
        if let Some(canon) = canonicalize_cursor_slug(&n) {
            if canon != n {
                if let Some(p) = self.lookup_exact(&canon) {
                    return Some(p);
                }
            }
            // Do not prefix-match Fast onto standard (cursor-grok-4.6-xhigh-fast
            // starts with cursor-grok-4.6).
            return None;
        }
        // longest prefix: claude-opus-5-thinking → claude-opus-5
        let mut best: Option<(&String, &ModelPrice)> = None;
        for (k, v) in &self.index {
            if n.starts_with(k) || k.starts_with(&n) {
                let better = match best {
                    None => true,
                    Some((bk, _)) => k.len() > bk.len() || (k.len() == bk.len() && k < bk),
                };
                if better {
                    best = Some((k, v));
                }
            }
        }
        best.map(|(_, v)| v)
    }

    fn lookup_exact(&self, n: &str) -> Option<&ModelPrice> {
        if let Some(p) = self.index.get(n) {
            return Some(p);
        }
        n.strip_suffix("-build")
            .and_then(|stripped| self.index.get(stripped))
    }

    #[allow(dead_code)]
    pub fn cost_usd(&self, model: &str, tokens: TokenSlice) -> Option<f64> {
        Some(self.lookup(model)?.cost_usd(tokens))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TokenSlice {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub reasoning: i64,
}

fn read_cache(path: &Path) -> Option<PriceBookFile> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// True only when both stamps parse and `a` is strictly before `b`.
fn older_than(a: Option<&str>, b: Option<&str>) -> bool {
    let parse = |s: Option<&str>| s.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
    match (parse(a), parse(b)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

fn apply_override(merged: &mut HashMap<String, ModelPrice>, path: &Path) -> Result<()> {
    let file: PriceBookFile = serde_json::from_slice(&std::fs::read(path)?)?;
    for (k, v) in file.models {
        merged.insert(k, v);
    }
    Ok(())
}

fn build_index(models: HashMap<String, ModelPrice>) -> HashMap<String, ModelPrice> {
    let mut index: HashMap<String, (u8, String, ModelPrice)> = HashMap::new();
    for (key, price) in models {
        let n = normalize_model(&key);
        let rank = key_rank(&key);
        let replace = match index.get(&n) {
            None => true,
            Some((prev_rank, prev_key, _)) => {
                (rank, key.len(), key.as_str()) < (*prev_rank, prev_key.len(), prev_key.as_str())
            }
        };
        if replace {
            index.insert(n, (rank, key, price));
        }
    }
    index.into_iter().map(|(k, (_, _, v))| (k, v)).collect()
}

fn key_rank(key: &str) -> u8 {
    let lower = key.to_ascii_lowercase();
    if let Some((prefix, rest)) = lower.split_once('/') {
        if !rest.contains('/')
            && matches!(prefix, "openai" | "anthropic" | "google" | "xai" | "gemini")
        {
            return 1;
        }
        return 2;
    }
    // Bedrock / regional keys start with a pure-alpha dot prefix like `anthropic.` or `eu.anthropic.`.
    // Versioned canonical slugs like `gpt-5.4` or `gemini-2.5-pro` have digits/hyphens before `.`.
    if let Some((head, _)) = lower.split_once('.') {
        if !head.is_empty() && head.bytes().all(|b| b.is_ascii_alphabetic()) {
            return 2;
        }
    }
    0
}

/// Cursor CSV slugs include effort (`xhigh`/`high`/…) before the speed tier.
/// Pricing only distinguishes Fast vs standard; do not reuse query display
/// folding (that also strips `cursor-` / `thinking` / `max`).
fn canonicalize_cursor_slug(n: &str) -> Option<String> {
    if !(n.starts_with("composer-") || n.starts_with("cursor-grok-")) {
        return None;
    }
    let parts: Vec<&str> = n
        .split('-')
        .filter(|p| !matches!(*p, "xhigh" | "high" | "medium" | "low"))
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("-"))
}

pub fn normalize_model(name: &str) -> String {
    let mut s = name.trim().to_lowercase();
    const PREFIXES: &[&str] = &[
        "anthropic/",
        "openai/",
        "xai/",
        "google/",
        "azure/",
        "azure_ai/",
        "vertex_ai/",
        "bedrock/",
        "openrouter/",
        "grok/",
    ];
    for p in PREFIXES {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest.to_string();
            break;
        }
    }
    if let Some((_, rest)) = s.split_once('/') {
        s = rest.to_string();
    }
    s
}

pub const LITELLM_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

/// Downloads the upstream LiteLLM table and caches it in the data dir.
pub fn fetch_and_store(data_dir: &Path) -> Result<usize> {
    let resp = ureq::get(LITELLM_URL)
        .timeout(std::time::Duration::from_secs(30))
        .call()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let raw: serde_json::Value = resp.into_json()?;
    let file = PriceBookFile {
        updated_at: Some(chrono::Utc::now().to_rfc3339()),
        models: parse_litellm(&raw)?,
    };
    store(data_dir, &file)
}

/// Caches a table handed over as bytes, for a dash host that cannot reach
/// upstream itself: either the raw LiteLLM JSON or the condensed
/// `{updated_at, models}` file `scripts/update-pricing-snapshot.py` writes.
pub fn import_and_store(data_dir: &Path, raw: &[u8]) -> Result<usize> {
    let file = parse_import(raw)?;
    store(data_dir, &file)
}

pub fn parse_import(raw: &[u8]) -> Result<PriceBookFile> {
    let v: serde_json::Value = serde_json::from_slice(raw).context("不是合法 JSON")?;
    let file = if v.get("models").is_some_and(serde_json::Value::is_object) {
        let mut file: PriceBookFile = serde_json::from_value(v).context("精简快照格式不对")?;
        if file.updated_at.is_none() {
            file.updated_at = Some(chrono::Utc::now().to_rfc3339());
        }
        file
    } else {
        PriceBookFile {
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
            models: parse_litellm(&v)?,
        }
    };
    if file.models.is_empty() {
        anyhow::bail!("没有解析到任何模型报价：既不是 LiteLLM 原始价目表，也不是精简快照");
    }
    Ok(file)
}

const LITELLM_TIER_THRESHOLDS: &[(i64, &str)] = &[(200_000, "200k"), (272_000, "272k")];

fn parse_litellm(raw: &serde_json::Value) -> Result<HashMap<String, ModelPrice>> {
    let obj = raw
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("报价 JSON 不是对象"))?;
    let mut models = HashMap::new();
    for (k, v) in obj {
        if !v.is_object() {
            continue;
        }
        let input = v.get("input_cost_per_token").and_then(|x| x.as_f64());
        let output = v.get("output_cost_per_token").and_then(|x| x.as_f64());
        if input.is_none() && output.is_none() {
            continue;
        }
        let base_input = input.unwrap_or(0.0);
        let base_output = output.unwrap_or(0.0);
        let mut tiers = Vec::new();
        for &(min_context_tokens, tag) in LITELLM_TIER_THRESHOLDS {
            let t_in = v
                .get(&format!("input_cost_per_token_above_{tag}_tokens"))
                .and_then(|x| x.as_f64());
            let t_out = v
                .get(&format!("output_cost_per_token_above_{tag}_tokens"))
                .and_then(|x| x.as_f64());
            if t_in.is_none() && t_out.is_none() {
                continue;
            }
            tiers.push(ContextTierPrice {
                min_context_tokens,
                input: t_in.unwrap_or(base_input),
                output: t_out.unwrap_or(base_output),
                cache_read: v
                    .get(&format!("cache_read_input_token_cost_above_{tag}_tokens"))
                    .and_then(|x| x.as_f64()),
                cache_write: v
                    .get(&format!(
                        "cache_creation_input_token_cost_above_{tag}_tokens"
                    ))
                    .and_then(|x| x.as_f64()),
                reasoning: v
                    .get(&format!(
                        "output_cost_per_reasoning_token_above_{tag}_tokens"
                    ))
                    .and_then(|x| x.as_f64()),
            });
        }
        models.insert(
            k.clone(),
            ModelPrice {
                input: base_input,
                output: base_output,
                cache_read: v
                    .get("cache_read_input_token_cost")
                    .or_else(|| v.get("input_cost_per_token_cache_hit"))
                    .and_then(|x| x.as_f64()),
                cache_write: v
                    .get("cache_creation_input_token_cost")
                    .and_then(|x| x.as_f64()),
                reasoning: v
                    .get("output_cost_per_reasoning_token")
                    .and_then(|x| x.as_f64()),
                tiers,
            },
        );
    }
    Ok(models)
}

fn store(data_dir: &Path, file: &PriceBookFile) -> Result<usize> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(
        data_dir.join("pricing.json"),
        serde_json::to_vec_pretty(file)?,
    )?;
    Ok(file.models.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_book() -> PriceBook {
        PriceBook::load(Path::new("/tmp/does-not-exist-ai-usage"), None).unwrap()
    }

    #[test]
    fn finds_canonical_models() {
        let book = empty_book();
        assert!(book.lookup("claude-opus-5").is_some());
        assert!(book.lookup("gpt-5.4").is_some());
        assert!(book.lookup("grok-4.6-build").is_some());
        assert!(book.lookup("xai/grok-4.6").is_some());
    }

    #[test]
    fn cursor_first_party_uses_official_fast_vs_standard() {
        let book = empty_book();
        let composer_fast = book.lookup("composer-2.5-fast").unwrap();
        let composer = book.lookup("composer-2.5").unwrap();
        assert!(composer_fast.input > composer.input);

        let grok_fast = book.lookup("cursor-grok-4.6-xhigh-fast").unwrap();
        let grok_std = book.lookup("cursor-grok-4.6-high").unwrap();
        assert_eq!(
            grok_fast.input,
            book.lookup("cursor-grok-4.6-fast").unwrap().input
        );
        assert_eq!(
            grok_std.input,
            book.lookup("cursor-grok-4.6").unwrap().input
        );
        assert!(grok_fast.input > grok_std.input);
        assert_eq!(
            book.lookup("cursor-grok-4.6-high-fast").unwrap().output,
            book.lookup("cursor-grok-4.6-fast").unwrap().output
        );

        let million = TokenSlice {
            input: 1_000_000,
            ..TokenSlice::default()
        };
        let cost = book.cost_usd("composer-2.5-fast", million).unwrap();
        assert!((cost - 3.0).abs() < 1e-9);
        assert!(book.lookup("composer-1").is_none());
    }

    #[test]
    fn cursor_fast_does_not_inherit_xai_grok_standard() {
        let book = empty_book();
        let xai = book.lookup("xai/grok-4.6").unwrap();
        let cursor_fast = book.lookup("cursor-grok-4.6-xhigh-fast").unwrap();
        assert!(cursor_fast.input > xai.input);
        let grok45_fast = book.lookup("cursor-grok-4.5-medium-fast").unwrap();
        assert_eq!(grok45_fast.output, 1.8e-5);
    }

    #[test]
    fn import_accepts_litellm_raw_and_condensed_snapshot() {
        let raw = serde_json::json!({
            "sample_spec": {"input_cost_per_token": 0.0, "output_cost_per_token": 0.0},
            "test-import-model": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 1e-7
            }
        });
        let file = parse_import(raw.to_string().as_bytes()).unwrap();
        let m = &file.models["test-import-model"];
        assert_eq!(m.input, 1e-6);
        assert_eq!(m.cache_read, Some(1e-7));
        assert!(file.updated_at.is_some());

        // 精简快照保留自己的 updated_at（即上游拉取时刻）
        let condensed = serde_json::json!({
            "updated_at": "2026-09-01T00:00:00Z",
            "models": {"x-model": {"input": 3e-6, "output": 4e-6}}
        });
        let file = parse_import(condensed.to_string().as_bytes()).unwrap();
        assert_eq!(file.updated_at.as_deref(), Some("2026-09-01T00:00:00Z"));
        assert_eq!(file.models["x-model"].output, 4e-6);

        assert!(parse_import(b"not json").is_err());
        assert!(parse_import(b"{\"foo\": 1}").is_err());
    }

    #[test]
    fn imported_cache_overrides_embedded_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let condensed =
            serde_json::json!({"models": {"claude-opus-5": {"input": 1.0, "output": 2.0}}});
        let n = import_and_store(dir.path(), condensed.to_string().as_bytes()).unwrap();
        assert_eq!(n, 1);
        let book = PriceBook::load(dir.path(), None).unwrap();
        assert!(book.cache_applied);
        assert_eq!(book.lookup("claude-opus-5").unwrap().input, 1.0);
    }

    #[test]
    fn cache_older_than_snapshot_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot_price = empty_book().lookup("claude-opus-5").unwrap().input;
        let stale = serde_json::json!({
            "updated_at": "2000-01-01T00:00:00Z",
            "models": {"claude-opus-5": {"input": 1.0, "output": 2.0}}
        });
        std::fs::write(dir.path().join("pricing.json"), stale.to_string()).unwrap();
        let book = PriceBook::load(dir.path(), None).unwrap();
        assert!(!book.cache_applied);
        assert_eq!(book.lookup("claude-opus-5").unwrap().input, snapshot_price);
        assert_eq!(book.updated_at, empty_book().updated_at);
        // 没有时间戳的缓存照旧生效
        let undated =
            serde_json::json!({"models": {"claude-opus-5": {"input": 1.0, "output": 2.0}}});
        std::fs::write(dir.path().join("pricing.json"), undated.to_string()).unwrap();
        assert!(PriceBook::load(dir.path(), None).unwrap().cache_applied);
    }

    #[test]
    fn lookup_cache_and_cache_savings_work() {
        let book = empty_book();
        let first = book.lookup("claude-opus-5-thinking");
        let second = book.lookup("claude-opus-5-thinking");
        assert!(first.is_some());
        assert_eq!(first, second);
        let p = first.unwrap();
        let tokens = TokenSlice {
            input: 100_000,
            output: 10_000,
            cache_read: 1_000_000,
            cache_write: 100_000,
            reasoning: 0,
        };
        let savings = p.cache_savings_usd(tokens);
        // cache_read saves 90% of input rate on 1M tokens, cache_write costs +25% on 100K tokens
        assert!(savings > 0.0);
        // Unknown models are also memoized as None.
        assert!(book.lookup("totally-nonexistent-model-xyz").is_none());
        assert!(book.lookup("totally-nonexistent-model-xyz").is_none());
    }

    #[test]
    fn canonical_dotted_models_beat_regional_copies_deterministically() {
        assert_eq!(key_rank("gpt-5.4"), 0);
        assert_eq!(key_rank("gemini-2.5-pro"), 0);
        assert_eq!(key_rank("openai/gpt-5.4"), 1);
        assert_eq!(key_rank("azure/eu/gpt-5.4"), 2);
        assert_eq!(key_rank("eu.anthropic.claude-sonnet-4-5-20250929-v1:0"), 2);

        for _ in 0..20 {
            let book = empty_book();
            let p = book.lookup("gpt-5.4").unwrap();
            // Official OpenAI price ($2.50 / 1M), never Azure EU ($2.75 / 1M)
            assert!(
                (p.input * 1_000_000.0 - 2.5).abs() < 1e-6,
                "got {} / 1M",
                p.input * 1_000_000.0
            );
        }
    }

    #[test]
    fn parses_litellm_context_tiers_and_computes_delta() {
        let raw = serde_json::json!({
            "gpt-6.3-astra": {
                "input_cost_per_token": 8e-6,
                "output_cost_per_token": 40e-6,
                "cache_read_input_token_cost": 4e-7,
                "input_cost_per_token_above_272k_tokens": 16e-6,
                "output_cost_per_token_above_272k_tokens": 60e-6,
                "cache_read_input_token_cost_above_272k_tokens": 8e-7
            },
            "gemini-2.5-pro": {
                "input_cost_per_token": 1.25e-6,
                "output_cost_per_token": 10e-6,
                "cache_read_input_token_cost": 1.25e-7,
                "input_cost_per_token_above_200k_tokens": 2.5e-6,
                "output_cost_per_token_above_200k_tokens": 15e-6,
                "cache_read_input_token_cost_above_200k_tokens": 2.5e-7
            }
        });
        let file = parse_import(raw.to_string().as_bytes()).unwrap();
        let astra = &file.models["gpt-6.3-astra"];
        assert_eq!(astra.tiers.len(), 1);
        assert_eq!(astra.tiers[0].min_context_tokens, 272_000);
        let slice = TokenSlice {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 0,
            reasoning: 0,
        };
        // Band 200k has no tier on gpt-6.3-astra -> zero surcharge.
        assert_eq!(astra.tier_cost_delta_usd(200_000, slice), 0.0);
        // Band 272k adds +$8 input + $20 output + $0.40 cache_read = $28.40.
        assert!((astra.tier_cost_delta_usd(272_000, slice) - 28.4).abs() < 1e-9);
        // Gemini's 200k tier applies to both 200k and 272k bands.
        let gem = &file.models["gemini-2.5-pro"];
        let expected_gem_delta = 1.25 + 5.0 + 0.125;
        assert!((gem.tier_cost_delta_usd(200_000, slice) - expected_gem_delta).abs() < 1e-9);
        assert!((gem.tier_cost_delta_usd(272_000, slice) - expected_gem_delta).abs() < 1e-9);
    }
}
