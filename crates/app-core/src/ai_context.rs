//! Optional AI composition notes provider (Google Gemini API or local AI CLI)
//! with structured JSON output, movement-focused analysis, depth tiers, and
//! permanent SQLite caching.
//!
//! API key resolution order:
//! 1. Environment variable (`ARIA_GEMINI_API_KEY`, then `GEMINI_API_KEY`)
//! 2. Stored secret in SQLite (`app_settings` -> `ai_notes_api_key`)

use std::time::Duration;

use aria_domain::{
    log_diagnostic, AiAnalysisDepth, AiModelOption, AiNotesSettings, AiNotesTransport,
    ContextArticleSection, ContextEntityKind, ContextFact, ContextLookupRequest,
    ContextNotesResponse, DiagnosticLogLevel, DiagnosticSubsystem,
};
use aria_storage::AppDatabase;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ai_cli;
use crate::context::{clean_composition_title_with_composer, extract_surname, fold_key};

const USER_AGENT: &str = "AriaClassicalPlayer/0.8.1 (https://github.com/aria-player/aria)";
const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";
const MIN_MAX_OUTPUT_TOKENS: u32 = 200;
const MAX_MAX_OUTPUT_TOKENS: u32 = 8192;
const MAX_CUSTOM_PROMPT_CHARS: usize = 2000;
const AI_HTTP_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy)]
struct DepthSpec {
    min_visible_tokens: u32,
    max_paragraph_chars: usize,
    max_facts: usize,
    max_fact_value_chars: usize,
    include_sections: bool,
    max_sections: usize,
    max_section_chars: usize,
    label: &'static str,
    slug: &'static str,
}

fn depth_spec(depth: AiAnalysisDepth, has_custom_prompt: bool) -> DepthSpec {
    match depth {
        AiAnalysisDepth::Concise => DepthSpec {
            min_visible_tokens: 0,
            max_paragraph_chars: if has_custom_prompt { 1400 } else { 900 },
            max_facts: 5,
            max_fact_value_chars: 90,
            include_sections: false,
            max_sections: 0,
            max_section_chars: 0,
            label: "Concise",
            slug: "concise",
        },
        AiAnalysisDepth::Detailed => DepthSpec {
            min_visible_tokens: 1800,
            max_paragraph_chars: 2400,
            max_facts: 8,
            max_fact_value_chars: 140,
            include_sections: true,
            max_sections: 5,
            max_section_chars: 3200,
            label: "Detailed",
            slug: "detailed",
        },
        AiAnalysisDepth::InDepth => DepthSpec {
            min_visible_tokens: 3600,
            max_paragraph_chars: 4000,
            max_facts: 10,
            max_fact_value_chars: 180,
            include_sections: true,
            max_sections: 8,
            max_section_chars: 4800,
            label: "In-Depth",
            slug: "in_depth",
        },
    }
}

const CONCISE_SYSTEM_PROMPT: &str = "\
You are a concise classical musicologist writing program notes for a music player. \
Always surface four pillars clearly and accurately: (1) musical form and structure, (2) key and tonality, \
(3) principal themes and motivic development, and (4) historical background. \
Write in plain prose (no markdown, no bullet symbols, no headings inside field values). \
Be strictly factual: if you are unsure of a specific year, premiere, key, or catalog number, omit it rather than guessing. \
Keep the entire analysis tight and scannable (roughly 170 to 230 words total across formAndTonality, themes, and historicalBackground).";

const DETAILED_SYSTEM_PROMPT: &str = "\
You are a knowledgeable classical musicologist writing detailed concert program notes for a classical music player. \
Cover four core pillars thoroughly: (1) musical form and structure, (2) key and tonality, \
(3) principal themes and motivic development, and (4) historical background, plus structured analytical sections \
covering a structural walkthrough, orchestration and texture, and notable listening highlights. \
Write in clear, engaging plain prose (no markdown formatting such as **, *, or # headings inside field values; \
you may separate paragraphs within section content using blank lines). \
Be strictly factual: if you are unsure of a specific year, premiere, key, catalog number, or movement marking, omit it rather than guessing. \
Aim for roughly 500 to 750 words total across all fields and sections.";

const IN_DEPTH_SYSTEM_PROMPT: &str = "\
You are a senior classical musicologist writing an in-depth analytical essay for an attentive classical listener. \
Provide rigorous, substantive coverage of formal architecture, tonal and harmonic language, thematic and motivic craft, \
orchestration and counterpoint, historical context, and performance or interpretive considerations. \
Write in clear, polished plain prose (no markdown formatting such as **, *, or # headings inside field values; \
separate paragraphs within section content using blank lines). \
Be strictly factual: never invent catalog numbers, premiere dates, keys, or movement markings—omit uncertain specifics rather than guessing. \
Aim for roughly 950 to 1,400 words total across all fields and sections.";

const MOVEMENT_FOCUS_DIRECTIVE: &str = "\
Movement focus: The listener is currently playing a specific movement or section of a larger work. \
Center your musical analysis squarely on THIS current movement/track—its own form, key and harmonic trajectory, \
themes and motifs, structural progression, orchestration and texture, and listening highlights. \
Include only brief, high-level context for the parent work (such as where this movement fits in the overall work \
and the work's historical genesis), and do NOT give detailed descriptions, theme summaries, or walkthroughs of the other movements \
unless directly needed to explain a genuine cyclic quotation or attacca link inside this movement.";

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

    settings.custom_prompt = truncate_chars(settings.custom_prompt.trim(), MAX_CUSTOM_PROMPT_CHARS);
    settings.cli_binary_path = settings.cli_binary_path.trim().to_string();
    settings.cli_model = settings.cli_model.trim().to_string();
    if !ai_cli::cli_supported() {
        settings.transport = AiNotesTransport::Api;
    }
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

    settings.cli_supported = ai_cli::cli_supported();
    if settings.cli_supported {
        if let Some(resolved) =
            ai_cli::resolve_cli_binary_for(settings.cli_provider, &settings.cli_binary_path)
        {
            settings.cli_available = true;
            settings.cli_resolved_path = Some(resolved.to_string_lossy().into_owned());
        } else {
            settings.cli_available = false;
            settings.cli_resolved_path = None;
        }
    } else {
        settings.cli_available = false;
        settings.cli_resolved_path = None;
    }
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

pub fn resolve_effective_depth(
    request: &ContextLookupRequest,
    settings: &AiNotesSettings,
) -> AiAnalysisDepth {
    request.ai_depth.unwrap_or(settings.detail_level)
}

pub fn resolve_effective_custom_prompt(
    request: &ContextLookupRequest,
    settings: &AiNotesSettings,
) -> String {
    let raw = match request.ai_custom_prompt.as_deref() {
        Some(override_prompt) => override_prompt,
        None => settings.custom_prompt.as_str(),
    };
    truncate_chars(raw.trim(), MAX_CUSTOM_PROMPT_CHARS)
}

