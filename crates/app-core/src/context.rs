//! Background context lookup service for classical works and artists.
//!
//! Resolves notes and structured metadata using a layered pipeline:
//! 1. SQLite cache (`context_notes_cache`)
//! 2. MusicBrainz API (Work / Artist search or direct MBID lookup, with URL relations)
//! 3. Wikidata API (QID -> English Wikipedia title bridge)
//! 4. English Wikipedia MediaWiki API (full plain-text article with sections, short description, thumbnail, canonical URL)

use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use aria_domain::{
    log_diagnostic, AiModelOption, AiNotesSettings, ContextArticleSection, ContextEntityKind,
    ContextExternalLink, ContextFact, ContextLookupRequest, ContextNotesResponse,
    ContextSourceMode, DiagnosticLogLevel, DiagnosticSubsystem,
};
use aria_storage::AppDatabase;
use chrono::{DateTime, Utc};
use deunicode::deunicode;
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::{watch, Mutex};
use url::Url;

const USER_AGENT: &str = "AriaClassicalPlayer/0.7.1 (https://github.com/aria-player/aria)";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const MUSICBRAINZ_MIN_INTERVAL: Duration = Duration::from_millis(1050);
const FOUND_CACHE_TTL_DAYS: i64 = 30;
const NOT_FOUND_CACHE_TTL_HOURS: i64 = 24;
const CONTEXT_CACHE_VERSION: u8 = 2;
const MAX_THUMBNAIL_BYTES: usize = 256 * 1024;
pub const CONTEXT_CANCELLED_ERROR: &str = "Context lookup cancelled.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextCancelSlot {
    Composition,
    Artist,
    All,
}

struct ActiveLookupHandle {
    generation: u64,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct ActiveLookupSlots {
    next_generation: u64,
    composition: Option<ActiveLookupHandle>,
    artist: Option<ActiveLookupHandle>,
}

struct SlotGuard {
    slots: Arc<StdMutex<ActiveLookupSlots>>,
    is_composition: bool,
    generation: u64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slots.lock() {
            let slot = if self.is_composition {
                &mut guard.composition
            } else {
                &mut guard.artist
            };
            if slot
                .as_ref()
                .is_some_and(|h| h.generation == self.generation)
            {
                *slot = None;
            }
        }
    }
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    // Sender dropped without signalling; keep pending so normal completion wins.
    std::future::pending::<()>().await;
}

#[derive(Clone)]
pub struct ContextService {
    client: Client,
    database: AppDatabase,
    mb_last_request: Arc<Mutex<Option<Instant>>>,
    active_slots: Arc<StdMutex<ActiveLookupSlots>>,
}

impl ContextService {
    pub fn new(database: AppDatabase) -> Self {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .unwrap_or_else(|err| {
                log_diagnostic(
                    DiagnosticSubsystem::General,
                    DiagnosticLogLevel::Warn,
                    format!(
                        "ContextService reqwest client builder failed; using default client: {err}"
                    ),
                    None,
                );
                Client::new()
            });

        Self {
            client,
            database,
            mb_last_request: Arc::new(Mutex::new(None)),
            active_slots: Arc::new(StdMutex::new(ActiveLookupSlots::default())),
        }
    }

    fn begin_slot(&self, is_composition: bool) -> (watch::Receiver<bool>, SlotGuard) {
        let (tx, rx) = watch::channel(false);
        let generation = {
            let mut guard = self
                .active_slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.next_generation = guard.next_generation.wrapping_add(1);
            let generation = guard.next_generation;
            let slot = if is_composition {
                &mut guard.composition
            } else {
                &mut guard.artist
            };
            if let Some(previous) = slot.replace(ActiveLookupHandle {
                generation,
                cancel_tx: tx,
            }) {
                let _ = previous.cancel_tx.send(true);
            }
            generation
        };
        (
            rx,
            SlotGuard {
                slots: Arc::clone(&self.active_slots),
                is_composition,
                generation,
            },
        )
    }

    pub fn cancel_in_flight(&self, slot: ContextCancelSlot) {
        let mut guard = self
            .active_slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            slot,
            ContextCancelSlot::Composition | ContextCancelSlot::All
        ) {
            if let Some(prev) = guard.composition.take() {
                let _ = prev.cancel_tx.send(true);
            }
        }
        if matches!(slot, ContextCancelSlot::Artist | ContextCancelSlot::All) {
            if let Some(prev) = guard.artist.take() {
                let _ = prev.cancel_tx.send(true);
            }
        }
    }

    pub async fn fetch_notes(
        &self,
        request: ContextLookupRequest,
        ai_settings: &AiNotesSettings,
    ) -> Result<ContextNotesResponse, String> {
        let is_composition = request.kind.is_composition();
        let title_for_log = request.title.trim().to_string();
        let (mut cancel_rx, _guard) = self.begin_slot(is_composition);

        tokio::select! {
            biased;
            _ = wait_for_cancel(&mut cancel_rx) => {
                log_diagnostic(
                    DiagnosticSubsystem::General,
                    DiagnosticLogLevel::Debug,
                    format!(
                        "Cancelled in-flight {} context lookup for '{}'",
                        if is_composition { "composition" } else { "artist" },
                        title_for_log
                    ),
                    None,
                );
                Err(CONTEXT_CANCELLED_ERROR.to_string())
            }
            res = self.fetch_notes_inner(request, ai_settings) => res,
        }
    }

    async fn fetch_notes_inner(
        &self,
        request: ContextLookupRequest,
        ai_settings: &AiNotesSettings,
    ) -> Result<ContextNotesResponse, String> {
        let trimmed_title = request.title.trim();
        if trimmed_title.is_empty() {
            return Err("Context lookup requires a non-empty title.".to_string());
        }

        // Artist/composer/conductor/ensemble/soloist always rely on Wikipedia + MusicBrainz.
        if request.kind.is_composition() && request.source_mode == ContextSourceMode::Ai {
            return crate::ai_context::fetch_ai_composition_notes(
                &self.client,
                &self.database,
                ai_settings,
                &request,
            )
            .await;
        }

        let cache_key = build_cache_key(&request);
        let mut stale_cached_fallback: Option<ContextNotesResponse> = None;

        if !request.force_refresh {
            if let Some(mut cached) = self.load_cached_note_async(&cache_key).await {
                let has_explicit_mbid = request
                    .musicbrainz_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
                let cache_matches_entity = if !cached.found || has_explicit_mbid {
                    true
                } else if request.kind.is_composition() {
                    is_valid_composition_article(
                        &request,
                        &cached.title,
                        cached.subtitle.as_deref(),
                        cached.summary.as_deref().unwrap_or_default(),
                    )
                } else {
                    is_artist_name_compatible(&request.title, &cached.title, request.kind)
                };
                if is_cache_fresh(&cached) && cache_matches_entity {
                    if has_current_wiki_payload(&cached) {
                        if let Some(remote_thumb) = cached
                            .thumbnail_url
                            .as_deref()
                            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                            .map(str::to_string)
                        {
                            cached.thumbnail_url =
                                self.fetch_thumbnail_data_uri(&remote_thumb).await;
                            let _ = self.save_cached_note_async(&cache_key, &cached).await;
                        }
                        return Ok(cached);
                    }
                    stale_cached_fallback = Some(cached);
                }
            }
        }

        let mut mb_succeeded = false;
        let mut mb_error: Option<String> = None;

        let mb_info = if request.kind.is_composition() {
            match self.lookup_musicbrainz_work(&request).await {
                Ok(info) => {
                    mb_succeeded = true;
                    info
                }
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!(
                            "Context MusicBrainz work lookup failed for '{}': {err}",
                            trimmed_title
                        ),
                        None,
                    );
                    mb_error = Some(err);
                    None
                }
            }
        } else {
            match self.lookup_musicbrainz_artist(&request).await {
                Ok(info) => {
                    mb_succeeded = true;
                    info
                }
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!(
                            "Context MusicBrainz artist lookup failed for '{}': {err}",
                            trimmed_title
                        ),
                        None,
                    );
                    mb_error = Some(err);
                    None
                }
            }
        };

        let mut wiki_title = mb_info.as_ref().and_then(|mb| mb.wikipedia_title.clone());
        let mut wikidata_description: Option<String> = None;

        if wiki_title.is_none() {
            if let Some(qid) = mb_info.as_ref().and_then(|mb| mb.wikidata_qid.as_deref()) {
                match self.resolve_wikidata_enwiki(qid).await {
                    Ok((title, desc)) => {
                        wiki_title = title;
                        wikidata_description = desc;
                    }
                    Err(err) => {
                        log_diagnostic(
                            DiagnosticSubsystem::General,
                            DiagnosticLogLevel::Warn,
                            format!("Context Wikidata lookup failed for {qid}: {err}"),
                            None,
                        );
                    }
                }
            }
        }

        let mut wiki_succeeded = false;
        let mut wiki_error: Option<String> = None;
        let mut wiki_article: Option<WikipediaArticle> = None;
        let mut tried_wiki_titles: Vec<String> = Vec::new();

        if let Some(ref title) = wiki_title {
            tried_wiki_titles.push(title.clone());
            match self.fetch_wikipedia_article(title).await {
                Ok(article) => {
                    wiki_succeeded = true;
                    wiki_article = article.filter(|a| {
                        !request.kind.is_composition()
                            || is_valid_composition_article(
                                &request,
                                &a.title,
                                a.description.as_deref(),
                                &a.extract,
                            )
                    });
                }
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!("Context Wikipedia article fetch failed for '{title}': {err}"),
                        None,
                    );
                    wiki_error = Some(err);
                }
            }
        }

        if wiki_article.is_none() && request.kind.is_composition() {
            let composer_surname = request.composer.as_deref().and_then(extract_surname);
            let cleaned = clean_composition_title_with_composer(
                &request.title,
                composer_surname.as_deref(),
            );
            if let Some(canonical_title) =
                canonical_numbered_work_wiki_title(&cleaned, composer_surname.as_deref())
            {
                let already_tried = tried_wiki_titles
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(&canonical_title));
                if !already_tried {
                    tried_wiki_titles.push(canonical_title.clone());
                    match self.fetch_wikipedia_article(&canonical_title).await {
                        Ok(Some(article)) => {
                            wiki_succeeded = true;
                            if is_valid_composition_article(
                                &request,
                                &article.title,
                                article.description.as_deref(),
                                &article.extract,
                            ) {
                                wiki_article = Some(article);
                            }
                        }
                        Ok(None) => {
                            wiki_succeeded = true;
                        }
                        Err(err) => {
                            log_diagnostic(
                                DiagnosticSubsystem::General,
                                DiagnosticLogLevel::Warn,
                                format!(
                                    "Context Wikipedia canonical lookup failed for '{canonical_title}': {err}"
                                ),
                                None,
                            );
                            wiki_error = Some(err);
                        }
                    }
                }
            }
        }

        if wiki_article.is_none() && !request.kind.is_composition() {
            let normalized_name = normalize_artist_name(&request.title);
            let already_tried = tried_wiki_titles
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&normalized_name));
            if !normalized_name.is_empty() && !already_tried {
                tried_wiki_titles.push(normalized_name.clone());
                match self.fetch_wikipedia_article(&normalized_name).await {
                    Ok(Some(article)) => {
                        wiki_succeeded = true;
                        if is_valid_direct_artist_article(&request, &article) {
                            wiki_article = Some(article);
                        }
                    }
                    Ok(None) => {
                        wiki_succeeded = true;
                    }
                    Err(err) => {
                        log_diagnostic(
                            DiagnosticSubsystem::General,
                            DiagnosticLogLevel::Warn,
                            format!(
                                "Context Wikipedia direct lookup failed for '{}': {err}",
                                normalized_name
                            ),
                            None,
                        );
                        wiki_error = Some(err);
                    }
                }
            }
        }

        if wiki_article.is_none() {
            match self.search_wikipedia_title(&request).await {
                Ok(Some(found_title)) => {
                    wiki_succeeded = true;
                    let already_tried = tried_wiki_titles
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(&found_title));
                    if !already_tried {
                        match self.fetch_wikipedia_article(&found_title).await {
                            Ok(article) => {
                                wiki_succeeded = true;
                                wiki_article = article.filter(|a| {
                                    !request.kind.is_composition()
                                        || is_valid_composition_article(
                                            &request,
                                            &a.title,
                                            a.description.as_deref(),
                                            &a.extract,
                                        )
                                });
                            }
                            Err(err) => {
                                log_diagnostic(
                                    DiagnosticSubsystem::General,
                                    DiagnosticLogLevel::Warn,
                                    format!(
                                        "Context Wikipedia article fetch failed for '{found_title}': {err}"
                                    ),
                                    None,
                                );
                                wiki_error = Some(err);
                            }
                        }
                    }
                }
                Ok(None) => {
                    wiki_succeeded = true;
                }
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!(
                            "Context Wikipedia search failed for '{}': {err}",
                            trimmed_title
                        ),
                        None,
                    );
                    wiki_error = Some(err);
                }
            }
        }

        let response = assemble_context_response(
            &request,
            cache_key.clone(),
            mb_info,
            wikidata_description,
            wiki_article,
        );

        let (mut response, should_cache) = finalize_context_lookup(
            response,
            stale_cached_fallback,
            mb_succeeded,
            mb_error.as_deref(),
            wiki_succeeded,
            wiki_error.as_deref(),
        )?;

        if let Some(remote_thumb) = response
            .thumbnail_url
            .as_deref()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(str::to_string)
        {
            response.thumbnail_url = self.fetch_thumbnail_data_uri(&remote_thumb).await;
        }

        if should_cache {
            if let Err(err) = self.save_cached_note_async(&cache_key, &response).await {
                log_diagnostic(
                    DiagnosticSubsystem::General,
                    DiagnosticLogLevel::Warn,
                    format!("Failed to cache context note '{cache_key}': {err}"),
                    None,
                );
            }
        }

        Ok(response)
    }

    async fn load_cached_note_async(&self, cache_key: &str) -> Option<ContextNotesResponse> {
        let database = self.database.clone();
        let key = cache_key.to_string();
        tokio::task::spawn_blocking(move || database.get_cached_context_note(&key).ok().flatten())
            .await
            .ok()
            .flatten()
    }

    async fn save_cached_note_async(
        &self,
        cache_key: &str,
        response: &ContextNotesResponse,
    ) -> Result<(), String> {
        let database = self.database.clone();
        let key = cache_key.to_string();
        let response = response.clone();
        tokio::task::spawn_blocking(move || {
            database
                .save_cached_context_note(&key, &response)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn list_ai_models(
        &self,
        ai_settings: &AiNotesSettings,
        override_api_key: Option<&str>,
    ) -> Result<Vec<AiModelOption>, String> {
        crate::ai_context::list_gemini_models(
            &self.client,
            &self.database,
            ai_settings,
            override_api_key,
        )
        .await
    }

    pub async fn test_ai_connection(
        &self,
        ai_settings: &AiNotesSettings,
        override_api_key: Option<&str>,
    ) -> Result<String, String> {
        crate::ai_context::test_gemini_connection(
            &self.client,
            &self.database,
            ai_settings,
            override_api_key,
        )
        .await
    }

    async fn fetch_thumbnail_data_uri(&self, url: &str) -> Option<String> {
        let parsed = Url::parse(url).ok()?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" {
            return None;
        }

        let response = self
            .client
            .get(parsed)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .filter(|s| s.starts_with("image/"))
            .unwrap_or("image/jpeg")
            .to_string();

        let bytes = response.bytes().await.ok()?;
        if bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
            return None;
        }

        Some(format!(
            "data:{content_type};base64,{}",
            encode_base64(&bytes)
        ))
    }

    async fn throttle_musicbrainz(&self) {
        let mut guard = self.mb_last_request.lock().await;
        if let Some(last) = *guard {
            let elapsed = last.elapsed();
            if elapsed < MUSICBRAINZ_MIN_INTERVAL {
                tokio::time::sleep(MUSICBRAINZ_MIN_INTERVAL - elapsed).await;
            }
        }
        *guard = Some(Instant::now());
    }

    async fn mb_get_json<T: for<'de> Deserialize<'de>>(&self, url: Url) -> Result<T, String> {
        self.throttle_musicbrainz().await;
        let response = self
            .client
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("MusicBrainz HTTP error: {e}"))?;

        if !response.status().is_success() {
            return Err(format!("MusicBrainz returned status {}", response.status()));
        }

        response
            .json::<T>()
            .await
            .map_err(|e| format!("MusicBrainz JSON decode error: {e}"))
    }

    async fn lookup_musicbrainz_work(
        &self,
        request: &ContextLookupRequest,
    ) -> Result<Option<MusicBrainzEntityInfo>, String> {
        if let Some(id) = request
            .musicbrainz_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut url = Url::parse(&format!("https://musicbrainz.org/ws/2/work/{id}"))
                .map_err(|e| e.to_string())?;
            url.query_pairs_mut()
                .append_pair("inc", "url-rels+artist-rels")
                .append_pair("fmt", "json");

            match self.mb_get_json::<MbWorkDetail>(url).await {
                Ok(detail) => return Ok(Some(extract_mb_work_info(detail))),
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!(
                            "MusicBrainz direct work MBID '{id}' lookup failed ({err}); falling back to search"
                        ),
                        None,
                    );
                }
            }
        }

        let composer_surname = request
            .composer
            .as_deref()
            .and_then(extract_surname)
            .unwrap_or_default();
        let cleaned = clean_composition_title_with_composer(
            &request.title,
            (!composer_surname.is_empty()).then_some(composer_surname.as_str()),
        );
        if escape_lucene(&cleaned).is_empty() {
            return Ok(None);
        }
        let cleaned_catalog = request
            .catalog
            .as_deref()
            .map(clean_catalog_for_lookup)
            .filter(|s| !s.is_empty());
        let catalog = cleaned_catalog.as_deref();

        let strict_query = build_mb_work_query(&cleaned, catalog, &composer_surname);
        let mut candidates = self.search_mb_works(&strict_query).await?;

        if candidates.is_empty() && (!composer_surname.is_empty() || catalog.is_some()) {
            let fallback_query = build_mb_work_fallback_query(&cleaned, catalog, &composer_surname);
            if !fallback_query.is_empty() && fallback_query != strict_query {
                candidates = self.search_mb_works(&fallback_query).await?;
            }
        }

        let Some(mbid) = select_best_mb_work(&candidates, &cleaned, catalog, &composer_surname)
            .map(|w| w.id.clone())
        else {
            return Ok(None);
        };

        let mut url = Url::parse(&format!("https://musicbrainz.org/ws/2/work/{mbid}"))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("inc", "url-rels+artist-rels")
            .append_pair("fmt", "json");

        let detail: MbWorkDetail = self.mb_get_json(url).await?;
        Ok(Some(extract_mb_work_info(detail)))
    }

    async fn search_mb_works(&self, query: &str) -> Result<Vec<MbWorkSearchHit>, String> {
        let mut url = Url::parse("https://musicbrainz.org/ws/2/work").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("limit", "5")
            .append_pair("fmt", "json");

        let resp: MbWorkSearchResponse = self.mb_get_json(url).await?;
        Ok(resp.works)
    }

    async fn lookup_musicbrainz_artist(
        &self,
        request: &ContextLookupRequest,
    ) -> Result<Option<MusicBrainzEntityInfo>, String> {
        if let Some(id) = request
            .musicbrainz_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut url = Url::parse(&format!("https://musicbrainz.org/ws/2/artist/{id}"))
                .map_err(|e| e.to_string())?;
            url.query_pairs_mut()
                .append_pair("inc", "url-rels")
                .append_pair("fmt", "json");

            match self.mb_get_json::<MbArtistDetail>(url).await {
                Ok(detail) => return Ok(Some(extract_mb_artist_info(detail))),
                Err(err) => {
                    log_diagnostic(
                        DiagnosticSubsystem::General,
                        DiagnosticLogLevel::Warn,
                        format!(
                            "MusicBrainz direct artist MBID '{id}' lookup failed ({err}); falling back to search"
                        ),
                        None,
                    );
                }
            }
        }

        let normalized_name = normalize_artist_name(&request.title);
        let escaped = escape_lucene(&normalized_name);
        if escaped.is_empty() {
            return Ok(None);
        }
        let query = format!("artist:\"{escaped}\"");
        let mut url =
            Url::parse("https://musicbrainz.org/ws/2/artist").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("query", &query)
            .append_pair("limit", "10")
            .append_pair("fmt", "json");

        let resp: MbArtistSearchResponse = self.mb_get_json(url).await?;
        let Some(mbid) = select_best_mb_artist(&resp.artists, &normalized_name, request.kind)
            .map(|a| a.id.clone())
        else {
            return Ok(None);
        };

        let mut url = Url::parse(&format!("https://musicbrainz.org/ws/2/artist/{mbid}"))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("inc", "url-rels")
            .append_pair("fmt", "json");

        let detail: MbArtistDetail = self.mb_get_json(url).await?;
        Ok(Some(extract_mb_artist_info(detail)))
    }

    async fn resolve_wikidata_enwiki(
        &self,
        qid: &str,
    ) -> Result<(Option<String>, Option<String>), String> {
        let mut url =
            Url::parse("https://www.wikidata.org/w/api.php").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("action", "wbgetentities")
            .append_pair("ids", qid)
            .append_pair("props", "sitelinks|descriptions")
            .append_pair("sitefilter", "enwiki")
            .append_pair("languages", "en")
            .append_pair("format", "json");

        let response = self
            .client
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Wikidata HTTP error: {e}"))?;

        if !response.status().is_success() {
            return Err(format!("Wikidata returned status {}", response.status()));
        }

        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| format!("Wikidata JSON error: {e}"))?;

        Ok(parse_wikidata_enwiki_response(&body, qid))
    }

    async fn search_wikipedia_title(
        &self,
        request: &ContextLookupRequest,
    ) -> Result<Option<String>, String> {
        let primary_query = build_wikipedia_search_query(request);
        if primary_query.trim().is_empty() {
            return Ok(None);
        }
        if let Some(title) = self.query_wikipedia_search(&primary_query, request).await? {
            return Ok(Some(title));
        }

        if request.kind.is_composition() {
            let surname = request.composer.as_deref().and_then(extract_surname);
            let cleaned =
                clean_composition_title_with_composer(&request.title, surname.as_deref());
            if let Some(concise_query) =
                concise_numbered_work_search_query(&cleaned, surname.as_deref())
            {
                if concise_query.to_lowercase() != primary_query.to_lowercase() {
                    if let Some(title) =
                        self.query_wikipedia_search(&concise_query, request).await?
                    {
                        return Ok(Some(title));
                    }
                }
            }
            if let Some(catalog) = request
                .catalog
                .as_deref()
                .map(clean_catalog_for_lookup)
                .filter(|s| !s.is_empty())
            {
                if let Some(surname) = surname {
                    let catalog_query = format!("{surname} {catalog}");
                    if catalog_query.to_lowercase() != primary_query.to_lowercase() {
                        if let Some(title) =
                            self.query_wikipedia_search(&catalog_query, request).await?
                        {
                            return Ok(Some(title));
                        }
                    }
                }
            }
        }

        Ok(None)
    }

    async fn query_wikipedia_search(
        &self,
        query: &str,
        request: &ContextLookupRequest,
    ) -> Result<Option<String>, String> {
        let mut url =
            Url::parse("https://en.wikipedia.org/w/api.php").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("action", "query")
            .append_pair("list", "search")
            .append_pair("srsearch", query)
            .append_pair("srlimit", "10")
            .append_pair("format", "json")
            .append_pair("formatversion", "2");

        let response = self
            .client
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Wikipedia search HTTP error: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "Wikipedia search returned status {}",
                response.status()
            ));
        }

        let parsed: WikiSearchResponse = response
            .json()
            .await
            .map_err(|e| format!("Wikipedia search JSON error: {e}"))?;

        Ok(select_best_wikipedia_hit(&parsed.query.search, request))
    }

    async fn fetch_wikipedia_article(
        &self,
        title: &str,
    ) -> Result<Option<WikipediaArticle>, String> {
        let mut url =
            Url::parse("https://en.wikipedia.org/w/api.php").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("action", "query")
            .append_pair("prop", "extracts|pageimages|description|info")
            .append_pair("inprop", "url")
            .append_pair("explaintext", "1")
            .append_pair("exsectionformat", "wiki")
            .append_pair("pithumbsize", "240")
            .append_pair("redirects", "1")
            .append_pair("format", "json")
            .append_pair("formatversion", "2")
            .append_pair("titles", title);

        let response = self
            .client
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Wikipedia article HTTP error: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "Wikipedia article returned status {}",
                response.status()
            ));
        }

        let parsed: WikiQueryResponse = response
            .json()
            .await
            .map_err(|e| format!("Wikipedia article JSON error: {e}"))?;

        Ok(extract_wikipedia_article(parsed))
    }
}

