//! Tier 3 Score Source Resolver:
//! 1. Local sidecar `.rntxt` / `.analysis.txt` next to the audio file (offline override).
//! 2. Cached or fetched `MarkGotham/When-in-Rome` human-annotated RomanText corpus on GitHub
//!    (~1,294 classical movements across Beethoven, Mozart, Bach, Haydn, Schubert, Chopin, etc.).
//!
//! All network lookups run on background worker threads with strict timeouts and persistent local
//! disk caching, never touching real-time audio paths. If no score matches (or offline & uncached),
//! returns `None` so callers seamlessly fall back to Simple (Tier 1+2) analysis.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aria_domain::TonalityMetadataHint;
use aria_playback::score_align::ScoreSourceInput;
use deunicode::deunicode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const WHEN_IN_ROME_TREE_URL: &str =
    "https://api.github.com/repos/MarkGotham/When-in-Rome/git/trees/master?recursive=1";
const WHEN_IN_ROME_RAW_BASE: &str =
    "https://raw.githubusercontent.com/MarkGotham/When-in-Rome/master/";
const INDEX_TTL_SECS: u64 = 14 * 24 * 3600; // 14 days
const USER_AGENT: &str = "AriaPlayer/0.8.1 (+https://github.com/kjpus/aria)";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedCorpusIndex {
    fetched_unix_secs: u64,
    paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GitTreeResponse {
    tree: Vec<GitTreeEntry>,
}

#[derive(Debug, Deserialize)]
struct GitTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
}

fn score_cache_root() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        return aria_domain::android_cache_dir().join("tonality_scores");
    }
    #[cfg(not(target_os = "android"))]
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("aria")
        .join("tonality_scores")
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn load_or_fetch_when_in_rome_index_default(cancel: &AtomicBool) -> Option<Vec<String>> {
    let cache_root = score_cache_root();
    load_or_fetch_when_in_rome_index(&cache_root, cancel)
}

pub fn load_or_fetch_when_in_rome_analysis_default(
    corpus_path: &str,
    cancel: &AtomicBool,
) -> Option<String> {
    let cache_root = score_cache_root();
    load_or_fetch_when_in_rome_analysis(&cache_root, corpus_path, cancel)
}

/// Resolve a Tier 3 RomanText score source for the given track (local sidecar first, then
/// cached/online When-in-Rome corpus). Returns `None` if no matching score source is available.
pub fn resolve_score_source_blocking(
    audio_path: &Path,
    hint: &TonalityMetadataHint,
    cancel: &AtomicBool,
) -> Option<ScoreSourceInput> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    // 1. Local sidecar override (`<stem>.rntxt` or `<stem>.analysis.txt`)
    if let Some(local) = try_load_local_sidecar(audio_path) {
        return Some(local);
    }

    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    // 2. When-in-Rome corpus lookup (disk-cached index + disk-cached analysis.txt)
    let cache_root = score_cache_root();
    let index_paths = load_or_fetch_when_in_rome_index(&cache_root, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let matched_path = match_when_in_rome_path(&index_paths, hint)?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let romantext = load_or_fetch_when_in_rome_analysis(&cache_root, &matched_path, cancel)?;
    let label = format_when_in_rome_label(&matched_path);
    Some(ScoreSourceInput {
        source_label: label,
        romantext,
    })
}

fn try_load_local_sidecar(audio_path: &Path) -> Option<ScoreSourceInput> {
    let parent = audio_path.parent()?;
    let stem = audio_path.file_stem()?.to_str()?;
    let candidates = [
        parent.join(format!("{stem}.rntxt")),
        parent.join(format!("{stem}.analysis.txt")),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            if let Ok(content) = fs::read_to_string(&candidate) {
                if !content.trim().is_empty() {
                    let name = candidate
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("sidecar.rntxt");
                    return Some(ScoreSourceInput {
                        source_label: format!("Local score · {name}"),
                        romantext: content,
                    });
                }
            }
        }
    }
    None
}

fn build_http_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(12))
        .build()
        .ok()
}

fn run_small_async<F, T>(future: F) -> Option<T>
where
    F: std::future::Future<Output = Option<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    rt.block_on(future)
}