fn fnv1a_prompt_hash(prompt: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut prev_ws = false;
    for ch in prompt.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_whitespace() {
            if prev_ws {
                continue;
            }
            prev_ws = true;
            hash ^= b' ' as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        } else {
            prev_ws = false;
            let mut buf = [0u8; 4];
            for byte in ch.encode_utf8(&mut buf).as_bytes() {
                hash ^= *byte as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
    }
    hash
}

fn strip_trailing_edition_parens(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(open_idx) = trimmed.rfind('(') {
        if trimmed.ends_with(')') && open_idx > 0 {
            let inside = trimmed[open_idx + 1..trimmed.len() - 1].to_lowercase();
            if ["version", "edition", "live", "remaster", "mono", "stereo"]
                .iter()
                .any(|kw| inside.contains(kw))
            {
                return trimmed[..open_idx].trim();
            }
        }
    }
    trimmed
}

fn find_case_insensitive_substr_end(haystack: &str, needle: &str) -> Option<usize> {
    if let Some(pos) = haystack.find(needle) {
        return Some(pos + needle.len());
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return None;
    }
    let hay_positions: Vec<(usize, char)> = haystack
        .char_indices()
        .flat_map(|(byte_idx, ch)| {
            let char_len = ch.len_utf8();
            ch.to_lowercase()
                .map(move |lower_ch| (byte_idx + char_len, lower_ch))
        })
        .collect();
    if needle_chars.len() > hay_positions.len() {
        return None;
    }
    for window in hay_positions.windows(needle_chars.len()) {
        if window
            .iter()
            .zip(needle_chars.iter())
            .all(|((_, hc), nc)| hc == nc)
        {
            return Some(window[window.len() - 1].0);
        }
    }
    None
}

fn extract_movement_after_work(raw: &str, cleaned_work: &str) -> Option<String> {
    let raw_trimmed = raw.trim();
    let work_trimmed = cleaned_work.trim();
    if raw_trimmed.is_empty() || work_trimmed.is_empty() {
        return None;
    }

    let end_idx = find_case_insensitive_substr_end(raw_trimmed, work_trimmed)?;
    let after_trimmed = raw_trimmed[end_idx..].trim();
    let rest = after_trimmed
        .strip_prefix(':')
        .or_else(|| after_trimmed.strip_prefix('-'))
        .or_else(|| after_trimmed.strip_prefix('–'))
        .or_else(|| after_trimmed.strip_prefix('—'))
        .or_else(|| after_trimmed.strip_prefix('/'))?;

    let cleaned_mvt = strip_trailing_edition_parens(rest.trim());
    if cleaned_mvt.is_empty() || fold_key(cleaned_mvt) == fold_key(work_trimmed) {
        return None;
    }
    Some(cleaned_mvt.to_string())
}

/// Resolves the specific movement or section currently playing, when distinct from the parent work.
pub fn extract_current_movement(
    request: &ContextLookupRequest,
    cleaned_work: &str,
) -> Option<String> {
    let composer_surname = request.composer.as_deref().and_then(extract_surname);
    let work_folded = fold_key(cleaned_work);

    if let Some(raw_mvt) = request
        .movement
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(extracted) = extract_movement_after_work(raw_mvt, cleaned_work) {
            return Some(extracted);
        }
        let cleaned_mvt = strip_trailing_edition_parens(raw_mvt);
        let cleaned_mvt_as_work =
            clean_composition_title_with_composer(cleaned_mvt, composer_surname.as_deref());
        if !cleaned_mvt.is_empty()
            && fold_key(cleaned_mvt) != work_folded
            && fold_key(&cleaned_mvt_as_work) != work_folded
        {
            return Some(cleaned_mvt.to_string());
        }
    }

    extract_movement_after_work(&request.title, cleaned_work)
}

/// Movement-aware cache key when a specific movement is playing, falling back to a work-level
/// cache key for single-movement works (preserving the legacy concise key format).
pub fn build_ai_composition_cache_key_for(
    request: &ContextLookupRequest,
    depth: AiAnalysisDepth,
    custom_prompt: &str,
) -> String {
    let composer = request.composer.as_deref().unwrap_or_default();
    let composer_surname = extract_surname(composer);
    let cleaned =
        clean_composition_title_with_composer(&request.title, composer_surname.as_deref());
    let catalog = request.catalog.as_deref().unwrap_or_default();
    let current_movement = extract_current_movement(request, &cleaned);
    let base_work = format!(
        "{}:{}:{}",
        fold_key(composer),
        fold_key(catalog),
        fold_key(&cleaned)
    );
    let scope_key = match current_movement
        .as_deref()
        .map(fold_key)
        .filter(|k| !k.is_empty())
    {
        Some(mvt_key) => format!("{base_work}:mvt:{mvt_key}"),
        None => base_work,
    };
    let prompt_trimmed = custom_prompt.trim();
    if depth == AiAnalysisDepth::Concise && prompt_trimmed.is_empty() {
        return format!("ai:composition:{scope_key}");
    }
    let slug = depth_spec(depth, !prompt_trimmed.is_empty()).slug;
    if prompt_trimmed.is_empty() {
        format!("ai:composition:{slug}:{scope_key}")
    } else {
        let prompt_hash = fnv1a_prompt_hash(prompt_trimmed) & 0xffff_ffff_ffff;
        format!("ai:composition:{slug}:p{prompt_hash:012x}:{scope_key}")
    }
}

#[cfg(test)]
fn build_ai_composition_cache_key(request: &ContextLookupRequest) -> String {
    build_ai_composition_cache_key_for(
        request,
        request.ai_depth.unwrap_or(AiAnalysisDepth::Concise),
        request.ai_custom_prompt.as_deref().unwrap_or(""),
    )
}