#[derive(Debug, Clone)]
struct MusicBrainzEntityInfo {
    title: String,
    subtitle: Option<String>,
    facts: Vec<ContextFact>,
    musicbrainz_url: String,
    wikipedia_title: Option<String>,
    wikidata_qid: Option<String>,
    imslp_url: Option<String>,
}

#[derive(Debug, Clone)]
struct WikipediaArticle {
    title: String,
    description: Option<String>,
    extract: String,
    sections: Vec<ContextArticleSection>,
    thumbnail_url: Option<String>,
    page_url: String,
}

fn assemble_context_response(
    request: &ContextLookupRequest,
    cache_key: String,
    mb_info: Option<MusicBrainzEntityInfo>,
    wikidata_description: Option<String>,
    wiki_article: Option<WikipediaArticle>,
) -> ContextNotesResponse {
    let has_wiki = wiki_article.is_some();
    let has_mb = mb_info.is_some();

    let source_label = match (has_wiki, has_mb) {
        (true, true) => "Wikipedia + MusicBrainz",
        (true, false) => "Wikipedia",
        (false, true) => "MusicBrainz",
        (false, false) => "Wikipedia / MusicBrainz",
    }
    .to_string();

    let title = wiki_article
        .as_ref()
        .map(|w| w.title.clone())
        .or_else(|| mb_info.as_ref().map(|m| m.title.clone()))
        .unwrap_or_else(|| {
            if request.kind.is_composition() {
                clean_composition_title(&request.title)
            } else {
                request.title.trim().to_string()
            }
        });

    let subtitle = wiki_article
        .as_ref()
        .and_then(|w| w.description.clone())
        .or(wikidata_description)
        .or_else(|| mb_info.as_ref().and_then(|m| m.subtitle.clone()));

    let summary = wiki_article
        .as_ref()
        .and_then(|w| (!w.extract.is_empty()).then(|| w.extract.clone()));
    let sections = wiki_article
        .as_ref()
        .map(|w| w.sections.clone())
        .unwrap_or_default();
    let thumbnail_url = wiki_article.as_ref().and_then(|w| w.thumbnail_url.clone());

    let facts = mb_info
        .as_ref()
        .map(|m| m.facts.clone())
        .unwrap_or_default();

    let mut links = Vec::new();
    if let Some(ref wiki) = wiki_article {
        links.push(ContextExternalLink {
            label: "Wikipedia".to_string(),
            url: wiki.page_url.clone(),
        });
    }
    if let Some(ref mb) = mb_info {
        links.push(ContextExternalLink {
            label: "MusicBrainz".to_string(),
            url: mb.musicbrainz_url.clone(),
        });
        if let Some(ref imslp) = mb.imslp_url {
            links.push(ContextExternalLink {
                label: "IMSLP".to_string(),
                url: imslp.clone(),
            });
        }
    }

    let found = summary.is_some() || !sections.is_empty() || !facts.is_empty();

    ContextNotesResponse {
        cache_key,
        kind: request.kind,
        found,
        title,
        subtitle,
        summary,
        sections,
        thumbnail_url,
        facts,
        source_label,
        links,
        fetched_at: Utc::now().to_rfc3339(),
        from_cache: false,
        is_ai_generated: false,
        model_id: None,
        cache_version: CONTEXT_CACHE_VERSION,
    }
}

fn has_current_wiki_payload(note: &ContextNotesResponse) -> bool {
    if !note.found || note.is_ai_generated {
        return true;
    }
    let has_wikipedia_source = note.source_label.contains("Wikipedia")
        || note.links.iter().any(|link| link.label == "Wikipedia");
    if !has_wikipedia_source {
        return true;
    }
    note.cache_version >= CONTEXT_CACHE_VERSION
}

fn finalize_context_lookup(
    response: ContextNotesResponse,
    stale_cached_fallback: Option<ContextNotesResponse>,
    mb_succeeded: bool,
    mb_error: Option<&str>,
    wiki_succeeded: bool,
    wiki_error: Option<&str>,
) -> Result<(ContextNotesResponse, bool), String> {
    let any_source_succeeded = mb_succeeded || wiki_succeeded;
    let any_source_errored = mb_error.is_some() || wiki_error.is_some();

    if response.found {
        // At least one source produced usable info; ignore any failure from the other source.
        return Ok((response, true));
    }

    if let Some(fallback) = stale_cached_fallback {
        return Ok((fallback, false));
    }

    if any_source_succeeded {
        // At least one source succeeded with no results; ignore errors from the other source
        // instead of surfacing an error banner, and skip negative caching if a source errored.
        return Ok((response, !any_source_errored));
    }

    let detail = match (wiki_error, mb_error) {
        (Some(w), Some(m)) => format!("{w}; {m}"),
        (Some(w), None) => w.to_string(),
        (None, Some(m)) => m.to_string(),
        (None, None) => "network error".to_string(),
    };
    Err(format!(
        "Unable to reach Wikipedia or MusicBrainz ({detail}). Check your internet connection and try again."
    ))
}

