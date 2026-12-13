use crate::round4;
use anyhow::{anyhow, Context};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const PRICING_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const MAX_PRICING_BYTES: u64 = 64 * 1024 * 1024;
const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
static PRICING_CATALOG: OnceLock<PricingCatalog> = OnceLock::new();
static PRICING_OVERRIDE_MODELS: OnceLock<BTreeSet<String>> = OnceLock::new();

#[derive(Debug, Clone, Copy, Default, serde::Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cw: f64,
    pub cr: f64,
    /// 1-hour prompt cache write rate ($/M tokens); defaults to 2x input when 0.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub cw_1h: f64,
    /// Model max input context window (tokens), populated from LiteLLM or builtins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<usize>,
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

impl Price {
    const fn simple(input: f64, output: f64, cw: f64, cr: f64) -> Self {
        Self {
            input,
            output,
            cw,
            cr,
            cw_1h: 0.0,
            max_input_tokens: None,
        }
    }

    const fn with_meta(
        input: f64,
        output: f64,
        cw: f64,
        cr: f64,
        cw_1h: f64,
        max_input_tokens: usize,
    ) -> Self {
        Self {
            input,
            output,
            cw,
            cr,
            cw_1h,
            max_input_tokens: Some(max_input_tokens),
        }
    }

    /// Effective 1-hour cache write rate ($/M tokens): explicit rate if set, else 2x input.
    pub fn effective_cw_1h(&self) -> f64 {
        if self.cw_1h > 0.0 {
            self.cw_1h
        } else {
            self.input * 2.0
        }
    }

    /// Cost in USD of cache writes; the 1h-TTL subset is billed at `effective_cw_1h`,
    /// and the remaining (5m or untagged) writes are billed at `cw`.
    pub fn cache_write_cost(&self, cache_write: i64, cache_write_1h: i64) -> f64 {
        let total = cache_write.max(0);
        let w1h = cache_write_1h.clamp(0, total);
        let w5m = total - w1h;
        w5m as f64 / 1e6 * self.cw + w1h as f64 / 1e6 * self.effective_cw_1h()
    }

    /// USD for the given token counts (unrounded), with optional 1-hour cache write subset.
    pub fn cost_with_1h(
        &self,
        input: i64,
        output: i64,
        cache_write: i64,
        cache_write_1h: i64,
        cache_read: i64,
    ) -> f64 {
        input as f64 / 1e6 * self.input
            + output as f64 / 1e6 * self.output
            + self.cache_write_cost(cache_write, cache_write_1h)
            + cache_read as f64 / 1e6 * self.cr
    }

    /// USD for the given token counts (unrounded).
    pub fn cost(&self, input: i64, output: i64, cache_write: i64, cache_read: i64) -> f64 {
        self.cost_with_1h(input, output, cache_write, 0, cache_read)
    }
}

#[derive(Debug, Clone)]
pub struct PricingCatalog {
    pub entries: BTreeMap<String, Price>,
    pub aliases: BTreeMap<String, String>,
    pub source: String,
    pub loaded_at: Option<SystemTime>,
}

#[derive(Debug, Deserialize)]
struct LiteLlmModel {
    #[serde(default, rename = "input_cost_per_token")]
    input_cost: f64,
    #[serde(default, rename = "output_cost_per_token")]
    output_cost: f64,
    #[serde(default, rename = "cache_creation_input_token_cost")]
    cache_write_cost: f64,
    #[serde(default, rename = "cache_creation_input_token_cost_above_1hr")]
    cache_write_1h_cost: f64,
    #[serde(default, rename = "cache_read_input_token_cost")]
    cache_read_cost: f64,
    #[serde(default, rename = "max_input_tokens")]
    max_input_tokens: Option<usize>,
    #[serde(default)]
    mode: String,
    #[serde(default, rename = "litellm_provider")]
    provider: String,
}

pub fn lookup_price(model: &str) -> Price {
    let catalog = pricing_catalog();
    resolve_price_with_status(model, catalog, pricing_override_models()).0
}

/// Returns the model's maximum input context window in tokens, preferring catalog metadata
/// over model-family defaults.
pub fn context_window_for(model: &str) -> usize {
    if let Some(tokens) = lookup_price(model).max_input_tokens.filter(|&v| v > 0) {
        return tokens;
    }
    let lower = normalize_model(model);
    if lower.contains("gemini") {
        1_048_576
    } else if lower.contains("claude") {
        if lower.contains("haiku-4-5") || lower.contains("haiku-4.5") || lower.contains("haiku-3") {
            200_000
        } else if lower.contains("-5")
            || lower.contains("4-6")
            || lower.contains("4.6")
            || lower.contains("4-7")
            || lower.contains("4.7")
            || lower.contains("4-8")
            || lower.contains("4.8")
        {
            1_000_000
        } else {
            200_000
        }
    } else if lower.contains("gpt-5.5")
        || (lower.contains("gpt-5.4") && !lower.contains("mini") && !lower.contains("nano"))
    {
        1_050_000
    } else if lower.contains("gpt-4.1") {
        1_047_576
    } else if lower.contains("gpt-5.1") {
        400_000
    } else if lower.contains("gpt-5") {
        272_000
    } else if lower.contains("kimi") {
        262_144
    } else if lower.contains("glm-5") {
        200_000
    } else if lower.contains("gpt") || lower.contains("deepseek") {
        128_000
    } else {
        131_072
    }
}

