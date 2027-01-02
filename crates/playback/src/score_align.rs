//! Tier 3 Score-Aligned Harmonic Analysis:
//! - Parses RomanText (`analysis.txt` / `.rntxt`, e.g., When-in-Rome / DCML corpora).
//! - Synthesizes beat-level 12-bin harmonic chroma templates from `(local_key, roman_numeral)`.
//! - Aligns decoded audio chroma frames to the symbolic score via slope-constrained Banded DTW.
//! - Rejects low-confidence alignments cleanly so callers fall back to Simple (Tier 1+2) analysis.

use std::collections::BTreeMap;

use aria_domain::{
    TonalityChordEvent, TonalityKey, TonalityMode, TonalitySegment,
};

use crate::tonality::{describe_key_relation, make_key};

const MAX_DTW_FRAMES: usize = 640;

const MAJOR_SCALE_OFFSETS: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_SCALE_OFFSETS: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];

const DIATONIC_MAJOR_WEIGHTS: [f32; 12] = [
    0.24, 0.01, 0.11, 0.01, 0.14, 0.10, 0.02, 0.21, 0.01, 0.08, 0.01, 0.08,
];
const DIATONIC_MINOR_WEIGHTS: [f32; 12] = [
    0.22, 0.01, 0.10, 0.13, 0.02, 0.10, 0.01, 0.21, 0.06, 0.02, 0.06, 0.06,
];

#[derive(Debug, Clone)]
pub struct ScoreChordEvent {
    pub beat_start: f32,
    pub beat_end: f32,
    pub measure: u32,
    pub local_key: TonalityKey,
    pub chord_label: String,
    pub chroma: [f32; 12],
}

#[derive(Debug, Clone)]
pub struct ParsedRomanTextScore {
    pub title: Option<String>,
    pub composer: Option<String>,
    pub home_key: TonalityKey,
    pub events: Vec<ScoreChordEvent>,
    pub total_beats: f32,
}

#[derive(Debug, Clone)]
pub struct ScoreSourceInput {
    pub source_label: String,
    pub romantext: String,
}

#[derive(Debug, Clone)]
pub struct AlignedScoreResult {
    pub home_key: TonalityKey,
    pub segments: Vec<TonalitySegment>,
    pub chord_events: Vec<TonalityChordEvent>,
    pub alignment_score: f32,
    pub semitone_correction: i8,
    pub tuning_cents: f32,
    pub tuning_hz: f32,
    pub tuning_label: Option<String>,
}