fn is_cache_fresh(note: &ContextNotesResponse) -> bool {
    let Ok(fetched_at) = DateTime::parse_from_rfc3339(&note.fetched_at) else {
        return false;
    };
    let age = Utc::now().signed_duration_since(fetched_at.with_timezone(&Utc));
    if note.found {
        age < chrono::Duration::days(FOUND_CACHE_TTL_DAYS)
    } else {
        age < chrono::Duration::hours(NOT_FOUND_CACHE_TTL_HOURS)
    }
}

pub fn build_cache_key(request: &ContextLookupRequest) -> String {
    if let Some(mbid) = request
        .musicbrainz_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!(
            "{}:mbid:{}",
            request.kind.as_cache_prefix(),
            mbid.to_lowercase()
        );
    }

    if request.kind.is_composition() {
        let composer = request.composer.as_deref().unwrap_or_default();
        let composer_surname = extract_surname(composer);
        let cleaned =
            clean_composition_title_with_composer(&request.title, composer_surname.as_deref());
        let catalog = request.catalog.as_deref().unwrap_or_default();
        format!(
            "composition:{}:{}:{}",
            fold_key(composer),
            fold_key(catalog),
            fold_key(&cleaned)
        )
    } else {
        let normalized = normalize_artist_name(&request.title);
        format!(
            "{}:{}",
            request.kind.as_cache_prefix(),
            fold_key(&normalized)
        )
    }
}

pub(crate) fn fold_key(input: &str) -> String {
    deunicode(input)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

/// Strips trailing movement indicators (e.g. `: I. Allegro`, ` - 2. Adagio`) from classical track titles
/// so we look up the parent work rather than an individual movement.
pub fn clean_composition_title(raw: &str) -> String {
    clean_composition_title_with_composer(raw, None)
}

pub fn clean_composition_title_with_composer(raw: &str, composer_surname: Option<&str>) -> String {
    static MOVEMENT_SUFFIX_RE: OnceLock<Regex> = OnceLock::new();
    static BOX_SET_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static EDITION_PAREN_RE: OnceLock<Regex> = OnceLock::new();

    let movement_re = MOVEMENT_SUFFIX_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?::\s*|\s+[-–—/]\s+)(?:(?:[IVX]{1,4}|[0-9]{1,2})\.\s+.+|(?:Movement|Mvt\.?|Part)\s+.+)$",
        )
        .expect("valid movement regex")
    });
    let box_set_re = BOX_SET_PREFIX_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:complete|the)\s+)?(?:symphonies|concertos|sonatas|quartets|quintets|suites|works|etudes|preludes|nocturnes|mazurkas|partitas)\b(?:[^-–—]*|\s*[-–—]\s*\d+)*?\s+[-–—]\s+",
        )
        .expect("valid box set regex")
    });
    let edition_re = EDITION_PAREN_RE.get_or_init(|| {
        Regex::new(r"(?i)\s*\([^)]*(?:version|edition|live|remaster|mono|stereo)\b[^)]*\)\s*$")
            .expect("valid edition regex")
    });

    let trimmed = raw.trim();
    let mut current = movement_re.replace(trimmed, "").trim().to_string();

    if let Some(surname) = composer_surname.filter(|s| !s.is_empty()) {
        let lower_surname = fold_key(surname);
        if let Some((prefix, rest)) = current.split_once(':') {
            let prefix_folded = fold_key(prefix);
            if !lower_surname.is_empty()
                && (prefix_folded == lower_surname
                    || prefix_folded.ends_with(&format!("-{lower_surname}")))
                && rest.trim().len() >= 4
            {
                current = rest.trim().to_string();
            }
        }
    }

    let without_box = box_set_re.replace(&current, "").trim().to_string();
    if without_box.len() >= 4 {
        current = without_box;
    }

    // Handle bilingual titles like "Sonate en si bémol majeur, D 960: Piano Sonata No. 21 in B-Flat Major, D. 960"
    if let Some((_, right)) = current.split_once(':') {
        let right_trimmed = right.trim();
        let right_lower = right_trimmed.to_lowercase();
        if right_trimmed.len() >= 8
            && [
                "symphony",
                "sonata",
                "concerto",
                "quartet",
                "quintet",
                "trio",
                "suite",
                "partita",
                "prelude",
                "nocturne",
                "mass",
                "requiem",
                "variations",
            ]
            .iter()
            .any(|kw| right_lower.contains(kw))
        {
            current = right_trimmed.to_string();
        }
    }

    let without_edition = edition_re.replace(&current, "").trim().to_string();
    if without_edition.len() >= 3 {
        current = without_edition;
    }

    if current.len() >= 3 {
        current
    } else {
        trimmed.to_string()
    }
}

pub fn normalize_artist_name(raw: &str) -> String {
    static YEAR_SUFFIX_RE: OnceLock<Regex> = OnceLock::new();
    let year_re = YEAR_SUFFIX_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\s*[\(\[]\s*(?:b\.|c\.|ca\.|fl\.)?\s*\d{4}\s*(?:[-–—]\s*(?:c\.|ca\.)?\s*(?:\d{4})?)?\s*[\)\]]|\s*,\s*(?:b\.|c\.|ca\.)?\s*\d{4}\s*[-–—]\s*(?:\d{4})?)\s*$",
        )
        .expect("valid year suffix regex")
    });

    let without_years = year_re.replace(raw.trim(), "").trim().to_string();
    if let Some((last, first)) = without_years.split_once(',') {
        if !first.contains(',') && !last.trim().is_empty() && !first.trim().is_empty() {
            let first_trimmed = first.trim();
            let last_trimmed = last.trim();
            let first_folded = fold_key(first_trimmed);
            let is_generational_suffix = matches!(
                first_folded.as_str(),
                "jr" | "sr" | "ii" | "iii" | "iv" | "v" | "the-elder" | "the-younger"
            );
            if !is_generational_suffix && first_trimmed.len() <= 40 && last_trimmed.len() <= 40 {
                return format!("{first_trimmed} {last_trimmed}");
            }
        }
    }
    without_years
}

pub(crate) fn extract_surname(name: &str) -> Option<String> {
    let first = name.split(['/', ';']).next()?.trim();
    if first.is_empty() {
        return None;
    }
    if let Some((before_comma, _)) = first.split_once(',') {
        let candidate = before_comma.trim();
        if !candidate.is_empty() {
            return Some(candidate.to_string());
        }
    }
    first
        .split_whitespace()
        .last()
        .map(|s| s.trim_matches(|c: char| !c.is_alphabetic()).to_string())
        .filter(|s| !s.is_empty())
}

fn escape_lucene(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '+' | '-'
                | '&'
                | '|'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '"'
                | '~'
                | '*'
                | '?'
                | ':'
                | '\\'
                | '/'
        ) {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_mb_work_query(
    cleaned_title: &str,
    catalog: Option<&str>,
    composer_surname: &str,
) -> String {
    let escaped_title = escape_lucene(cleaned_title);
    let mut parts = vec![format!("work:\"{escaped_title}\"")];
    if let Some(cat) = catalog {
        let escaped_cat = escape_lucene(cat);
        if !escaped_cat.is_empty() && !cleaned_title.to_lowercase().contains(&cat.to_lowercase()) {
            parts.push(format!("work:\"{escaped_cat}\""));
        }
    }
    if !composer_surname.is_empty() {
        parts.push(format!("artist:\"{}\"", escape_lucene(composer_surname)));
    }
    parts.join(" AND ")
}

fn build_mb_work_fallback_query(
    cleaned_title: &str,
    catalog: Option<&str>,
    composer_surname: &str,
) -> String {
    let mut tokens = Vec::new();
    let escaped_title = escape_lucene(cleaned_title);
    if !escaped_title.is_empty() {
        tokens.push(escaped_title);
    }
    if let Some(cat) = catalog {
        let escaped_cat = escape_lucene(cat);
        if !escaped_cat.is_empty() {
            tokens.push(escaped_cat);
        }
    }
    if !composer_surname.is_empty() {
        tokens.push(escape_lucene(composer_surname));
    }
    tokens.join(" ")
}

fn clean_catalog_for_lookup(raw: &str) -> String {
    static TRAILING_MOVEMENT_ROMAN_RE: OnceLock<Regex> = OnceLock::new();
    let re = TRAILING_MOVEMENT_ROMAN_RE.get_or_init(|| {
        Regex::new(r"(?i)\s*[:,]\s*(?:[IVX]{1,4})\s*$").expect("valid trailing roman regex")
    });
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_ascii_digit()) {
        let stripped = re.replace(trimmed, "").trim().to_string();
        if stripped.chars().any(|c| c.is_ascii_digit()) {
            return stripped;
        }
    }
    trimmed.to_string()
}

fn extract_work_number(text: &str) -> Option<u32> {
    static WORK_NUM_RE: OnceLock<Regex> = OnceLock::new();
    let re = WORK_NUM_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:no\.?|nr\.?|number)\s*(\d{1,4})\b").expect("valid work number regex")
    });
    re.captures(text)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

fn extract_numbered_work_head(cleaned_title: &str) -> Option<String> {
    static NUMBERED_HEAD_RE: OnceLock<Regex> = OnceLock::new();
    let re = NUMBERED_HEAD_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^((?:[A-Za-zÀ-ÖØ-öø-ÿ'-]+\s+){0,2}(?:Symphony|Concerto|Sonata|Quartet|Quintet|Sextet|Septet|Octet|Trio|Suite|Partita|Etude|Étude|Nocturne|Ballade|Scherzo|Rhapsody|Prelude|Impromptu|Mass|Cantata))\s+No\.?\s*(\d{1,4})\b",
        )
        .expect("valid numbered work head regex")
    });
    let caps = re.captures(cleaned_title.trim())?;
    let form = caps.get(1)?.as_str().trim();
    let num = caps.get(2)?.as_str();
    Some(format!("{form} No. {num}"))
}

fn canonical_numbered_work_wiki_title(
    cleaned_title: &str,
    composer_surname: Option<&str>,
) -> Option<String> {
    let head = extract_numbered_work_head(cleaned_title)?;
    let surname = composer_surname.map(str::trim).filter(|s| !s.is_empty())?;
    Some(format!("{head} ({surname})"))
}

fn concise_numbered_work_search_query(
    cleaned_title: &str,
    composer_surname: Option<&str>,
) -> Option<String> {
    let head = extract_numbered_work_head(cleaned_title)?;
    let surname = composer_surname.map(str::trim).filter(|s| !s.is_empty())?;
    Some(format!("{head} {surname}"))
}

fn build_wikipedia_search_query(request: &ContextLookupRequest) -> String {
    if request.kind.is_composition() {
        let surname = request.composer.as_deref().and_then(extract_surname);
        let cleaned = clean_composition_title_with_composer(&request.title, surname.as_deref());
        let mut parts = vec![cleaned.clone()];
        if let Some(cat) = request
            .catalog
            .as_deref()
            .map(clean_catalog_for_lookup)
            .filter(|s| !s.is_empty())
        {
            if !cleaned.to_lowercase().contains(&cat.to_lowercase()) {
                parts.push(cat);
            }
        }
        if let Some(surname) = surname {
            if !cleaned.to_lowercase().contains(&surname.to_lowercase()) {
                parts.push(surname);
            }
        }
        parts.join(" ")
    } else {
        let name = normalize_artist_name(&request.title);
        match request.kind {
            ContextEntityKind::Composer => format!("{name} composer"),
            ContextEntityKind::Conductor => format!("{name} conductor"),
            ContextEntityKind::Ensemble => {
                let lower = name.to_lowercase();
                let already_describes_ensemble = [
                    "orchestra",
                    "philharmonic",
                    "philharmoniker",
                    "symphony",
                    "quartet",
                    "quintet",
                    "trio",
                    "ensemble",
                    "choir",
                    "chorus",
                    "consort",
                    "kapelle",
                    "sinfonietta",
                    "camerata",
                    "academy",
                    "collegium",
                    "players",
                    "singers",
                ]
                .iter()
                .any(|kw| lower.contains(kw));
                if already_describes_ensemble {
                    name
                } else {
                    format!("{name} orchestra")
                }
            }
            ContextEntityKind::Soloist | ContextEntityKind::Artist => format!("{name} musician"),
            ContextEntityKind::Composition => name,
        }
    }
}

fn select_best_mb_work<'a>(
    candidates: &'a [MbWorkSearchHit],
    cleaned_title: &str,
    catalog: Option<&str>,
    composer_surname: &str,
) -> Option<&'a MbWorkSearchHit> {
    let target_title = fold_key(cleaned_title);
    let target_cat = catalog.map(fold_key).filter(|s| !s.is_empty());
    let target_composer = fold_key(composer_surname);

    candidates
        .iter()
        .enumerate()
        .filter(|(_, hit)| hit.score >= 65)
        .max_by_key(|(idx, hit)| {
            let mut rank = hit.score as i32;
            let hit_title = fold_key(&hit.title);
            if hit_title == target_title {
                rank += 40;
            }
            if let Some(ref cat) = target_cat {
                if hit_title.contains(cat) {
                    rank += 30;
                }
            }
            if !target_composer.is_empty() {
                let matches_composer = hit.relations.iter().any(|rel| {
                    rel.artist
                        .as_ref()
                        .map(|a| fold_key(&a.name).contains(&target_composer))
                        .unwrap_or(false)
                });
                if matches_composer {
                    rank += 35;
                }
            }
            (rank, std::cmp::Reverse(*idx))
        })
        .map(|(_, hit)| hit)
}