/// Extracts a provider identifier only when the raw model string explicitly carries one
/// (for example `anthropic/claude-sonnet-4-6`, `vertex_ai/...`, or `us.anthropic....`).
pub fn extract_explicit_provider(raw_model: &str) -> Option<String> {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() || matches!(trimmed, "default" | "unknown" | "multiple" | "<synthetic>") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some((prefix, rest)) = lower.split_once('/') {
        let prefix = prefix.trim();
        if !prefix.is_empty()
            && !rest.trim().is_empty()
            && !prefix.chars().any(char::is_whitespace)
            && !prefix.starts_with("http")
        {
            return Some(prefix.to_string());
        }
    }
    for marker in [".anthropic.", ".google.", ".meta.", ".amazon."] {
        if lower.contains(marker) {
            return Some("bedrock".to_string());
        }
    }
    None
}

/// Machine-readable pricing match status for provenance reporting.
pub fn pricing_match_status(model: &str) -> &'static str {
    let catalog = pricing_catalog();
    pricing_match_status_for_catalog(model, catalog, pricing_override_models())
}

fn pricing_match_status_for_catalog(
    model: &str,
    catalog: &PricingCatalog,
    override_models: &BTreeSet<String>,
) -> &'static str {
    resolve_price_with_status(model, catalog, override_models).1
}

/// Resolves both price and provenance status through a single path so they can never diverge.
fn resolve_price_with_status(
    model: &str,
    catalog: &PricingCatalog,
    override_models: &BTreeSet<String>,
) -> (Price, &'static str) {
    let trimmed = model.trim();
    if matches!(trimmed, "" | "default" | "unknown") {
        return (default_price(), "unpriced");
    }
    if trimmed == "multiple" {
        return (default_price(), "mixed_models");
    }
    let raw_lower = trimmed.to_ascii_lowercase();
    let normalized = normalize_model(trimmed);
    let resolved = resolve_alias(&normalized, &catalog.aliases);
    let via_alias = normalized != resolved;
    let builtin = builtin_pricing();

    // 1. Exact or equivalent normalized variants (dot<->hyphen version swaps) in catalog then builtin.
    let exact_variants = exact_and_normalized_variants(&resolved);
    if let Some((key, price)) = exact_variants
        .iter()
        .find_map(|v| catalog.entries.get(v).map(|p| (v.as_str(), *p)))
    {
        if key != "default" {
            let status = if override_models.contains(key) {
                "user_override"
            } else if via_alias {
                "alias"
            } else if key == raw_lower {
                "exact"
            } else {
                "normalized"
            };
            return (price, status);
        }
    }
    if let Some((key, price)) = exact_variants
        .iter()
        .find_map(|v| builtin.get(v).map(|p| (v.as_str(), *p)))
    {
        if key != "default" {
            let status = if via_alias {
                "alias"
            } else if key == raw_lower {
                "exact"
            } else {
                "normalized"
            };
            return (price, status);
        }
    }

    // 2. Family-level fallbacks (e.g. DeepSeek v3/r1 variants) provide a best-effort estimate
    //    but are explicitly labeled `fallback_default` rather than exact/normalized.
    let family_variants = family_fallback_variants(&resolved);
    if let Some(price) = family_variants
        .iter()
        .find_map(|v| catalog.entries.get(v).copied())
        .or_else(|| family_variants.iter().find_map(|v| builtin.get(v).copied()))
    {
        return (price, "fallback_default");
    }

    (
        builtin.get("default").copied().unwrap_or_default(),
        "fallback_default",
    )
}

pub fn has_specific_price(model: &str) -> bool {
    !matches!(
        pricing_match_status(model),
        "unpriced" | "mixed_models" | "fallback_default"
    )
}

pub fn list_pricing() -> BTreeMap<String, Price> {
    let mut entries = builtin_pricing();
    entries.remove("default");
    let catalog = pricing_catalog();
    for (name, price) in &catalog.entries {
        entries.insert(name.clone(), *price);
    }
    entries
}

pub fn default_price() -> Price {
    builtin_pricing()
        .get("default")
        .copied()
        .unwrap_or_else(|| Price::simple(3.0, 15.0, 0.0, 0.0))
}

pub fn pricing_source() -> String {
    let catalog = pricing_catalog();
    let source = catalog_source(catalog);
    if pricing_override_models().is_empty() {
        source
    } else {
        format!("{source} + user overrides available")
    }
}

fn catalog_source(catalog: &PricingCatalog) -> String {
    match (catalog.source.as_str(), catalog.loaded_at) {
        ("cache", Some(time)) => format!("LiteLLM (cached {})", format_cache_time(time)),
        ("cache(stale)", Some(time)) => {
            format!("LiteLLM (stale cache {})", format_cache_time(time))
        }
        ("remote", Some(time)) => format!("LiteLLM (fetched {})", format_cache_time(time)),
        _ => "built-in fallback (use --update-pricing for latest)".to_string(),
    }
}

