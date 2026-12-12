//! Optional AI composition notes provider (Google Gemini) with structured JSON
//! output, strict size caps, live model discovery, and permanent work-level
//! SQLite caching.
//!
//! API key resolution order:
//! 1. Environment variable (`ARIA_GEMINI_API_KEY`, then `GEMINI_API_KEY`)
//! 2. Stored secret in SQLite (`app_settings` -> `ai_notes_api_key`)

use aria_domain::{
    log_diagnostic, AiModelOption, AiNotesSettings, ContextEntityKind, ContextFact,
    ContextLookupRequest, ContextNotesResponse, DiagnosticLogLevel, DiagnosticSubsystem,
};
use aria_storage::AppDatabase;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::context::{clean_composition_title_with_composer, extract_surname, fold_key};

const USER_AGENT: &str = "AriaClassicalPlayer/0.6.0 (https://github.com/aria-player/aria)";
const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";
const MIN_MAX_OUTPUT_TOKENS: u32 = 200;
const MAX_MAX_OUTPUT_TOKENS: u32 = 1500;
const MAX_PARAGRAPH_CHARS: usize = 900;
const MAX_FACTS: usize = 5;

const COMPOSITION_SYSTEM_PROMPT: &str = "\
You are a concise classical musicologist writing program notes for a music player. \
Always surface four pillars clearly and accurately: (1) musical form and structure, (2) key and tonality, \
(3) principal themes and motivic development, and (4) historical background. \
Write in plain prose (no markdown, no bullet symbols, no headings inside field values). \
Be strictly factual: if you are unsure of a specific year, premiere, key, or catalog number, omit it rather than guessing. \
Keep the entire analysis tight and scannable (roughly 170 to 230 words total across formAndTonality, themes, and historicalBackground).";

pub fn detect_env_gemini_api_key() -> Option<(String, &'static str)> {
    for var_name in ["ARIA_GEMINI_API_KEY", "GEMINI_API_KEY"] {
        if let Ok(val) = std::env::var(var_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), var_name));
            }
        }
    }
    None
}

pub fn sanitize_ai_notes_settings(settings: &mut AiNotesSettings) {
    let model = settings.model.trim().trim_start_matches("models/");
    settings.model = if model.is_empty() {
        DEFAULT_GEMINI_MODEL.to_string()
    } else {
        model.to_string()
    };

    let base = settings.api_base_url.trim().trim_end_matches('/');
    settings.api_base_url = if base.is_empty() {
        DEFAULT_GEMINI_BASE_URL.to_string()
    } else {
        base.to_string()
    };

    settings.max_output_tokens = settings
        .max_output_tokens
        .clamp(MIN_MAX_OUTPUT_TOKENS, MAX_MAX_OUTPUT_TOKENS);

    if !settings.temperature.is_finite() {
        settings.temperature = 0.3;
    } else {
        settings.temperature = settings.temperature.clamp(0.0, 1.0);
    }

    settings.custom_prompt = truncate_chars(settings.custom_prompt.trim(), 500);
}

pub fn hydrate_ai_notes_settings(database: &AppDatabase, settings: &mut AiNotesSettings) {
    sanitize_ai_notes_settings(settings);
    if let Some((_, env_name)) = detect_env_gemini_api_key() {
        settings.has_env_api_key = true;
        settings.env_var_name = Some(env_name.to_string());
    } else {
        settings.has_env_api_key = false;
        settings.env_var_name = None;
    }
    settings.has_stored_api_key = database.get_ai_notes_api_key().ok().flatten().is_some();
}

pub fn resolve_gemini_api_key(
    database: &AppDatabase,
    override_api_key: Option<&str>,
) -> Option<(String, String)> {
    if let Some(key) = override_api_key.map(str::trim).filter(|s| !s.is_empty()) {
        return Some((key.to_string(), "entered API key".to_string()));
    }
    if let Some((key, env_name)) = detect_env_gemini_api_key() {
        return Some((key, format!("environment variable {env_name}")));
    }
    if let Ok(Some(key)) = database.get_ai_notes_api_key() {
        return Some((key, "saved SQLite key".to_string()));
    }
    None
}