fn format_ai_source_label(
    settings: &AiNotesSettings,
    model_override: Option<&str>,
    depth: AiAnalysisDepth,
    has_custom_prompt: bool,
) -> String {
    let primary = match settings.transport {
        AiNotesTransport::Api => {
            let model = model_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&settings.model);
            format!("Gemini ({model})")
        }
        AiNotesTransport::Cli => {
            let cli_name = ai_cli::cli_provider_display_name(settings.cli_provider);
            let model = model_override
                .or(Some(settings.cli_model.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match model {
                Some(m) => format!("{cli_name} ({m})"),
                None => cli_name.to_string(),
            }
        }
    };
    let mut parts = vec![primary];
    if depth != AiAnalysisDepth::Concise {
        parts.push(depth_spec(depth, has_custom_prompt).label.to_string());
    }
    if has_custom_prompt {
        parts.push("Custom prompt".to_string());
    }
    parts.join(" • ")
}

fn configured_model_id(settings: &AiNotesSettings) -> Option<String> {
    match settings.transport {
        AiNotesTransport::Api => Some(settings.model.clone()),
        AiNotesTransport::Cli => {
            let trimmed = settings.cli_model.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
    }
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

    let mut effective = ai_settings.clone();
    sanitize_ai_notes_settings(&mut effective);

    let effective_depth = resolve_effective_depth(request, &effective);
    let effective_custom_prompt = resolve_effective_custom_prompt(request, &effective);
    let has_custom_prompt = !effective_custom_prompt.is_empty();
    let spec = depth_spec(effective_depth, has_custom_prompt);
    let default_source_label =
        format_ai_source_label(&effective, None, effective_depth, has_custom_prompt);

    let cache_key =
        build_ai_composition_cache_key_for(request, effective_depth, &effective_custom_prompt);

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

    let composer_surname = request.composer.as_deref().and_then(extract_surname);
    let cleaned_work =
        clean_composition_title_with_composer(&request.title, composer_surname.as_deref());
    let current_movement = extract_current_movement(request, &cleaned_work);
    let fallback_display_title = match current_movement.as_deref() {
        Some(mvt) => format!("{cleaned_work} — {mvt}"),
        None => cleaned_work.clone(),
    };

    if request.cache_only {
        return Ok(ContextNotesResponse {
            cache_key,
            kind: ContextEntityKind::Composition,
            found: false,
            title: fallback_display_title,
            subtitle: None,
            summary: None,
            sections: Vec::new(),
            thumbnail_url: None,
            facts: Vec::new(),
            source_label: default_source_label,
            links: Vec::new(),
            fetched_at: Utc::now().to_rfc3339(),
            from_cache: false,
            is_ai_generated: true,
            model_id: configured_model_id(&effective),
            cache_version: 0,
        });
    }

    let user_prompt = build_composition_user_prompt(
        request,
        &cleaned_work,
        current_movement.as_deref(),
        effective_depth,
    );
    let system_prompt = build_composition_system_prompt(
        effective_depth,
        current_movement.is_some(),
        &effective_custom_prompt,
    );

    let (raw_text, resolved_model_id) = match effective.transport {
        AiNotesTransport::Api => {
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

            let requested_visible_tokens = effective
                .max_output_tokens
                .max(spec.min_visible_tokens)
                .min(MAX_MAX_OUTPUT_TOKENS);

            log_diagnostic(
                DiagnosticSubsystem::General,
                DiagnosticLogLevel::Info,
                format!(
                    "Generating {} AI composition notes for '{}' with model '{}' ({key_source}, visibleTokenTarget={requested_visible_tokens})",
                    spec.label, cleaned_work, effective.model
                ),
                None,
            );

            let text = call_gemini_generate_content(
                client,
                &effective,
                &api_key,
                &GeminiGenerateRequest {
                    system_prompt: &system_prompt,
                    user_prompt: &user_prompt,
                    structured_json: true,
                    include_sections: spec.include_sections,
                    custom_response_schema: None,
                    requested_visible_tokens,
                },
            )
            .await?;
            (text, Some(effective.model.clone()))
        }
        AiNotesTransport::Cli => {
            let cli_name = ai_cli::cli_provider_display_name(effective.cli_provider);
            log_diagnostic(
                DiagnosticSubsystem::General,
                DiagnosticLogLevel::Info,
                format!(
                    "Generating {} AI composition notes for '{}' via {cli_name} (model={})",
                    spec.label,
                    cleaned_work,
                    if effective.cli_model.is_empty() {
                        "CLI default"
                    } else {
                        effective.cli_model.as_str()
                    }
                ),
                None,
            );

            let cli_resp = ai_cli::generate_via_cli(
                &effective,
                &system_prompt,
                &user_prompt,
                true,
                spec.include_sections,
            )
            .await?;
            let model_id = cli_resp
                .reported_model
                .or_else(|| configured_model_id(&effective));
            (cli_resp.text, model_id)
        }
    };

    let source_label = format_ai_source_label(
        &effective,
        resolved_model_id.as_deref(),
        effective_depth,
        has_custom_prompt,
    );

    let parsed = parse_structured_composition_note(&raw_text, &fallback_display_title, spec)?;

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
        found: summary.is_some() || !parsed.facts.is_empty() || !parsed.sections.is_empty(),
        title: parsed.title,
        subtitle: parsed.subtitle,
        summary,
        sections: parsed.sections,
        thumbnail_url: None,
        facts: parsed.facts,
        source_label,
        links: Vec::new(),
        fetched_at: Utc::now().to_rfc3339(),
        from_cache: false,
        is_ai_generated: true,
        model_id: resolved_model_id,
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

    if effective.transport == AiNotesTransport::Cli {
        return ai_cli::list_cli_models(&effective).await;
    }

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

    if effective.transport == AiNotesTransport::Cli {
        return ai_cli::test_cli_connection(&effective).await;
    }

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
        &GeminiGenerateRequest {
            system_prompt: "Reply briefly with OK.",
            user_prompt: "Respond with OK.",
            structured_json: false,
            include_sections: false,
            custom_response_schema: None,
            requested_visible_tokens: 128,
        },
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
    LevelLow,
    BudgetZero,
    BudgetMinimal,
}

fn is_thinking_required_level_model(lower: &str) -> bool {
    lower.starts_with("gemini-4")
        || lower.contains("hydrogen")
        || lower.contains("carbon")
        || lower.contains("neon")
        || lower.contains("helium")
        || (lower.starts_with("gemini-3") && lower.contains("pro"))
}

fn is_likely_thinking_model(lower: &str) -> bool {
    lower.starts_with("gemini-2.5")
        || lower.starts_with("gemini-3")
        || lower.starts_with("gemini-4")
        || lower.contains("hydrogen")
        || lower.contains("carbon")
        || lower.contains("neon")
        || lower.contains("helium")
        || lower.contains("thinking")
}

fn thinking_attempt_sequence(model: &str, disable_thinking: bool) -> Vec<GeminiThinkingMode> {
    if !disable_thinking {
        return vec![GeminiThinkingMode::None];
    }
    let lower = model.to_lowercase();
    if lower.starts_with("gemini-2.5-pro") {
        vec![GeminiThinkingMode::BudgetMinimal, GeminiThinkingMode::None]
    } else if lower.starts_with("gemini-2.5") {
        vec![
            GeminiThinkingMode::BudgetZero,
            GeminiThinkingMode::BudgetMinimal,
            GeminiThinkingMode::None,
        ]
    } else if lower.starts_with("gemini-2.") || lower.starts_with("gemini-2-") {
        vec![GeminiThinkingMode::BudgetZero, GeminiThinkingMode::None]
    } else if is_thinking_required_level_model(&lower) {
        vec![GeminiThinkingMode::LevelLow, GeminiThinkingMode::None]
    } else {
        vec![
            GeminiThinkingMode::LevelMinimal,
            GeminiThinkingMode::LevelLow,
            GeminiThinkingMode::BudgetZero,
            GeminiThinkingMode::None,
        ]
    }
}

/// In Gemini's generateContent API, `maxOutputTokens` covers both hidden thinking tokens
/// and visible output tokens. When thinking is active (or required by models such as
/// Gemini 4 Hydrogen or Gemini 2.5/3 Pro), add thinking headroom so reasoning tokens do
/// not exhaust `maxOutputTokens` before visible output is emitted.
fn effective_max_output_tokens(
    model: &str,
    requested: u32,
    thinking_mode: GeminiThinkingMode,
) -> u32 {
    match thinking_mode {
        GeminiThinkingMode::BudgetZero | GeminiThinkingMode::LevelMinimal => requested,
        GeminiThinkingMode::BudgetMinimal => requested.saturating_add(256),
        GeminiThinkingMode::LevelLow => requested.saturating_add(3072).max(3072),
        GeminiThinkingMode::None => {
            if is_likely_thinking_model(&model.to_lowercase()) {
                requested.saturating_add(8192).max(8192)
            } else {
                requested
            }
        }
    }
}

struct GeminiGenerateRequest<'a> {
    system_prompt: &'a str,
    user_prompt: &'a str,
    structured_json: bool,
    include_sections: bool,
    custom_response_schema: Option<Value>,
    requested_visible_tokens: u32,
}

/// Calls the configured Gemini HTTP API with an arbitrary Gemini-style
/// `responseSchema` (uppercase types), reusing thinking-budget fallbacks and
/// MAX_TOKENS retry logic.
pub(crate) async fn generate_gemini_structured_json(
    client: &Client,
    database: &AppDatabase,
    ai_settings: &AiNotesSettings,
    system_prompt: &str,
    user_prompt: &str,
    response_schema: Value,
    requested_visible_tokens: u32,
) -> Result<(String, String), String> {
    let mut effective = ai_settings.clone();
    sanitize_ai_notes_settings(&mut effective);

    let db_for_key = database.clone();
    let Some((api_key, _key_source)) =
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

    let text = call_gemini_generate_content(
        client,
        &effective,
        &api_key,
        &GeminiGenerateRequest {
            system_prompt,
            user_prompt,
            structured_json: true,
            include_sections: false,
            custom_response_schema: Some(response_schema),
            requested_visible_tokens,
        },
    )
    .await?;

    Ok((text, effective.model))
}

async fn call_gemini_generate_content(
    client: &Client,
    settings: &AiNotesSettings,
    api_key: &str,
    request: &GeminiGenerateRequest<'_>,
) -> Result<String, String> {
    let url = format!(
        "{}/models/{}:generateContent",
        settings.api_base_url, settings.model
    );

    let attempts = thinking_attempt_sequence(&settings.model, settings.disable_thinking);
    let mut last_status = 0u16;
    let mut last_body = String::new();

    for (idx, thinking_mode) in attempts.iter().copied().enumerate() {
        let initial_max_tokens = effective_max_output_tokens(
            &settings.model,
            request.requested_visible_tokens,
            thinking_mode,
        );
        let body = build_gemini_request_body(
            settings,
            request.system_prompt,
            request.user_prompt,
            request.structured_json,
            request.include_sections,
            request.custom_response_schema.as_ref(),
            thinking_mode,
            initial_max_tokens,
        );
        let (status, text) = post_gemini_json(client, &url, api_key, &body).await?;
        if (200..300).contains(&status) {
            let outcome = inspect_gemini_response(&text, request.structured_json)?;
            match outcome {
                GeminiResponseOutcome::Text(content) => return Ok(content),
                GeminiResponseOutcome::TruncatedMaxTokens {
                    thoughts_tokens,
                    has_partial_text,
                } => {
                    let retry_max_tokens = initial_max_tokens.saturating_mul(2).clamp(8192, 24576);
                    if retry_max_tokens > initial_max_tokens {
                        log_diagnostic(
                            DiagnosticSubsystem::General,
                            DiagnosticLogLevel::Warn,
                            format!(
                                "Gemini model '{}' hit MAX_TOKENS (maxOutputTokens={}, thoughts={:?}); retrying with maxOutputTokens={}",
                                settings.model, initial_max_tokens, thoughts_tokens, retry_max_tokens
                            ),
                            None,
                        );
                        let retry_body = build_gemini_request_body(
                            settings,
                            request.system_prompt,
                            request.user_prompt,
                            request.structured_json,
                            request.include_sections,
                            request.custom_response_schema.as_ref(),
                            thinking_mode,
                            retry_max_tokens,
                        );
                        let (retry_status, retry_text) =
                            post_gemini_json(client, &url, api_key, &retry_body).await?;
                        if (200..300).contains(&retry_status) {
                            return match inspect_gemini_response(
                                &retry_text,
                                request.structured_json,
                            )? {
                                GeminiResponseOutcome::Text(content) => Ok(content),
                                GeminiResponseOutcome::TruncatedMaxTokens {
                                    thoughts_tokens,
                                    has_partial_text,
                                } => Err(format_max_tokens_error(
                                    thoughts_tokens,
                                    has_partial_text,
                                )),
                                GeminiResponseOutcome::Empty(reason) => Err(reason),
                            };
                        }
                        return Err(format_gemini_api_error(retry_status, &retry_text));
                    }
                    return Err(format_max_tokens_error(thoughts_tokens, has_partial_text));
                }
                GeminiResponseOutcome::Empty(reason) => return Err(reason),
            }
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
        .timeout(AI_HTTP_TIMEOUT)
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

fn build_composition_system_prompt(
    depth: AiAnalysisDepth,
    has_current_movement: bool,
    custom_prompt: &str,
) -> String {
    let base = match depth {
        AiAnalysisDepth::Concise => CONCISE_SYSTEM_PROMPT,
        AiAnalysisDepth::Detailed => DETAILED_SYSTEM_PROMPT,
        AiAnalysisDepth::InDepth => IN_DEPTH_SYSTEM_PROMPT,
    };
    let mut prompt = String::from(base);
    if has_current_movement {
        prompt.push('\n');
        prompt.push_str(MOVEMENT_FOCUS_DIRECTIVE);
    }
    let custom = custom_prompt.trim();
    if !custom.is_empty() {
        prompt.push('\n');
        if depth == AiAnalysisDepth::Concise {
            prompt.push_str(&format!(
                "Additional user instructions (follow closely while staying strictly factual and concise): {custom}"
            ));
        } else {
            prompt.push_str(&format!(
                "Additional user instructions (follow these closely—prioritize any requested topics, analytical angles, or comparisons, and feel free to add dedicated entries in 'sections' for them while staying strictly factual and conforming to the JSON schema): {custom}"
            ));
        }
    }
    prompt
}

fn build_composition_user_prompt(
    request: &ContextLookupRequest,
    cleaned_work: &str,
    current_movement: Option<&str>,
    depth: AiAnalysisDepth,
) -> String {
    let mut lines = vec![format!("Parent composition: {cleaned_work}")];
    if let Some(movement) = current_movement {
        lines.push(format!("Current movement / track (PRIMARY FOCUS): {movement}"));
    }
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
    if let Some(album) = request
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Album context: {album}"));
    }

    lines.push(String::new());
    let instruction = match (current_movement.is_some(), depth) {
        (true, AiAnalysisDepth::Concise) => {
            "Focus your analysis on the CURRENT MOVEMENT / TRACK listed above, with only brief high-level framing of the parent work (do not summarize the other movements). \
Return JSON with: title (canonical work title with this movement, e.g. 'Symphony No. 40 in G minor, K. 550 — II. Andante'), \
subtitle (one short line naming this movement's role/key and the parent work's genre and composition year), \
facts (up to 5 concise {label, value} pairs prioritizing Movement Key, Form, Tempo / Meter, Composed, and Instrumentation — omit any uncertain item), \
formAndTonality (55-75 words focused on THIS movement's form, key, and harmonic trajectory, with at most a brief phrase situating it in the parent work), \
themes (55-75 words focused exclusively on THIS movement's main melodic themes or motifs, their character and contrast, and how they develop or return), \
and historicalBackground (55-75 words giving a brief high-level background of the parent work—when and why composed, premiere or significance—plus any notable history specific to this movement)."
        }
        (true, AiAnalysisDepth::Detailed) => {
            "Focus your analysis on the CURRENT MOVEMENT / TRACK listed above, keeping parent-work remarks brief and high-level (do NOT walk through or summarize the other movements). \
Return JSON with: title (canonical work title with this movement, e.g. 'Symphony No. 40 in G minor, K. 550 — II. Andante'), \
subtitle (one concise line naming this movement's role/key and the parent work's genre and composition year), \
facts (up to 8 concise {label, value} pairs prioritizing Movement Key, Form, Tempo / Meter, Parent Work Key, Composed, Instrumentation, Premiere, and Edition / Version — omit any uncertain item), \
formAndTonality (90-130 words focused on THIS movement's formal structure, home key, tonal plan, and notable harmonic shifts, with at most one brief sentence placing it in the overall work), \
themes (90-130 words examining THIS movement's principal themes, secondary ideas, accompanying figures, contrast, and developmental transformations), \
historicalBackground (90-130 words giving a high-level historical overview of the parent work—genesis, context, premiere, significance—plus any notable historical detail about this movement), \
and sections (an array of 2 to 4 structured {title, content} sections dedicated to THIS movement—such as 'Structural Walkthrough' tracing this movement from opening to close, 'Orchestration & Texture' examining how instruments and counterpoint operate in this movement, and 'Listening Highlights' noting key moments inside this movement—with roughly 80-130 words per section)."
        }
        (true, AiAnalysisDepth::InDepth) => {
            "Focus your analysis squarely on the CURRENT MOVEMENT / TRACK listed above, keeping parent-work context brief and high-level (do NOT write a movement-by-movement survey of the other movements). \
Return JSON with: title (canonical work title with this movement, e.g. 'Symphony No. 40 in G minor, K. 550 — II. Andante'), \
subtitle (one concise line naming this movement's role/key and the parent work's genre and composition year), \
facts (up to 10 concise {label, value} pairs covering Movement Key, Form, Tempo / Meter, Parent Work Key, Composed, Instrumentation, Premiere, Dedication, Edition / Revisions, and Musical Period — omit any uncertain item), \
formAndTonality (140-200 words analyzing THIS movement's formal architecture, phrase/section proportions, tonal plan, and key relationships, with only brief framing of its place in the parent work), \
themes (140-200 words analyzing THIS movement's principal themes, contrapuntal or motivic cells, thematic contrast, and developmental craft), \
historicalBackground (140-200 words giving high-level genesis, biographical and stylistic context, premiere, reception, and legacy of the parent work, highlighting anything specific to this movement), \
and sections (an array of 3 to 6 detailed {title, content} analytical sections dedicated to THIS movement—such as 'Structural Walkthrough' tracing this movement from opening bars to coda, 'Harmonic Language & Tonal Architecture' within this movement, 'Orchestration, Counterpoint & Texture' in this movement, and 'Performance Practice & Interpretive Notes' for this movement and work—with roughly 130-220 words per section)."
        }
        (false, AiAnalysisDepth::Concise) => {
            "Return JSON with: title (canonical work title), subtitle (one short line naming genre, key/tonality, and composition year), \
facts (up to 5 concise {label, value} pairs prioritizing Form, Key / Tonality, Composed, Instrumentation, and Premiere — omit any uncertain item), \
formAndTonality (55-75 words detailing the overall form and structure, home key, tonal plan, and notable harmonic shifts), \
themes (55-75 words identifying the main melodic themes or motifs, their character and contrast, and how they develop or return), \
and historicalBackground (55-75 words on when and why the work was composed, biographical or cultural context, premiere or dedication, and significance)."
        }
        (false, AiAnalysisDepth::Detailed) => {
            "Return JSON with: title (canonical work title), subtitle (one concise line naming genre, key/tonality, and composition year), \
facts (up to 8 concise {label, value} pairs prioritizing Form, Key / Tonality, Composed, Instrumentation, Premiere, Dedication, Structure / Scale, and Edition / Version — omit any uncertain item), \
formAndTonality (90-130 words detailing the overall form, structural layout, home key, tonal plan, and notable harmonic shifts), \
themes (90-130 words examining the principal melodic themes or motifs, their expressive character and contrast, and how they develop or return), \
historicalBackground (90-130 words on genesis, biographical and cultural context, premiere, reception, and historical significance), \
and sections (an array of 2 to 4 structured {title, content} sections such as 'Structural Walkthrough', 'Orchestration & Texture', and 'Listening Highlights', with roughly 80-130 words per section)."
        }
        (false, AiAnalysisDepth::InDepth) => {
            "Return JSON with: title (canonical work title), subtitle (one concise line naming genre, key/tonality, and composition year), \
facts (up to 10 concise {label, value} pairs covering Form, Key / Tonality, Composed, Instrumentation, Premiere, Dedication, Structure / Scale, Typical Duration, Edition / Revisions, and Musical Period — omit any uncertain item), \
formAndTonality (140-200 words analyzing the large-scale formal architecture, proportions, home key, tonal plan, and structural key relationships), \
themes (140-200 words analyzing principal themes, contrapuntal or motivic cells, and developmental techniques), \
historicalBackground (140-200 words detailing compositional genesis, biographical and stylistic context, premiere, reception history, and legacy), \
and sections (an array of 3 to 6 detailed {title, content} analytical sections such as 'Structural Walkthrough', 'Harmonic Language & Tonal Architecture', 'Orchestration, Counterpoint & Texture', and 'Performance Practice & Interpretive Notes', with roughly 130-220 words per section)."
        }
    };
    lines.push(instruction.to_string());

    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn build_gemini_request_body(
    settings: &AiNotesSettings,
    system_prompt: &str,
    user_prompt: &str,
    structured_json: bool,
    include_sections: bool,
    custom_response_schema: Option<&Value>,
    thinking_mode: GeminiThinkingMode,
    max_output_tokens: u32,
) -> Value {
    let mut gen_config = json!({
        "temperature": settings.temperature,
        "maxOutputTokens": max_output_tokens,
    });

    if structured_json {
        gen_config["responseMimeType"] = json!("application/json");
        if let Some(custom) = custom_response_schema {
            gen_config["responseSchema"] = custom.clone();
        } else {
            let mut properties = json!({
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
            });
            let mut required = vec![
                "title",
                "formAndTonality",
                "themes",
                "historicalBackground",
            ];
            if include_sections {
                properties["sections"] = json!({
                    "type": "ARRAY",
                    "items": {
                        "type": "OBJECT",
                        "properties": {
                            "title": { "type": "STRING" },
                            "content": { "type": "STRING" }
                        },
                        "required": ["title", "content"]
                    }
                });
                required.push("sections");
            }
            gen_config["responseSchema"] = json!({
                "type": "OBJECT",
                "properties": properties,
                "required": required
            });
        }
    }

    match thinking_mode {
        GeminiThinkingMode::None => {}
        GeminiThinkingMode::LevelMinimal => {
            gen_config["thinkingConfig"] = json!({
                "thinkingLevel": "minimal"
            });
        }
        GeminiThinkingMode::LevelLow => {
            gen_config["thinkingConfig"] = json!({
                "thinkingLevel": "low"
            });
        }
        GeminiThinkingMode::BudgetZero => {
            gen_config["thinkingConfig"] = json!({
                "thinkingBudget": 0
            });
        }
        GeminiThinkingMode::BudgetMinimal => {
            gen_config["thinkingConfig"] = json!({
                "thinkingBudget": 128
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

#[derive(Debug, PartialEq, Eq)]
enum GeminiResponseOutcome {
    Text(String),
    TruncatedMaxTokens {
        thoughts_tokens: Option<u32>,
        has_partial_text: bool,
    },
    Empty(String),
}

fn format_max_tokens_error(thoughts_tokens: Option<u32>, has_partial_text: bool) -> String {
    let base = if has_partial_text {
        "Gemini reached the output token limit and truncated the response"
    } else {
        "Gemini reached the output token limit before producing a response"
    };
    match thoughts_tokens.filter(|&n| n > 0) {
        Some(n) => format!(
            "{base} (thinking used {n} tokens). Try enabling 'Minimize or disable thinking tokens' in Settings."
        ),
        None => format!("{base}. Try increasing Max Output Tokens in Settings."),
    }
}

fn inspect_gemini_response(
    raw_body: &str,
    structured_json: bool,
) -> Result<GeminiResponseOutcome, String> {
    let parsed: GeminiGenerateResponse = serde_json::from_str(raw_body)
        .map_err(|e| format!("Failed to decode Gemini response JSON: {e}"))?;

    let thoughts_tokens = parsed
        .usage_metadata
        .as_ref()
        .and_then(|u| u.thoughts_token_count);

    let mut first_finish_reason: Option<String> = None;

    for candidate in parsed.candidates {
        let finish_reason = candidate.finish_reason.clone();
        if first_finish_reason.is_none() {
            first_finish_reason = finish_reason.clone();
        }
        let is_max_tokens = finish_reason
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("MAX_TOKENS"));

        if let Some(content) = candidate.content {
            let joined: String = content
                .parts
                .into_iter()
                .filter(|p| !p.thought.unwrap_or(false))
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join("");
            if !joined.trim().is_empty() {
                if is_max_tokens && structured_json {
                    let cleaned = strip_code_fences(&joined);
                    if serde_json::from_str::<Value>(&cleaned).is_err() {
                        return Ok(GeminiResponseOutcome::TruncatedMaxTokens {
                            thoughts_tokens,
                            has_partial_text: true,
                        });
                    }
                }
                return Ok(GeminiResponseOutcome::Text(joined));
            }
        }

        if is_max_tokens {
            return Ok(GeminiResponseOutcome::TruncatedMaxTokens {
                thoughts_tokens,
                has_partial_text: false,
            });
        }
    }

    if let Some(block_reason) = parsed
        .prompt_feedback
        .and_then(|f| f.block_reason)
        .filter(|r| !r.trim().is_empty())
    {
        return Ok(GeminiResponseOutcome::Empty(format!(
            "Gemini blocked the request ({block_reason})."
        )));
    }

    if let Some(reason) = first_finish_reason.filter(|r| !r.trim().is_empty()) {
        return Ok(GeminiResponseOutcome::Empty(format!(
            "Gemini returned an empty response (finishReason: {reason})."
        )));
    }

    Ok(GeminiResponseOutcome::Empty(
        "Gemini returned an empty response.".to_string(),
    ))
}

#[cfg(test)]
fn extract_gemini_response_text(raw_body: &str) -> Result<String, String> {
    match inspect_gemini_response(raw_body, false)? {
        GeminiResponseOutcome::Text(text) => Ok(text),
        GeminiResponseOutcome::TruncatedMaxTokens {
            thoughts_tokens,
            has_partial_text,
        } => Err(format_max_tokens_error(thoughts_tokens, has_partial_text)),
        GeminiResponseOutcome::Empty(reason) => Err(reason),
    }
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
    sections: Vec<ContextArticleSection>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAiSection {
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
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
    #[serde(default)]
    sections: Vec<RawAiSection>,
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

fn clean_section_title(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches('*')
        .trim()
        .to_string()
}

fn parse_structured_composition_note(
    raw_text: &str,
    fallback_title: &str,
    spec: DepthSpec,
) -> Result<ParsedCompositionNote, String> {
    let cleaned = strip_code_fences(raw_text);
    let parsed: RawAiCompositionJson = match serde_json::from_str(&cleaned) {
        Ok(val) => val,
        Err(first_err) => {
            if let Some(extracted) = ai_cli::extract_outermost_json_object(&cleaned) {
                serde_json::from_str(extracted)
                    .map_err(|e| format!("Could not parse AI structured notes JSON: {e}"))?
            } else {
                return Err(format!("Could not parse AI structured notes JSON: {first_err}"));
            }
        }
    };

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
        .map(|s| truncate_chars(s, 220));

    let facts = parsed
        .facts
        .into_iter()
        .filter_map(|f| {
            let label = truncate_chars(f.label.trim(), 40);
            let value = truncate_chars(f.value.trim(), spec.max_fact_value_chars);
            if label.is_empty() || value.is_empty() {
                None
            } else {
                Some(ContextFact { label, value })
            }
        })
        .take(spec.max_facts)
        .collect();

    let form_and_tonality = parsed
        .form_and_tonality
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, spec.max_paragraph_chars))
        .unwrap_or_default();

    let themes = parsed
        .themes
        .as_deref()
        .or(parsed.listening_guide.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, spec.max_paragraph_chars))
        .unwrap_or_default();

    let historical_background = parsed
        .historical_background
        .as_deref()
        .or(parsed.overview.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, spec.max_paragraph_chars))
        .unwrap_or_default();

    let sections = if spec.max_sections > 0 {
        parsed
            .sections
            .into_iter()
            .filter_map(|s| {
                let sec_title = truncate_chars(&clean_section_title(&s.title), 120);
                let sec_content = truncate_chars(s.content.trim(), spec.max_section_chars);
                if sec_title.is_empty() || sec_content.is_empty() {
                    None
                } else {
                    Some(ContextArticleSection {
                        title: sec_title,
                        level: 2,
                        content: sec_content,
                        subsections: Vec::new(),
                    })
                }
            })
            .take(spec.max_sections)
            .collect()
    } else {
        Vec::new()
    };

    Ok(ParsedCompositionNote {
        title,
        subtitle,
        facts,
        form_and_tonality,
        themes,
        historical_background,
        sections,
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
#[serde(rename_all = "camelCase")]
struct GeminiGenerateResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(default)]
    prompt_feedback: Option<GeminiPromptFeedback>,
    #[serde(default)]
    usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContent>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiPromptFeedback {
    #[serde(default)]
    block_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiUsageMetadata {
    #[serde(default)]
    thoughts_token_count: Option<u32>,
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
    fn extract_current_movement_handles_separate_and_combined_titles() {
        let combined = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Symphony No. 40 in G minor, K. 550: II. Andante".to_string(),
            composer: Some("Wolfgang Amadeus Mozart".to_string()),
            catalog: Some("K. 550".to_string()),
            movement: Some("Symphony No. 40 in G minor, K. 550: II. Andante".to_string()),
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Ai,
            cache_only: false,
            ai_depth: None,
            ai_custom_prompt: None,
        };
        let cleaned = clean_composition_title_with_composer(&combined.title, Some("Mozart"));
        assert_eq!(cleaned, "Symphony No. 40 in G minor, K. 550");
        assert_eq!(
            extract_current_movement(&combined, &cleaned).as_deref(),
            Some("II. Andante")
        );

        let separate = ContextLookupRequest {
            title: "Symphony No. 40 in G minor, K. 550".to_string(),
            movement: Some("II. Andante".to_string()),
            ..combined.clone()
        };
        assert_eq!(
            extract_current_movement(&separate, &cleaned).as_deref(),
            Some("II. Andante")
        );

        let single_mvt = ContextLookupRequest {
            title: "Wagner: Siegfried Idyll (1870 Live)".to_string(),
            composer: Some("Richard Wagner".to_string()),
            catalog: Some("WWV 103".to_string()),
            movement: Some("Wagner: Siegfried Idyll (1870 Live)".to_string()),
            ..combined
        };
        let cleaned_single =
            clean_composition_title_with_composer(&single_mvt.title, Some("Wagner"));
        assert_eq!(cleaned_single, "Siegfried Idyll");
        assert_eq!(extract_current_movement(&single_mvt, &cleaned_single), None);
    }

    #[test]
    fn ai_composition_cache_key_is_movement_scoped_and_preserves_single_movement_legacy_key() {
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
            ai_depth: None,
            ai_custom_prompt: None,
        };
        let mvt1_combined_only = ContextLookupRequest {
            movement: Some(mvt1.title.clone()),
            ..mvt1.clone()
        };
        let mvt2 = ContextLookupRequest {
            title: "Bruckner: Symphonies Nos. 1 - 9 - Symphony No. 1 in C Minor: II. Adagio (1877 Linz Version)".to_string(),
            movement: Some("II. Adagio".to_string()),
            ..mvt1.clone()
        };

        let mvt1_key = build_ai_composition_cache_key(&mvt1);
        let mvt1_combined_key = build_ai_composition_cache_key(&mvt1_combined_only);
        let mvt2_key = build_ai_composition_cache_key(&mvt2);

        // Separate WORK+MOVEMENT tags and combined TITLE produce the same movement cache key.
        assert_eq!(mvt1_key, mvt1_combined_key);
        // Different movements cache independently so each movement gets its own focused analysis.
        assert_ne!(mvt1_key, mvt2_key);
        assert!(mvt1_key.ends_with(":mvt:i-allegro"));
        assert!(mvt2_key.ends_with(":mvt:ii-adagio"));
        assert!(mvt1_key.starts_with("ai:composition:"));
        assert!(!mvt1_key.contains(":detailed:"));
        assert!(!mvt1_key.contains(":in_depth:"));

        // Single-movement work keeps the legacy key without `:mvt:`.
        let single = ContextLookupRequest {
            title: "Siegfried Idyll".to_string(),
            composer: Some("Richard Wagner".to_string()),
            catalog: Some("WWV 103".to_string()),
            movement: Some("Siegfried Idyll".to_string()),
            ..mvt1.clone()
        };
        assert_eq!(
            build_ai_composition_cache_key(&single),
            "ai:composition:richard-wagner:wwv-103:siegfried-idyll"
        );

        let detailed_key =
            build_ai_composition_cache_key_for(&mvt1, AiAnalysisDepth::Detailed, "");
        let in_depth_key = build_ai_composition_cache_key_for(&mvt1, AiAnalysisDepth::InDepth, "");
        let custom_key = build_ai_composition_cache_key_for(
            &mvt1,
            AiAnalysisDepth::Detailed,
            "Compare 1877 Linz and 1891 Vienna revisions",
        );
        let custom_key_whitespace = build_ai_composition_cache_key_for(
            &mvt1,
            AiAnalysisDepth::Detailed,
            "  compare   1877 linz and 1891 vienna revisions ",
        );

        assert_ne!(mvt1_key, detailed_key);
        assert_ne!(detailed_key, in_depth_key);
        assert_ne!(detailed_key, custom_key);
        assert_eq!(custom_key, custom_key_whitespace);
        assert!(detailed_key.starts_with("ai:composition:detailed:"));
        assert!(in_depth_key.starts_with("ai:composition:in_depth:"));
    }

    #[test]
    fn movement_prompts_focus_on_current_movement_not_other_movements() {
        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Symphony No. 40 in G minor, K. 550: II. Andante".to_string(),
            composer: Some("Wolfgang Amadeus Mozart".to_string()),
            catalog: Some("K. 550".to_string()),
            movement: Some("II. Andante".to_string()),
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Ai,
            cache_only: false,
            ai_depth: Some(AiAnalysisDepth::Detailed),
            ai_custom_prompt: None,
        };
        let sys = build_composition_system_prompt(AiAnalysisDepth::Detailed, true, "");
        assert!(sys.contains("Center your musical analysis squarely on THIS current movement/track"));
        assert!(sys.contains("do NOT give detailed descriptions"));

        let usr = build_composition_user_prompt(
            &req,
            "Symphony No. 40 in G minor, K. 550",
            Some("II. Andante"),
            AiAnalysisDepth::Detailed,
        );
        assert!(usr.contains("Current movement / track (PRIMARY FOCUS): II. Andante"));
        assert!(usr.contains("Structural Walkthrough"));
        assert!(!usr.contains("Movement-by-Movement Guide"));

        let sys_whole = build_composition_system_prompt(AiAnalysisDepth::Detailed, false, "");
        assert!(!sys_whole.contains("Movement focus:"));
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

        let note = parse_structured_composition_note(
            fenced,
            "Fallback",
            depth_spec(AiAnalysisDepth::Concise, false),
        )
        .expect("parse");
        assert_eq!(note.title, "Symphony No. 1 in C minor, WAB 101");
        assert_eq!(note.facts.len(), 5);
        assert!(note.sections.is_empty());
        assert!(note.form_and_tonality.contains("C minor"));
        assert!(note.themes.contains("march-like"));
        assert!(note.historical_background.contains("saucy little maid"));
        assert_eq!(
            format_labeled_section("Themes", "Themes: Bold motif"),
            "Themes: Bold motif"
        );
    }

    #[test]
    fn parse_structured_composition_note_parses_sections_for_detailed_and_in_depth() {
        let detailed_json = json!({
            "title": "Symphony No. 9 in D minor, Op. 125",
            "subtitle": "Choral symphony in D minor by Ludwig van Beethoven (1822–1824)",
            "facts": [
                {"label": "Form", "value": "Four-movement choral symphony"},
                {"label": "Key / Tonality", "value": "D minor to D major"},
                {"label": "Composed", "value": "1822–1824"},
                {"label": "Instrumentation", "value": "Large orchestra, SATB soloists, chorus"},
                {"label": "Premiere", "value": "7 May 1824, Vienna"},
                {"label": "Dedication", "value": "King Frederick William III of Prussia"}
            ],
            "formAndTonality": "Expansive four-movement plan placing the Scherzo second and the Adagio third before the choral finale.",
            "themes": "Opens from an ambiguous open fifth into a jagged D minor unison theme, culminating in the Ode to Joy melody.",
            "historicalBackground": "Commissioned by the Philharmonic Society of London and premiered in Vienna to rapturous acclaim.",
            "sections": [
                {
                    "title": "**Movement-by-Movement Guide**",
                    "content": "I. Allegro ma non troppo establishes cosmic tension.\n\nII. Molto vivace transforms the scherzo into a driving fugato."
                },
                {
                    "title": "## Orchestration & Texture",
                    "content": "Adds contrabassoon, four horns, Turkish percussion, and vocal forces in the finale."
                }
            ]
        })
        .to_string();

        let note = parse_structured_composition_note(
            &detailed_json,
            "Fallback",
            depth_spec(AiAnalysisDepth::Detailed, false),
        )
        .expect("parse detailed");
        assert_eq!(note.facts.len(), 6);
        assert_eq!(note.sections.len(), 2);
        assert_eq!(note.sections[0].title, "Movement-by-Movement Guide");
        assert_eq!(note.sections[1].title, "Orchestration & Texture");
        assert!(note.sections[0].content.contains("Molto vivace"));
    }

    #[test]
    fn build_gemini_request_body_includes_sections_schema_only_when_requested() {
        let settings = AiNotesSettings::default();
        let concise_body = build_gemini_request_body(
            &settings,
            "sys",
            "usr",
            true,
            false,
            None,
            GeminiThinkingMode::None,
            500,
        );
        let detailed_body = build_gemini_request_body(
            &settings,
            "sys",
            "usr",
            true,
            true,
            None,
            GeminiThinkingMode::None,
            1800,
        );

        assert!(concise_body["generationConfig"]["responseSchema"]["properties"]["sections"].is_null());
        assert!(detailed_body["generationConfig"]["responseSchema"]["properties"]["sections"].is_object());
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
            vec![
                GeminiThinkingMode::BudgetZero,
                GeminiThinkingMode::BudgetMinimal,
                GeminiThinkingMode::None
            ]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-2.5-pro", true),
            vec![GeminiThinkingMode::BudgetMinimal, GeminiThinkingMode::None]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-4-hydrogen", true),
            vec![GeminiThinkingMode::LevelLow, GeminiThinkingMode::None]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-3.5-flash-lite", true),
            vec![
                GeminiThinkingMode::LevelMinimal,
                GeminiThinkingMode::LevelLow,
                GeminiThinkingMode::BudgetZero,
                GeminiThinkingMode::None
            ]
        );
        assert_eq!(
            thinking_attempt_sequence("gemini-4-hydrogen", false),
            vec![GeminiThinkingMode::None]
        );
    }

    #[test]
    fn effective_max_output_tokens_adds_thinking_headroom_when_active() {
        assert_eq!(
            effective_max_output_tokens("gemini-2.5-flash", 500, GeminiThinkingMode::BudgetZero),
            500
        );
        assert_eq!(
            effective_max_output_tokens("gemini-4-hydrogen", 500, GeminiThinkingMode::LevelLow),
            3572
        );
        assert_eq!(
            effective_max_output_tokens("gemini-4-hydrogen", 128, GeminiThinkingMode::LevelLow),
            3200
        );
        assert_eq!(
            effective_max_output_tokens("gemini-4-hydrogen", 500, GeminiThinkingMode::None),
            8692
        );
        assert_eq!(
            effective_max_output_tokens("gemini-2.0-flash", 500, GeminiThinkingMode::None),
            500
        );
    }

    #[test]
    fn inspect_gemini_response_detects_max_tokens_exhausted_by_thinking() {
        let raw = json!({
            "candidates": [{
                "content": { "role": "model" },
                "finishReason": "MAX_TOKENS"
            }],
            "usageMetadata": {
                "thoughtsTokenCount": 500
            }
        })
        .to_string();

        assert_eq!(
            inspect_gemini_response(&raw, true).expect("inspect"),
            GeminiResponseOutcome::TruncatedMaxTokens {
                thoughts_tokens: Some(500),
                has_partial_text: false,
            }
        );

        let err = extract_gemini_response_text(&raw).expect_err("should report max tokens");
        assert!(err.contains("thinking used 500 tokens"));
    }

    #[test]
    fn inspect_gemini_response_detects_truncated_structured_json() {
        let raw = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "text": "{\"title\":\"Mass in B Minor\",\"formAndTona" }]
                },
                "finishReason": "MAX_TOKENS"
            }],
            "usageMetadata": {
                "thoughtsTokenCount": 420
            }
        })
        .to_string();

        assert_eq!(
            inspect_gemini_response(&raw, true).expect("inspect"),
            GeminiResponseOutcome::TruncatedMaxTokens {
                thoughts_tokens: Some(420),
                has_partial_text: true,
            }
        );
    }

    #[test]
    fn inspect_gemini_response_surfaces_prompt_block_reason() {
        let raw = json!({
            "candidates": [],
            "promptFeedback": {
                "blockReason": "SAFETY"
            }
        })
        .to_string();

        assert_eq!(
            inspect_gemini_response(&raw, true).expect("inspect"),
            GeminiResponseOutcome::Empty("Gemini blocked the request (SAFETY).".to_string())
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

    #[test]
    fn legacy_ai_notes_settings_json_defaults_to_api_and_antigravity_cli() {
        let legacy = json!({
            "mode": "prefer_ai",
            "trigger": "auto",
            "provider": "gemini",
            "model": "gemini-2.5-flash",
            "apiBaseUrl": "https://generativelanguage.googleapis.com/v1beta",
            "detailLevel": "detailed",
            "maxOutputTokens": 1800,
            "temperature": 0.3,
            "disableThinking": true,
            "customPrompt": ""
        });
        let settings: AiNotesSettings = serde_json::from_value(legacy).expect("deserialize legacy");
        assert_eq!(settings.transport, AiNotesTransport::Api);
        assert_eq!(settings.cli_provider, aria_domain::AiCliProvider::Antigravity);
        assert!(settings.cli_binary_path.is_empty());
        assert!(settings.cli_model.is_empty());
    }

    #[test]
    fn format_ai_source_label_reflects_transport_and_cli_model() {
        let mut settings = AiNotesSettings {
            transport: AiNotesTransport::Cli,
            cli_model: String::new(),
            ..Default::default()
        };
        assert_eq!(
            format_ai_source_label(&settings, None, AiAnalysisDepth::Concise, false),
            "Antigravity CLI"
        );
        settings.cli_model = "gemini-4-hydrogen-low".to_string();
        assert_eq!(
            format_ai_source_label(&settings, None, AiAnalysisDepth::Detailed, true),
            "Antigravity CLI (gemini-4-hydrogen-low) • Detailed • Custom prompt"
        );
    }

    #[test]
    fn parse_structured_composition_note_extracts_json_from_surrounding_prose() {
        let wrapped = r#"Here are the requested notes:
{"title":"Nocturne in E-flat major, Op. 9 No. 2","formAndTonality":"Rounded binary form in E-flat major.","themes":"Bel canto cantabile melody over waltz-like accompaniment.","historicalBackground":"Composed by Chopin around 1830–1832."}
Hope this helps!"#;
        let note = parse_structured_composition_note(
            wrapped,
            "Fallback",
            depth_spec(AiAnalysisDepth::Concise, false),
        )
        .expect("parse wrapped json");
        assert_eq!(note.title, "Nocturne in E-flat major, Op. 9 No. 2");
        assert!(note.form_and_tonality.contains("E-flat major"));
    }

    #[tokio::test]
    #[ignore = "Requires locally installed and authenticated Antigravity CLI (agy)"]
    async fn live_antigravity_cli_smoke_test() {
        let resolved = ai_cli::resolve_cli_binary_for(aria_domain::AiCliProvider::Antigravity, "");
        assert!(
            resolved.is_some(),
            "Expected Antigravity CLI (agy) to be auto-detected"
        );

        let settings = AiNotesSettings {
            mode: aria_domain::AiNotesMode::PreferAi,
            transport: AiNotesTransport::Cli,
            cli_provider: aria_domain::AiCliProvider::Antigravity,
            cli_model: "gemini-4-hydrogen-low".to_string(),
            detail_level: AiAnalysisDepth::Concise,
            ..Default::default()
        };

        let models = ai_cli::list_cli_models(&settings)
            .await
            .expect("list_cli_models via agy");
        assert!(!models.is_empty(), "Expected non-empty agy models list");

        let conn_msg = ai_cli::test_cli_connection(&settings)
            .await
            .expect("test_cli_connection via agy");
        assert!(conn_msg.contains("Connected via Antigravity CLI"));

        let db_path = std::env::temp_dir().join(format!(
            "aria-agy-smoke-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&db_path);
        let db = AppDatabase::at(&db_path).expect("temp db");
        let client = Client::new();
        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Symphony No. 5 in C minor".to_string(),
            composer: Some("Ludwig van Beethoven".to_string()),
            catalog: Some("Op. 67".to_string()),
            movement: Some("I. Allegro con brio".to_string()),
            album: None,
            musicbrainz_id: None,
            force_refresh: true,
            source_mode: ContextSourceMode::Ai,
            cache_only: false,
            ai_depth: Some(AiAnalysisDepth::Concise),
            ai_custom_prompt: None,
        };

        let note = fetch_ai_composition_notes(&client, &db, &settings, &req)
            .await
            .expect("fetch_ai_composition_notes via agy");
        assert!(note.found, "Expected structured note to be found");
        assert!(note.is_ai_generated);
        assert!(note.source_label.starts_with("Antigravity CLI"));
        assert!(
            note.summary
                .as_deref()
                .is_some_and(|s| s.contains("Form & Tonality:") && s.contains("Themes:")),
            "Unexpected summary: {:?}",
            note.summary
        );

        let _ = std::fs::remove_file(&db_path);
    }
}