/// Parse a RomanText (`.rntxt` / When-in-Rome `analysis.txt`) document into beat-indexed
/// harmonic events with synthesized 12-bin chroma templates.
pub fn parse_romantext(input: &str) -> Option<ParsedRomanTextScore> {
    let mut title: Option<String> = None;
    let mut composer: Option<String> = None;
    let mut beats_per_measure: f32 = 4.0;
    let mut current_key: Option<TonalityKey> = None;
    let mut home_key: Option<TonalityKey> = None;

    // Store per-measure raw events (beat_in_measure_0based, key, chord_label, chroma)
    type RawMeasureEvent = (f32, TonalityKey, String, [f32; 12]);
    let mut measure_map: BTreeMap<u32, (f32, Vec<RawMeasureEvent>)> = BTreeMap::new();
    let mut measure_order: Vec<u32> = Vec::new();

    for raw_line in input.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('%') || line.starts_with('#') {
            continue;
        }

        // Metadata headers
        if let Some(rest) = strip_header_prefix(line, "Composer:") {
            if !rest.is_empty() {
                composer = Some(rest.to_string());
            }
            continue;
        }
        if let Some(rest) = strip_header_prefix(line, "Title:") {
            if !rest.is_empty() {
                title = Some(rest.to_string());
            }
            continue;
        }
        if let Some(rest) = strip_header_prefix(line, "Time Signature:") {
            if let Some(bpm) = parse_time_signature_beats(rest) {
                beats_per_measure = bpm;
            }
            continue;
        }
        if strip_header_prefix(line, "Analyst:").is_some()
            || strip_header_prefix(line, "Proofreader:").is_some()
            || strip_header_prefix(line, "Note:").is_some()
            || strip_header_prefix(line, "Form:").is_some()
            || strip_header_prefix(line, "Pedal:").is_some()
        {
            continue;
        }

        // Measure lines start with `m<digit>`
        if !line.starts_with('m')
            || !line
                .as_bytes()
                .get(1)
                .is_some_and(|b| b.is_ascii_digit())
        {
            continue;
        }

        // Handle measure-copy directives like `m60=m1` or `m60-68=m1-9`
        let first_tok = line.split_whitespace().next().unwrap_or("");
        if let Some((dst_spec, src_spec)) = first_tok.split_once('=') {
            if let Some(copies) = parse_measure_copy_directive(dst_spec, src_spec) {
                for (dst_m, src_m) in copies {
                    if let Some((src_bpm, src_ev)) = measure_map.get(&src_m).cloned() {
                        if !measure_map.contains_key(&dst_m) {
                            measure_order.push(dst_m);
                        }
                        if let Some(last) = src_ev.last() {
                            current_key = Some(last.1.clone());
                        }
                        measure_map.insert(dst_m, (src_bpm, src_ev));
                    }
                }
                continue;
            }
        }

        let mut tokens = line.split_whitespace();
        let m_tok = tokens.next().unwrap_or("");
        // Skip alternate endings like `m12b` (keep primary pass `m12` or `m12a`)
        if m_tok.ends_with('b') || m_tok.ends_with('c') {
            continue;
        }
        let Some(measure_num) = parse_measure_number(m_tok) else {
            continue;
        };

        let mut current_beat: f32 = 0.0;
        let mut measure_events: Vec<(f32, TonalityKey, String, [f32; 12])> = Vec::new();

        for tok in tokens {
            if tok == "||" || tok == "|" || tok.starts_with("var") {
                continue;
            }
            // Beat offset marker e.g. `b2`, `b3.5`, `b4.5`
            if let Some(beat_str) = tok.strip_prefix('b') {
                if let Ok(b_val) = beat_str.parse::<f32>() {
                    if (1.0..=32.0).contains(&b_val) {
                        current_beat = (b_val - 1.0).max(0.0);
                        continue;
                    }
                }
            }

            // Key change marker e.g. `C:`, `g:`, `Eb:`, `B-:`, `f#:`
            if let Some(key_str) = tok.strip_suffix(':') {
                if let Some(parsed_key) = parse_romantext_key(key_str) {
                    if home_key.is_none() {
                        home_key = Some(parsed_key.clone());
                    }
                    current_key = Some(parsed_key);
                    continue;
                }
            }

            // Combined `Key:Chord` without space (occasionally seen in corpora)
            let chord_tok = if let Some((k_part, c_part)) = tok.split_once(':') {
                if let Some(parsed_key) = parse_romantext_key(k_part) {
                    if home_key.is_none() {
                        home_key = Some(parsed_key.clone());
                    }
                    current_key = Some(parsed_key);
                }
                c_part
            } else {
                tok
            };

            if chord_tok.is_empty() {
                continue;
            }

            let Some(ref active_key) = current_key else {
                continue;
            };

            let clean_label = clean_roman_label(chord_tok);
            if clean_label.is_empty() {
                continue;
            }
            if let Some(chroma) = synthesize_chord_chroma(active_key, &clean_label) {
                measure_events.push((current_beat, active_key.clone(), clean_label, chroma));
            }
        }

        if !measure_map.contains_key(&measure_num) {
            measure_order.push(measure_num);
        }
        measure_map.insert(measure_num, (beats_per_measure, measure_events));
    }

    let resolved_home = home_key?;
    if measure_order.is_empty() {
        return None;
    }

    // Flatten measures into continuous beat timeline, carrying forward last chord across empty/held measures
    let mut events: Vec<ScoreChordEvent> = Vec::new();
    let mut cursor_beat: f32 = 0.0;
    let mut last_key = resolved_home.clone();
    let mut last_chord = if resolved_home.mode == TonalityMode::Major {
        "I".to_string()
    } else {
        "i".to_string()
    };
    let mut last_chroma = synthesize_chord_chroma(&last_key, &last_chord)
        .unwrap_or_else(|| key_diatonic_chroma(&last_key));

    for m_num in measure_order {
        let Some((m_bpm, m_events)) = measure_map.get(&m_num) else {
            continue;
        };
        let m_len = if m_num == 0 {
            // Pickup measure: length is remaining beats after first event or 1 beat
            m_events
                .first()
                .map(|(b, _, _, _)| (*m_bpm - *b).clamp(0.5, *m_bpm))
                .unwrap_or(1.0)
        } else {
            *m_bpm
        };

        if m_events.is_empty() {
            events.push(ScoreChordEvent {
                beat_start: cursor_beat,
                beat_end: cursor_beat + m_len,
                measure: m_num,
                local_key: last_key.clone(),
                chord_label: last_chord.clone(),
                chroma: last_chroma,
            });
            cursor_beat += m_len;
            continue;
        }

        let base_beat = if m_num == 0 {
            m_events.first().map(|(b, _, _, _)| *b).unwrap_or(0.0)
        } else {
            0.0
        };

        for idx in 0..m_events.len() {
            let (b_start_raw, ref key, ref chord, chroma) = m_events[idx];
            let b_start = (b_start_raw - base_beat).clamp(0.0, m_len);
            let b_end = if idx + 1 < m_events.len() {
                (m_events[idx + 1].0 - base_beat).clamp(b_start + 0.125, m_len)
            } else {
                m_len
            };

            if idx == 0 && b_start > 0.05 {
                events.push(ScoreChordEvent {
                    beat_start: cursor_beat,
                    beat_end: cursor_beat + b_start,
                    measure: m_num,
                    local_key: last_key.clone(),
                    chord_label: last_chord.clone(),
                    chroma: last_chroma,
                });
            }

            events.push(ScoreChordEvent {
                beat_start: cursor_beat + b_start,
                beat_end: cursor_beat + b_end,
                measure: m_num,
                local_key: key.clone(),
                chord_label: chord.clone(),
                chroma,
            });
            last_key = key.clone();
            last_chord = chord.clone();
            last_chroma = chroma;
        }

        cursor_beat += m_len;
    }

    if events.len() < 4 || cursor_beat <= 0.0 {
        return None;
    }

    Some(ParsedRomanTextScore {
        title,
        composer,
        home_key: resolved_home,
        events,
        total_beats: cursor_beat,
    })
}