pub fn pricing_source_for(model: &str) -> String {
    let catalog = pricing_catalog();
    pricing_source_for_catalog(model, catalog, pricing_override_models())
}

fn pricing_source_for_catalog(
    model: &str,
    catalog: &PricingCatalog,
    override_models: &BTreeSet<String>,
) -> String {
    let normalized = normalize_model(model);
    let resolved = resolve_alias(&normalized, &catalog.aliases);
    let Some(key) = matching_catalog_key(&resolved, &catalog.entries) else {
        return "built-in fallback".to_string();
    };
    if override_models.contains(&key) {
        "user override".to_string()
    } else if normalized != resolved {
        format!("{} via user override alias", catalog_source(catalog))
    } else {
        catalog_source(catalog)
    }
}

pub fn pricing_cache_path() -> PathBuf {
    user_cache_dir().join("agenttrace").join("pricing.json")
}

pub fn update_pricing() -> anyhow::Result<usize> {
    let (raw, entries) = download_pricing(Duration::from_secs(30))?;
    write_pricing_cache(&raw)?;
    Ok(entries.len())
}

pub fn render_model_pricing_list() -> String {
    let prices = list_pricing();
    let default = default_price();
    let names = prices.keys().cloned().collect::<Vec<_>>();
    let name_width = pricing_name_width(&names);
    let mut out = String::new();
    out.push_str(&format!(
        "agenttrace v{} - Supported Models\n",
        crate::VERSION
    ));
    out.push_str(&format!("{}\n", "=".repeat(58.max(name_width + 28))));
    out.push_str(&format!("Source: {}\n", pricing_source()));
    out.push_str(&format!(
        "{} model prices loaded. Common/default models are shown first; the complete catalog follows.\n\n",
        prices.len()
    ));
    out.push_str("Common/default pricing\n");
    write_pricing_header(&mut out, name_width);
    out.push_str(&format!(
        "  {:<width$} ${:>8.2}  ${:>8.2}\n",
        "default",
        default.input,
        default.output,
        width = name_width
    ));
    for &name in common_pricing_models() {
        if let Some(price) = prices.get(name) {
            out.push_str(&format!(
                "  {:<width$} ${:>8.2}  ${:>8.2}\n",
                name,
                price.input,
                price.output,
                width = name_width
            ));
        }
    }
    out.push('\n');
    out.push_str(&format!("Full pricing catalog ({} models)\n", prices.len()));
    write_pricing_header(&mut out, name_width);
    for (name, price) in prices {
        out.push_str(&format!(
            "  {:<width$} ${:>8.2}  ${:>8.2}\n",
            name,
            price.input,
            price.output,
            width = name_width
        ));
    }
    out.push('\n');
    out
}

pub fn render_test_match() -> String {
    let mut out = format!("Pricing: {}\n\n", pricing_source());
    for model in [
        "claude-sonnet-4-5-20250929",
        "anthropic/claude-sonnet-4-6",
        "vertex_ai/claude-opus-4-5@20251101",
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "openai/gpt-4.1",
        "gpt-4.1-mini-2025-04-14",
        "deepseek-chat",
        "deepseek/deepseek-v3.2",
        "gemini-2.5-pro",
        "unknown-model-xyz",
    ] {
        let p = lookup_price(model);
        out.push_str(&format!(
            "  {:<50} → in=${:>7.2}/M  out=${:>7.2}/M  cw=${:>6.2}/M  cr=${:>6.2}/M\n",
            model, p.input, p.output, p.cw, p.cr
        ));
    }
    out
}

pub(crate) fn token_cost(
    input: i64,
    output: i64,
    cache_write: i64,
    cache_read: i64,
    model: &str,
) -> f64 {
    round4(lookup_price(model).cost(input, output, cache_write, cache_read))
}

fn pricing_catalog() -> &'static PricingCatalog {
    PRICING_CATALOG.get_or_init(|| {
        let mut catalog = load_pricing_cache().unwrap_or_else(|| PricingCatalog {
            entries: builtin_pricing(),
            aliases: BTreeMap::new(),
            source: "builtin".to_string(),
            loaded_at: None,
        });
        if catalog.source == "cache(stale)" {
            if let Ok((raw, entries)) = download_pricing(Duration::from_secs(5)) {
                if write_pricing_cache(&raw).is_ok() {
                    catalog = PricingCatalog {
                        entries,
                        aliases: BTreeMap::new(),
                        source: "remote".to_string(),
                        loaded_at: Some(SystemTime::now()),
                    };
                }
            }
        }
        let mut override_models = BTreeSet::new();
        if let Some((prices, aliases)) = load_pricing_overrides() {
            override_models.extend(prices.keys().cloned());
            catalog.entries.extend(prices);
            catalog.aliases.extend(aliases);
        }
        let _ = PRICING_OVERRIDE_MODELS.set(override_models);
        catalog
    })
}