fn select_best_mb_artist<'a>(
    candidates: &'a [MbArtistSearchHit],
    name: &str,
    kind: ContextEntityKind,
) -> Option<&'a MbArtistSearchHit> {
    let expects_group = matches!(kind, ContextEntityKind::Ensemble);
    let expects_person = matches!(
        kind,
        ContextEntityKind::Composer | ContextEntityKind::Conductor | ContextEntityKind::Soloist
    );

    candidates
        .iter()
        .enumerate()
        .filter(|(_, hit)| hit.score >= 70)
        .filter_map(|(idx, hit)| {
            let canonical_score = score_artist_name_match(name, &hit.name, kind).map(|s| s + 15);
            let alias_score = hit
                .aliases
                .iter()
                .filter_map(|alias| score_artist_name_match(name, &alias.name, kind))
                .max();
            let name_score = match (canonical_score, alias_score) {
                (Some(c), Some(a)) => Some(c.max(a)),
                (Some(c), None) => Some(c),
                (None, Some(a)) => Some(a),
                (None, None) => None,
            }?;

            let mut rank = hit.score as i32 + name_score;
            if let Some(ref artist_type) = hit.artist_type {
                let is_group = matches!(artist_type.as_str(), "Group" | "Orchestra" | "Choir");
                let is_person = artist_type == "Person";
                if expects_group {
                    if is_group {
                        rank += 25;
                    } else if is_person {
                        rank -= 90;
                    }
                } else if expects_person {
                    if is_person {
                        rank += 25;
                    } else if is_group {
                        rank -= 90;
                    }
                } else if !is_group {
                    rank += 10;
                }
            }

            if let Some(ref disambig) = hit.disambiguation {
                rank += role_keyword_bonus(disambig, kind);
            }

            Some((rank, std::cmp::Reverse(idx), hit))
        })
        .max_by_key(|(rank, rev_idx, _)| (*rank, *rev_idx))
        .map(|(_, _, hit)| hit)
}

fn select_best_wikipedia_hit(
    hits: &[WikiSearchHit],
    request: &ContextLookupRequest,
) -> Option<String> {
    if request.kind.is_composition() {
        let composer_surname_raw = request.composer.as_deref().and_then(extract_surname);
        let cleaned =
            clean_composition_title_with_composer(&request.title, composer_surname_raw.as_deref());
        let cleaned_folded = fold_key(&cleaned);
        let composer_surname = composer_surname_raw
            .as_deref()
            .map(fold_key)
            .unwrap_or_default();
        let catalog_folded = request
            .catalog
            .as_deref()
            .map(clean_catalog_for_lookup)
            .map(|s| fold_key(&s))
            .filter(|s| !s.is_empty());
        let requested_work_num = extract_work_number(&cleaned);

        let significant_words: Vec<String> = cleaned_folded
            .split('-')
            .filter(|w| {
                w.len() >= 4
                    && !matches!(
                        *w,
                        "major"
                            | "minor"
                            | "flat"
                            | "sharp"
                            | "opus"
                            | "from"
                            | "with"
                            | "into"
                            | "over"
                            | "part"
                            | "work"
                            | "works"
                            | "complete"
                    )
                    && *w != composer_surname.as_str()
            })
            .map(str::to_string)
            .collect();

        hits.iter()
            .enumerate()
            .filter_map(|(idx, hit)| {
                if is_excluded_artist_wiki_title(&hit.title) {
                    return None;
                }
                if looks_like_composer_relative_title(&hit.title, &composer_surname, &cleaned) {
                    return None;
                }
                let plain_snippet = strip_html_tags(&hit.snippet);
                if looks_like_person_biography(None, &plain_snippet)
                    || looks_like_non_composition_article(None, &plain_snippet)
                {
                    return None;
                }

                let (base_title, paren_hint) = strip_trailing_parenthetical(&hit.title);
                if has_conflicting_composer_parenthetical(paren_hint, &composer_surname) {
                    return None;
                }

                let hit_work_num = extract_work_number(&hit.title);
                if let (Some(req_n), Some(hit_n)) = (requested_work_num, hit_work_num) {
                    if req_n != hit_n {
                        return None;
                    }
                }
                let work_num_in_title = requested_work_num.is_some()
                    && requested_work_num == hit_work_num;
                let work_num_in_snippet = requested_work_num.is_some()
                    && requested_work_num == extract_work_number(&plain_snippet);

                let title_folded = fold_key(&hit.title);
                let base_title_folded = fold_key(base_title);
                let snippet_folded = fold_key(&plain_snippet);

                let has_composer = composer_surname.is_empty()
                    || paren_hint
                        .map(|h| fold_key(h).contains(&composer_surname))
                        .unwrap_or(false)
                    || snippet_folded.contains(&composer_surname)
                    || title_folded.contains(&composer_surname);

                let catalog_in_title = catalog_folded
                    .as_ref()
                    .map(|c| title_folded.contains(c))
                    .unwrap_or(false);
                let catalog_in_snippet = catalog_folded
                    .as_ref()
                    .map(|c| snippet_folded.contains(c))
                    .unwrap_or(false);

                let title_word_matches = significant_words
                    .iter()
                    .filter(|w| base_title_folded.contains(w.as_str()))
                    .count();
                let snippet_word_matches = significant_words
                    .iter()
                    .filter(|w| snippet_folded.contains(w.as_str()))
                    .count();

                let has_work_parenthetical = paren_hint
                    .map(|h| {
                        let hl = h.to_lowercase();
                        (!composer_surname.is_empty() && fold_key(h).contains(&composer_surname))
                            || has_composition_keyword(&hl)
                    })
                    .unwrap_or(false);
                let snippet_describes_work = snippet_describes_composition(&plain_snippet);
                let exact_title_match =
                    !cleaned_folded.is_empty() && base_title_folded == cleaned_folded;

                let qualifies_by_title = exact_title_match
                    || catalog_in_title
                    || (work_num_in_title && title_word_matches >= 1 && has_composer)
                    || (title_word_matches >= 1
                        && (requested_work_num.is_none() || work_num_in_title || work_num_in_snippet || catalog_in_snippet)
                        && (has_composer
                            || catalog_in_snippet
                            || title_word_matches >= 2
                            || has_work_parenthetical));
                let qualifies_by_translation = has_composer
                    && (catalog_in_snippet
                        || (requested_work_num.is_none() && snippet_word_matches >= 2)
                        || (work_num_in_snippet && snippet_word_matches >= 1))
                    && (has_work_parenthetical || snippet_describes_work);

                if !qualifies_by_title && !qualifies_by_translation {
                    return None;
                }

                let mut rank = if qualifies_by_title { 40 } else { 10 };
                if exact_title_match {
                    rank += 150;
                }
                if work_num_in_title {
                    rank += 60;
                } else if work_num_in_snippet {
                    rank += 20;
                }
                if catalog_in_title {
                    rank += 45;
                } else if catalog_in_snippet {
                    rank += 25;
                }
                rank += (title_word_matches as i32) * 35;
                rank += (snippet_word_matches.saturating_sub(title_word_matches) as i32) * 8;
                if has_composer {
                    rank += 25;
                }
                if has_work_parenthetical {
                    rank += 35;
                }
                if snippet_describes_work {
                    rank += 15;
                }
                rank -= (idx as i32) * 3;

                Some((rank, std::cmp::Reverse(idx), hit.title.clone()))
            })
            .max_by_key(|(rank, rev_idx, _)| (*rank, *rev_idx))
            .map(|(_, _, title)| title)
    } else {
        let normalized = normalize_artist_name(&request.title);
        hits.iter()
            .enumerate()
            .filter_map(|(idx, hit)| {
                if is_excluded_artist_wiki_title(&hit.title) {
                    return None;
                }
                let (base_title, paren_hint) = strip_trailing_parenthetical(&hit.title);
                let name_score = score_artist_name_match(&normalized, base_title, request.kind)?;

                let mut rank = name_score;
                if let Some(hint) = paren_hint {
                    rank += role_keyword_bonus(hint, request.kind) * 2;
                }
                rank += role_keyword_bonus(&hit.snippet, request.kind);
                // Mildly prefer Wikipedia's earlier search hits when scores are otherwise close.
                rank -= (idx as i32) * 3;
                Some((rank, std::cmp::Reverse(idx), hit.title.clone()))
            })
            .max_by_key(|(rank, rev_idx, _)| (*rank, *rev_idx))
            .map(|(_, _, title)| title)
    }
}

fn is_valid_direct_artist_article(
    request: &ContextLookupRequest,
    article: &WikipediaArticle,
) -> bool {
    if is_excluded_artist_wiki_title(&article.title) {
        return false;
    }
    let normalized = normalize_artist_name(&request.title);
    let (base_title, _) = strip_trailing_parenthetical(&article.title);
    if score_artist_name_match(&normalized, base_title, request.kind).is_none() {
        return false;
    }
    let lead_text = if !article.extract.is_empty() {
        article.extract.as_str()
    } else {
        article
            .sections
            .first()
            .map(|s| s.content.as_str())
            .unwrap_or_default()
    };
    let combined = format!(
        "{} {}",
        article.description.as_deref().unwrap_or_default(),
        lead_text
    );
    has_music_context(&combined, request.kind)
}

pub(crate) fn is_artist_name_compatible(
    requested_raw: &str,
    candidate_raw: &str,
    kind: ContextEntityKind,
) -> bool {
    let normalized = normalize_artist_name(requested_raw);
    let (candidate_base, _) = strip_trailing_parenthetical(candidate_raw);
    score_artist_name_match(&normalized, candidate_base, kind).is_some()
}

fn is_excluded_artist_wiki_title(title: &str) -> bool {
    let folded = fold_key(title);
    folded.contains("disambiguation")
        || folded.starts_with("list-of-")
        || folded.starts_with("category-")
        || folded.starts_with("template-")
        || folded.ends_with("-family")
        || folded.ends_with("-discography")
        || folded.ends_with("-bibliography")
        || folded.starts_with("works-by-")
        || folded.starts_with("compositions-by-")
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn has_composition_keyword(lower: &str) -> bool {
    [
        "symphony",
        "concerto",
        "sonata",
        "quartet",
        "quintet",
        "trio",
        "suite",
        "partita",
        "prelude",
        "overture",
        "idyll",
        "opera",
        "music drama",
        "ballet",
        "mass",
        "requiem",
        "cantata",
        "oratorio",
        "variations",
        "etude",
        "nocturne",
        "ballade",
        "scherzo",
        "rhapsody",
        "fantasia",
        "fantasy",
        "polonaise",
        "mazurka",
        "waltz",
        "impromptu",
        "lieder",
        "song cycle",
        "serenade",
        "divertimento",
        "fugue",
        "toccata",
        "passion",
        "motet",
        "aria",
        "symphonic poem",
        "tone poem",
        "composition",
        "musical work",
        "piece by",
        "work by",
        "music)",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn snippet_describes_composition(plain_snippet: &str) -> bool {
    let lower = plain_snippet.to_lowercase();
    has_composition_keyword(&lower)
        || lower.contains("composed by")
        || lower.contains("written by")
        || lower.contains("premiered")
}

/// Detects Wikipedia titles like "Cosima Wagner", "Richard Wagner", or "Siegfried Wagner"
/// that are person names sharing the composer's surname rather than musical works.
fn looks_like_composer_relative_title(
    wiki_title: &str,
    composer_surname: &str,
    cleaned_work: &str,
) -> bool {
    if composer_surname.is_empty() {
        return false;
    }
    let (base_title, paren_hint) = strip_trailing_parenthetical(wiki_title);
    if paren_hint
        .map(|h| has_composition_keyword(&h.to_lowercase()))
        .unwrap_or(false)
    {
        return false;
    }
    let base_lower = base_title.to_lowercase();
    if has_composition_keyword(&base_lower) {
        return false;
    }
    let base_folded = fold_key(base_title);
    let tokens: Vec<&str> = base_folded.split('-').filter(|t| !t.is_empty()).collect();
    if (2..=4).contains(&tokens.len()) && tokens.last() == Some(&composer_surname) {
        // Allow only if the work title itself literally contains this full person name
        // (e.g. a piece explicitly named after the person).
        let work_folded = fold_key(cleaned_work);
        return work_folded != base_folded && !work_folded.contains(&base_folded);
    }
    false
}

/// Returns true when a Wikipedia short description or opening extract clearly describes a
/// person biography (e.g., "Cosima Wagner (née ...; 24 December 1837 – 1 April 1930) was the
/// second wife of Richard Wagner") rather than a musical composition.
pub(crate) fn looks_like_person_biography(description: Option<&str>, extract: &str) -> bool {
    static DESC_LIFESPAN_RE: OnceLock<Regex> = OnceLock::new();
    static INTRO_BIO_DATE_RE: OnceLock<Regex> = OnceLock::new();

    let desc_lifespan_re = DESC_LIFESPAN_RE.get_or_init(|| {
        Regex::new(r"(?i)\(\s*(?:(?:b\.|born|c\.|ca\.)\s*)?\d{4}\s*(?:[-–—]\s*(?:c\.|ca\.)?\s*\d{4})?\s*\)")
            .expect("valid desc lifespan regex")
    });
    let intro_bio_date_re = INTRO_BIO_DATE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\([^)]{0,90}(?:née\b|born\s+\d{1,2}\s+[a-z]+\s+\d{4}|born\s+[a-z]+\s+\d{1,2},?\s+\d{4}|\d{1,2}\s+[a-z]+\s+\d{4}\s*[-–—]\s*\d{1,2}\s+[a-z]+\s+\d{4}|[a-z]+\s+\d{1,2},?\s+\d{4}\s*[-–—]\s*[a-z]+\s+\d{1,2},?\s+\d{4})[^)]{0,40}\)",
        )
        .expect("valid intro bio date regex")
    });

    const BIO_PHRASES: &[&str] = &[
        "wife of ",
        "second wife of ",
        "first wife of ",
        "husband of ",
        "son of ",
        "daughter of ",
        "mother of ",
        "father of ",
        "sister of ",
        "brother of ",
        "mistress of ",
        "patron of ",
        "was a german composer",
        "was an austrian composer",
        "was a french composer",
        "was an italian composer",
        "was a russian composer",
        "was a polish composer",
        "was an english composer",
        "was a british composer",
        "was an american composer",
        "was a czech composer",
        "was a hungarian composer",
        "was a bohemian composer",
        "was a norwegian composer",
        "was a finnish composer",
        "was a spanish composer",
        "was a conductor",
        "was a pianist",
        "was a violinist",
        "was a soprano",
        "was a musicologist",
        "was the daughter of",
        "was the son of",
        "was the wife of",
        "was the second wife",
        "was the first wife",
    ];

    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        let desc_lower = desc.to_lowercase();
        if !has_composition_keyword(&desc_lower) {
            if BIO_PHRASES.iter().any(|p| desc_lower.contains(p)) {
                return true;
            }
            if desc_lifespan_re.is_match(desc) {
                return true;
            }
        }
    }

    let head: String = extract.chars().take(320).collect();
    if !head.is_empty() {
        let head_lower = head.to_lowercase();
        let first_sentence = head_lower.split('.').next().unwrap_or(&head_lower);
        if !has_composition_keyword(first_sentence) {
            if BIO_PHRASES.iter().any(|p| first_sentence.contains(p)) {
                return true;
            }
            if intro_bio_date_re.is_match(&head) {
                return true;
            }
        }
    }

    false
}