/// Work-level cache key so all movements of a symphony or suite share one cached AI note.
pub fn build_ai_composition_cache_key(request: &ContextLookupRequest) -> String {
    let composer = request.composer.as_deref().unwrap_or_default();
    let composer_surname = extract_surname(composer);
    let cleaned =
        clean_composition_title_with_composer(&request.title, composer_surname.as_deref());
    let catalog = request.catalog.as_deref().unwrap_or_default();
    format!(
        "ai:composition:{}:{}:{}",
        fold_key(composer),
        fold_key(catalog),
        fold_key(&cleaned)
    )
}

pub async fn fetch_ai_composition_notes(
    client: &Client,
    database: &AppDatabase,
    ai_settings: &AiNotesSettings,
    request: &ContextLookupRequest,
) -> Result<ContextNotesResponse, String> {
    if !request.kind.is_composition() {
        return Err("AI notes are only enabled for compositions.".to_string());
    }

    let trimmed_title = request.title.trim();
    if trimmed_title.is_empty() {
        return Err("Composition lookup requires a non-empty title.".to_string());
    }

    let cache_key = build_ai_composition_cache_key(request);

    if !request.force_refresh {
        let db = database.clone();
        let key = cache_key.clone();
        if let Ok(Ok(Some(cached))) =
            tokio::task::spawn_blocking(move || db.get_cached_context_note(&key)).await
        {
            if cached.found {
                return Ok(cached);
            }
        }
    }

    if request.cache_only {
        let composer_surname = request.composer.as_deref().and_then(extract_surname);
        let cleaned =
            clean_composition_title_with_composer(&request.title, composer_surname.as_deref());
        return Ok(ContextNotesResponse {
            cache_key,
            kind: ContextEntityKind::Composition,
            found: false,
            title: cleaned,
            subtitle: None,
            summary: None,
            sections: Vec::new(),
            thumbnail_url: None,
            facts: Vec::new(),
            source_label: format!("Gemini ({})", ai_settings.model),
            links: Vec::new(),
            fetched_at: Utc::now().to_rfc3339(),
            from_cache: false,
            is_ai_generated: true,
            model_id: Some(ai_settings.model.clone()),
            cache_version: 0,
        });
    }

    let mut effective = ai_settings.clone();
    sanitize_ai_notes_settings(&mut effective);

    let db_for_key = database.clone();
    let Some((api_key, key_source)) =
        tokio::task::spawn_blocking(move || resolve_gemini_api_key(&db_for_key, None))
            .await
            .ok()
            .flatten()
    else {
        return Err(
            "No Gemini API key configured. Set GEMINI_API_KEY (or ARIA_GEMINI_API_KEY) in your environment, or save a key in Settings → AI Composition Notes."
                .to_string(),
        );
    };

    let composer_surname = request.composer.as_deref().and_then(extract_surname);
    let cleaned_work =
        clean_composition_title_with_composer(&request.title, composer_surname.as_deref());

    let user_prompt = build_composition_user_prompt(request, &cleaned_work);
    let system_prompt = build_composition_system_prompt(&effective);

    log_diagnostic(
        DiagnosticSubsystem::General,
        DiagnosticLogLevel::Info,
        format!(
            "Generating AI composition notes for '{}' with model '{}' ({key_source})",
            cleaned_work, effective.model
        ),
        None,
    );

    let raw_text = call_gemini_generate_content(
        client,
        &effective,
        &api_key,
        &system_prompt,
        &user_prompt,
        true,
    )
    .await?;

    let parsed = parse_structured_composition_note(&raw_text, &cleaned_work)?;

    let mut summary_parts = Vec::new();
    if !parsed.form_and_tonality.is_empty() {
        summary_parts.push(format_labeled_section(
            "Form & Tonality",
            &parsed.form_and_tonality,
        ));
    }
    if !parsed.themes.is_empty() {
        summary_parts.push(format_labeled_section("Themes", &parsed.themes));
    }
    if !parsed.historical_background.is_empty() {
        summary_parts.push(format_labeled_section(
            "Historical Background",
            &parsed.historical_background,
        ));
    }
    let summary = if summary_parts.is_empty() {
        None
    } else {
        Some(summary_parts.join("\n\n"))
    };

    let response = ContextNotesResponse {
        cache_key: cache_key.clone(),
        kind: ContextEntityKind::Composition,
        found: summary.is_some() || !parsed.facts.is_empty(),
        title: parsed.title,
        subtitle: parsed.subtitle,
        summary,
        sections: Vec::new(),
        thumbnail_url: None,
        facts: parsed.facts,
        source_label: format!("Gemini ({})", effective.model),
        links: Vec::new(),
        fetched_at: Utc::now().to_rfc3339(),
        from_cache: false,
        is_ai_generated: true,
        model_id: Some(effective.model),
        cache_version: 0,
    };

    if response.found {
        let db = database.clone();
        let key = cache_key.clone();
        let to_save = response.clone();
        let save_result =
            tokio::task::spawn_blocking(move || db.save_cached_context_note(&key, &to_save)).await;
        match save_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                log_diagnostic(
                    DiagnosticSubsystem::General,
                    DiagnosticLogLevel::Warn,
                    format!("Failed to cache AI composition note '{cache_key}': {err}"),
                    None,
                );
            }
            Err(err) => {
                log_diagnostic(
                    DiagnosticSubsystem::General,
                    DiagnosticLogLevel::Warn,
                    format!("Failed to join AI cache save task '{cache_key}': {err}"),
                    None,
                );
            }
        }
    }

    Ok(response)
}