fn load_pricing_cache() -> Option<PricingCatalog> {
    let path = pricing_cache_path();
    let metadata = path.metadata().ok()?;
    let loaded_at = metadata.modified().ok();
    let raw = std::fs::read(&path).ok()?;
    let entries = convert_litellm(&raw);
    if entries.is_empty() {
        return None;
    }
    let stale = loaded_at
        .and_then(|time| SystemTime::now().duration_since(time).ok())
        .map(|age| age > CACHE_MAX_AGE)
        .unwrap_or(false);
    Some(PricingCatalog {
        entries,
        aliases: BTreeMap::new(),
        source: if stale { "cache(stale)" } else { "cache" }.to_string(),
        loaded_at,
    })
}

fn pricing_override_models() -> &'static BTreeSet<String> {
    PRICING_OVERRIDE_MODELS.get_or_init(BTreeSet::new)
}

fn download_pricing(timeout: Duration) -> anyhow::Result<(String, BTreeMap<String, Price>)> {
    let raw = ureq::get(PRICING_URL)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|err| anyhow!("download failed: {err}"))?
        .body_mut()
        .with_config()
        // ureq caps string bodies at 10 MB by default; the LiteLLM table is ~3 MB and growing.
        .limit(MAX_PRICING_BYTES)
        .read_to_string()
        .context("read pricing response")?;
    let entries = convert_litellm(raw.as_bytes());
    if entries.is_empty() {
        return Err(anyhow!("no chat models found in downloaded data"));
    }
    Ok((raw, entries))
}

fn write_pricing_cache(raw: &str) -> anyhow::Result<()> {
    let path = pricing_cache_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, raw)?;
    Ok(())
}

#[cfg(test)]
fn lookup_price_in(model: &str, entries: &BTreeMap<String, Price>) -> Price {
    let catalog = PricingCatalog {
        entries: entries.clone(),
        aliases: BTreeMap::new(),
        source: "test".to_string(),
        loaded_at: None,
    };
    resolve_price_with_status(model, &catalog, &BTreeSet::new()).0
}

fn matching_catalog_key(model: &str, entries: &BTreeMap<String, Price>) -> Option<String> {
    match_variants(model)
        .into_iter()
        .find(|variant| entries.contains_key(variant))
}

#[derive(Default, Deserialize)]
struct PricingOverrides {
    #[serde(default)]
    prices: BTreeMap<String, Price>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
}

fn load_pricing_overrides() -> Option<(BTreeMap<String, Price>, BTreeMap<String, String>)> {
    let path = std::env::var_os("AGENTTRACE_PRICING_FILE").map(PathBuf::from)?;
    parse_pricing_overrides(&std::fs::read(path).ok()?)
}

fn parse_pricing_overrides(
    raw: &[u8],
) -> Option<(BTreeMap<String, Price>, BTreeMap<String, String>)> {
    let overrides: PricingOverrides = serde_json::from_slice(raw).ok()?;
    Some((
        overrides
            .prices
            .into_iter()
            .map(|(model, price)| (normalize_model(&model), price))
            .collect(),
        overrides
            .aliases
            .into_iter()
            .map(|(alias, model)| (normalize_model(&alias), normalize_model(&model)))
            .collect(),
    ))
}

fn resolve_alias(model: &str, aliases: &BTreeMap<String, String>) -> String {
    let mut current = normalize_model(model);
    for _ in 0..8 {
        let Some(next) = aliases.get(&current) else {
            break;
        };
        if next == &current {
            break;
        }
        current = next.clone();
    }
    current
}

fn convert_litellm(raw: &[u8]) -> BTreeMap<String, Price> {
    let Ok(Value::Object(source)) = serde_json::from_slice::<Value>(raw) else {
        return BTreeMap::new();
    };
    let mut selected: BTreeMap<String, (i32, Price)> = BTreeMap::new();
    for (key, value) in source {
        let Ok(model) = serde_json::from_value::<LiteLlmModel>(value) else {
            continue;
        };
        if model.mode != "chat" || (model.input_cost == 0.0 && model.output_cost == 0.0) {
            continue;
        }
        let normalized = normalize_model(&key);
        if normalized == "default" || normalized == "unknown" {
            continue;
        }
        let price = Price {
            input: model.input_cost * 1e6,
            output: model.output_cost * 1e6,
            cw: model.cache_write_cost * 1e6,
            cr: model.cache_read_cost * 1e6,
            cw_1h: model.cache_write_1h_cost * 1e6,
            max_input_tokens: model.max_input_tokens.filter(|&v| v > 0),
        };
        let priority = provider_priority(&model.provider);
        match selected.get(&normalized) {
            Some((existing, _)) if *existing >= priority => {}
            _ => {
                selected.insert(normalized, (priority, price));
            }
        }
    }
    selected
        .into_iter()
        .map(|(name, (_, price))| (name, price))
        .collect()
}

fn provider_priority(provider: &str) -> i32 {
    match provider {
        "anthropic" | "openai" | "deepseek" | "gemini" | "xai" | "mistral" => 10,
        "cohere" => 9,
        "openrouter" => 8,
        "vercel_ai_gateway" => 7,
        "github_copilot" => 6,
        "bedrock_converse"
        | "bedrock"
        | "vertex_ai-anthropic_models"
        | "vertex_ai-language-models"
        | "azure"
        | "azure_ai" => 5,
        _ => 0,
    }
}