/// Returns true when a Wikipedia title has a parenthetical like "(Shostakovich)" that clearly
/// disambiguates a different composer than the requested `composer_surname`.
fn has_conflicting_composer_parenthetical(
    paren_hint: Option<&str>,
    composer_surname_folded: &str,
) -> bool {
    if composer_surname_folded.is_empty() {
        return false;
    }
    let Some(hint) = paren_hint.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let hint_folded = fold_key(hint);
    if hint_folded.contains(composer_surname_folded) {
        return false;
    }
    let hint_lower = hint.to_lowercase();
    if has_composition_keyword(&hint_lower)
        || hint_lower.contains("music")
        || hint_lower.contains("song")
        || hint_lower.contains("album")
        || hint_lower.contains("film")
        || hint.chars().any(|c| c.is_ascii_digit())
    {
        return false;
    }
    let word_count = hint.split_whitespace().count();
    (1..=3).contains(&word_count)
}

/// Returns true when a Wikipedia short description or opening extract clearly describes a
/// non-composition subject such as a musical instrument (e.g., "Cor anglais: Double-reed
/// woodwind instrument"), a generic musical form/key, or an ensemble/venue/label.
pub(crate) fn looks_like_non_composition_article(
    description: Option<&str>,
    extract: &str,
) -> bool {
    const EXPLICIT_WORK_PHRASES: &[&str] = &[
        "composed by",
        "written by",
        "symphony by",
        "concerto by",
        "concerto for",
        "sonata by",
        "sonata for",
        "quartet by",
        "quintet by",
        "trio by",
        "suite by",
        "opera by",
        "ballet by",
        "mass by",
        "requiem by",
        "cantata by",
        "oratorio by",
        "symphonic poem",
        "tone poem",
        "musical composition",
        "musical work",
        "piece by",
        "work by",
    ];
    const NON_COMPOSITION_PHRASES: &[&str] = &[
        "musical instrument",
        "woodwind instrument",
        "brass instrument",
        "string instrument",
        "stringed instrument",
        "percussion instrument",
        "keyboard instrument",
        "reed instrument",
        "transposing instrument",
        "double-reed",
        "single-reed",
        "instrument in the ",
        "musical form",
        "musical genre",
        "musical key",
        "major scale",
        "minor scale",
        "musical scale",
        "musical interval",
        "musical notation",
        "tempo marking",
        "record label",
        "concert hall",
        "opera house",
        "symphony orchestra",
        "philharmonic orchestra",
        "chamber orchestra",
        "music festival",
        "radio station",
        "music publishing",
    ];

    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        let desc_lower = desc.to_lowercase();
        if !EXPLICIT_WORK_PHRASES.iter().any(|p| desc_lower.contains(p))
            && NON_COMPOSITION_PHRASES.iter().any(|p| desc_lower.contains(p))
        {
            return true;
        }
    }

    let head: String = extract.chars().take(320).collect();
    if !head.is_empty() {
        let head_lower = head.to_lowercase();
        let first_sentence = head_lower.split('.').next().unwrap_or(&head_lower);
        if !EXPLICIT_WORK_PHRASES
            .iter()
            .any(|p| first_sentence.contains(p))
            && NON_COMPOSITION_PHRASES
                .iter()
                .any(|p| first_sentence.contains(p))
        {
            return true;
        }
    }

    false
}

/// Validates that a fetched or cached Wikipedia article actually corresponds to the requested
/// classical composition rather than a biography, musical instrument, wrong work number, or
/// different composer's work.
pub(crate) fn is_valid_composition_article(
    request: &ContextLookupRequest,
    article_title: &str,
    description: Option<&str>,
    extract: &str,
) -> bool {
    if is_excluded_artist_wiki_title(article_title) {
        return false;
    }
    if looks_like_person_biography(description, extract)
        || looks_like_non_composition_article(description, extract)
    {
        return false;
    }

    let composer_surname_raw = request.composer.as_deref().and_then(extract_surname);
    let composer_surname_folded = composer_surname_raw
        .as_deref()
        .map(fold_key)
        .unwrap_or_default();
    let cleaned =
        clean_composition_title_with_composer(&request.title, composer_surname_raw.as_deref());

    if looks_like_composer_relative_title(article_title, &composer_surname_folded, &cleaned) {
        return false;
    }

    let (_, paren_hint) = strip_trailing_parenthetical(article_title);
    if has_conflicting_composer_parenthetical(paren_hint, &composer_surname_folded) {
        return false;
    }

    if let (Some(req_num), Some(art_num)) = (
        extract_work_number(&cleaned),
        extract_work_number(article_title),
    ) {
        if req_num != art_num {
            return false;
        }
    }

    true
}

fn strip_trailing_parenthetical(title: &str) -> (&str, Option<&str>) {
    let trimmed = title.trim();
    if let Some(without_close) = trimmed.strip_suffix(')') {
        if let Some(open_idx) = without_close.rfind(" (") {
            let base = without_close[..open_idx].trim();
            let hint = without_close[open_idx + 2..].trim();
            if !base.is_empty() && !hint.is_empty() {
                return (base, Some(hint));
            }
        }
    }
    (trimmed, None)
}

fn role_keyword_bonus(text: &str, kind: ContextEntityKind) -> i32 {
    let lower = text.to_lowercase();
    let primary: &[&str] = match kind {
        ContextEntityKind::Composer => &["composer", "baroque", "classical", "symphon", "opera"],
        ContextEntityKind::Conductor => {
            &["conductor", "music director", "kapellmeister", "orchestra"]
        }
        ContextEntityKind::Ensemble => &[
            "orchestra",
            "philharmonic",
            "ensemble",
            "quartet",
            "choir",
            "chorus",
            "symphony",
        ],
        ContextEntityKind::Soloist | ContextEntityKind::Artist => &[
            "pianist",
            "violinist",
            "cellist",
            "soprano",
            "tenor",
            "baritone",
            "organist",
            "harpsichordist",
            "flutist",
            "clarinetist",
            "guitarist",
            "musician",
            "composer",
            "conductor",
        ],
        ContextEntityKind::Composition => &[],
    };
    if primary.iter().any(|kw| lower.contains(kw)) {
        15
    } else if has_music_context(&lower, kind) {
        5
    } else {
        0
    }
}

fn has_music_context(text: &str, kind: ContextEntityKind) -> bool {
    let lower = text.to_lowercase();
    let common_music = [
        "composer",
        "conductor",
        "musician",
        "orchestra",
        "philharmonic",
        "symphony",
        "concerto",
        "sonata",
        "opera",
        "pianist",
        "violinist",
        "cellist",
        "violist",
        "organist",
        "harpsichordist",
        "soprano",
        "mezzo-soprano",
        "contralto",
        "tenor",
        "baritone",
        "bass-baritone",
        "singer",
        "vocalist",
        "flutist",
        "flautist",
        "oboist",
        "clarinetist",
        "bassoonist",
        "trumpeter",
        "horn player",
        "harpist",
        "guitarist",
        "lutenist",
        "percussionist",
        "ensemble",
        "quartet",
        "quintet",
        "trio",
        "choir",
        "chorus",
        "conservatory",
        "conservatoire",
        "kapellmeister",
        "cantor",
        "kantor",
        "baroque",
        "classical music",
        "romantic era",
        "chamber music",
        "choral",
        "musicologist",
        "record",
        "band",
        "music",
    ];
    let _ = kind;
    common_music.iter().any(|kw| lower.contains(kw))
}

fn score_artist_name_match(
    query_name: &str,
    candidate_name: &str,
    kind: ContextEntityKind,
) -> Option<i32> {
    let q_folded = fold_key(query_name);
    let c_folded = fold_key(candidate_name);
    if q_folded.is_empty() || c_folded.is_empty() {
        return None;
    }
    if q_folded == c_folded {
        return Some(120);
    }

    if matches!(kind, ContextEntityKind::Ensemble) {
        return score_ensemble_name_match(&q_folded, &c_folded);
    }

    score_person_name_match(query_name, candidate_name)
}

fn score_ensemble_name_match(q_folded: &str, c_folded: &str) -> Option<i32> {
    if c_folded.contains(q_folded) || q_folded.contains(c_folded) {
        return Some(85);
    }
    let stop_words = [
        "the", "of", "in", "and", "de", "la", "le", "des", "der", "die", "das",
    ];
    let q_tokens: Vec<&str> = q_folded
        .split('-')
        .filter(|t| !t.is_empty() && !stop_words.contains(t))
        .collect();
    let c_tokens: Vec<&str> = c_folded
        .split('-')
        .filter(|t| !t.is_empty() && !stop_words.contains(t))
        .collect();
    if q_tokens.is_empty() || c_tokens.is_empty() {
        return None;
    }
    let matched = q_tokens
        .iter()
        .filter(|qt| {
            c_tokens.iter().any(|ct| {
                ct == *qt || (qt.len() >= 5 && ct.len() >= 5 && levenshtein_le(qt, ct, 2))
            })
        })
        .count();
    let ratio = (matched * 100) / q_tokens.len();
    if ratio >= 60 {
        Some(40 + (ratio as i32) / 2)
    } else {
        None
    }
}

fn score_person_name_match(query_raw: &str, candidate_raw: &str) -> Option<i32> {
    let (q_tokens, q_suffix) = split_person_tokens(query_raw);
    let (c_tokens, c_suffix) = split_person_tokens(candidate_raw);
    if q_tokens.is_empty() || c_tokens.is_empty() {
        return None;
    }

    // Generational suffixes (I, II, III, Jr., Sr., Elder, Younger) must never conflict.
    if let (Some(ref qs), Some(ref cs)) = (&q_suffix, &c_suffix) {
        if qs != cs {
            return None;
        }
    }
    let suffix_adjustment = match (&q_suffix, &c_suffix) {
        (Some(_), Some(_)) => 15,
        (Some(_), None) => -25,
        (None, Some(_)) => -15,
        (None, None) => 0,
    };

    // Single-token query (e.g. "Bach", "Mozart", "Beethoven"): require surname match.
    if q_tokens.len() == 1 {
        let q_only = &q_tokens[0];
        let c_last = c_tokens.last()?;
        if surname_matches(q_only, c_last) {
            let exact_bonus = if c_tokens.len() == 1 { 40 } else { 0 };
            return Some(45 + exact_bonus + suffix_adjustment);
        }
        return None;
    }

    // Handle 2-token reversed East Asian / Hungarian order (e.g. "Bartok Bela" vs "Bela Bartok").
    if q_tokens.len() == 2
        && c_tokens.len() == 2
        && surname_matches(&q_tokens[0], &c_tokens[1])
        && given_token_matches(&q_tokens[1], &c_tokens[0])
    {
        return Some(95 + suffix_adjustment);
    }

    let q_surname = q_tokens.last()?;
    let c_surname = c_tokens.last()?;
    if !surname_matches(q_surname, c_surname) {
        return None;
    }

    let q_raw_given_upper = extract_raw_uppercase_initial_tokens(query_raw);
    let q_given_all = &q_tokens[..q_tokens.len() - 1];
    let c_given_all = &c_tokens[..c_tokens.len() - 1];

    let q_given: Vec<&str> = q_given_all
        .iter()
        .map(String::as_str)
        .filter(|t| !is_name_particle(t))
        .collect();

    if q_given.is_empty() {
        return Some(50 + suffix_adjustment);
    }
    if c_given_all.is_empty() {
        return None;
    }

    // Try matching query given tokens (including initials) against candidate's pre-surname tokens.
    let mut expanded_initials: Vec<String> = Vec::new();
    let match_score = match_given_tokens(&q_given, c_given_all).or_else(|| {
        // Fallback for mashed all-caps initials like "JS Bach" or "CPE Bach" or "WA Mozart".
        let mut did_expand = false;
        for tok in &q_given {
            if (2..=3).contains(&tok.len())
                && q_raw_given_upper.iter().any(|u| u == tok)
                && !matches!(*tok, "ii" | "iii" | "iv" | "jr" | "sr")
            {
                for ch in tok.chars() {
                    expanded_initials.push(ch.to_string());
                }
                did_expand = true;
            } else {
                expanded_initials.push((*tok).to_string());
            }
        }
        if did_expand {
            let expanded_refs: Vec<&str> = expanded_initials.iter().map(String::as_str).collect();
            match_given_tokens(&expanded_refs, c_given_all)
        } else {
            None
        }
    })?;

    let c_non_particle_count = c_given_all.iter().filter(|t| !is_name_particle(t)).count();
    let extra_c_tokens = c_non_particle_count.saturating_sub(q_given.len()) as i32;
    let exact_surname_bonus = if q_surname == c_surname { 10 } else { 0 };

    Some(match_score + exact_surname_bonus + suffix_adjustment - extra_c_tokens * 4)
}

fn match_given_tokens(q_given: &[&str], c_given: &[String]) -> Option<i32> {
    let mut used = vec![false; c_given.len()];
    let mut total_score = 55;
    let mut last_matched_idx: Option<usize> = None;

    for q_tok in q_given {
        // Prefer an exact match first, then a prefix/initial match, then a transliteration variant.
        let best_idx = (0..c_given.len())
            .filter(|&i| !used[i])
            .filter_map(|i| {
                let c_tok = &c_given[i];
                let token_score = if c_tok == q_tok {
                    Some(20)
                } else if q_tok.len() == 1 && c_tok.starts_with(q_tok) {
                    Some(14)
                } else if c_tok.len() == 1 && q_tok.starts_with(c_tok.as_str()) {
                    Some(10)
                } else if given_token_matches(q_tok, c_tok) {
                    Some(14)
                } else {
                    None
                }?;
                let order_bonus = if last_matched_idx.map(|prev| i > prev).unwrap_or(true) {
                    3
                } else {
                    0
                };
                Some((
                    token_score + order_bonus,
                    std::cmp::Reverse(i),
                    i,
                    token_score,
                ))
            })
            .max_by_key(|(rank, rev_i, _, _)| (*rank, *rev_i));

        let (_, _, matched_idx, token_score) = best_idx?;
        used[matched_idx] = true;
        last_matched_idx = Some(matched_idx);
        total_score += token_score;
    }

    Some(total_score.min(115))
}

fn split_person_tokens(raw: &str) -> (Vec<String>, Option<String>) {
    let mut tokens: Vec<String> = fold_key(raw)
        .split('-')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    if tokens.len() < 2 {
        return (tokens, None);
    }

    // Handle trailing "the elder" / "the younger"
    if tokens.len() >= 3 && tokens[tokens.len() - 2] == "the" {
        if let Some(last) = tokens.last().map(String::as_str) {
            if matches!(last, "elder" | "younger") {
                let suffix = normalize_generational_suffix(last);
                tokens.truncate(tokens.len() - 2);
                return (tokens, suffix);
            }
        }
    }

    if let Some(last) = tokens.last().map(String::as_str) {
        if let Some(suffix) = normalize_generational_suffix(last) {
            tokens.pop();
            return (tokens, Some(suffix));
        }
    }

    (tokens, None)
}