pub async fn list_gemini_models(
    client: &Client,
    database: &AppDatabase,
    ai_settings: &AiNotesSettings,
    override_api_key: Option<&str>,
) -> Result<Vec<AiModelOption>, String> {
    let mut effective = ai_settings.clone();
    sanitize_ai_notes_settings(&mut effective);

    let Some((api_key, _)) = resolve_gemini_api_key(database, override_api_key) else {
        return Err(
            "No Gemini API key available. Set GEMINI_API_KEY in your environment or enter an API key first."
                .to_string(),
        );
    };

    let url = format!("{}/models?pageSize=100", effective.api_base_url);
    let response = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header("x-goog-api-key", &api_key)
        .send()
        .await
        .map_err(|e| format!("Failed to reach Gemini models API: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format_gemini_api_error(status.as_u16(), &body));
    }

    let payload: GeminiListModelsResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to decode Gemini models response: {e}"))?;

    Ok(extract_text_generation_models(payload))
}

pub async fn test_gemini_connection(
    client: &Client,
    database: &AppDatabase,
    ai_settings: &AiNotesSettings,
    override_api_key: Option<&str>,
) -> Result<String, String> {
    let mut effective = ai_settings.clone();
    sanitize_ai_notes_settings(&mut effective);
    effective.max_output_tokens = 128;

    let Some((api_key, key_source)) = resolve_gemini_api_key(database, override_api_key) else {
        return Err(
            "No Gemini API key available. Set GEMINI_API_KEY in your environment or enter an API key first."
                .to_string(),
        );
    };

    let reply = call_gemini_generate_content(
        client,
        &effective,
        &api_key,
        "Reply briefly with OK.",
        "Respond with OK.",
        false,
    )
    .await?;

    let preview = truncate_chars(reply.trim(), 40);
    Ok(format!(
        "Connected to {} using {} (response: \"{}\").",
        effective.model, key_source, preview
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GeminiThinkingMode {
    None,
    LevelMinimal,
    BudgetZero,
}

fn thinking_attempt_sequence(model: &str, disable_thinking: bool) -> Vec<GeminiThinkingMode> {
    if !disable_thinking {
        return vec![GeminiThinkingMode::None];
    }
    let lower = model.to_lowercase();
    if lower.starts_with("gemini-2.") || lower.starts_with("gemini-2-") {
        vec![GeminiThinkingMode::BudgetZero, GeminiThinkingMode::None]
    } else {
        vec![
            GeminiThinkingMode::LevelMinimal,
            GeminiThinkingMode::BudgetZero,
            GeminiThinkingMode::None,
        ]
    }
}

async fn call_gemini_generate_content(
    client: &Client,
    settings: &AiNotesSettings,
    api_key: &str,
    system_prompt: &str,
    user_prompt: &str,
    structured_json: bool,
) -> Result<String, String> {
    let url = format!(
        "{}/models/{}:generateContent",
        settings.api_base_url, settings.model
    );

    let attempts = thinking_attempt_sequence(&settings.model, settings.disable_thinking);
    let mut last_status = 0u16;
    let mut last_body = String::new();

    for (idx, thinking_mode) in attempts.iter().copied().enumerate() {
        let body = build_gemini_request_body(
            settings,
            system_prompt,
            user_prompt,
            structured_json,
            thinking_mode,
        );
        let (status, text) = post_gemini_json(client, &url, api_key, &body).await?;
        if (200..300).contains(&status) {
            return extract_gemini_response_text(&text);
        }

        last_status = status;
        last_body = text;

        let has_next = idx + 1 < attempts.len();
        if status == 400 && thinking_mode != GeminiThinkingMode::None && has_next {
            log_diagnostic(
                DiagnosticSubsystem::General,
                DiagnosticLogLevel::Debug,
                format!(
                    "Gemini model '{}' rejected {:?} with HTTP 400; retrying with next fallback",
                    settings.model, thinking_mode
                ),
                None,
            );
            continue;
        }
        break;
    }

    Err(format_gemini_api_error(last_status, &last_body))
}

async fn post_gemini_json(
    client: &Client,
    url: &str,
    api_key: &str,
    body: &Value,
) -> Result<(u16, String), String> {
    let response = client
        .post(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("x-goog-api-key", api_key)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Gemini HTTP request failed: {e}"))?;

    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|e| format!("Failed reading Gemini response body: {e}"))?;
    Ok((status, text))
}

fn build_composition_system_prompt(settings: &AiNotesSettings) -> String {
    let custom = settings.custom_prompt.trim();
    if custom.is_empty() {
        COMPOSITION_SYSTEM_PROMPT.to_string()
    } else {
        format!("{COMPOSITION_SYSTEM_PROMPT}\nAdditional user preference: {custom}")
    }
}

fn build_composition_user_prompt(request: &ContextLookupRequest, cleaned_work: &str) -> String {
    let mut lines = vec![format!("Composition: {cleaned_work}")];
    if let Some(composer) = request
        .composer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Composer: {composer}"));
    }
    if let Some(catalog) = request
        .catalog
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Catalog / Opus: {catalog}"));
    }
    if let Some(movement) = request
        .movement
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(cleaned_work))
    {
        lines.push(format!("Current track / movement: {movement}"));
    }
    if let Some(album) = request
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Album context: {album}"));
    }

    lines.push(String::new());
    lines.push(
        "Return JSON with: title (canonical work title), subtitle (one short line naming genre, key/tonality, and composition year), \
facts (up to 5 concise {label, value} pairs prioritizing Form, Key / Tonality, Composed, Instrumentation, and Premiere — omit any uncertain item), \
formAndTonality (55-75 words detailing the overall form and movement structure, home key, tonal plan across sections or movements, and notable harmonic shifts), \
themes (55-75 words identifying the main melodic themes or motifs, their character and contrast, and how they develop or return), \
and historicalBackground (55-75 words on when and why the work was composed, biographical or cultural context, premiere or dedication, and significance)."
            .to_string(),
    );

    lines.join("\n")
}