fn exact_and_normalized_variants(raw: &str) -> Vec<String> {
    let normalized = normalize_model(raw);
    // Refuse trailing-segment stripping (`-4-9`, `-mini`, `-flash`): dropping a version
    // or size suffix would silently price an unknown model as a neighbouring family member.
    let mut variants = vec![raw.to_string(), normalized.clone()];
    if let Some(swapped) = swap_version_separator(&normalized, '.', '-') {
        variants.push(swapped);
    }
    if let Some(swapped) = swap_version_separator(&normalized, '-', '.') {
        variants.push(swapped);
    }
    variants
}

fn family_fallback_variants(raw: &str) -> Vec<String> {
    let normalized = normalize_model(raw);
    let mut variants = Vec::new();
    if normalized.contains("deepseek") {
        if normalized.contains("v3") || normalized.contains("chat") {
            variants.push("deepseek-chat".to_string());
            variants.push("deepseek-v3".to_string());
        }
        if normalized.contains("r1") || normalized.contains("reasoner") {
            variants.push("deepseek-reasoner".to_string());
            variants.push("deepseek-r1".to_string());
        }
    }
    variants
}

fn match_variants(raw: &str) -> Vec<String> {
    let mut variants = exact_and_normalized_variants(raw);
    variants.extend(family_fallback_variants(raw));
    variants
}

/// Converts a single version separator between ASCII digits (e.g. `claude-opus-5.5`
/// <-> `claude-opus-5-5`) without stripping any version segment.
fn swap_version_separator(value: &str, from: char, to: char) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut changed = false;
    for (idx, ch) in value.char_indices() {
        let prev_digit = idx > 0 && bytes[idx - 1].is_ascii_digit();
        let next_digit = idx + 1 < bytes.len() && bytes[idx + 1].is_ascii_digit();
        if ch == from && prev_digit && next_digit {
            out.push(to);
            changed = true;
        } else {
            out.push(ch);
        }
    }
    changed.then_some(out)
}

fn normalize_model(raw: &str) -> String {
    if raw.is_empty() || raw == "unknown" {
        return "default".to_string();
    }
    let mut value = raw.trim().to_ascii_lowercase();
    if let Some((_, candidate)) = value.rsplit_once('/') {
        if !candidate.starts_with('v') && !candidate.starts_with("20") {
            value = candidate.to_string();
        }
    }
    for marker in [".anthropic.", ".google.", ".meta.", ".amazon."] {
        if let Some(idx) = value.find(marker) {
            if idx > 0 {
                value = value[idx + marker.len()..].to_string();
                break;
            }
        }
    }
    // Strip :v1 / @v1 tags before date suffixes so `foo-20260101:v1` normalizes to `foo` in one pass.
    value = strip_version_suffix(&value);
    value = strip_date_suffix(&value);
    while value.contains("--") {
        value = value.replace("--", "-");
    }
    let value = value.trim_matches(['-', '.']).to_string();
    if value.is_empty() {
        "default".to_string()
    } else {
        value
    }
}

fn strip_date_suffix(value: &str) -> String {
    for (idx, sep) in value.char_indices().rev() {
        if sep != '-' && sep != '@' {
            continue;
        }
        let suffix = &value[idx + sep.len_utf8()..];
        let digit_count = suffix.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_count >= 4
            && suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return value[..idx].to_string();
        }
    }
    value.to_string()
}

fn strip_version_suffix(value: &str) -> String {
    for sep in [':', '@'] {
        if let Some(idx) = value.rfind(sep) {
            let suffix = &value[idx + 1..];
            let suffix = suffix.strip_prefix('v').unwrap_or(suffix);
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return value[..idx].to_string();
            }
        }
    }
    value.to_string()
}