fn strip_header_prefix<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_bytes = prefix.as_bytes();
    if line
        .as_bytes()
        .get(..prefix_bytes.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix_bytes))
    {
        Some(line[prefix_bytes.len()..].trim())
    } else {
        None
    }
}

fn parse_time_signature_beats(raw: &str) -> Option<f32> {
    let token = raw.split_whitespace().next()?;
    let (num_s, den_s) = token.split_once('/')?;
    let num: f32 = num_s.parse().ok()?;
    let den: f32 = den_s.parse().ok()?;
    if num <= 0.0 || den <= 0.0 {
        return None;
    }
    // Express measure length in beat units matching RomanText `b<n>` convention:
    // Compound meters (6/8, 9/8, 12/8) typically use 2, 3, 4 dotted-quarter beats in RomanText,
    // while simple meters use `num` beats.
    if (den - 8.0).abs() < 0.01 && (num == 6.0 || num == 9.0 || num == 12.0) {
        Some(num / 3.0)
    } else {
        Some(num)
    }
}

fn parse_measure_number(tok: &str) -> Option<u32> {
    let rest = tok.strip_prefix('m')?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn parse_measure_copy_directive(dst: &str, src: &str) -> Option<Vec<(u32, u32)>> {
    let parse_range = |spec: &str| -> Option<(u32, u32)> {
        let s = spec.strip_prefix('m').unwrap_or(spec);
        if let Some((a, b)) = s.split_once('-') {
            let start = a.trim_start_matches('m').parse::<u32>().ok()?;
            let end = b.trim_start_matches('m').parse::<u32>().ok()?;
            if end >= start && end - start <= 256 {
                return Some((start, end));
            }
            return None;
        }
        let single = s.parse::<u32>().ok()?;
        Some((single, single))
    };
    let (d0, d1) = parse_range(dst)?;
    let (s0, s1) = parse_range(src)?;
    if d1 - d0 != s1 - s0 {
        return None;
    }
    Some((0..=(d1 - d0)).map(|i| (d0 + i, s0 + i)).collect())
}

/// Parse RomanText key tokens (`C`, `g`, `Eb`, `B-`, `f#`, `F♯`, `bb`, etc.).
/// Uppercase letter = Major, lowercase letter = Minor.
pub fn parse_romantext_key(tok: &str) -> Option<TonalityKey> {
    let mut chars = tok.trim().chars();
    let letter = chars.next()?;
    let (base_pc, mode): (i8, TonalityMode) = match letter {
        'C' => (0, TonalityMode::Major),
        'D' => (2, TonalityMode::Major),
        'E' => (4, TonalityMode::Major),
        'F' => (5, TonalityMode::Major),
        'G' => (7, TonalityMode::Major),
        'A' => (9, TonalityMode::Major),
        'B' => (11, TonalityMode::Major),
        'c' => (0, TonalityMode::Minor),
        'd' => (2, TonalityMode::Minor),
        'e' => (4, TonalityMode::Minor),
        'f' => (5, TonalityMode::Minor),
        'g' => (7, TonalityMode::Minor),
        'a' => (9, TonalityMode::Minor),
        'b' => (11, TonalityMode::Minor),
        _ => return None,
    };

    let mut acc: i8 = 0;
    for ch in chars {
        match ch {
            '#' | '♯' => acc += 1,
            'b' | '-' | '♭' => acc -= 1,
            _ => return None,
        }
    }
    let pc = (base_pc + acc).rem_euclid(12) as u8;
    Some(make_key(pc, mode))
}

fn clean_roman_label(raw: &str) -> String {
    // Strip bracketed additions like `[no3][add4]` and trailing punctuation
    let mut out = String::with_capacity(raw.len());
    let mut in_bracket = false;
    for ch in raw.chars() {
        match ch {
            '[' => in_bracket = true,
            ']' => in_bracket = false,
            ';' | ',' | '(' | ')' => {}
            _ if !in_bracket => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn key_diatonic_chroma(key: &TonalityKey) -> [f32; 12] {
    let base = match key.mode {
        TonalityMode::Major => DIATONIC_MAJOR_WEIGHTS,
        TonalityMode::Minor => DIATONIC_MINOR_WEIGHTS,
    };
    let mut out = [0.0f32; 12];
    let root = (key.pitch_class % 12) as usize;
    for i in 0..12 {
        out[(root + i) % 12] = base[i];
    }
    normalize_chroma_12(&mut out);
    out
}

fn normalize_chroma_12(v: &mut [f32; 12]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Return the chord root pitch class (`0..=11`) for a Roman numeral chord inside `key`.
pub fn roman_chord_root_pc(key: &TonalityKey, roman: &str) -> Option<u8> {
    if let Some((num_part, target_part)) = roman.split_once('/') {
        if !target_part.starts_with('o') {
            let tonicized = resolve_secondary_key(key, target_part).unwrap_or_else(|| key.clone());
            return roman_chord_root_pc(&tonicized, num_part);
        }
    }
    let tones = chord_pitch_classes(key, roman)?;
    tones.first().map(|(pc, _)| *pc % 12)
}

/// Synthesize a 12-bin expected audio chroma vector for a Roman numeral chord inside `key`.
pub fn synthesize_chord_chroma(key: &TonalityKey, roman: &str) -> Option<[f32; 12]> {
    // Handle secondary / applied chords (`V65/V`, `viio7/ii`, `V/V/V`),
    // while preserving RomanText ASCII half-diminished `/o` (`ii/o65`, `vii/o7`).
    if let Some((num_part, target_part)) = roman.split_once('/') {
        if !target_part.starts_with('o') {
            let tonicized = resolve_secondary_key(key, target_part).unwrap_or_else(|| key.clone());
            return synthesize_chord_chroma(&tonicized, num_part);
        }
    }

    let tones = chord_pitch_classes(key, roman)?;
    let mut chroma = [0.0f32; 12];

    for (idx, &(pc, weight)) in tones.iter().enumerate() {
        chroma[(pc % 12) as usize] += weight;
        // Subtle 3rd harmonic overtone on the chord root/bass helps match real acoustic spectra
        if idx == 0 {
            chroma[((pc + 7) % 12) as usize] += 0.14 * weight;
        }
    }

    // Blend gentle diatonic key context for passing tones / arpeggios
    let key_ctx = key_diatonic_chroma(key);
    for i in 0..12 {
        chroma[i] += 0.18 * key_ctx[i];
    }

    normalize_chroma_12(&mut chroma);
    Some(chroma)
}

fn resolve_secondary_key(base_key: &TonalityKey, target_chain: &str) -> Option<TonalityKey> {
    if let Some((first, rest)) = target_chain.split_once('/') {
        let parent = resolve_secondary_key(base_key, rest)?;
        return resolve_secondary_key(&parent, first);
    }
    let (degree_pc, is_upper, _) = parse_roman_degree(base_key, target_chain)?;
    let mode = if is_upper {
        TonalityMode::Major
    } else {
        TonalityMode::Minor
    };
    Some(make_key(degree_pc, mode))
}

fn chord_pitch_classes(key: &TonalityKey, roman: &str) -> Option<Vec<(u8, f32)>> {
    let trimmed = roman.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tonic = key.pitch_class % 12;

    // Cadential 6/4: tonic triad over dominant bass
    if trimmed.eq_ignore_ascii_case("Cad64") {
        let third = if key.mode == TonalityMode::Major { 4 } else { 3 };
        return Some(vec![
            ((tonic + 7) % 12, 1.0),
            (tonic, 0.90),
            ((tonic + third) % 12, 0.80),
        ]);
    }

    // Neapolitan chord (N, N6)
    if trimmed == "N" || trimmed.starts_with("N6") {
        let root = (tonic + 1) % 12;
        return Some(vec![
            (root, 1.0),
            ((root + 4) % 12, 0.82),
            ((root + 7) % 12, 0.85),
        ]);
    }

    // Augmented sixth chords (It6, Fr43, Ger65)
    if trimmed.starts_with("Ger") {
        return Some(vec![
            ((tonic + 8) % 12, 1.0),
            (tonic, 0.82),
            ((tonic + 3) % 12, 0.75),
            ((tonic + 6) % 12, 0.88),
        ]);
    }
    if trimmed.starts_with("Fr") {
        return Some(vec![
            ((tonic + 8) % 12, 1.0),
            (tonic, 0.82),
            ((tonic + 2) % 12, 0.75),
            ((tonic + 6) % 12, 0.88),
        ]);
    }
    if trimmed.starts_with("It") {
        return Some(vec![
            ((tonic + 8) % 12, 1.0),
            (tonic, 0.85),
            ((tonic + 6) % 12, 0.88),
        ]);
    }

    let (root, is_upper, suffix) = parse_roman_degree(key, trimmed)?;
    let is_dim = suffix.contains('o') || suffix.contains('°');
    let is_half_dim = suffix.contains('ø') || suffix.contains('%') || suffix.contains("/o");
    let is_aug = suffix.contains('+');
    let has_seventh = suffix.contains('7')
        || suffix.contains("65")
        || suffix.contains("43")
        || suffix.contains("42")
        || suffix == "2"
        || suffix.ends_with('2')
        || suffix.contains('9');

    let (third, fifth) = if is_dim || is_half_dim {
        (3u8, 6u8)
    } else if is_aug {
        (4u8, 8u8)
    } else if is_upper {
        (4u8, 7u8)
    } else {
        (3u8, 7u8)
    };

    let mut tones = vec![
        (root, 1.0f32),
        ((root + third) % 12, 0.80),
        ((root + fifth) % 12, 0.85),
    ];

    if has_seventh {
        let rel_deg = (root + 12 - tonic) % 12;
        let seventh = if is_dim && !is_half_dim {
            9u8 // fully diminished 7th
        } else if is_upper
            && ((rel_deg == 0 && !suffix.contains('b'))
                || (rel_deg == 5 && key.mode == TonalityMode::Major))
        {
            11u8 // major 7th on I or IV in major
        } else {
            10u8 // dominant / minor / half-diminished 7th
        };
        tones.push(((root + seventh) % 12, 0.68));
    }

    Some(tones)
}

fn parse_roman_degree<'a>(key: &TonalityKey, s: &'a str) -> Option<(u8, bool, &'a str)> {
    let mut rest = s;
    let mut acc: i8 = 0;
    while let Some(first) = rest.chars().next() {
        match first {
            'b' | '-' | '♭' => {
                acc -= 1;
                rest = &rest[first.len_utf8()..];
            }
            '#' | '♯' => {
                acc += 1;
                rest = &rest[first.len_utf8()..];
            }
            _ => break,
        }
    }

    const NUMERALS: &[(&str, usize, bool)] = &[
        ("VII", 6, true),
        ("vii", 6, false),
        ("III", 2, true),
        ("iii", 2, false),
        ("VI", 5, true),
        ("vi", 5, false),
        ("IV", 3, true),
        ("iv", 3, false),
        ("II", 1, true),
        ("ii", 1, false),
        ("V", 4, true),
        ("v", 4, false),
        ("I", 0, true),
        ("i", 0, false),
    ];

    for &(sym, deg_idx, is_upper) in NUMERALS {
        if let Some(after) = rest.strip_prefix(sym) {
            let scale = match key.mode {
                TonalityMode::Major => MAJOR_SCALE_OFFSETS,
                TonalityMode::Minor => MINOR_SCALE_OFFSETS,
            };
            // In minor keys, leading-tone vii°/VII° without explicit accidental sits on raised 7th (+11)
            let mut degree_semitone = scale[deg_idx] as i8;
            if key.mode == TonalityMode::Minor
                && deg_idx == 6
                && acc == 0
                && !is_upper
                && (after.starts_with('o') || after.starts_with('°') || after.starts_with('ø'))
            {
                degree_semitone = 11;
            }
            let pc = ((key.pitch_class as i8) + degree_semitone + acc).rem_euclid(12) as u8;
            return Some((pc, is_upper, after));
        }
    }
    None
}

fn cosine_sim(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum::<f32>().clamp(0.0, 1.0)
}

fn rotate_chroma(chroma: &[f32; 12], semitones_up: i8) -> [f32; 12] {
    let shift = semitones_up.rem_euclid(12) as usize;
    if shift == 0 {
        return *chroma;
    }
    let mut out = [0.0f32; 12];
    for i in 0..12 {
        out[(i + shift) % 12] = chroma[i];
    }
    out
}

fn resample_chroma(frames: &[[f32; 12]], target_len: usize) -> Vec<[f32; 12]> {
    let src_len = frames.len();
    if src_len == 0 || target_len == 0 {
        return Vec::new();
    }
    if src_len <= target_len {
        return frames.to_vec();
    }
    let mut out = Vec::with_capacity(target_len);
    for i in 0..target_len {
        let start = (i * src_len) / target_len;
        let end = (((i + 1) * src_len) / target_len).max(start + 1).min(src_len);
        let mut acc = [0.0f32; 12];
        for f in &frames[start..end] {
            for k in 0..12 {
                acc[k] += f[k];
            }
        }
        normalize_chroma_12(&mut acc);
        out.push(acc);
    }
    out
}

fn sample_score_frames(score: &ParsedRomanTextScore, count: usize) -> Vec<([f32; 12], usize)> {
    let mut out = Vec::with_capacity(count);
    let mut ev_idx = 0usize;
    for i in 0..count {
        let beat = ((i as f32 + 0.5) / count as f32) * score.total_beats;
        while ev_idx + 1 < score.events.len() && score.events[ev_idx].beat_end <= beat {
            ev_idx += 1;
        }
        out.push((score.events[ev_idx].chroma, ev_idx));
    }
    out
}

/// Slope-constrained Banded DTW returning `(mean_cosine_similarity, score_frame_to_audio_frame)`.
fn banded_dtw_align(audio: &[[f32; 12]], score: &[[f32; 12]]) -> (f32, Vec<usize>) {
    let m = audio.len();
    let s = score.len();
    if m == 0 || s == 0 {
        return (0.0, Vec::new());
    }

    let band = ((m.max(s) as f32) * 0.35).ceil() as usize;
    let band = band.max(24);
    let inf = 1e20f32;

    let mut dp = vec![inf; m * s];
    let mut back = vec![0u8; m * s]; // 1 = diag (i-1,j-1), 2 = up (i-1,j), 3 = left (i,j-1)

    let idx = |i: usize, j: usize| i * s + j;

    for i in 0..m {
        let diag_j = (i * s) / m;
        let j_min = diag_j.saturating_sub(band);
        let j_max = (diag_j + band).min(s - 1);

        for j in j_min..=j_max {
            let cost = 1.0 - cosine_sim(&audio[i], &score[j]);
            if i == 0 && j == 0 {
                dp[idx(0, 0)] = cost;
                back[idx(0, 0)] = 1;
                continue;
            }

            let mut best = inf;
            let mut dir = 0u8;

            if i > 0 && j > 0 {
                let v = dp[idx(i - 1, j - 1)] + cost;
                if v < best {
                    best = v;
                    dir = 1;
                }
            }
            if i > 0 {
                let v = dp[idx(i - 1, j)] + 1.25 * cost;
                if v < best {
                    best = v;
                    dir = 2;
                }
            }
            if j > 0 {
                let v = dp[idx(i, j - 1)] + 1.25 * cost;
                if v < best {
                    best = v;
                    dir = 3;
                }
            }

            dp[idx(i, j)] = best;
            back[idx(i, j)] = dir;
        }
    }

    // Backtrack from (m-1, s-1)
    let mut i = m - 1;
    let mut j = s - 1;
    let mut score_to_audio_sum = vec![0usize; s];
    let mut score_to_audio_cnt = vec![0usize; s];
    let mut sim_sum = 0.0f32;
    let mut path_len = 0usize;

    loop {
        score_to_audio_sum[j] += i;
        score_to_audio_cnt[j] += 1;
        sim_sum += cosine_sim(&audio[i], &score[j]);
        path_len += 1;

        if i == 0 && j == 0 {
            break;
        }
        match back[idx(i, j)] {
            1 => {
                i = i.saturating_sub(1);
                j = j.saturating_sub(1);
            }
            2 => {
                i = i.saturating_sub(1);
            }
            3 => {
                j = j.saturating_sub(1);
            }
            _ => {
                if i > 0 {
                    i -= 1;
                } else if j > 0 {
                    j -= 1;
                } else {
                    break;
                }
            }
        }
    }

    let mut mapping = vec![0usize; s];
    let mut last_a = 0usize;
    for k in 0..s {
        if let Some(avg) = score_to_audio_sum[k].checked_div(score_to_audio_cnt[k]) {
            last_a = avg;
        }
        mapping[k] = last_a;
    }

    let mean_sim = if path_len > 0 {
        sim_sum / path_len as f32
    } else {
        0.0
    };
    (mean_sim, mapping)
}

/// Align decoded audio chroma frames to a parsed RomanText score via Banded DTW.
/// Returns `None` if alignment confidence is too low (triggering clean fallback to Simple Tier 1+2).
pub fn align_audio_to_score(
    audio_chroma: &[[f32; 12]],
    audio_energies: &[f32],
    total_duration_ms: u64,
    fine_cents: f32,
    is_baroque_classical: bool,
    allow_vocal_transposition: bool,
    score: &ParsedRomanTextScore,
) -> Option<AlignedScoreResult> {
    if audio_chroma.len() < 12 || score.events.is_empty() || total_duration_ms == 0 {
        return None;
    }

    // 1. Check pitch alignment (concert pitch, Baroque A=415 Hz, or vocal/Lieder transposition)
    let mut audio_global = [0.0f32; 12];
    for (c, &e) in audio_chroma.iter().zip(audio_energies.iter()) {
        if e > 0.002 {
            for k in 0..12 {
                audio_global[k] += c[k] * e;
            }
        }
    }
    normalize_chroma_12(&mut audio_global);

    let mut score_global = [0.0f32; 12];
    for ev in &score.events {
        let dur = (ev.beat_end - ev.beat_start).max(0.1);
        for k in 0..12 {
            score_global[k] += ev.chroma[k] * dur;
        }
    }
    normalize_chroma_12(&mut score_global);

    let base_sim = cosine_sim(&audio_global, &score_global);
    let up1_sim = cosine_sim(&rotate_chroma(&audio_global, 1), &score_global);
    let base_hz = 440.0 * 2.0f32.powf(fine_cents / 1200.0);

    let (semitone_correction, tuning_cents, tuning_hz, tuning_label) =
        if up1_sim > 0.72 && up1_sim - base_sim >= if is_baroque_classical { 0.08 } else { 0.16 } {
            let cents = -100.0 + fine_cents;
            let hz = 440.0 * 2.0f32.powf(cents / 1200.0);
            (
                1i8,
                cents,
                hz,
                Some(format!("A ≈ {:.0} Hz · Baroque pitch (notated key)", hz)),
            )
        } else if allow_vocal_transposition {
            let mut best_shift = 0i8;
            let mut best_s = base_sim;
            for shift in [-5i8, -4, -3, -2, 2, 3, 4, 5] {
                let s = cosine_sim(&rotate_chroma(&audio_global, shift), &score_global);
                if s > best_s {
                    best_s = s;
                    best_shift = shift;
                }
            }
            if best_shift != 0 && best_s > 0.80 && best_s - base_sim >= 0.22 {
                let sounding_delta = -best_shift;
                let sounding_pc =
                    (score.home_key.pitch_class as i8 + sounding_delta).rem_euclid(12) as u8;
                let sounding_key = make_key(sounding_pc, score.home_key.mode);
                (
                    best_shift,
                    fine_cents,
                    base_hz,
                    Some(format!(
                        "Transposed {:+} st · sounding {}",
                        sounding_delta, sounding_key.short_label
                    )),
                )
            } else {
                let lbl = if fine_cents.abs() >= 10.0 {
                    Some(format!("A ≈ {:.0} Hz ({:+.0}¢)", base_hz, fine_cents))
                } else {
                    None
                };
                (0, fine_cents, base_hz, lbl)
            }
        } else {
            let lbl = if fine_cents.abs() >= 10.0 {
                Some(format!("A ≈ {:.0} Hz ({:+.0}¢)", base_hz, fine_cents))
            } else {
                None
            };
            (0, fine_cents, base_hz, lbl)
        };

    // 2. Apply pitch correction & resample both audio and score onto compact DTW grid
    let corrected_audio: Vec<[f32; 12]> = if semitone_correction != 0 {
        audio_chroma
            .iter()
            .map(|c| rotate_chroma(c, semitone_correction))
            .collect()
    } else {
        audio_chroma.to_vec()
    };

    let dtw_audio = resample_chroma(&corrected_audio, MAX_DTW_FRAMES);
    let score_grid_len = dtw_audio.len().clamp(32, MAX_DTW_FRAMES);
    let sampled_score = sample_score_frames(score, score_grid_len);
    let score_chroma_grid: Vec<[f32; 12]> = sampled_score.iter().map(|(c, _)| *c).collect();

    // 3. Run Banded DTW + reversed-score sanity baseline
    let (forward_sim, mapping) = banded_dtw_align(&dtw_audio, &score_chroma_grid);
    let mut rev_score_grid = score_chroma_grid.clone();
    rev_score_grid.reverse();
    let (reverse_sim, _) = banded_dtw_align(&dtw_audio, &rev_score_grid);

    // Reject weak or structurally unaligned matches (e.g. wrong movement or unrelated piece)
    // so callers fall back cleanly to Simple (Tier 1+2).
    if forward_sim < 0.58 || (forward_sim < 0.82 && forward_sim < reverse_sim + 0.01) {
        return None;
    }

    let dtw_audio_len = dtw_audio.len().max(1);
    let beat_to_ms = |beat: f32| -> u64 {
        let ratio = (beat / score.total_beats).clamp(0.0, 1.0);
        let s_idx = ((ratio * (score_grid_len - 1) as f32).round() as usize).min(score_grid_len - 1);
        let a_idx = mapping[s_idx];
        ((a_idx as f64 / dtw_audio_len as f64) * total_duration_ms as f64).round() as u64
    };

    // 4. Build live chord_events (measure + chord) mapped to audio timestamps
    let mut chord_events: Vec<TonalityChordEvent> = Vec::with_capacity(score.events.len());
    for (idx, ev) in score.events.iter().enumerate() {
        let start_ms = beat_to_ms(ev.beat_start);
        let end_ms = if idx + 1 == score.events.len() {
            total_duration_ms.max(start_ms)
        } else {
            beat_to_ms(ev.beat_end).max(start_ms)
        };
        if let Some(prev) = chord_events.last_mut() {
            if prev.measure == format!("m. {}", ev.measure)
                && prev.chord == ev.chord_label
                && prev.key_label.as_deref() == Some(ev.local_key.label.as_str())
            {
                prev.end_ms = end_ms;
                continue;
            }
        }
        chord_events.push(TonalityChordEvent {
            start_ms,
            end_ms,
            measure: format!("m. {}", ev.measure),
            chord: ev.chord_label.clone(),
            key_label: Some(ev.local_key.label.clone()),
        });
    }

    // 5. Group contiguous score events by local_key into clean TonalitySegments
    let mut segments: Vec<TonalitySegment> = Vec::new();
    let mut group_start = 0usize;
    while group_start < score.events.len() {
        let key = score.events[group_start].local_key.clone();
        let mut group_end = group_start + 1;
        while group_end < score.events.len() && score.events[group_end].local_key == key {
            group_end += 1;
        }

        let start_ms = beat_to_ms(score.events[group_start].beat_start);
        let end_ms = if group_end == score.events.len() {
            total_duration_ms.max(start_ms)
        } else {
            beat_to_ms(score.events[group_end - 1].beat_end).max(start_ms)
        };

        let first_m = score.events[group_start].measure;
        let last_m = score.events[group_end - 1].measure;
        let measure_span = if first_m == last_m {
            format!("m. {first_m}")
        } else {
            format!("m. {first_m}–{last_m}")
        };

        // Build compact progression summary (up to 4 distinct representative chords)
        let mut prog: Vec<&str> = Vec::new();
        for ev in &score.events[group_start..group_end] {
            if prog.last().copied() != Some(ev.chord_label.as_str()) {
                prog.push(ev.chord_label.as_str());
                if prog.len() >= 4 {
                    break;
                }
            }
        }
        let chord_summary = (!prog.is_empty()).then(|| prog.join(" → "));

        // Compute per-segment alignment confidence along mapped audio frames
        let a_start = ((start_ms as f64 / total_duration_ms as f64) * dtw_audio_len as f64)
            .floor() as usize;
        let a_end = (((end_ms as f64 / total_duration_ms as f64) * dtw_audio_len as f64)
            .ceil() as usize)
            .max(a_start + 1)
            .min(dtw_audio_len);
        let seg_sim = if a_end > a_start {
            let mut sum = 0.0f32;
            let mut cnt = 0usize;
            for (a_i, audio_vec) in dtw_audio.iter().enumerate().take(a_end).skip(a_start) {
                let s_i = ((a_i * score_grid_len) / dtw_audio_len).min(score_grid_len - 1);
                sum += cosine_sim(audio_vec, &score_chroma_grid[s_i]);
                cnt += 1;
            }
            if cnt > 0 {
                (sum / cnt as f32).max(forward_sim * 0.85)
            } else {
                forward_sim
            }
        } else {
            forward_sim
        };

        let (roman_numeral, relation_label, category) =
            describe_key_relation(&score.home_key, &key);

        segments.push(TonalitySegment {
            start_ms,
            end_ms,
            key: Some(key),
            roman_numeral,
            relation_label: relation_label.clone(),
            category,
            confidence: seg_sim.clamp(0.50, 0.99),
            measure: Some(measure_span),
            section: Some(relation_label),
            chord: chord_summary,
        });

        group_start = group_end;
    }

    if segments.is_empty() {
        return None;
    }

    Some(AlignedScoreResult {
        home_key: score.home_key.clone(),
        segments,
        chord_events,
        alignment_score: forward_sim,
        semitone_correction,
        tuning_cents,
        tuning_hz,
        tuning_label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOZART_K545_SAMPLE: &str = r#"
Composer: Mozart, Wolfgang Amadeus
Title: K545-1
Time Signature: 4/4
m1 C: I
m2 V43 b3 I
m3 IV64 b3 I
m4 V6 b2 V65 b3 I
m5 G: V b3 V2
m6 I6
m7 Cad64 b3 V7
m8 I
m9 g: i b4 V7
m10 i
m11 C: V7
m12 I
"#;

    #[test]
    fn parses_romantext_keys_measures_and_chords() {
        let parsed = parse_romantext(MOZART_K545_SAMPLE).expect("valid romantext");
        assert_eq!(parsed.home_key.label, "C major");
        assert_eq!(parsed.composer.as_deref(), Some("Mozart, Wolfgang Amadeus"));
        assert!(parsed.events.iter().any(|e| e.local_key.label == "G major" && e.measure == 5));
        assert!(parsed.events.iter().any(|e| e.local_key.label == "G minor" && e.measure == 9));
        assert!(parsed.events.iter().any(|e| e.chord_label == "Cad64"));
    }

    #[test]
    fn aligns_matching_score_chroma_with_rubato_and_rejects_mismatch() {
        let parsed = parse_romantext(MOZART_K545_SAMPLE).expect("valid romantext");
        // Build synthetic audio chroma that follows the score with mild rubato (first half slower, second half faster)
        let mut audio_chroma = Vec::new();
        let mut energies = Vec::new();
        for ev in &parsed.events {
            let frames = if ev.measure <= 6 { 6 } else { 3 };
            for _ in 0..frames {
                audio_chroma.push(ev.chroma);
                energies.push(0.15);
            }
        }

        let aligned = align_audio_to_score(
            &audio_chroma,
            &energies,
            40_000,
            0.0,
            true,
            false,
            &parsed,
        )
        .expect("matching audio should align to score");

        assert_eq!(aligned.home_key.label, "C major");
        assert!(aligned.alignment_score > 0.85);
        assert_eq!(aligned.segments.len(), 4); // C -> G -> g -> C
        assert_eq!(aligned.segments[0].measure.as_deref(), Some("m. 1–4"));
        assert_eq!(aligned.segments[1].key.as_ref().unwrap().label, "G major");
        assert_eq!(aligned.segments[2].key.as_ref().unwrap().label, "G minor");
        assert!(!aligned.chord_events.is_empty());

        // Now test completely mismatched audio (F# minor constant chord against C major Mozart)
        let bad_chroma = synthesize_chord_chroma(&make_key(6, TonalityMode::Minor), "i").unwrap();
        let bad_audio = vec![bad_chroma; audio_chroma.len()];
        let rejected = align_audio_to_score(
            &bad_audio,
            &energies,
            40_000,
            0.0,
            true,
            false,
            &parsed,
        );
        assert!(
            rejected.is_none(),
            "mismatched audio must be rejected to trigger Simple fallback"
        );
    }

    #[test]
    fn parses_utf8_half_diminished_and_accented_romantext_without_panicking() {
        // Real lines from Beethoven Op. 13 (Pathétique), Op. 27 No. 2 (Moonlight), and Haydn Sym 104
        // where multi-byte `ø` / `°` straddles byte index 12 (`"Proofreader:".len()`).
        let sample = r#"
Composer: Beethoven, Ludwig van
Title: Piano Sonata No. 8 in C minor, Op. 13 (Pathétique) — Mvt. 1
Time Signature: 4/4
m1 c: i
m10 b2.5 iiø65 b3 i64 b4 V7
m13 i b2 iiø65
m14 vii°7 b3 i
m224 b1 viiø7 b2 iii7
m225 ii/o65 b3 V7
m226 i
"#;
        let parsed = parse_romantext(sample).expect("UTF-8 romantext should parse cleanly");
        assert_eq!(parsed.home_key.label, "C minor");
        assert!(parsed.events.iter().any(|e| e.chord_label == "iiø65"));
        assert!(parsed.events.iter().any(|e| e.chord_label == "vii°7"));
        assert!(parsed.events.iter().any(|e| e.chord_label == "ii/o65"));
    }

    #[test]
    fn score_alignment_only_allows_vocal_transposition_when_enabled() {
        let parsed = parse_romantext(MOZART_K545_SAMPLE).expect("valid romantext");
        // Transpose synthetic audio chroma down 3 semitones (sounding A major vs notated C major)
        let mut transposed_chroma = Vec::new();
        let mut energies = Vec::new();
        for ev in &parsed.events {
            let mut shifted = [0.0f32; 12];
            for pc in 0..12 {
                shifted[(pc + 9) % 12] = ev.chroma[pc];
            }
            for _ in 0..4 {
                transposed_chroma.push(shifted);
                energies.push(0.15);
            }
        }

        let blocked = align_audio_to_score(
            &transposed_chroma,
            &energies,
            40_000,
            0.0,
            false,
            false,
            &parsed,
        );
        assert!(
            blocked.is_none(),
            "instrumental score alignment must not allow 3-semitone transposition"
        );

        let allowed = align_audio_to_score(
            &transposed_chroma,
            &energies,
            40_000,
            0.0,
            false,
            true,
            &parsed,
        )
        .expect("vocal score alignment should allow 3-semitone transposition");
        let label = allowed.tuning_label.as_deref().unwrap_or_default();
        assert!(
            label.contains("Transposed -3 st"),
            "expected transposition label, got {label:?}"
        );
    }
}