fn normalize_generational_suffix(token: &str) -> Option<String> {
    match token {
        "i" | "sr" | "senior" | "elder" => Some("i".to_string()),
        "ii" | "jr" | "junior" | "younger" => Some("ii".to_string()),
        "iii" => Some("iii".to_string()),
        "iv" => Some("iv".to_string()),
        _ => None,
    }
}

fn extract_raw_uppercase_initial_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| (2..=3).contains(&tok.len()) && tok.chars().all(|c| c.is_ascii_uppercase()))
        .map(|tok| tok.to_ascii_lowercase())
        .collect()
}

fn is_name_particle(token: &str) -> bool {
    matches!(
        token,
        "van"
            | "von"
            | "de"
            | "di"
            | "da"
            | "del"
            | "della"
            | "des"
            | "du"
            | "la"
            | "le"
            | "der"
            | "den"
            | "ter"
            | "ten"
            | "zu"
            | "zur"
            | "al"
            | "el"
    )
}

fn surname_matches(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len() >= 5 && b.len() >= 5 {
        let same_first = a.as_bytes().first() == b.as_bytes().first();
        if same_first && levenshtein_le(a, b, 2) {
            return true;
        }
    }
    false
}

fn given_token_matches(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    const EQUIV_GROUPS: &[&[&str]] = &[
        &["pyotr", "piotr", "peter", "petr"],
        &["sergei", "sergey", "serge"],
        &["dmitri", "dmitry", "dmitrij", "dmitrii"],
        &["nikolai", "nicolai", "nikolay", "nicholas", "nicolas"],
        &["alexander", "aleksandr", "alexandre"],
        &["carl", "karl"],
        &["philipp", "philip", "philippe", "filippo"],
        &["frederic", "friedrich", "frederick"],
        &["georg", "george", "georges"],
        &["joseph", "josef", "giuseppe"],
        &["edvard", "edward", "eduard"],
        &["mikhail", "michael", "michel"],
        &["franz", "francis", "francois"],
        &["anton", "antonio", "antonin"],
        &["johann", "johannes"],
        &["wilhelm", "william", "guillaume"],
        &["heinrich", "henry", "henri"],
        &["ludwig", "louis"],
        &["maurice", "moritz"],
        &["pavel", "paul"],
    ];
    for group in EQUIV_GROUPS {
        if group.contains(&a) && group.contains(&b) {
            return true;
        }
    }
    a.len() >= 5
        && b.len() >= 5
        && a.as_bytes().get(..3) == b.as_bytes().get(..3)
        && levenshtein_le(a, b, 1)
}

fn levenshtein_le(a: &str, b: &str, max_dist: usize) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len().abs_diff(b_bytes.len()) > max_dist {
        return false;
    }
    let mut prev: Vec<usize> = (0..=b_bytes.len()).collect();
    let mut curr = vec![0usize; b_bytes.len() + 1];
    for (i, &ca) in a_bytes.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &cb) in b_bytes.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            row_min = row_min.min(curr[j + 1]);
        }
        if row_min > max_dist {
            return false;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_bytes.len()] <= max_dist
}

fn extract_mb_work_info(detail: MbWorkDetail) -> MusicBrainzEntityInfo {
    let mut facts = Vec::new();
    if let Some(work_type) = detail.work_type.filter(|s| !s.trim().is_empty()) {
        facts.push(ContextFact {
            label: "Form".to_string(),
            value: work_type,
        });
    }

    for attr in detail.attributes {
        let label = attr.attr_type.trim();
        let value = attr.value.trim();
        if label.is_empty() || value.is_empty() {
            continue;
        }
        if facts.len() < 6 {
            facts.push(ContextFact {
                label: label.to_string(),
                value: value.to_string(),
            });
        }
    }

    let (wikipedia_title, wikidata_qid, imslp_url) = extract_url_relations(&detail.relations);

    MusicBrainzEntityInfo {
        title: detail.title,
        subtitle: detail.disambiguation.filter(|s| !s.trim().is_empty()),
        facts,
        musicbrainz_url: format!("https://musicbrainz.org/work/{}", detail.id),
        wikipedia_title,
        wikidata_qid,
        imslp_url,
    }
}

fn extract_mb_artist_info(detail: MbArtistDetail) -> MusicBrainzEntityInfo {
    let mut facts = Vec::new();

    if let Some(artist_type) = detail.artist_type.filter(|s| !s.trim().is_empty()) {
        facts.push(ContextFact {
            label: "Type".to_string(),
            value: artist_type,
        });
    }

    if let Some(area) = detail
        .area
        .and_then(|a| (!a.name.trim().is_empty()).then_some(a.name))
        .or_else(|| detail.country.filter(|c| !c.trim().is_empty()))
    {
        facts.push(ContextFact {
            label: "Origin".to_string(),
            value: area,
        });
    }

    if let Some(span) = detail.life_span {
        let begin = span
            .begin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let end = span.end.as_deref().map(str::trim).filter(|s| !s.is_empty());
        match (begin, end) {
            (Some(b), Some(e)) => facts.push(ContextFact {
                label: "Dates".to_string(),
                value: format!("{b} – {e}"),
            }),
            (Some(b), None) => facts.push(ContextFact {
                label: if span.ended == Some(true) {
                    "Dates"
                } else {
                    "Born / Founded"
                }
                .to_string(),
                value: b.to_string(),
            }),
            _ => {}
        }
    }

    let (wikipedia_title, wikidata_qid, imslp_url) = extract_url_relations(&detail.relations);

    MusicBrainzEntityInfo {
        title: detail.name,
        subtitle: detail.disambiguation.filter(|s| !s.trim().is_empty()),
        facts,
        musicbrainz_url: format!("https://musicbrainz.org/artist/{}", detail.id),
        wikipedia_title,
        wikidata_qid,
        imslp_url,
    }
}

fn extract_url_relations(
    relations: &[MbRelation],
) -> (Option<String>, Option<String>, Option<String>) {
    let mut wikipedia_title = None;
    let mut wikidata_qid = None;
    let mut imslp_url = None;

    for rel in relations {
        let Some(ref resource) = rel.url.as_ref().map(|u| u.resource.as_str()) else {
            continue;
        };
        if let Ok(parsed) = Url::parse(resource) {
            let host = parsed.host_str().unwrap_or_default().to_lowercase();
            if host == "en.wikipedia.org" && wikipedia_title.is_none() {
                if let Some(raw_title) = parsed.path().strip_prefix("/wiki/") {
                    let decoded = percent_decode_title(raw_title);
                    if !decoded.is_empty() {
                        wikipedia_title = Some(decoded);
                    }
                }
            } else if (host == "www.wikidata.org" || host == "wikidata.org")
                && wikidata_qid.is_none()
            {
                if let Some(qid) = parsed
                    .path()
                    .strip_prefix("/wiki/")
                    .or_else(|| parsed.path().strip_prefix("/entity/"))
                {
                    let trimmed = qid.trim_matches('/');
                    if trimmed.starts_with('Q') && trimmed[1..].chars().all(|c| c.is_ascii_digit())
                    {
                        wikidata_qid = Some(trimmed.to_string());
                    }
                }
            } else if (host == "imslp.org" || host == "www.imslp.org") && imslp_url.is_none() {
                imslp_url = Some(resource.to_string());
            }
        }
    }

    (wikipedia_title, wikidata_qid, imslp_url)
}