fn builtin_pricing() -> BTreeMap<String, Price> {
    [
        // Claude 5.x / 4.x (with explicit 1h cache write rate & max input context window)
        (
            "claude-opus-5-5",
            Price::with_meta(4.0, 20.0, 5.0, 0.20, 8.0, 1_000_000),
        ),
        (
            "claude-opus-5",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-opus-4-8",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-sonnet-5-5",
            Price::with_meta(2.0, 10.0, 2.50, 0.10, 4.0, 1_000_000),
        ),
        (
            "claude-sonnet-5",
            Price::with_meta(2.0, 10.0, 2.50, 0.20, 4.0, 1_000_000),
        ),
        (
            "claude-haiku-5-5",
            Price::with_meta(0.10, 0.50, 0.125, 0.01, 0.20, 1_000_000),
        ),
        (
            "claude-fable-5-1",
            Price::with_meta(10.0, 50.0, 12.50, 0.25, 20.0, 1_000_000),
        ),
        (
            "claude-fable-5",
            Price::with_meta(10.0, 50.0, 12.50, 1.00, 20.0, 1_000_000),
        ),
        (
            "claude-opus-4.7",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-opus-4.6",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-opus-4-7",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-opus-4-6",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 1_000_000),
        ),
        (
            "claude-opus-4.5",
            Price::with_meta(5.0, 25.0, 6.25, 0.50, 10.0, 200_000),
        ),
        (
            "claude-opus-4",
            Price::with_meta(15.0, 75.0, 18.75, 1.50, 30.0, 200_000),
        ),
        (
            "claude-sonnet-4.6",
            Price::with_meta(3.0, 15.0, 3.75, 0.30, 6.0, 1_000_000),
        ),
        (
            "claude-sonnet-4-6",
            Price::with_meta(3.0, 15.0, 3.75, 0.30, 6.0, 1_000_000),
        ),
        (
            "claude-sonnet-4.5",
            Price::with_meta(3.0, 15.0, 3.75, 0.30, 6.0, 200_000),
        ),
        (
            "claude-sonnet-4-5",
            Price::with_meta(3.0, 15.0, 3.75, 0.30, 6.0, 200_000),
        ),
        (
            "claude-sonnet-4",
            Price::with_meta(3.0, 15.0, 3.75, 0.30, 6.0, 200_000),
        ),
        (
            "claude-haiku-4-5",
            Price::with_meta(1.0, 5.0, 1.25, 0.10, 2.0, 200_000),
        ),
        (
            "claude-haiku-4.5",
            Price::with_meta(1.0, 5.0, 1.25, 0.10, 2.0, 200_000),
        ),
        (
            "claude-haiku-3.5",
            Price::with_meta(0.80, 4.0, 1.0, 0.08, 1.6, 200_000),
        ),
        // Gemini
        (
            "gemini-3.1-pro-preview",
            Price::with_meta(2.0, 12.0, 0.0, 0.20, 0.0, 1_048_576),
        ),
        (
            "gemini-3-flash-preview",
            Price::with_meta(0.5, 3.0, 0.0, 0.05, 0.0, 1_048_576),
        ),
        (
            "gemini-2.5-pro",
            Price::with_meta(1.25, 10.0, 0.0, 0.125, 0.0, 1_048_576),
        ),
        (
            "gemini-2.5-flash",
            Price::with_meta(0.30, 2.50, 0.0, 0.03, 0.0, 1_048_576),
        ),
        // OpenAI / Codex
        (
            "gpt-5.5",
            Price::with_meta(5.0, 30.0, 0.0, 0.50, 0.0, 1_050_000),
        ),
        (
            "gpt-5.4",
            Price::with_meta(2.5, 15.0, 0.0, 0.25, 0.0, 1_050_000),
        ),
        ("pa/gpt-5.4", Price::simple(0.0, 0.0, 0.0, 0.0)),
        (
            "gpt-5.4-mini",
            Price::with_meta(0.75, 4.5, 0.0, 0.075, 0.0, 272_000),
        ),
        (
            "gpt-5.4-nano",
            Price::with_meta(0.20, 1.25, 0.0, 0.02, 0.0, 272_000),
        ),
        (
            "gpt-5.3-codex",
            Price::with_meta(1.75, 14.0, 0.0, 0.175, 0.0, 272_000),
        ),
        (
            "gpt-5.2-codex",
            Price::with_meta(1.75, 14.0, 0.0, 0.175, 0.0, 272_000),
        ),
        (
            "gpt-5.2",
            Price::with_meta(1.75, 14.0, 0.0, 0.175, 0.0, 272_000),
        ),
        (
            "gpt-5.1",
            Price::with_meta(1.25, 10.0, 0.0, 0.125, 0.0, 400_000),
        ),
        (
            "gpt-5.1-codex",
            Price::with_meta(1.25, 10.0, 0.0, 0.125, 0.0, 400_000),
        ),
        (
            "gpt-5.1-mini",
            Price::with_meta(0.25, 2.0, 0.0, 0.025, 0.0, 272_000),
        ),
        (
            "gpt-5.1-codex-mini",
            Price::with_meta(0.25, 2.0, 0.0, 0.025, 0.0, 272_000),
        ),
        (
            "gpt-5-mini",
            Price::with_meta(0.25, 2.0, 0.0, 0.025, 0.0, 272_000),
        ),
        (
            "gpt-4.1",
            Price::with_meta(2.0, 8.0, 0.0, 0.50, 0.0, 1_047_576),
        ),
        (
            "gpt-4.1-mini",
            Price::with_meta(0.40, 1.60, 0.0, 0.10, 0.0, 1_047_576),
        ),
        (
            "gpt-4.1-nano",
            Price::with_meta(0.10, 0.40, 0.0, 0.025, 0.0, 1_047_576),
        ),
        // DeepSeek / GLM / Kimi / MiMo / MiniMax / Qwen / Grok
        (
            "deepseek-v4-pro",
            Price::with_meta(0.435, 0.87, 0.0, 0.003625, 0.0, 131_072),
        ),
        (
            "deepseek-v4-flash",
            Price::with_meta(0.14, 0.28, 0.0, 0.0028, 0.0, 131_072),
        ),
        (
            "deepseek-chat",
            Price::with_meta(0.27, 1.10, 0.07, 0.014, 0.0, 131_072),
        ),
        (
            "deepseek-reasoner",
            Price::with_meta(0.55, 2.19, 0.14, 0.028, 0.0, 131_072),
        ),
        (
            "glm-5",
            Price::with_meta(1.0, 3.20, 0.0, 0.20, 0.0, 200_000),
        ),
        (
            "glm-5-turbo",
            Price::with_meta(1.20, 4.0, 0.0, 0.24, 0.0, 200_000),
        ),
        (
            "glm-5.1",
            Price::with_meta(1.40, 4.40, 0.0, 0.26, 0.0, 200_000),
        ),
        (
            "kimi-k2.5",
            Price::with_meta(0.60, 3.0, 0.0, 0.10, 0.0, 262_144),
        ),
        (
            "kimi-k2.6",
            Price::with_meta(0.95, 4.0, 0.0, 0.16, 0.0, 262_144),
        ),
        ("mimo-v2-pro", Price::simple(0.10, 0.30, 0.0, 0.02)),
        ("mimo-v2.5-pro", Price::simple(0.0, 0.0, 0.0, 0.0)),
        ("minimax-2.5", Price::simple(0.30, 2.40, 0.375, 0.03)),
        ("minimax-2.7", Price::simple(0.30, 2.40, 0.375, 0.03)),
        (
            "minimax-2.7-highspeed",
            Price::simple(0.30, 2.40, 0.375, 0.03),
        ),
        ("minimax-m2.5", Price::simple(0.30, 1.20, 0.375, 0.03)),
        ("minimax-m2.5-free", Price::simple(0.30, 2.40, 0.375, 0.03)),
        ("minimax-m2.7", Price::simple(0.30, 2.40, 0.375, 0.03)),
        (
            "qwen/qwen3.6-plus-04-02:free",
            Price::simple(0.325, 1.95, 0.40625, 0.0),
        ),
        ("qwen3.6-plus", Price::simple(0.325, 1.95, 0.40625, 0.0)),
        ("qwen3.5-plus", Price::simple(0.40, 2.40, 0.0, 0.0)),
        (
            "qwen3.6:35b-a3b-coding-nvfp4",
            Price::simple(0.0, 0.0, 0.0, 0.0),
        ),
        ("doubao-seed-2-0-pro", Price::simple(0.0, 0.0, 0.0, 0.0)),
        (
            "stepfun/step-3.5-flash:free",
            Price::simple(0.0, 0.0, 0.0, 0.0),
        ),
        ("grok-code-fast-1", Price::simple(0.20, 1.50, 0.0, 0.02)),
        (
            "x-ai/grok-code-fast-1",
            Price::simple(0.20, 1.50, 0.0, 0.02),
        ),
        ("<synthetic>", Price::simple(0.0, 0.0, 0.0, 0.0)),
        ("grok-3", Price::simple(3.0, 15.0, 0.0, 0.0)),
        ("default", Price::simple(3.0, 15.0, 0.0, 0.0)),
    ]
    .into_iter()
    .map(|(name, price)| (name.to_string(), price))
    .collect()
}