fn build_gemini_request_body(
    settings: &AiNotesSettings,
    system_prompt: &str,
    user_prompt: &str,
    structured_json: bool,
    thinking_mode: GeminiThinkingMode,
) -> Value {
    let mut gen_config = json!({
        "temperature": settings.temperature,
        "maxOutputTokens": settings.max_output_tokens,
    });

    if structured_json {
        gen_config["responseMimeType"] = json!("application/json");
        gen_config["responseSchema"] = json!({
            "type": "OBJECT",
            "properties": {
                "title": { "type": "STRING" },
                "subtitle": { "type": "STRING" },
                "facts": {
                    "type": "ARRAY",
                    "items": {
                        "type": "OBJECT",
                        "properties": {
                            "label": { "type": "STRING" },
                            "value": { "type": "STRING" }
                        },
                        "required": ["label", "value"]
                    }
                },
                "formAndTonality": { "type": "STRING" },
                "themes": { "type": "STRING" },
                "historicalBackground": { "type": "STRING" }
            },
            "required": ["title", "formAndTonality", "themes", "historicalBackground"]
        });
    }

    match thinking_mode {
        GeminiThinkingMode::None => {}
        GeminiThinkingMode::LevelMinimal => {
            gen_config["thinkingConfig"] = json!({
                "thinkingLevel": "minimal"
            });
        }
        GeminiThinkingMode::BudgetZero => {
            gen_config["thinkingConfig"] = json!({
                "thinkingBudget": 0
            });
        }
    }

    json!({
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": user_prompt }]
        }],
        "generationConfig": gen_config
    })
}