fn percent_decode_title(raw: &str) -> String {
    let with_spaces = raw.replace('_', " ");
    url::form_urlencoded::parse(format!("t={with_spaces}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or(with_spaces)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn parse_wikidata_enwiki_response(
    body: &serde_json::Value,
    qid: &str,
) -> (Option<String>, Option<String>) {
    let entity = body.get("entities").and_then(|e| e.get(qid));
    let title = entity
        .and_then(|e| e.get("sitelinks"))
        .and_then(|s| s.get("enwiki"))
        .and_then(|w| w.get("title"))
        .and_then(|t| t.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let description = entity
        .and_then(|e| e.get("descriptions"))
        .and_then(|d| d.get("en"))
        .and_then(|en| en.get("value"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    (title, description)
}

fn extract_wikipedia_article(parsed: WikiQueryResponse) -> Option<WikipediaArticle> {
    let page = parsed.query.pages.into_iter().find(|p| !p.missing)?;
    let raw_extract = page.extract.unwrap_or_default();
    let (extract, sections) = parse_wikipedia_extract_sections(&raw_extract);
    if extract.is_empty() && sections.is_empty() {
        return None;
    }

    let description = page
        .description
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());

    if let Some(ref desc) = description {
        if desc
            .to_lowercase()
            .contains("topics referred to by the same term")
        {
            return None;
        }
    }

    let page_url = page.fullurl.unwrap_or_else(|| {
        format!(
            "https://en.wikipedia.org/wiki/{}",
            page.title.replace(' ', "_")
        )
    });

    Some(WikipediaArticle {
        title: page.title,
        description,
        extract,
        sections,
        thumbnail_url: page.thumbnail.map(|t| t.source),
        page_url,
    })
}

fn parse_wiki_heading_line(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("==") || !trimmed.ends_with("==") {
        return None;
    }
    let leading_eq = trimmed.bytes().take_while(|&b| b == b'=').count();
    let trailing_eq = trimmed.bytes().rev().take_while(|&b| b == b'=').count();
    let level = leading_eq.min(trailing_eq);
    if !(2..=6).contains(&level) || trimmed.len() <= leading_eq + trailing_eq {
        return None;
    }
    let title = trimmed[level..trimmed.len() - level].trim();
    if title.is_empty() || title.bytes().all(|b| b == b'=') {
        return None;
    }
    Some((level as u8, title.to_string()))
}

fn is_wikipedia_boilerplate_section(title: &str) -> bool {
    matches!(
        title.trim().to_lowercase().as_str(),
        "references"
            | "notes"
            | "footnotes"
            | "citations"
            | "sources"
            | "bibliography"
            | "further reading"
            | "external links"
            | "see also"
            | "works cited"
            | "notes and references"
            | "references and notes"
            | "citations and references"
            | "general and cited references"
            | "general references"
            | "cited sources"
            | "cited works"
            | "reference list"
    )
}

fn format_wiki_paragraphs(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn prune_wiki_sections(sections: Vec<ContextArticleSection>) -> Vec<ContextArticleSection> {
    sections
        .into_iter()
        .filter_map(|mut section| {
            if is_wikipedia_boilerplate_section(&section.title) {
                return None;
            }
            section.subsections = prune_wiki_sections(section.subsections);
            if section.content.is_empty() && section.subsections.is_empty() {
                return None;
            }
            Some(section)
        })
        .collect()
}

fn parse_wikipedia_extract_sections(raw: &str) -> (String, Vec<ContextArticleSection>) {
    struct SectionBuilder {
        title: String,
        level: u8,
        lines: Vec<String>,
        subsections: Vec<ContextArticleSection>,
    }

    impl SectionBuilder {
        fn build(self) -> ContextArticleSection {
            ContextArticleSection {
                title: self.title,
                level: self.level,
                content: format_wiki_paragraphs(&self.lines),
                subsections: self.subsections,
            }
        }
    }

    let mut lead_lines: Vec<String> = Vec::new();
    let mut root_sections: Vec<ContextArticleSection> = Vec::new();
    let mut stack: Vec<SectionBuilder> = Vec::new();

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((level, title)) = parse_wiki_heading_line(trimmed) {
            while stack.last().is_some_and(|top| top.level >= level) {
                let finished = stack.pop().expect("stack non-empty").build();
                if let Some(parent) = stack.last_mut() {
                    parent.subsections.push(finished);
                } else {
                    root_sections.push(finished);
                }
            }
            stack.push(SectionBuilder {
                title,
                level,
                lines: Vec::new(),
                subsections: Vec::new(),
            });
        } else if let Some(current) = stack.last_mut() {
            current.lines.push(trimmed.to_string());
        } else {
            lead_lines.push(trimmed.to_string());
        }
    }

    while let Some(finished) = stack.pop() {
        let built = finished.build();
        if let Some(parent) = stack.last_mut() {
            parent.subsections.push(built);
        } else {
            root_sections.push(built);
        }
    }

    let lead = format_wiki_paragraphs(&lead_lines);
    let sections = prune_wiki_sections(root_sections);
    (lead, sections)
}

// --- Deserialization structs for MusicBrainz & MediaWiki ---

#[derive(Debug, Deserialize)]
struct MbWorkSearchResponse {
    #[serde(default)]
    works: Vec<MbWorkSearchHit>,
}

#[derive(Debug, Deserialize)]
struct MbWorkSearchHit {
    id: String,
    title: String,
    #[serde(default)]
    score: u32,
    #[serde(default)]
    relations: Vec<MbRelation>,
}

#[derive(Debug, Deserialize)]
struct MbWorkDetail {
    id: String,
    title: String,
    #[serde(rename = "type", default)]
    work_type: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    attributes: Vec<MbWorkAttribute>,
    #[serde(default)]
    relations: Vec<MbRelation>,
}

#[derive(Debug, Deserialize)]
struct MbWorkAttribute {
    #[serde(rename = "type", default)]
    attr_type: String,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Deserialize)]
struct MbArtistSearchResponse {
    #[serde(default)]
    artists: Vec<MbArtistSearchHit>,
}

#[derive(Debug, Deserialize)]
struct MbArtistSearchHit {
    id: String,
    name: String,
    #[serde(rename = "type", default)]
    artist_type: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    score: u32,
    #[serde(default)]
    aliases: Vec<MbArtistAlias>,
}

#[derive(Debug, Deserialize)]
struct MbArtistAlias {
    name: String,
}

#[derive(Debug, Deserialize)]
struct MbArtistDetail {
    id: String,
    name: String,
    #[serde(rename = "type", default)]
    artist_type: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    area: Option<MbArea>,
    #[serde(rename = "life-span", default)]
    life_span: Option<MbLifeSpan>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    relations: Vec<MbRelation>,
}

#[derive(Debug, Deserialize)]
struct MbArea {
    name: String,
}

#[derive(Debug, Deserialize)]
struct MbLifeSpan {
    #[serde(default)]
    begin: Option<String>,
    #[serde(default)]
    end: Option<String>,
    #[serde(default)]
    ended: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct MbRelation {
    #[serde(default)]
    url: Option<MbUrlResource>,
    #[serde(default)]
    artist: Option<MbRelatedArtist>,
}

#[derive(Debug, Deserialize)]
struct MbUrlResource {
    resource: String,
}

#[derive(Debug, Deserialize)]
struct MbRelatedArtist {
    name: String,
}

#[derive(Debug, Deserialize)]
struct WikiSearchResponse {
    #[serde(default)]
    query: WikiSearchQuery,
}

#[derive(Debug, Default, Deserialize)]
struct WikiSearchQuery {
    #[serde(default)]
    search: Vec<WikiSearchHit>,
}

#[derive(Debug, Clone, Deserialize)]
struct WikiSearchHit {
    title: String,
    #[serde(default)]
    snippet: String,
}

#[derive(Debug, Deserialize)]
struct WikiQueryResponse {
    #[serde(default)]
    query: WikiPagesQuery,
}

#[derive(Debug, Default, Deserialize)]
struct WikiPagesQuery {
    #[serde(default)]
    pages: Vec<WikiPage>,
}

#[derive(Debug, Deserialize)]
struct WikiPage {
    #[serde(default)]
    title: String,
    #[serde(default)]
    missing: bool,
    #[serde(default)]
    extract: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    thumbnail: Option<WikiThumbnail>,
    #[serde(default)]
    fullurl: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WikiThumbnail {
    source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_composition_title_strips_movement_suffixes() {
        assert_eq!(
            clean_composition_title(
                "Symphony No. 2 in G major \"A London Symphony\": I. Lento - Allegro risoluto"
            ),
            "Symphony No. 2 in G major \"A London Symphony\""
        );
        assert_eq!(
            clean_composition_title("Piano Concerto No. 21 in C major, K. 467 - II. Andante"),
            "Piano Concerto No. 21 in C major, K. 467"
        );
        assert_eq!(
            clean_composition_title("Cello Suite No. 1 in G major, BWV 1007: 1. Prélude"),
            "Cello Suite No. 1 in G major, BWV 1007"
        );
        assert_eq!(
            clean_composition_title("Symphony No. 5 in C minor, Op. 67"),
            "Symphony No. 5 in C minor, Op. 67"
        );
        assert_eq!(
            clean_composition_title_with_composer(
                "Bruckner: Symphonies Nos. 1 - 9 - Symphony No. 1 in C Minor: I. Allegro (1877 Linz Version)",
                Some("Bruckner")
            ),
            "Symphony No. 1 in C Minor"
        );
        assert_eq!(
            clean_composition_title("Symphony No.9 in D / 2. Satz: Tempo II"),
            "Symphony No.9 in D"
        );
        assert_eq!(
            clean_composition_title_with_composer(
                "Sonate en si bémol majeur, D 960: Piano Sonata No. 21 in B-Flat Major, D. 960: II. Andante sostenuto",
                Some("Schubert")
            ),
            "Piano Sonata No. 21 in B-Flat Major, D. 960"
        );
    }

    #[test]
    fn normalize_artist_name_handles_last_first_and_lifespan_parens() {
        assert_eq!(normalize_artist_name("Bruckner, Anton"), "Anton Bruckner");
        assert_eq!(
            normalize_artist_name("Anton Bruckner (1824–1896)"),
            "Anton Bruckner"
        );
        assert_eq!(
            normalize_artist_name("Staatskapelle Dresden"),
            "Staatskapelle Dresden"
        );
    }

    #[test]
    fn build_cache_key_normalizes_accents_and_mbids() {
        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composer,
            title: "Antonín Dvořák".to_string(),
            composer: None,
            catalog: None,
            movement: None,
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Auto,
            cache_only: false,
        };
        assert_eq!(build_cache_key(&req), "composer:antonin-dvorak");

        let req_mbid = ContextLookupRequest {
            musicbrainz_id: Some("819eaeb2-8dd8-48a5-ad07-0f042c72276a".to_string()),
            ..req
        };
        assert_eq!(
            build_cache_key(&req_mbid),
            "composer:mbid:819eaeb2-8dd8-48a5-ad07-0f042c72276a"
        );
    }

    #[test]
    fn extract_url_relations_finds_wikipedia_wikidata_and_imslp() {
        let rels = vec![
            MbRelation {
                url: Some(MbUrlResource {
                    resource: "https://www.wikidata.org/wiki/Q11990".to_string(),
                }),
                artist: None,
            },
            MbRelation {
                url: Some(MbUrlResource {
                    resource: "https://en.wikipedia.org/wiki/Symphony_No._5_(Beethoven)"
                        .to_string(),
                }),
                artist: None,
            },
            MbRelation {
                url: Some(MbUrlResource {
                    resource: "https://imslp.org/wiki/Symphony_No.5,_Op.67_(Beethoven,_Ludwig_van)"
                        .to_string(),
                }),
                artist: None,
            },
        ];

        let (wiki, qid, imslp) = extract_url_relations(&rels);
        assert_eq!(wiki.as_deref(), Some("Symphony No. 5 (Beethoven)"));
        assert_eq!(qid.as_deref(), Some("Q11990"));
        assert_eq!(
            imslp.as_deref(),
            Some("https://imslp.org/wiki/Symphony_No.5,_Op.67_(Beethoven,_Ludwig_van)")
        );
    }

    #[test]
    fn extract_wikipedia_article_ignores_disambiguation_pages() {
        let disambig: WikiQueryResponse = serde_json::from_value(serde_json::json!({
            "query": {
                "pages": [{
                    "title": "Symphony No. 5",
                    "description": "Topics referred to by the same term",
                    "extract": "Symphony No. 5 may refer to..."
                }]
            }
        }))
        .unwrap();
        assert!(extract_wikipedia_article(disambig).is_none());

        let valid: WikiQueryResponse = serde_json::from_value(serde_json::json!({
            "query": {
                "pages": [{
                    "title": "Symphony No. 5 (Beethoven)",
                    "description": "Symphony by Ludwig van Beethoven",
                    "extract": "The Symphony No. 5 in C minor of Ludwig van Beethoven, Op. 67, was written between 1804 and 1808.",
                    "fullurl": "https://en.wikipedia.org/wiki/Symphony_No._5_(Beethoven)"
                }]
            }
        }))
        .unwrap();
        let article = extract_wikipedia_article(valid).expect("valid article");
        assert_eq!(article.title, "Symphony No. 5 (Beethoven)");
        assert_eq!(
            article.description.as_deref(),
            Some("Symphony by Ludwig van Beethoven")
        );
    }

    #[test]
    fn parse_wikidata_enwiki_extracts_title_and_description() {
        let body = serde_json::json!({
            "entities": {
                "Q255": {
                    "sitelinks": {
                        "enwiki": { "title": "Ludwig van Beethoven" }
                    },
                    "descriptions": {
                        "en": { "value": "German composer and pianist (1770–1827)" }
                    }
                }
            }
        });

        let (title, desc) = parse_wikidata_enwiki_response(&body, "Q255");
        assert_eq!(title.as_deref(), Some("Ludwig van Beethoven"));
        assert_eq!(
            desc.as_deref(),
            Some("German composer and pianist (1770–1827)")
        );
    }

    #[test]
    fn encode_base64_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn mb_artist_selection_does_not_confuse_bach_family_or_tie_break_to_last() {
        let candidates = vec![
            MbArtistSearchHit {
                id: "js-bach".to_string(),
                name: "Johann Sebastian Bach".to_string(),
                artist_type: Some("Person".to_string()),
                disambiguation: Some("German composer".to_string()),
                score: 100,
                aliases: vec![MbArtistAlias {
                    name: "J. S. Bach".to_string(),
                }],
            },
            MbArtistSearchHit {
                id: "cpe-bach".to_string(),
                name: "Carl Philipp Emanuel Bach".to_string(),
                artist_type: Some("Person".to_string()),
                disambiguation: Some("German composer".to_string()),
                score: 100,
                aliases: vec![MbArtistAlias {
                    name: "C. P. E. Bach".to_string(),
                }],
            },
            MbArtistSearchHit {
                id: "jc-bach".to_string(),
                name: "Johann Christian Bach".to_string(),
                artist_type: Some("Person".to_string()),
                disambiguation: Some("German composer".to_string()),
                score: 100,
                aliases: vec![MbArtistAlias {
                    name: "J. C. Bach".to_string(),
                }],
            },
        ];

        for query in [
            "Johann Sebastian Bach",
            "J. S. Bach",
            "J.S. Bach",
            "Bach, J. S.",
            "JS Bach",
            "Bach",
        ] {
            let normalized = normalize_artist_name(query);
            let picked =
                select_best_mb_artist(&candidates, &normalized, ContextEntityKind::Composer)
                    .expect("should match J. S. Bach");
            assert_eq!(picked.id, "js-bach", "query '{query}' picked wrong Bach");
        }

        let cpe = select_best_mb_artist(&candidates, "C. P. E. Bach", ContextEntityKind::Composer)
            .expect("should match C. P. E. Bach");
        assert_eq!(cpe.id, "cpe-bach");

        let jc = select_best_mb_artist(
            &candidates,
            "Johann Christian Bach",
            ContextEntityKind::Composer,
        )
        .expect("should match Johann Christian Bach");
        assert_eq!(jc.id, "jc-bach");

        // When only Johann Christian Bach is present, querying Johann Sebastian Bach must NOT match it.
        let only_jc = &candidates[2..];
        assert!(select_best_mb_artist(
            only_jc,
            "Johann Sebastian Bach",
            ContextEntityKind::Composer
        )
        .is_none());
        assert!(
            select_best_mb_artist(only_jc, "J. S. Bach", ContextEntityKind::Composer).is_none()
        );
    }

    #[test]
    fn wikipedia_artist_selection_rejects_wrong_given_names_lists_and_family_pages() {
        let hits = vec![
            WikiSearchHit {
                title: "List of compositions by Johann Sebastian Bach".to_string(),
                snippet: "This is a list of compositions by Johann Sebastian Bach.".to_string(),
            },
            WikiSearchHit {
                title: "Bach family".to_string(),
                snippet: "The Bach family was important in the history of music.".to_string(),
            },
            WikiSearchHit {
                title: "Johann Christian Bach".to_string(),
                snippet: "Johann Christian Bach was a German composer of the Classical era.".to_string(),
            },
            WikiSearchHit {
                title: "Johann Sebastian Bach".to_string(),
                snippet: "Johann Sebastian Bach was a German composer and musician of the Baroque period.".to_string(),
            },
        ];

        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composer,
            title: "Johann Sebastian Bach".to_string(),
            composer: None,
            catalog: None,
            movement: None,
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Auto,
            cache_only: false,
        };
        assert_eq!(
            select_best_wikipedia_hit(&hits, &req).as_deref(),
            Some("Johann Sebastian Bach")
        );

        let req_initials = ContextLookupRequest {
            title: "Bach, J.S.".to_string(),
            ..req.clone()
        };
        assert_eq!(
            select_best_wikipedia_hit(&hits, &req_initials).as_deref(),
            Some("Johann Sebastian Bach")
        );

        // If J. S. Bach is missing from hits, must return None instead of Johann Christian Bach.
        assert!(select_best_wikipedia_hit(&hits[..3], &req).is_none());
    }

    #[test]
    fn person_name_compatibility_handles_strauss_transliterations_and_cache_healing() {
        assert!(!is_artist_name_compatible(
            "Johann Sebastian Bach",
            "Johann Christian Bach",
            ContextEntityKind::Composer
        ));
        assert!(!is_artist_name_compatible(
            "J. S. Bach",
            "Johann Christian Bach",
            ContextEntityKind::Composer
        ));
        assert!(is_artist_name_compatible(
            "J. S. Bach",
            "Johann Sebastian Bach",
            ContextEntityKind::Composer
        ));
        assert!(!is_artist_name_compatible(
            "Johann Strauss II",
            "Johann Strauss I",
            ContextEntityKind::Composer
        ));
        assert!(!is_artist_name_compatible(
            "Wolfgang Amadeus Mozart",
            "Leopold Mozart",
            ContextEntityKind::Composer
        ));
        assert!(is_artist_name_compatible(
            "W. A. Mozart",
            "Wolfgang Amadeus Mozart",
            ContextEntityKind::Composer
        ));
        assert!(is_artist_name_compatible(
            "Sergei Rachmaninoff",
            "Sergei Rachmaninov",
            ContextEntityKind::Composer
        ));
        assert!(is_artist_name_compatible(
            "Peter Ilyich Tchaikovsky",
            "Pyotr Ilyich Tchaikovsky",
            ContextEntityKind::Composer
        ));
        assert!(is_artist_name_compatible(
            "L. v. Beethoven",
            "Ludwig van Beethoven",
            ContextEntityKind::Composer
        ));
        assert_eq!(
            normalize_artist_name("Bach, Johann Sebastian, 1685-1750"),
            "Johann Sebastian Bach"
        );
        assert_eq!(
            normalize_artist_name("Johann Strauss, Jr."),
            "Johann Strauss, Jr."
        );
    }

    #[tokio::test]
    async fn slot_cancellation_aborts_previous_same_slot_without_affecting_other_slot() {
        let db_path = std::env::temp_dir().join(format!(
            "aria-context-cancel-test-{}.sqlite",
            std::process::id()
        ));
        let db = AppDatabase::at(&db_path).expect("temp db");
        let service = ContextService::new(db);

        let (mut comp_rx_1, comp_guard_1) = service.begin_slot(true);
        let (artist_rx_1, _artist_guard_1) = service.begin_slot(false);

        // Starting a second composition lookup cancels the first composition lookup,
        // while leaving the active artist lookup untouched.
        let (comp_rx_2, comp_guard_2) = service.begin_slot(true);
        assert!(*comp_rx_1.borrow());
        assert!(!*artist_rx_1.borrow());
        assert!(!*comp_rx_2.borrow());

        // Dropping the superseded guard must NOT clear the newer active composition slot.
        drop(comp_guard_1);
        service.cancel_in_flight(ContextCancelSlot::Composition);
        assert!(*comp_rx_2.borrow());
        assert!(!*artist_rx_1.borrow());
        drop(comp_guard_2);

        // Cancelling All cancels the remaining artist lookup.
        service.cancel_in_flight(ContextCancelSlot::All);
        assert!(*artist_rx_1.borrow());

        // Verify wait_for_cancel resolves immediately once signalled.
        tokio::time::timeout(Duration::from_millis(50), wait_for_cancel(&mut comp_rx_1))
            .await
            .expect("cancelled receiver should wake immediately");

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn composition_wikipedia_selection_rejects_composer_wife_and_family_biographies() {
        let hits = vec![
            WikiSearchHit {
                title: "Cosima Wagner".to_string(),
                snippet: "Cosima Wagner (née Francesca Gaetana Cosima Liszt; 24 December 1837 – 1 April 1930) was the second wife of Richard Wagner; he composed the Siegfried Idyll for her birthday.".to_string(),
            },
            WikiSearchHit {
                title: "Siegfried Wagner".to_string(),
                snippet: "Siegfried Wagner (6 June 1869 – 4 August 1930) was a German composer and conductor, son of Richard Wagner.".to_string(),
            },
            WikiSearchHit {
                title: "Richard Wagner".to_string(),
                snippet: "Wilhelm Richard Wagner (22 May 1813 – 13 February 1883) was a German composer who wrote Siegfried Idyll.".to_string(),
            },
            WikiSearchHit {
                title: "Siegfried Idyll".to_string(),
                snippet: "The <span class=\"searchmatch\">Siegfried Idyll</span>, WWV 103, is a symphonic poem for chamber orchestra by Richard Wagner.".to_string(),
            },
        ];

        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Siegfried Idyll".to_string(),
            composer: Some("Richard Wagner".to_string()),
            catalog: Some("WWV 103".to_string()),
            movement: None,
            album: None,
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Auto,
            cache_only: false,
        };

        assert_eq!(
            select_best_wikipedia_hit(&hits, &req).as_deref(),
            Some("Siegfried Idyll")
        );
        // When only biographies appear in search hits, must return None instead of Cosima Wagner.
        assert!(select_best_wikipedia_hit(&hits[..3], &req).is_none());

        // Translated title fallback still resolves when clearly a composition.
        let translated_hits = vec![
            hits[0].clone(),
            WikiSearchHit {
                title: "The Flying Dutchman (opera)".to_string(),
                snippet: "The Flying Dutchman (German: Der fliegende Holländer) is an opera by Richard Wagner.".to_string(),
            },
        ];
        let dutchman_req = ContextLookupRequest {
            title: "Der fliegende Holländer".to_string(),
            catalog: None,
            ..req
        };
        assert_eq!(
            select_best_wikipedia_hit(&translated_hits, &dutchman_req).as_deref(),
            Some("The Flying Dutchman (opera)")
        );

        // Post-fetch / stale-cache biography guard.
        assert!(looks_like_person_biography(
            Some("Second wife of Richard Wagner (1837–1930)"),
            "Cosima Wagner (24 December 1837 – 1 April 1930) was the daughter of Franz Liszt."
        ));
        assert!(looks_like_person_biography(
            Some("German composer and theatre director (1813–1883)"),
            "Wilhelm Richard Wagner (22 May 1813 – 13 February 1883) was a German composer."
        ));
        assert!(!looks_like_person_biography(
            Some("Symphonic poem by Richard Wagner"),
            "The Siegfried Idyll, WWV 103, is a symphonic poem for chamber orchestra by Richard Wagner."
        ));
        assert!(!looks_like_person_biography(
            Some("Symphony by Anton Bruckner (1865–1866)"),
            "Symphony No. 1 in C minor, WAB 101, was completed by Anton Bruckner in 1866."
        ));
    }

    #[test]
    fn parse_wikipedia_extract_builds_hierarchy_and_prunes_boilerplate() {
        let raw = "\
The Symphony No. 5 in C minor, Op. 67, was written by Ludwig van Beethoven.
It was first performed in Vienna in 1808.

== History ==
Beethoven began sketching themes in 1804.

=== Composition ===
Work continued alongside the Pastoral Symphony.

==== Early sketches ====
Drafts appear in the Landsberg 6 sketchbook.

=== Premiere ===
The premiere took place at the Theater an der Wien.

== Instrumentation ==
The work is scored for piccolo, flutes, oboes, clarinets, bassoons, horns, trumpets, trombones, timpani, and strings.

== Empty Section ==

== See also ==
List of compositions by Ludwig van Beethoven

== References ==
Grove Music Online.

== External links ==
IMSLP score.
";

        let (lead, sections) = parse_wikipedia_extract_sections(raw);
        assert_eq!(
            lead,
            "The Symphony No. 5 in C minor, Op. 67, was written by Ludwig van Beethoven.\n\nIt was first performed in Vienna in 1808."
        );
        assert_eq!(sections.len(), 2);

        let history = &sections[0];
        assert_eq!(history.title, "History");
        assert_eq!(history.level, 2);
        assert_eq!(history.content, "Beethoven began sketching themes in 1804.");
        assert_eq!(history.subsections.len(), 2);

        let composition = &history.subsections[0];
        assert_eq!(composition.title, "Composition");
        assert_eq!(composition.level, 3);
        assert_eq!(
            composition.content,
            "Work continued alongside the Pastoral Symphony."
        );
        assert_eq!(composition.subsections.len(), 1);
        assert_eq!(composition.subsections[0].title, "Early sketches");
        assert_eq!(composition.subsections[0].level, 4);

        let premiere = &history.subsections[1];
        assert_eq!(premiere.title, "Premiere");
        assert_eq!(premiere.level, 3);

        let instrumentation = &sections[1];
        assert_eq!(instrumentation.title, "Instrumentation");
        assert_eq!(instrumentation.level, 2);
        assert!(instrumentation.subsections.is_empty());
    }

    #[test]
    fn has_current_wiki_payload_upgrades_legacy_wikipedia_cache_entries() {
        let legacy_wiki = ContextNotesResponse {
            cache_key: "composer:ludwig-van-beethoven".to_string(),
            kind: ContextEntityKind::Composer,
            found: true,
            title: "Ludwig van Beethoven".to_string(),
            subtitle: Some("German composer".to_string()),
            summary: Some("Intro only.".to_string()),
            sections: Vec::new(),
            thumbnail_url: None,
            facts: Vec::new(),
            source_label: "Wikipedia + MusicBrainz".to_string(),
            links: vec![ContextExternalLink {
                label: "Wikipedia".to_string(),
                url: "https://en.wikipedia.org/wiki/Ludwig_van_Beethoven".to_string(),
            }],
            fetched_at: Utc::now().to_rfc3339(),
            from_cache: true,
            is_ai_generated: false,
            model_id: None,
            cache_version: 0,
        };
        assert!(!has_current_wiki_payload(&legacy_wiki));

        let upgraded_wiki = ContextNotesResponse {
            cache_version: CONTEXT_CACHE_VERSION,
            ..legacy_wiki.clone()
        };
        assert!(has_current_wiki_payload(&upgraded_wiki));

        let ai_note = ContextNotesResponse {
            is_ai_generated: true,
            source_label: "Gemini (gemini-2.5-flash)".to_string(),
            links: Vec::new(),
            ..legacy_wiki.clone()
        };
        assert!(has_current_wiki_payload(&ai_note));

        let mb_only = ContextNotesResponse {
            source_label: "MusicBrainz".to_string(),
            links: vec![ContextExternalLink {
                label: "MusicBrainz".to_string(),
                url: "https://musicbrainz.org/artist/example".to_string(),
            }],
            ..legacy_wiki
        };
        assert!(has_current_wiki_payload(&mb_only));
    }

    #[test]
    fn finalize_context_lookup_ignores_single_source_failures() {
        let wiki_only_found = ContextNotesResponse {
            cache_key: "composition:beethoven:op67:symphony-5".to_string(),
            kind: ContextEntityKind::Composition,
            found: true,
            title: "Symphony No. 5 (Beethoven)".to_string(),
            subtitle: Some("Symphony by Ludwig van Beethoven".to_string()),
            summary: Some("Written between 1804 and 1808.".to_string()),
            sections: Vec::new(),
            thumbnail_url: None,
            facts: Vec::new(),
            source_label: "Wikipedia".to_string(),
            links: vec![ContextExternalLink {
                label: "Wikipedia".to_string(),
                url: "https://en.wikipedia.org/wiki/Symphony_No._5_(Beethoven)".to_string(),
            }],
            fetched_at: Utc::now().to_rfc3339(),
            from_cache: false,
            is_ai_generated: false,
            model_id: None,
            cache_version: CONTEXT_CACHE_VERSION,
        };

        // Wiki found + MusicBrainz failed -> ignore MusicBrainz failure and return Wikipedia only.
        let (res, should_cache) = finalize_context_lookup(
            wiki_only_found.clone(),
            None,
            false,
            Some("MusicBrainz returned status 503"),
            true,
            None,
        )
        .expect("wiki-only result should succeed despite MB error");
        assert!(res.found);
        assert_eq!(res.source_label, "Wikipedia");
        assert!(should_cache);

        // MusicBrainz found + Wiki failed -> ignore Wikipedia failure and return MusicBrainz only.
        let mb_only_found = ContextNotesResponse {
            summary: None,
            facts: vec![ContextFact {
                label: "Key".to_string(),
                value: "C minor".to_string(),
            }],
            source_label: "MusicBrainz".to_string(),
            links: vec![ContextExternalLink {
                label: "MusicBrainz".to_string(),
                url: "https://musicbrainz.org/work/example".to_string(),
            }],
            ..wiki_only_found.clone()
        };
        let (res, should_cache) = finalize_context_lookup(
            mb_only_found,
            None,
            true,
            None,
            false,
            Some("Wikipedia article HTTP error: timeout"),
        )
        .expect("MB-only result should succeed despite Wiki error");
        assert!(res.found);
        assert_eq!(res.source_label, "MusicBrainz");
        assert!(should_cache);

        // Wiki returned no results + MusicBrainz failed -> ignore MB error, return found=false without caching.
        let not_found = ContextNotesResponse {
            found: false,
            summary: None,
            facts: Vec::new(),
            source_label: "Wikipedia / MusicBrainz".to_string(),
            links: Vec::new(),
            ..wiki_only_found.clone()
        };
        let (res, should_cache) = finalize_context_lookup(
            not_found.clone(),
            None,
            false,
            Some("MusicBrainz returned status 503"),
            true,
            None,
        )
        .expect("no-result wiki + MB error should not surface an error");
        assert!(!res.found);
        assert!(!should_cache);

        // Both succeeded with no results -> return found=false and cache negative result.
        let (res, should_cache) =
            finalize_context_lookup(not_found.clone(), None, true, None, true, None)
                .expect("both empty should return Ok(not found)");
        assert!(!res.found);
        assert!(should_cache);

        // Both failed -> return Err when no stale cache fallback exists.
        let err = finalize_context_lookup(
            not_found,
            None,
            false,
            Some("MB timeout"),
            false,
            Some("Wiki timeout"),
        )
        .expect_err("both sources failing should return an error");
        assert!(err.contains("Wiki timeout"));
        assert!(err.contains("MB timeout"));
    }

    #[test]
    fn numbered_symphony_rejects_instrument_and_wrong_symphony_hits() {
        let req = ContextLookupRequest {
            kind: ContextEntityKind::Composition,
            title: "Symphony No. 11 in E-Flat Major, Hob. I:11: IV. Finale. Presto".to_string(),
            composer: Some("Joseph Haydn".to_string()),
            catalog: Some("Hob. I:11: IV".to_string()),
            movement: None,
            album: Some("Haydn: The Complete Symphonies".to_string()),
            musicbrainz_id: None,
            force_refresh: false,
            source_mode: ContextSourceMode::Auto,
            cache_only: false,
        };

        assert_eq!(clean_catalog_for_lookup("Hob. I:11: IV"), "Hob. I:11");
        let cleaned = clean_composition_title_with_composer(&req.title, Some("Haydn"));
        assert_eq!(cleaned, "Symphony No. 11 in E-Flat Major, Hob. I:11");
        assert_eq!(
            canonical_numbered_work_wiki_title(&cleaned, Some("Haydn")).as_deref(),
            Some("Symphony No. 11 (Haydn)")
        );
        assert_eq!(
            build_wikipedia_search_query(&req),
            "Symphony No. 11 in E-Flat Major, Hob. I:11 Haydn"
        );

        let bad_hits = vec![
            WikiSearchHit {
                title: "Cor anglais".to_string(),
                snippet: "The cor anglais is a double-reed woodwind instrument in the oboe family. Haydn used it in his Symphony No. 22 in E-flat major.".to_string(),
            },
            WikiSearchHit {
                title: "Symphony No. 22 (Haydn)".to_string(),
                snippet: "Symphony No. 22 in E-flat major, Hob. I:22, by Joseph Haydn is nicknamed The Philosopher.".to_string(),
            },
            WikiSearchHit {
                title: "Symphony No. 11 (Shostakovich)".to_string(),
                snippet: "Symphony No. 11 in G minor, Op. 103, by Dmitri Shostakovich.".to_string(),
            },
        ];
        assert!(select_best_wikipedia_hit(&bad_hits, &req).is_none());

        let mut mixed_hits = bad_hits;
        mixed_hits.push(WikiSearchHit {
            title: "Symphony No. 11 (Haydn)".to_string(),
            snippet: "Symphony No. 11 in E-flat major, Hoboken I/11, is a symphony by Joseph Haydn.".to_string(),
        });
        assert_eq!(
            select_best_wikipedia_hit(&mixed_hits, &req).as_deref(),
            Some("Symphony No. 11 (Haydn)")
        );

        // Post-fetch / stale-cache guard rejects Cor anglais, wrong symphony number, and wrong composer.
        assert!(!is_valid_composition_article(
            &req,
            "Cor anglais",
            Some("Double-reed woodwind instrument"),
            "The cor anglais is a double-reed woodwind instrument in the oboe family."
        ));
        assert!(!is_valid_composition_article(
            &req,
            "Symphony No. 22 (Haydn)",
            Some("Symphony by Joseph Haydn"),
            "Symphony No. 22 in E-flat major by Joseph Haydn."
        ));
        assert!(!is_valid_composition_article(
            &req,
            "Symphony No. 11 (Shostakovich)",
            Some("Symphony by Dmitri Shostakovich"),
            "Symphony No. 11 in G minor by Dmitri Shostakovich."
        ));
        assert!(is_valid_composition_article(
            &req,
            "Symphony No. 11 (Haydn)",
            Some("Symphony by Joseph Haydn"),
            "Symphony No. 11 in E-flat major, Hoboken I/11, is a symphony by Joseph Haydn."
        ));

        // Instrument concertos / sonatas must still be accepted even if an instrument is mentioned.
        let concerto_req = ContextLookupRequest {
            title: "Oboe Concerto in C major, K. 314".to_string(),
            composer: Some("Wolfgang Amadeus Mozart".to_string()),
            catalog: Some("K. 314".to_string()),
            ..req
        };
        assert!(is_valid_composition_article(
            &concerto_req,
            "Oboe Concerto (Mozart)",
            Some("Concerto for oboe and orchestra by Wolfgang Amadeus Mozart"),
            "The Oboe Concerto in C major, K. 314, was composed by Wolfgang Amadeus Mozart for the oboe, a woodwind instrument."
        ));
    }
}