fn load_or_fetch_when_in_rome_index(
    cache_root: &Path,
    cancel: &AtomicBool,
) -> Option<Vec<String>> {
    let index_file = cache_root.join("when_in_rome_index_v1.json");
    let now = now_unix_secs();
    let cached: Option<CachedCorpusIndex> = fs::read_to_string(&index_file)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    if let Some(ref c) = cached {
        if !c.paths.is_empty() && now.saturating_sub(c.fetched_unix_secs) < INDEX_TTL_SECS {
            return Some(c.paths.clone());
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return cached.map(|c| c.paths);
    }

    let fetched = run_small_async(async {
        let client = build_http_client()?;
        let resp = client.get(WHEN_IN_ROME_TREE_URL).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let tree: GitTreeResponse = resp.json().await.ok()?;
        let paths: Vec<String> = tree
            .tree
            .into_iter()
            .filter(|e| e.entry_type == "blob" && e.path.ends_with("/analysis.txt"))
            .map(|e| e.path)
            .collect();
        if paths.is_empty() {
            None
        } else {
            Some(paths)
        }
    });

    if let Some(paths) = fetched {
        let _ = fs::create_dir_all(cache_root);
        let entry = CachedCorpusIndex {
            fetched_unix_secs: now,
            paths: paths.clone(),
        };
        if let Ok(json) = serde_json::to_string(&entry) {
            let _ = fs::write(&index_file, json);
        }
        return Some(paths);
    }

    // Offline fallback: use stale cache if present
    cached.map(|c| c.paths).filter(|p| !p.is_empty())
}

fn load_or_fetch_when_in_rome_analysis(
    cache_root: &Path,
    corpus_path: &str,
    cancel: &AtomicBool,
) -> Option<String> {
    let packs_dir = cache_root.join("when_in_rome");
    let mut hasher = Sha256::new();
    hasher.update(corpus_path.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    let cache_file = packs_dir.join(format!("{}.rntxt", &digest[..24]));

    if let Ok(cached) = fs::read_to_string(&cache_file) {
        if !cached.trim().is_empty() {
            return Some(cached);
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    // Percent-encode path segments cleanly (RFC 3986, preserves `/` separators)
    let encoded_path: String = corpus_path
        .split('/')
        .map(percent_encode_path_segment)
        .collect::<Vec<_>>()
        .join("/");
    let url = format!("{WHEN_IN_ROME_RAW_BASE}{encoded_path}");

    let fetched = run_small_async(async {
        let client = build_http_client()?;
        let resp = client.get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    })?;

    let _ = fs::create_dir_all(&packs_dir);
    let _ = fs::write(&cache_file, &fetched);
    Some(fetched)
}

fn percent_encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for byte in seg.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~' | b',' | b'(' | b')');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn format_when_in_rome_label(corpus_path: &str) -> String {
    let parts: Vec<&str> = corpus_path.split('/').collect();
    // Corpus/<genre>/<Composer>/<set>/<movement>/analysis.txt
    if parts.len() >= 5 {
        let composer_last = parts[2].split(',').next().unwrap_or(parts[2]).replace('_', " ");
        let work_part = parts[3].replace('_', " ");
        let tail = if parts.len() >= 6 {
            format!("{} / {}", work_part, parts[4].replace('_', " "))
        } else {
            work_part
        };
        return format!("When-in-Rome · {composer_last} {tail}");
    }
    "When-in-Rome".into()
}

#[derive(Debug, Clone, Default)]
struct TrackQuery {
    composer_tokens: Vec<String>,
    full_text_norm: String,
    movement_text_norm: String,
    opus: Option<(u32, Option<u32>)>,
    kv: Option<u32>,
    bwv: Option<u32>,
    deutsch: Option<u32>,
    searle: Option<u32>,
    woo: Option<u32>,
    lesure: Option<u32>,
    symphony_num: Option<u32>,
    movement_num: Option<u32>,
}

fn normalize_ascii_lower(s: &str) -> String {
    deunicode(s)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_track_query(hint: &TonalityMetadataHint) -> TrackQuery {
    let composer_norm = normalize_ascii_lower(hint.composer.as_deref().unwrap_or_default());
    let mut composer_tokens: Vec<String> = composer_norm
        .split_whitespace()
        .filter(|w| w.len() >= 3 && !matches!(*w, "van" | "von" | "der" | "de" | "del" | "the"))
        .map(String::from)
        .collect();
    // Normalize common German/Russian spelling variants
    if composer_tokens.iter().any(|t| t == "tschaikowsky" || t == "chaikovsky") {
        composer_tokens.push("tchaikovsky".into());
    }

    let raw_title = hint.title.as_deref().unwrap_or_default();
    let raw_work = hint.work.as_deref().unwrap_or_default();
    let raw_mov = hint.movement.as_deref().unwrap_or_default();
    let raw_cat = hint.catalog.as_deref().unwrap_or_default();

    let combined_raw = format!("{raw_work} {raw_cat} {raw_title} {raw_mov}");
    let full_text_norm = normalize_ascii_lower(&combined_raw);

    // Prefer explicit movement field, or after-colon part of title
    let mov_source = if !raw_mov.is_empty() {
        raw_mov
    } else if let Some((_, after)) = raw_title.rsplit_once(':') {
        after
    } else {
        raw_title
    };
    let movement_text_norm = normalize_ascii_lower(mov_source);

    let mut opus = extract_opus_and_no(&combined_raw);
    let mut kv = extract_prefixed_num(&combined_raw, &["k.", "kv.", "kv", "k"]);
    let bwv = extract_prefixed_num(&combined_raw, &["bwv"]);
    let deutsch = extract_prefixed_num(&combined_raw, &["d.", "d"]);
    let searle = extract_prefixed_num(&combined_raw, &["s.", "s"]);
    let woo = extract_prefixed_num(&combined_raw, &["woo"]);
    let lesure = extract_prefixed_num(&combined_raw, &["l.", "l"]);
    let symphony_num = extract_symphony_num(&full_text_norm);
    let movement_num = extract_movement_number(mov_source);

    // Standard classical catalog aliases when Opus / Köchel numbers are omitted from tags
    let is_beethoven = composer_tokens.iter().any(|t| t == "beethoven");
    let is_mozart = composer_tokens.iter().any(|t| t == "mozart");

    if opus.is_none() && is_beethoven {
        opus = infer_beethoven_opus(&full_text_norm);
    }
    if kv.is_none() && is_mozart {
        kv = infer_mozart_kv(&full_text_norm);
    }

    TrackQuery {
        composer_tokens,
        full_text_norm,
        movement_text_norm,
        opus,
        kv,
        bwv,
        deutsch,
        searle,
        woo,
        lesure,
        symphony_num,
        movement_num,
    }
}

fn extract_numbered_form(norm: &str, form_keywords: &[&str]) -> Option<u32> {
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    for (idx, &tok) in tokens.iter().enumerate() {
        if form_keywords.contains(&tok) {
            for &next in tokens.iter().skip(idx + 1).take(3) {
                if matches!(next, "no" | "nr" | "num" | "number") {
                    continue;
                }
                if let Ok(n) = next.parse::<u32>() {
                    if (1..=40).contains(&n) {
                        return Some(n);
                    }
                }
                break;
            }
        }
    }
    None
}

fn infer_beethoven_opus(norm: &str) -> Option<(u32, Option<u32>)> {
    if norm.contains("quartet") || norm.contains("streichquartett") {
        if norm.contains("harp") || norm.contains("harfen") {
            return Some((74, None));
        }
        if norm.contains("serioso") {
            return Some((95, None));
        }
        if let Some(n) = extract_numbered_form(norm, &["quartet", "streichquartett"]) {
            return match n {
                1 => Some((18, Some(1))),
                2 => Some((18, Some(2))),
                3 => Some((18, Some(3))),
                4 => Some((18, Some(4))),
                5 => Some((18, Some(5))),
                6 => Some((18, Some(6))),
                7 => Some((59, Some(1))),
                8 => Some((59, Some(2))),
                9 => Some((59, Some(3))),
                10 => Some((74, None)),
                11 => Some((95, None)),
                12 => Some((127, None)),
                13 => Some((130, None)),
                14 => Some((131, None)),
                15 => Some((132, None)),
                16 => Some((135, None)),
                _ => None,
            };
        }
    }

    if norm.contains("sonata") || norm.contains("klaviersonate") || norm.contains("sonate") {
        // Avoid matching violin/cello sonatas against piano sonata opus numbers
        if norm.contains("violin") || norm.contains("cello") || norm.contains("violoncello") {
            return None;
        }
        if norm.contains("pathetique") {
            return Some((13, None));
        }
        if norm.contains("moonlight") || norm.contains("mondschein") {
            return Some((27, Some(2)));
        }
        if norm.contains("pastorale") && !norm.contains("symphony") {
            return Some((28, None));
        }
        if norm.contains("tempest") || norm.contains("sturm") {
            return Some((31, Some(2)));
        }
        if norm.contains("waldstein") {
            return Some((53, None));
        }
        if norm.contains("appassionata") {
            return Some((57, None));
        }
        if norm.contains("les adieux") || norm.contains("lebewohl") {
            return Some((81, None));
        }
        if norm.contains("hammerklavier") {
            return Some((106, None));
        }
        if let Some(n) = extract_numbered_form(norm, &["sonata", "klaviersonate", "sonate"]) {
            return match n {
                1 => Some((2, Some(1))),
                2 => Some((2, Some(2))),
                3 => Some((2, Some(3))),
                4 => Some((7, None)),
                5 => Some((10, Some(1))),
                6 => Some((10, Some(2))),
                7 => Some((10, Some(3))),
                8 => Some((13, None)),
                9 => Some((14, Some(1))),
                10 => Some((14, Some(2))),
                11 => Some((22, None)),
                12 => Some((26, None)),
                13 => Some((27, Some(1))),
                14 => Some((27, Some(2))),
                15 => Some((28, None)),
                16 => Some((31, Some(1))),
                17 => Some((31, Some(2))),
                18 => Some((31, Some(3))),
                19 => Some((49, Some(1))),
                20 => Some((49, Some(2))),
                21 => Some((53, None)),
                22 => Some((54, None)),
                23 => Some((57, None)),
                24 => Some((78, None)),
                25 => Some((79, None)),
                26 => Some((81, None)),
                27 => Some((90, None)),
                28 => Some((101, None)),
                29 => Some((106, None)),
                30 => Some((109, None)),
                31 => Some((110, None)),
                32 => Some((111, None)),
                _ => None,
            };
        }
    }

    None
}

fn infer_mozart_kv(norm: &str) -> Option<u32> {
    if !(norm.contains("sonata") || norm.contains("klaviersonate") || norm.contains("sonate")) {
        return None;
    }
    if norm.contains("violin") || norm.contains("cello") || norm.contains("duo") {
        return None;
    }
    if norm.contains("alla turca") || norm.contains("turkish march") {
        return Some(331);
    }
    if norm.contains("facile") || norm.contains("semplice") {
        return Some(545);
    }
    if let Some(n) = extract_numbered_form(norm, &["sonata", "klaviersonate", "sonate"]) {
        return match n {
            1 => Some(279),
            2 => Some(280),
            3 => Some(281),
            4 => Some(282),
            5 => Some(283),
            6 => Some(284),
            7 => Some(309),
            8 => Some(310),
            9 => Some(311),
            10 => Some(330),
            11 => Some(331),
            12 => Some(332),
            13 => Some(333),
            14 => Some(457),
            15 => Some(533),
            16 => Some(545),
            17 => Some(570),
            18 => Some(576),
            _ => None,
        };
    }
    None
}

fn extract_opus_and_no(raw: &str) -> Option<(u32, Option<u32>)> {
    let lower = deunicode(raw).to_lowercase();
    let bytes = lower.as_bytes();
    let mut fallback: Option<(u32, Option<u32>)> = None;
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_boundary && lower[i..].starts_with("op") {
            let mut j = i + 2;
            if j < bytes.len() && lower[j..].starts_with("us") {
                j += 2;
            }
            if j < bytes.len() && (bytes[j] == b'.' || bytes[j] == b' ' || bytes[j].is_ascii_digit()) {
                while j < bytes.len() && (bytes[j] == b'.' || bytes[j] == b' ' || bytes[j] == b'_') {
                    j += 1;
                }
                let num_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > num_start {
                    if let Ok(op_num) = lower[num_start..j].parse::<u32>() {
                        // Look closely ahead (within 14 chars) for `no. M` / `no M` / `/ M`
                        let tail = &lower[j..(j + 14).min(lower.len())];
                        let sub_no = extract_sub_number(tail);
                        if sub_no.is_some() {
                            return Some((op_num, sub_no));
                        }
                        if fallback.is_none() {
                            fallback = Some((op_num, None));
                        }
                    }
                }
            }
        }
        i += 1;
    }
    fallback
}

fn extract_sub_number(tail: &str) -> Option<u32> {
    let trimmed = tail.trim_start_matches([' ', ',', '.', '_', 'a', 'b']);
    if let Some(rest) = trimmed
        .strip_prefix("no.")
        .or_else(|| trimmed.strip_prefix("no "))
        .or_else(|| trimmed.strip_prefix("no"))
        .or_else(|| trimmed.strip_prefix("nr."))
        .or_else(|| trimmed.strip_prefix("nr "))
        .or_else(|| trimmed.strip_prefix('/'))
    {
        let digits: String = rest
            .trim_start_matches([' ', '.', '_'])
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            return digits.parse().ok();
        }
    }
    None
}

fn extract_prefixed_num(raw: &str, prefixes: &[&str]) -> Option<u32> {
    let lower = deunicode(raw).to_lowercase();
    let bytes = lower.as_bytes();
    for &pref in prefixes {
        let mut i = 0usize;
        while i + pref.len() < bytes.len() {
            let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if at_boundary && lower[i..].starts_with(pref) {
                let mut j = i + pref.len();
                // Require separator or digit immediately after prefix (for single-letter like "k" or "d")
                if pref.len() == 1
                    && j < bytes.len()
                    && !matches!(bytes[j], b'.' | b' ' | b'0'..=b'9')
                {
                    i += 1;
                    continue;
                }
                while j < bytes.len() && matches!(bytes[j], b'.' | b' ' | b'_') {
                    j += 1;
                }
                let start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start {
                    // Ensure not followed immediately by letters of another word (e.g. "d minor" wouldn't have digits anyway)
                    if let Ok(val) = lower[start..j].parse::<u32>() {
                        if val > 0 {
                            return Some(val);
                        }
                    }
                }
            }
            i += 1;
        }
    }
    None
}

fn extract_symphony_num(norm: &str) -> Option<u32> {
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    for (idx, &tok) in tokens.iter().enumerate() {
        if tok == "symphony" || tok == "sinfonie" || tok == "symphonie" {
            for &next in tokens.iter().skip(idx + 1).take(3) {
                if next == "no" || next == "nr" {
                    continue;
                }
                if let Ok(n) = next.parse::<u32>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn extract_movement_number(mov_raw: &str) -> Option<u32> {
    let trimmed = mov_raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Check leading Roman numeral ("I.", "II.", "III.", "IV.", "V.") or Arabic ("1.", "2.", "01 ")
    let first_tok = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | ':' | '-' | ')'))
        .find(|s| !s.is_empty())?;

    if let Some(n) = parse_roman_movement(first_tok) {
        return Some(n);
    }
    if let Ok(n) = first_tok.parse::<u32>() {
        if (1..=30).contains(&n) {
            return Some(n);
        }
    }

    // Look for "No. <N>" or "Mov. <N>" anywhere in movement string
    let norm = normalize_ascii_lower(trimmed);
    let words: Vec<&str> = norm.split_whitespace().collect();
    for i in 0..words.len() {
        if matches!(words[i], "no" | "nr" | "mov" | "movement" | "mvt" | "part") {
            if let Some(&next) = words.get(i + 1) {
                if let Ok(n) = next.parse::<u32>() {
                    if (1..=30).contains(&n) {
                        return Some(n);
                    }
                }
                if let Some(n) = parse_roman_movement(next) {
                    return Some(n);
                }
            }
        }
    }

    None
}

fn parse_roman_movement(tok: &str) -> Option<u32> {
    match tok.to_ascii_uppercase().as_str() {
        "I" => Some(1),
        "II" => Some(2),
        "III" => Some(3),
        "IV" => Some(4),
        "V" => Some(5),
        "VI" => Some(6),
        "VII" => Some(7),
        "VIII" => Some(8),
        "IX" => Some(9),
        "X" => Some(10),
        "XI" => Some(11),
        "XII" => Some(12),
        _ => None,
    }
}

/// Match a track's classical metadata strictly against the `When-in-Rome` corpus index.
/// Returns `None` unless composer, work/catalog, and movement align cleanly (avoiding false positives).
pub fn match_when_in_rome_path(paths: &[String], hint: &TonalityMetadataHint) -> Option<String> {
    let query = build_track_query(hint);
    if query.composer_tokens.is_empty() {
        return None;
    }

    let mut best_path: Option<&str> = None;
    let mut best_score: i32 = 0;

    for path in paths {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() < 5 || parts[0] != "Corpus" {
            continue;
        }
        let genre_seg = normalize_ascii_lower(parts[1]);
        let composer_seg = normalize_ascii_lower(parts[2]);
        let set_seg = normalize_ascii_lower(parts[3]);
        let mov_seg = if parts.len() >= 6 {
            normalize_ascii_lower(parts[4])
        } else {
            String::new()
        };

        // 1. Composer surname MUST match the first surname token of the corpus composer folder
        let corpus_surname = composer_seg.split_whitespace().next().unwrap_or("");
        if corpus_surname.is_empty() || !query.composer_tokens.iter().any(|t| t == corpus_surname) {
            continue;
        }

        // 2. Reject obvious genre mismatches
        if is_genre_conflict(&query.full_text_norm, &genre_seg) {
            continue;
        }

        let path_combined_raw = format!("{} {}", parts[3], parts.get(4).copied().unwrap_or(""));
        let path_norm = normalize_ascii_lower(&path_combined_raw);

        let mut score: i32 = 0;
        let mut work_matched = false;

        // 3a. Mozart K. numbers (`K545`, `K279`, etc.)
        if let Some(kv) = query.kv {
            if let Some(path_kv) = extract_prefixed_num(&path_combined_raw, &["k.", "kv", "k"]) {
                if path_kv == kv {
                    score += 80;
                    work_matched = true;
                } else {
                    continue;
                }
            }
        }

        // 3b. Opus + optional No. (`Op018_No1`, `Op002_No1`, `Op20_No1`, `Op.96`, `Preludes,_Op.28/20`, `Op12_No1`)
        let mut opus_collection_sub_matched = false;
        if !work_matched {
            if let Some((q_op, q_no)) = query.opus {
                if let Some((p_op, p_no)) = extract_opus_and_no(&path_combined_raw) {
                    if p_op == q_op {
                        let mov_leading_num = mov_seg
                            .split_whitespace()
                            .next()
                            .and_then(|t| t.parse::<u32>().ok());
                        match (q_no, p_no) {
                            (Some(a), Some(b)) if a == b => {
                                score += 85;
                                work_matched = true;
                            }
                            (Some(_), Some(_)) => continue,
                            (None, None) => {
                                score += 75;
                                work_matched = true;
                            }
                            // Collection folder with Opus only (`Preludes,_Op.28/20`, `Kinderszenen,_Op.15/7`, `6_Songs,_Op.3/3_...`)
                            (Some(a), None) if mov_leading_num == Some(a) => {
                                score += 85;
                                work_matched = true;
                                opus_collection_sub_matched = true;
                            }
                            (None, Some(_)) | (Some(_), None) => {
                                score += 45;
                                work_matched = true;
                            }
                        }
                    }
                }
            }
        }

        // 3c. Schubert Deutsch numbers (`D.795`, `D.957`, `D.839`, etc.)
        if !work_matched {
            if let Some(d_num) = query.deutsch {
                if let Some(path_d) = extract_prefixed_num(&path_combined_raw, &["d.", "d"]) {
                    if path_d == d_num {
                        score += 80;
                        work_matched = true;
                    }
                }
            }
        }

        // 3d. Bach WTC Book I (`BWV 846..869`) and Book II (`BWV 870..893`)
        if !work_matched && corpus_surname == "bach" && set_seg.contains("well tempered clavier") {
            let is_book_2 = set_seg.ends_with(" ii") || set_seg.contains("clavier ii");
            let is_book_1 = !is_book_2 && set_seg.contains("clavier i");
            let mov_wtc_num = mov_seg
                .split_whitespace()
                .next()
                .and_then(|t| t.parse::<u32>().ok());
            if let Some(bwv) = query.bwv {
                let expected = if is_book_1 && (846..=869).contains(&bwv) {
                    Some(bwv - 845)
                } else if is_book_2 && (870..=893).contains(&bwv) {
                    Some(bwv - 869)
                } else {
                    None
                };
                if let (Some(exp), Some(path_num)) = (expected, mov_wtc_num) {
                    if path_num == exp {
                        score += 95;
                        work_matched = true;
                    } else {
                        continue;
                    }
                }
            }
        }

        // 3e. Liszt Searle numbers (`S160`), Beethoven WoO (`WoO_80`), Debussy Lesure (`L.75`)
        if !work_matched {
            if let Some(s_num) = query.searle {
                if let Some(path_s) = extract_prefixed_num(&path_combined_raw, &["s.", "s"]) {
                    if path_s == s_num {
                        score += 75;
                        work_matched = true;
                    }
                }
            }
        }
        if !work_matched {
            if let Some(woo_num) = query.woo {
                if let Some(path_woo) = extract_prefixed_num(&path_combined_raw, &["woo"]) {
                    if path_woo == woo_num {
                        score += 95;
                        work_matched = true;
                    }
                }
            }
        }
        if !work_matched && corpus_surname == "debussy" {
            if let Some(l_num) = query.lesure {
                if let Some(path_l) = extract_prefixed_num(&path_combined_raw, &["l.", "l"]) {
                    if path_l == l_num {
                        score += 75;
                        work_matched = true;
                    }
                }
            }
        }

        // 3f. Symphonies (`Symphony_104`)
        if !work_matched {
            if let Some(sym) = query.symphony_num {
                if let Some(path_sym) = extract_symphony_num(&path_norm) {
                    if path_sym == sym {
                        score += 80;
                        work_matched = true;
                    }
                }
            }
        }

        // 3g. Distinctive title token overlap (Lieder / Kinderszenen / Seasons / Clair de Lune)
        if !work_matched && !mov_seg.is_empty() && !mov_seg.chars().all(|c| c.is_ascii_digit()) {
            let mov_words: Vec<&str> = mov_seg
                .split_whitespace()
                .filter(|w| w.len() >= 4 && !w.chars().all(|c| c.is_ascii_digit()))
                .collect();
            if !mov_words.is_empty() {
                let matched_words = mov_words
                    .iter()
                    .filter(|w| query.full_text_norm.contains(*w))
                    .count();
                if matched_words >= 2 || (mov_words.len() == 1 && matched_words == 1 && mov_words[0].len() >= 5) {
                    score += 65 + (matched_words as i32 * 5);
                    work_matched = true;
                }
            }
        }

        if !work_matched {
            continue;
        }

        // 4. Movement number verification when corpus path ends in a numeric movement folder (`1`, `2`, `3`, `4`)
        if !mov_seg.is_empty() && mov_seg.chars().all(|c| c.is_ascii_digit()) {
            let corpus_mov_num = mov_seg.parse::<u32>().ok();
            // Skip movement check if already matched by Bach WTC BWV number (01..24) or Opus collection sub-number
            let is_bach_wtc = corpus_surname == "bach" && set_seg.contains("well tempered clavier");
            if !is_bach_wtc {
                if opus_collection_sub_matched {
                    score += 30;
                } else {
                    match (query.movement_num, corpus_mov_num) {
                        (Some(q_m), Some(c_m)) if q_m == c_m => {
                            score += 30;
                        }
                        // Mismatched or unknown movement on a multi-movement corpus work -> reject!
                        _ => continue,
                    }
                }
            }
        } else if !mov_seg.is_empty() {
            // Skip song/movement word check if already matched exactly by Opus+No in parts[4] (e.g., Grieg `Op12_No1`),
            // Beethoven `WoO_80`, or Bach WTC Book II `16_fugue`
            let is_exact_piece_folder = (corpus_surname == "bach"
                && set_seg.contains("well tempered clavier"))
                || extract_opus_and_no(parts.get(4).copied().unwrap_or("")).is_some()
                || extract_prefixed_num(parts.get(4).copied().unwrap_or(""), &["woo"]).is_some();

            if is_exact_piece_folder {
                score += 20;
            } else {
                // Named movement/song folder (e.g. `01_Das_Wandern`): check song title or leading track number
                let first_num = mov_seg
                    .split_whitespace()
                    .next()
                    .and_then(|t| t.parse::<u32>().ok());
                let song_words: Vec<&str> = mov_seg
                    .split_whitespace()
                    .filter(|w| w.len() >= 4 && !w.chars().all(|c| c.is_ascii_digit()))
                    .collect();
                let title_hit = song_words
                    .iter()
                    .any(|w| query.movement_text_norm.contains(*w) || query.full_text_norm.contains(*w));
                let num_hit = first_num.is_some()
                    && (first_num == query.movement_num
                        || (opus_collection_sub_matched && first_num == query.opus.and_then(|(_, n)| n)));

                if title_hit {
                    score += 30;
                } else if num_hit {
                    score += 20;
                } else if !song_words.is_empty() {
                    // Song title clearly differs from requested track inside a cycle (e.g., Die schöne Müllerin)
                    continue;
                }
            }
        }

        // Genre boost when genre keywords agree
        if genre_matches(&query.full_text_norm, &genre_seg) {
            score += 15;
        }

        if score > best_score {
            best_score = score;
            best_path = Some(path.as_str());
        }
    }

    if best_score >= 90 {
        best_path.map(String::from)
    } else {
        None
    }
}

fn is_genre_conflict(full_text_norm: &str, genre_seg: &str) -> bool {
    if (full_text_norm.contains("symphony")
        || full_text_norm.contains("serenade")
        || full_text_norm.contains("concerto"))
        && (genre_seg.contains("piano sonatas")
            || genre_seg.contains("quartets")
            || genre_seg.contains("lieder"))
    {
        return true;
    }
    if full_text_norm.contains("quartet") && genre_seg.contains("piano sonatas") {
        return true;
    }
    if full_text_norm.contains("piano sonata") && genre_seg.contains("quartets") {
        return true;
    }
    false
}

fn genre_matches(full_text_norm: &str, genre_seg: &str) -> bool {
    (full_text_norm.contains("sonata") && genre_seg.contains("piano sonatas"))
        || (full_text_norm.contains("quartet") && genre_seg.contains("quartets"))
        || (full_text_norm.contains("symphony") && genre_seg.contains("orchestral"))
        || (full_text_norm.contains("chorale") && genre_seg.contains("choral"))
        || (full_text_norm.contains("variation") && genre_seg.contains("variations"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_corpus() -> Vec<String> {
        vec![
            "Corpus/Piano_Sonatas/Mozart,_Wolfgang_Amadeus/K545/1/analysis.txt".into(),
            "Corpus/Piano_Sonatas/Mozart,_Wolfgang_Amadeus/K545/2/analysis.txt".into(),
            "Corpus/Piano_Sonatas/Beethoven,_Ludwig_van/Op013(Pathetique)/1/analysis.txt".into(),
            "Corpus/Piano_Sonatas/Beethoven,_Ludwig_van/Op027_No2(Moonlight)/1/analysis.txt".into(),
            "Corpus/Quartets/Beethoven,_Ludwig_van/Op018_No1/1/analysis.txt".into(),
            "Corpus/Quartets/Beethoven,_Ludwig_van/Op018_No1/2/analysis.txt".into(),
            "Corpus/Piano_Sonatas/Beethoven,_Ludwig_van/Op002_No1/1/analysis.txt".into(),
            "Corpus/Variations_and_Grounds/Beethoven,_Ludwig_van/_/WoO_80/analysis.txt".into(),
            "Corpus/Keyboard_Other/Bach,_Johann_Sebastian/The_Well-Tempered_Clavier_I/01/analysis.txt".into(),
            "Corpus/Keyboard_Other/Bach,_Johann_Sebastian/The_Well-Tempered_Clavier_II/16_fugue/analysis.txt".into(),
            "Corpus/Keyboard_Other/Chopin,_Frédéric/Preludes,_Op.28/20/analysis.txt".into(),
            "Corpus/Keyboard_Other/Grieg,_Edvard/Lyric_Pieces/Op12_No1/analysis.txt".into(),
            "Corpus/Keyboard_Other/Debussy,_Claude/Suite_Bergamasque,_L.75/3_Clair/analysis.txt".into(),
            "Corpus/Orchestral/Haydn,_Franz_Joseph/Symphony_104/1/analysis.txt".into(),
            "Corpus/OpenScore-LiederCorpus/Schubert,_Franz/Die_schöne_Müllerin,_D.795/01_Das_Wandern/analysis.txt".into(),
            "Corpus/OpenScore-LiederCorpus/Schubert,_Franz/Die_schöne_Müllerin,_D.795/02_Wohin/analysis.txt".into(),
        ]
    }

    #[test]
    fn matches_mozart_k545_and_rejects_unlisted_k525() {
        let corpus = sample_corpus();

        let k545 = TonalityMetadataHint {
            composer: Some("Wolfgang Amadeus Mozart".into()),
            work: Some("Piano Sonata No. 16 in C major, K. 545".into()),
            movement: Some("I. Allegro".into()),
            catalog: Some("K. 545".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &k545).as_deref(),
            Some("Corpus/Piano_Sonatas/Mozart,_Wolfgang_Amadeus/K545/1/analysis.txt")
        );

        // Mozart Piano Sonata No. 16 WITHOUT K. number should also match via standard alias!
        let sonata16_no_k = TonalityMetadataHint {
            composer: Some("Wolfgang Amadeus Mozart".into()),
            work: Some("Piano Sonata No. 16 in C major".into()),
            movement: Some("II. Andante".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &sonata16_no_k).as_deref(),
            Some("Corpus/Piano_Sonatas/Mozart,_Wolfgang_Amadeus/K545/2/analysis.txt")
        );

        // Mozart K. 525 (Eine kleine Nachtmusik) is NOT in sample corpus -> must return None!
        let k525 = TonalityMetadataHint {
            composer: Some("Wolfgang Amadeus Mozart".into()),
            work: Some("Serenade in G, A Little Night Music, K. 525".into()),
            movement: Some("II. Romance (Andante)".into()),
            catalog: Some("K. 525".into()),
            ..Default::default()
        };
        assert_eq!(match_when_in_rome_path(&corpus, &k525), None);
    }

    #[test]
    fn matches_beethoven_quartet_bach_wtc_and_schubert_lied() {
        let corpus = sample_corpus();

        let op18 = TonalityMetadataHint {
            composer: Some("Ludwig van Beethoven".into()),
            work: Some("String Quartet No. 1 in F major, Op. 18 No. 1".into()),
            movement: Some("II. Adagio affettuoso ed appassionato".into()),
            catalog: Some("Op. 18 No. 1".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &op18).as_deref(),
            Some("Corpus/Quartets/Beethoven,_Ludwig_van/Op018_No1/2/analysis.txt")
        );

        let bwv846 = TonalityMetadataHint {
            composer: Some("Johann Sebastian Bach".into()),
            work: Some("The Well-Tempered Clavier, Book I: Prelude in C major, BWV 846".into()),
            catalog: Some("BWV 846".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &bwv846).as_deref(),
            Some("Corpus/Keyboard_Other/Bach,_Johann_Sebastian/The_Well-Tempered_Clavier_I/01/analysis.txt")
        );

        let schubert = TonalityMetadataHint {
            composer: Some("Franz Schubert".into()),
            work: Some("Die schöne Müllerin, D. 795".into()),
            movement: Some("2. Wohin?".into()),
            catalog: Some("D. 795".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &schubert).as_deref(),
            Some("Corpus/OpenScore-LiederCorpus/Schubert,_Franz/Die_schöne_Müllerin,_D.795/02_Wohin/analysis.txt")
        );
    }

    #[test]
    fn matches_nicknames_collections_wtc2_grieg_debussy_and_woo() {
        let corpus = sample_corpus();

        // Beethoven Moonlight without Opus number
        let moonlight = TonalityMetadataHint {
            composer: Some("Ludwig van Beethoven".into()),
            title: Some("Piano Sonata No. 14 in C-sharp minor 'Moonlight' – I. Adagio sostenuto".into()),
            movement: Some("I. Adagio sostenuto".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &moonlight).as_deref(),
            Some("Corpus/Piano_Sonatas/Beethoven,_Ludwig_van/Op027_No2(Moonlight)/1/analysis.txt")
        );

        // Beethoven Pathétique without Opus number
        let pathetique = TonalityMetadataHint {
            composer: Some("Ludwig van Beethoven".into()),
            work: Some("Piano Sonata No. 8 in C minor (Pathétique)".into()),
            movement: Some("1. Grave – Allegro di molto e con brio".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &pathetique).as_deref(),
            Some("Corpus/Piano_Sonatas/Beethoven,_Ludwig_van/Op013(Pathetique)/1/analysis.txt")
        );

        // Chopin Prelude Op. 28 No. 20 (collection subfolder)
        let chopin = TonalityMetadataHint {
            composer: Some("Frédéric Chopin".into()),
            title: Some("Prelude in C minor, Op. 28, No. 20".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &chopin).as_deref(),
            Some("Corpus/Keyboard_Other/Chopin,_Frédéric/Preludes,_Op.28/20/analysis.txt")
        );

        // Grieg Lyric Pieces Op. 12 No. 1 (Opus in subfolder)
        let grieg = TonalityMetadataHint {
            composer: Some("Edvard Grieg".into()),
            work: Some("Lyric Pieces, Op. 12".into()),
            title: Some("Arietta, Op. 12 No. 1".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &grieg).as_deref(),
            Some("Corpus/Keyboard_Other/Grieg,_Edvard/Lyric_Pieces/Op12_No1/analysis.txt")
        );

        // Bach WTC Book II BWV 885
        let wtc2 = TonalityMetadataHint {
            composer: Some("Johann Sebastian Bach".into()),
            title: Some("Well-Tempered Clavier Book II: Fugue in G minor, BWV 885".into()),
            catalog: Some("BWV 885".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &wtc2).as_deref(),
            Some("Corpus/Keyboard_Other/Bach,_Johann_Sebastian/The_Well-Tempered_Clavier_II/16_fugue/analysis.txt")
        );

        // Debussy Clair de Lune
        let debussy = TonalityMetadataHint {
            composer: Some("Claude Debussy".into()),
            work: Some("Suite bergamasque, L. 75".into()),
            movement: Some("III. Clair de lune".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &debussy).as_deref(),
            Some("Corpus/Keyboard_Other/Debussy,_Claude/Suite_Bergamasque,_L.75/3_Clair/analysis.txt")
        );

        // Beethoven WoO 80
        let woo80 = TonalityMetadataHint {
            composer: Some("Ludwig van Beethoven".into()),
            title: Some("32 Variations in C minor, WoO 80".into()),
            ..Default::default()
        };
        assert_eq!(
            match_when_in_rome_path(&corpus, &woo80).as_deref(),
            Some("Corpus/Variations_and_Grounds/Beethoven,_Ludwig_van/_/WoO_80/analysis.txt")
        );
    }
}