fn extract_gemini_response_text(raw_body: &str) -> Result<String, String> {
    let parsed: GeminiGenerateResponse = serde_json::from_str(raw_body)
        .map_err(|e| format!("Failed to decode Gemini response JSON: {e}"))?;

    for candidate in parsed.candidates {
        if let Some(content) = candidate.content {
            let joined: String = content
                .parts
                .into_iter()
                .filter(|p| !p.thought.unwrap_or(false))
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join("");
            if !joined.trim().is_empty() {
                return Ok(joined);
            }
        }
    }

    Err("Gemini returned an empty response.".to_string())
}

fn format_gemini_api_error(status: u16, raw_body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw_body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return format!(
                "Gemini API error ({status}): {}",
                truncate_chars(msg.trim(), 240)
            );
        }
    }
    let snippet = truncate_chars(raw_body.trim(), 180);
    if snippet.is_empty() {
        format!("Gemini API returned HTTP {status}.")
    } else {
        format!("Gemini API error ({status}): {snippet}")
    }
}

#[derive(Debug)]
struct ParsedCompositionNote {
    title: String,
    subtitle: Option<String>,
    facts: Vec<ContextFact>,
    form_and_tonality: String,
    themes: String,
    historical_background: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAiCompositionJson {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    facts: Vec<ContextFact>,
    #[serde(default)]
    form_and_tonality: Option<String>,
    #[serde(default)]
    themes: Option<String>,
    #[serde(default)]
    historical_background: Option<String>,
    // Legacy field fallbacks in case a custom model ignores schema property names.
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    listening_guide: Option<String>,
}

fn format_labeled_section(label: &str, body: &str) -> String {
    let trimmed = body.trim();
    let lower = trimmed.to_lowercase();
    let prefix = format!("{}:", label.to_lowercase());
    if lower.starts_with(&prefix) {
        let rest = trimmed[prefix.len()..].trim();
        if !rest.is_empty() {
            return format!("{label}: {rest}");
        }
    }
    format!("{label}: {trimmed}")
}

fn parse_structured_composition_note(
    raw_text: &str,
    fallback_title: &str,
) -> Result<ParsedCompositionNote, String> {
    let cleaned = strip_code_fences(raw_text);
    let parsed: RawAiCompositionJson = serde_json::from_str(&cleaned)
        .map_err(|e| format!("Could not parse AI structured notes JSON: {e}"))?;

    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 180))
        .unwrap_or_else(|| fallback_title.to_string());

    let subtitle = parsed
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 200));

    let facts = parsed
        .facts
        .into_iter()
        .filter_map(|f| {
            let label = truncate_chars(f.label.trim(), 40);
            let value = truncate_chars(f.value.trim(), 90);
            if label.is_empty() || value.is_empty() {
                None
            } else {
                Some(ContextFact { label, value })
            }
        })
        .take(MAX_FACTS)
        .collect();

    let form_and_tonality = parsed
        .form_and_tonality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_PARAGRAPH_CHARS))
        .unwrap_or_default();

    let themes = parsed
        .themes
        .as_deref()
        .or(parsed.listening_guide.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_PARAGRAPH_CHARS))
        .unwrap_or_default();

    let historical_background = parsed
        .historical_background
        .as_deref()
        .or(parsed.overview.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_PARAGRAPH_CHARS))
        .unwrap_or_default();

    Ok(ParsedCompositionNote {
        title,
        subtitle,
        facts,
        form_and_tonality,
        themes,
        historical_background,
    })
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = after_open
            .find('\n')
            .map(|idx| &after_open[idx + 1..])
            .unwrap_or(after_open);
        if let Some(before_close) = after_lang.strip_suffix("```") {
            return before_close.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", truncated.trim_end())
    } else {
        truncated
    }
}