fn common_pricing_models() -> &'static [&'static str] {
    &[
        "claude-sonnet-4",
        "claude-opus-4.5",
        "gpt-5.1",
        "gpt-5.1-mini",
        "gpt-4.1",
        "gpt-4.1-mini",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "deepseek-chat",
        "deepseek-reasoner",
        "grok-code-fast-1",
    ]
}

fn pricing_name_width(names: &[String]) -> usize {
    names
        .iter()
        .map(|name| name.len())
        .max()
        .unwrap_or(0)
        .max("Model".len())
        .max(22)
}

fn write_pricing_header(out: &mut String, name_width: usize) {
    out.push_str(&format!(
        "  {:<width$} {:>10} {:>10}\n",
        "Model",
        "Input $/M",
        "Output $/M",
        width = name_width
    ));
    out.push_str(&format!("  {}\n", "-".repeat(name_width + 24)));
}

fn format_cache_time(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Local> = time.into();
    datetime.format("%Y-%m-%d %H:%M").to_string()
}

fn user_cache_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            return home.join("Library").join("Caches");
        }
    }
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from) {
        if !cache.as_os_str().is_empty() {
            return cache;
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        return home.join(".cache");
    }
    std::env::temp_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fallback_includes_go_alias_slice() {
        let prices = builtin_pricing();
        for name in [
            "claude-haiku-3.5",
            "pa/gpt-5.4",
            "gpt-5.1-codex-mini",
            "deepseek-v4-pro",
            "glm-5.1",
            "mimo-v2.5-pro",
            "minimax-2.7-highspeed",
            "qwen/qwen3.6-plus-04-02:free",
            "qwen3.6:35b-a3b-coding-nvfp4",
            "stepfun/step-3.5-flash:free",
            "grok-3",
        ] {
            assert!(
                prices.contains_key(name),
                "missing builtin pricing for {name}"
            );
        }
    }

    #[test]
    fn user_pricing_overrides_normalize_models_and_aliases() {
        let (prices, aliases) = parse_pricing_overrides(
            br#"{"prices":{"Provider/My-Model":{"input":1,"output":2,"cw":3,"cr":4}},"aliases":{"MY-ALIAS":"Provider/My-Model"}}"#,
        )
        .expect("pricing overrides");
        assert!(prices.contains_key("my-model"));
        assert_eq!(
            aliases.get("my-alias").map(String::as_str),
            Some("my-model")
        );
    }

    #[test]
    fn aliases_resolve_normalized_chains_without_looping() {
        let aliases = BTreeMap::from([
            ("provider-model".to_string(), "model-v2".to_string()),
            ("model-v2".to_string(), "model".to_string()),
            ("loop".to_string(), "loop-2".to_string()),
            ("loop-2".to_string(), "loop".to_string()),
        ]);
        assert_eq!(resolve_alias("PROVIDER-MODEL", &aliases), "model");
        assert_eq!(resolve_alias("loop", &aliases), "loop");
    }

    #[test]
    fn pricing_source_is_specific_to_the_price_that_matched() {
        let catalog = PricingCatalog {
            entries: BTreeMap::from([
                ("catalog-model".to_string(), Price::default()),
                ("override-model".to_string(), Price::default()),
            ]),
            aliases: BTreeMap::from([("alias-model".to_string(), "catalog-model".to_string())]),
            source: "cache".to_string(),
            loaded_at: Some(SystemTime::UNIX_EPOCH),
        };
        let overrides = BTreeSet::from(["override-model".to_string()]);
        assert!(
            pricing_source_for_catalog("catalog-model", &catalog, &overrides)
                .starts_with("LiteLLM")
        );
        assert_eq!(
            pricing_source_for_catalog("override-model", &catalog, &overrides),
            "user override"
        );
        assert!(
            pricing_source_for_catalog("alias-model", &catalog, &overrides)
                .contains("via user override alias")
        );
    }

    #[test]
    fn unknown_version_is_not_priced_as_a_neighbouring_model() {
        let none = BTreeMap::new();
        let default = default_price();
        for model in ["claude-opus-4-9", "gpt-9-mini", "claude-sonnet-9"] {
            let p = lookup_price_in(model, &none);
            assert_eq!(p.input, default.input, "{model}");
            assert_eq!(p.output, default.output, "{model}");
        }
    }

    #[test]
    fn builtin_prices_cover_2026_models_and_dot_hyphen_variants() {
        let none = BTreeMap::new();
        let p = lookup_price_in("claude-opus-5-5", &none);
        assert_eq!(
            (p.input, p.output, p.cw, p.cr, p.cw_1h),
            (4.0, 20.0, 5.0, 0.2, 8.0)
        );
        let p_dot = lookup_price_in("claude-opus-5.5", &none);
        assert_eq!((p_dot.input, p_dot.output), (4.0, 20.0));
        let haiku = lookup_price_in("claude-haiku-5-5-20260601", &none);
        assert_eq!((haiku.input, haiku.output), (0.1, 0.5));
        assert_eq!(context_window_for("claude-opus-5-5"), 1_000_000);
        assert_eq!(context_window_for("gpt-5.4"), 1_050_000);
    }

    #[test]
    fn match_status_and_explicit_provider_are_machine_readable() {
        let catalog = PricingCatalog {
            entries: BTreeMap::from([
                (
                    "claude-sonnet-4-6".to_string(),
                    Price::simple(3.0, 15.0, 3.75, 0.3),
                ),
                (
                    "override-model".to_string(),
                    Price::simple(1.0, 2.0, 0.0, 0.0),
                ),
            ]),
            aliases: BTreeMap::from([("my-sonnet".to_string(), "claude-sonnet-4-6".to_string())]),
            source: "cache".to_string(),
            loaded_at: Some(SystemTime::UNIX_EPOCH),
        };
        let overrides = BTreeSet::from(["override-model".to_string()]);
        assert_eq!(
            pricing_match_status_for_catalog("claude-sonnet-4-6", &catalog, &overrides),
            "exact"
        );
        assert_eq!(
            pricing_match_status_for_catalog(
                "anthropic/claude-sonnet-4-6-20260101",
                &catalog,
                &overrides
            ),
            "normalized"
        );
        assert_eq!(
            pricing_match_status_for_catalog("my-sonnet", &catalog, &overrides),
            "alias"
        );
        assert_eq!(
            pricing_match_status_for_catalog("override-model", &catalog, &overrides),
            "user_override"
        );
        assert_eq!(
            pricing_match_status_for_catalog("unknown", &catalog, &overrides),
            "unpriced"
        );
        assert_eq!(
            pricing_match_status_for_catalog("multiple", &catalog, &overrides),
            "mixed_models"
        );
        assert_eq!(
            pricing_match_status_for_catalog("brand-new-99x", &catalog, &overrides),
            "fallback_default"
        );

        assert_eq!(
            extract_explicit_provider("anthropic/claude-sonnet-4-6").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            extract_explicit_provider("us.anthropic.claude-sonnet-4-5-20250929-v1:0").as_deref(),
            Some("bedrock")
        );
        assert_eq!(extract_explicit_provider("claude-sonnet-4-6"), None);
    }
}