fn extract_text_generation_models(payload: GeminiListModelsResponse) -> Vec<AiModelOption> {
    let mut models: Vec<AiModelOption> = payload
        .models
        .into_iter()
        .filter(|m| {
            m.supported_generation_methods
                .iter()
                .any(|method| method == "generateContent")
        })
        .filter_map(|m| {
            let id = m.name.trim().trim_start_matches("models/").to_string();
            let lower = id.to_lowercase();
            if id.is_empty()
                || lower.contains("embedding")
                || lower.contains("imagen")
                || lower.contains("veo")
                || lower.contains("aqa")
                || lower.contains("tts")
                || lower.contains("robotics")
            {
                return None;
            }
            let display_name = m
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| id.clone());
            let description = m
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, 140));
            Some(AiModelOption {
                id,
                display_name,
                description,
            })
        })
        .collect();

    models.sort_by(|a, b| {
        let rank = |id: &str| -> u8 {
            let l = id.to_lowercase();
            if l.contains("gemini") && l.contains("flash") && !l.contains("image") {
                0
            } else if l.contains("gemini") && !l.contains("image") {
                1
            } else {
                2
            }
        };
        rank(&a.id).cmp(&rank(&b.id)).then_with(|| b.id.cmp(&a.id))
    });

    models
}

#[derive(Debug, Deserialize)]
struct GeminiGenerateResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContent>,
}

#[derive(Debug, Deserialize)]
struct GeminiContent {
    #[serde(default)]
    parts: Vec<GeminiPart>,
}

#[derive(Debug, Deserialize)]
struct GeminiPart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GeminiListModelsResponse {
    #[serde(default)]
    models: Vec<GeminiModelEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModelEntry {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::ContextSourceMode;

    #[test]
    fn ai_composition_cache_key_is_work_level_across_movements() {
        let mvt1 = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Bruckner: Symphonies Nos. 1 - 9 - Symphony No. 1 in C Minor: I. Allegro (1877 Linz Version)".to_string(),
            composer: Some("Anton Bruckner".to_string()),
            catalog: Some("WAB 101".to_string()),
            movement: Some("I. Allegro".to_string()),
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Ai,
            cache_only: false,
        };
        let mvt2 = ContextLookupRequest {
            title: "Bruckner: Symphonies Nos. 1 - 9 - Symphony No. 1 in C Minor: II. Adagio (1877 Linz Version)".to_string(),
            movement: Some("II. Adagio".to_string()),
            ..mvt1.clone()
        };

        assert_eq!(
            build_ai_composition_cache_key(&mvt1),
            build_ai_composition_cache_key(&mvt2)
        );
        assert!(build_ai_composition_cache_key(&mvt1).starts_with("ai:composition:"));
    }

    #[test]
    fn parse_structured_composition_note_handles_fences_and_caps_facts() {
        let fenced = r#"```json
{
  "title": "Symphony No. 1 in C minor, WAB 101",
  "subtitle": "Romantic symphony in C minor by Anton Bruckner (1865–1866)",
  "facts": [
    {"label": "Form", "value": "Four-movement symphony"},
    {"label": "Key / Tonality", "value": "C minor (closing in C major)"},
    {"label": "Composed", "value": "1865–1866 (Linz version)"},
    {"label": "Instrumentation", "value": "Full Romantic orchestra"},
    {"label": "Premiere", "value": "9 May 1868, Linz"},
    {"label": "Extra", "value": "Should be truncated past 5 facts"}
  ],
  "formAndTonality": "Cast in four movements opening in C minor with a sonata-allegro first movement and culminating in a triumphant C major finale.",
  "themes": "Opens with a march-like C minor theme driven by energetic string figuration that contrasts with a lyrical song-like second group.",
  "historicalBackground": "Completed in Linz, Bruckner affectionately called this work his 'saucy little maid.'"
}
```"#;

        let note = parse_structured_composition_note(fenced, "Fallback").expect("parse");
        assert_eq!(note.title, "Symphony No. 1 in C minor, WAB 101");
        assert_eq!(note.facts.len(), 5);
        assert!(note.form_and_tonality.contains("C minor"));
        assert!(note.themes.contains("march-like"));
        assert!(note.historical_background.contains("saucy little maid"));
        assert_eq!(
            format_labeled_section("Themes", "Themes: Bold motif"),
            "Themes: Bold motif"
        );
    }

    #[test]
    fn extract_text_generation_models_filters_and_prioritizes_flash() {
        let payload: GeminiListModelsResponse = serde_json::from_value(json!({
            "models": [
                {
                    "name": "models/text-embedding-004",
                    "displayName": "Text Embedding",
                    "supportedGenerationMethods": ["embedContent"]
                },
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        }))
        .unwrap();

        let models = extract_text_generation_models(payload);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-2.5-flash");
        assert_eq!(models[1].id, "gemini-2.5-pro");
    }

    #[test]
    fn sanitize_ai_notes_settings_clamps_bounds() {
        let mut settings = AiNotesSettings {
            model: "  models/gemini-3-flash ".to_string(),
            api_base_url: "https://generativelanguage.googleapis.com/v1beta/".to_string(),
            max_output_tokens: 99999,
            temperature: 4.5,
            ..Default::default()
        };
        sanitize_ai_notes_settings(&mut settings);
        assert_eq!(settings.model, "gemini-3-flash");
        assert_eq!(
            settings.api_base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(settings.max_output_tokens, MAX_MAX_OUTPUT_TOKENS);
        assert_eq!(settings.temperature, 1.0);
    }

    #[test]
    fn thinking_attempt_sequence_adapts_by_gemini_generation() {
        assert_eq!(
            thinking_attempt_sequence("gemini-2.5-flash", true),
            vec![GeminiThinkingMode::BudgetZero, GeminiThinkingMode::None]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-3.5-flash-lite", true),
            vec![
                GeminiThinkingMode::LevelMinimal,
                GeminiThinkingMode::BudgetZero,
                GeminiThinkingMode::None
            ]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-3.5-flash-lite", false),
            vec![GeminiThinkingMode::None]
        );
    }

    #[test]
    fn extract_gemini_response_text_skips_thought_parts() {
        let raw = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "Internal reasoning...", "thought": true },
                        { "text": "{\"title\":\"Symphony No. 1\"}" }
                    ]
                }
            }]
        })
        .to_string();

        assert_eq!(
            extract_gemini_response_text(&raw).expect("extract"),
            "{\"title\":\"Symphony No. 1\"}"
        );
    }
}
