//! Shared chapter metadata parser and natural locale-aware collator.

use serde_json::Value;
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ChapterKind {
    Prologue,
    Oneshot,
    #[default]
    Chapter,
    Extra,
    Special,
    Omake,
    Bonus,
    SideStory,
    Epilogue,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParsedChapter {
    pub volume: Option<f64>,
    pub number: Option<f64>,
    pub part: Option<String>,
    pub kind: ChapterKind,
    pub lang: Option<String>,
    pub scanlator: Option<String>,
}

/// Converts full-width ASCII (`U+FF01..=U+FF5E`) and ideographic spaces (`U+3000`) to ASCII.
pub fn normalize_fullwidth(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{FF01}'..='\u{FF5E}' => {
                if let Some(ascii) = char::from_u32(c as u32 - 0xFEE0) {
                    out.push(ascii);
                }
            }
            '\u{3000}' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

/// Parses a single finite non-negative decimal (accepts full-width digits and dot; normalizes `-0.0` to `0.0`).
pub fn parse_decimal(s: &str) -> Option<f64> {
    let norm = normalize_fullwidth(s);
    let trimmed = norm.trim();
    if trimmed.is_empty() || trimmed.starts_with('+') || trimmed.contains(['e', 'E']) {
        return None;
    }
    let n = trimmed.parse::<f64>().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(if n == 0.0 { 0.0 } else { n })
}

/// Extracts a BCP-47-like language tag from prefixes such as `"[en] Group"` or `"[es-la] Group"`.
pub fn group_language(group: &str) -> Option<String> {
    let norm = normalize_fullwidth(group.trim_start());
    let (tag, _) = norm.strip_prefix('[')?.split_once(']')?;
    let tag = tag.trim();
    if !is_lang_tag(tag) {
        return None;
    }
    Some(tag.to_ascii_lowercase())
}

fn is_lang_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let Some(primary) = parts.next() else { return false };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    match rest.as_slice() {
        [] => true,
        [sub] => {
            (2..=4).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphabetic())
                || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit()))
        }
        [script, region] => {
            script.len() == 4
                && script.bytes().all(|b| b.is_ascii_alphabetic())
                && ((region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit())))
        }
        _ => false,
    }
}

fn is_boundary_before_str(s: &str, idx: usize) -> bool {
    s[..idx].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
}

fn is_boundary_after_str(s: &str, end: usize) -> bool {
    s[end..].chars().next().is_none_or(|c| !c.is_alphanumeric())
}

fn is_boundary_after(bytes: &[u8], end: usize) -> bool {
    if end >= bytes.len() {
        return true;
    }
    !bytes[end].is_ascii_alphanumeric()
}

fn is_gap_char(c: char) -> bool {
    c.is_whitespace() || matches!(c, '.' | ':' | '#' | '-' | '_' | '\u{2013}' | '\u{2014}' | '\u{2212}')
}

fn normalize_zero(n: f64) -> f64 {
    if n == 0.0 { 0.0 } else { n }
}

/// Reads a single decimal run starting at `s` after optional gap characters.
/// Stops before a second dot followed by digits (so `"1.2.3"` yields `1.2` and leaves `".3"`).
/// When `prev_is_alnum` is `false` and the digit run is immediately preceded by a standalone `.`
/// (e.g. `"Ch. .5"` or `"Ch..5"`), parses it as `0.<digits>`.
/// Returns `(value, start_offset_in_s, end_offset_in_s)`.
fn read_number_at(s: &str, allow_gap: bool, prev_is_alnum: bool) -> Option<(f64, usize, usize)> {
    let mut start = 0usize;
    if allow_gap {
        for (i, c) in s.char_indices() {
            if is_gap_char(c) {
                start = i + c.len_utf8();
            } else {
                break;
            }
        }
    }
    let rest = &s[start..];
    let bytes = rest.as_bytes();
    if bytes.first().is_none_or(|b| !b.is_ascii_digit()) {
        return None;
    }
    let mut len = 0usize;
    while len < bytes.len() && bytes[len].is_ascii_digit() {
        len += 1;
    }
    let leading_dot = allow_gap && start > 0 && s.as_bytes()[start - 1] == b'.' && {
        let before_dot = &s[..start - 1];
        if before_dot.is_empty() {
            !prev_is_alnum
        } else {
            before_dot.chars().next_back().is_none_or(|c| !c.is_alphanumeric())
        }
    };
    if !leading_dot && len + 1 < bytes.len() && bytes[len] == b'.' && bytes[len + 1].is_ascii_digit() {
        let mut frac = 1usize;
        while len + frac < bytes.len() && bytes[len + frac].is_ascii_digit() {
            frac += 1;
        }
        len += frac;
    }
    let val = if leading_dot {
        format!("0.{}", &rest[..len]).parse::<f64>().ok()?
    } else {
        rest[..len].parse::<f64>().ok()?
    };
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let num_start = if leading_dot { start - 1 } else { start };
    Some((normalize_zero(val), num_start, start + len))
}

fn overlaps(range: (usize, usize), spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(s, e)| range.0 < e && range.1 > s)
}

fn find_bracket_spans(s: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut open: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '[' if open.is_none() => open = Some(i),
            ']' => {
                if let Some(start) = open.take() {
                    spans.push((start, i + 1));
                }
            }
            _ => {}
        }
    }
    spans
}

fn skip_digit_dot_run(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    i
}

fn find_cjk_marked_number(
    s: &str,
    suffixes: &[char],
    consumed: &[(usize, usize)],
    skip_brackets: &[(usize, usize)],
) -> Option<(f64, usize, usize)> {
    let mut best: Option<(usize, usize, f64, usize, usize)> = None;
    let consider = |best: &mut Option<(usize, usize, f64, usize, usize)>, prio: usize, val: f64, start: usize, end: usize| {
        if best.is_none_or(|(bp, bs, _, _, _)| (prio, start) < (bp, bs)) {
            *best = Some((prio, start, val, start, end));
        }
    };
    let suffix_prio = |ch: char| suffixes.iter().position(|&x| x == ch).unwrap_or(suffixes.len());

    for (i, c) in s.char_indices() {
        if c != '第' {
            continue;
        }
        let after = i + c.len_utf8();
        if overlaps((i, after), skip_brackets) {
            continue;
        }
        if let Some((val, off, end)) = read_number_at(&s[after..], true, false) {
            let num_end = after + end;
            let num_start = after + off;
            let tail = &s[num_end..];
            let trimmed_tail = tail.trim_start_matches(' ');
            let space_len = tail.len() - trimmed_tail.len();
            if let Some(suf) = trimmed_tail.chars().next().filter(|ch| suffixes.contains(ch)) {
                let span = (i, num_end + space_len + suf.len_utf8());
                if !overlaps((num_start, num_end), consumed) && !overlaps(span, skip_brackets) {
                    consider(&mut best, suffix_prio(suf), val, span.0, span.1);
                }
            }
        }
    }
    // Also match trailing-only forms like "3巻" or "12話" when not attached to a word/letter.
    let mut pos = 0usize;
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        if !bytes[pos].is_ascii_digit() {
            pos += 1;
            continue;
        }
        if !is_boundary_before_str(s, pos) {
            pos = skip_digit_dot_run(bytes, pos);
            continue;
        }
        let Some((val, off, end)) = read_number_at(&s[pos..], false, false) else {
            pos = skip_digit_dot_run(bytes, pos);
            continue;
        };
        let num_start = pos + off;
        let num_end = pos + end;
        let tail = &s[num_end..];
        if let Some(suf) = tail.chars().next().filter(|ch| suffixes.contains(ch)) {
            let span = (num_start, num_end + suf.len_utf8());
            if !overlaps(span, consumed) && !overlaps(span, skip_brackets) {
                consider(&mut best, suffix_prio(suf), val, span.0, span.1);
            }
        }
        pos = num_end;
    }
    best.map(|(_, _, val, start, end)| (val, start, end))
}

fn find_keyword_number(lower: &str, kw: &str, consumed: &[(usize, usize)], skip_brackets: &[(usize, usize)]) -> Option<(f64, usize, usize)> {
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(kw) {
        let idx = search + rel;
        let kw_end = idx + kw.len();
        search = kw_end;
        if !is_boundary_before_str(lower, idx) {
            continue;
        }
        if overlaps((idx, kw_end), consumed) || overlaps((idx, kw_end), skip_brackets) {
            continue;
        }
        // Reject words starting with the keyword (e.g. "child", "choice", "epic", "volunteer").
        if lower[kw_end..].chars().next().is_some_and(char::is_alphabetic) {
            continue;
        }
        if let Some((val, _, num_end_rel)) = read_number_at(&lower[kw_end..], true, true) {
            let num_end = kw_end + num_end_rel;
            if !overlaps((idx, num_end), consumed) {
                return Some((val, idx, num_end));
            }
        }
    }
    None
}

fn find_earliest_keyword_number(
    lower: &str,
    keywords: &[&str],
    consumed: &[(usize, usize)],
    skip_brackets: &[(usize, usize)],
) -> Option<(f64, usize, usize)> {
    let mut best: Option<(f64, usize, usize)> = None;
    for kw in keywords {
        if let Some(hit) = find_keyword_number(lower, kw, consumed, skip_brackets)
            && best.is_none_or(|(_, bs, be)| hit.1 < bs || (hit.1 == bs && hit.2 > be))
        {
            best = Some(hit);
        }
    }
    best
}

fn has_explicit_chapter_after(lower: &str, after: usize, brackets: &[(usize, usize)]) -> bool {
    let tail = &lower[after..];
    let bytes = tail.as_bytes();
    for kw in ["chapters", "chapter", "chap", "episodes", "episode", "ch", "ep"] {
        let mut search = 0usize;
        while let Some(rel) = tail[search..].find(kw) {
            let idx = search + rel;
            let end = idx + kw.len();
            search = end;
            if !is_boundary_before_str(tail, idx) || overlaps((after + idx, after + end), brackets) {
                continue;
            }
            if tail[end..].chars().next().is_some_and(char::is_alphabetic) {
                continue;
            }
            if read_number_at(&tail[end..], true, true).is_some() {
                return true;
            }
        }
    }
    // Match compact `v2 c10` / `v2c10`.
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'c'
            && (i == 0 || is_boundary_before_str(tail, i))
            && !overlaps((after + i, after + i + 1), brackets)
            && let Some(next) = bytes.get(i + 1)
            && (next.is_ascii_digit() || *next == b'.')
            && read_number_at(&tail[i + 1..], false, false).is_some()
        {
            return true;
        }
        i += 1;
    }
    tail.contains('話') || tail.contains('话') || tail.contains('章') || tail.contains('回')
}

fn has_following_chapter_marker(lower: &str, after: usize, brackets: &[(usize, usize)]) -> bool {
    if has_explicit_chapter_after(lower, after, brackets) {
        return true;
    }
    let tail = &lower[after..];
    // Accept `v2 005` / `v02 - 005` only when bare digits aren't resolution tags (`1080p`/`4k`) or 4-digit years (`1900..=2099`).
    let trimmed = tail.trim_start_matches(is_gap_char);
    if trimmed.len() < tail.len()
        && let Some((val, off, end)) = read_number_at(trimmed, false, false)
        && off == 0
    {
        let raw = &trimmed[..end];
        let is_year = raw.len() == 4 && raw.bytes().all(|b| b.is_ascii_digit()) && (1900.0..=2099.0).contains(&val);
        let tb = trimmed.as_bytes();
        let is_res = matches!(tb.get(end), Some(b'p' | b'k')) && is_boundary_after(tb, end + 1);
        if !is_year && !is_res {
            return true;
        }
    }
    false
}

fn find_volume(lower: &str, brackets: &[(usize, usize)]) -> Option<(f64, usize, usize)> {
    const VOL_KWS: &[&str] = &["volumes", "volume", "vols", "vol", "tankoubon"];
    if let Some(hit) = find_earliest_keyword_number(lower, VOL_KWS, &[], brackets) {
        return Some(hit);
    }
    if let Some(hit) = find_cjk_marked_number(lower, &['巻', '卷'], &[], brackets) {
        return Some(hit);
    }
    // Reject `v2` revision tags when an explicit chapter marker (or bare number without later explicit chapter) preceded it.
    let has_prior_chapter = |pos: usize, has_explicit_after: bool| {
        let prefix = &lower[..pos];
        let explicit_before = ["chapters", "chapter", "chap", "episodes", "episode", "ch", "ep"]
            .iter()
            .any(|kw| {
                let mut search = 0usize;
                while let Some(rel) = prefix[search..].find(kw) {
                    let idx = search + rel;
                    let end = idx + kw.len();
                    search = end;
                    if is_boundary_before_str(prefix, idx)
                        && !overlaps((idx, end), brackets)
                        && !prefix[end..].chars().next().is_some_and(char::is_alphabetic)
                        && read_number_at(&prefix[end..], true, true).is_some()
                    {
                        return true;
                    }
                }
                false
            });
        if explicit_before {
            return true;
        }
        if !has_explicit_after {
            let pb = prefix.as_bytes();
            let mut j = 0usize;
            while j < pb.len() {
                if pb[j].is_ascii_digit() && !overlaps((j, j + 1), brackets) {
                    return true;
                }
                j += 1;
            }
        }
        false
    };
    // Single-letter `v2` / `v.2` only when outside brackets, before any chapter marker, and followed by one.
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'v'
            && is_boundary_before_str(lower, i)
            && !overlaps((i, i + 1), brackets)
            && let Some(b) = bytes.get(i + 1).copied()
            && (b.is_ascii_digit() || b == b'.')
        {
            let skip_dot = usize::from(b == b'.');
            if let Some((val, off, end)) = read_number_at(&lower[i + 1 + skip_dot..], false, false)
                && off == 0
            {
                let num_end = i + 1 + skip_dot + end;
                let explicit_after = has_explicit_chapter_after(lower, num_end, brackets);
                if !has_prior_chapter(i, explicit_after) && has_following_chapter_marker(lower, num_end, brackets) {
                    return Some((val, i, num_end));
                }
            }
        }
        i += 1;
    }
    // Fallback: allow explicit volume keywords inside `[Vol. 2]` (never bare `v2`).
    if !brackets.is_empty() {
        if let Some(hit) = find_earliest_keyword_number(lower, VOL_KWS, &[], &[]) {
            return Some(hit);
        }
        if let Some(hit) = find_cjk_marked_number(lower, &['巻', '卷'], &[], &[]) {
            return Some(hit);
        }
    }
    None
}

fn find_compact_c_chapter(lower: &str, consumed: &[(usize, usize)], brackets: &[(usize, usize)]) -> Option<(f64, usize, usize)> {
    let bytes = lower.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'c' || overlaps((i, i + 1), consumed) || overlaps((i, i + 1), brackets) {
            continue;
        }
        // Allow immediately after a consumed volume (`v2c5`) or at a word boundary (`v2 c5`).
        let after_consumed_vol = consumed.iter().any(|&(_, e)| e == i);
        if !after_consumed_vol && !is_boundary_before_str(lower, i) {
            continue;
        }
        let next = bytes.get(i + 1).copied();
        let skip_dot = usize::from(next == Some(b'.'));
        if matches!(next, Some(b'0'..=b'9' | b'.'))
            && let Some((val, off, end)) = read_number_at(&lower[i + 1 + skip_dot..], false, false)
            && off == 0
        {
            let num_end = i + 1 + skip_dot + end;
            if !overlaps((i, num_end), consumed) {
                return Some((val, i, num_end));
            }
        }
    }
    None
}

fn find_hash_chapter(lower: &str, consumed: &[(usize, usize)], brackets: &[(usize, usize)]) -> Option<(f64, usize, usize)> {
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find('#') {
        let idx = search + rel;
        search = idx + 1;
        if overlaps((idx, idx + 1), consumed)
            || overlaps((idx, idx + 1), brackets)
            || !is_boundary_before_str(lower, idx)
        {
            continue;
        }
        let after = &lower[idx + 1..];
        let trimmed = after.trim_start_matches(char::is_whitespace);
        let ws = after.len() - trimmed.len();
        if let Some((val, off, end)) = read_number_at(trimmed, false, false)
            && off == 0
        {
            let num_end = idx + 1 + ws + end;
            if !overlaps((idx, num_end), consumed) {
                return Some((val, idx, num_end));
            }
        }
    }
    None
}

fn find_chapter_number(lower: &str, consumed: &[(usize, usize)], brackets: &[(usize, usize)]) -> Option<(f64, usize, usize)> {
    const CH_KWS: &[&str] = &["chapters", "chapter", "chap", "episodes", "episode", "ch", "ep"];
    if let Some(hit) = find_earliest_keyword_number(lower, CH_KWS, consumed, brackets) {
        return Some(hit);
    }
    if let Some(hit) = find_cjk_marked_number(lower, &['話', '话', '章', '回'], consumed, brackets) {
        return Some(hit);
    }
    if let Some(hit) = find_compact_c_chapter(lower, consumed, brackets) {
        return Some(hit);
    }
    if let Some(hit) = find_hash_chapter(lower, consumed, brackets) {
        return Some(hit);
    }
    // Fallback: allow explicit chapter keywords inside `[Ch. 12]` before bare unbracketed digits.
    if !brackets.is_empty() {
        if let Some(hit) = find_earliest_keyword_number(lower, CH_KWS, consumed, &[]) {
            return Some(hit);
        }
        if let Some(hit) = find_cjk_marked_number(lower, &['話', '话', '章', '回'], consumed, &[]) {
            return Some(hit);
        }
    }
    // Fallback: first unconsumed digit run outside brackets.
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        if overlaps((i, i + 1), consumed) || overlaps((i, i + 1), brackets) {
            i += 1;
            continue;
        }
        // Skip revision tags like `v2` or resolution tags like `1080p`/`4k` when alone in fallback.
        if i > 0 && bytes[i - 1] == b'v' && is_boundary_before_str(lower, i - 1) {
            i = skip_digit_dot_run(bytes, i);
            continue;
        }
        if let Some((val, _, end)) = read_number_at(&lower[i..], false, false) {
            let num_end = i + end;
            let suffix = bytes.get(num_end).copied();
            if matches!(suffix, Some(b'p' | b'k')) && is_boundary_after(bytes, num_end + 1) {
                i = num_end + 1;
                continue;
            }
            if !overlaps((i, num_end), consumed) {
                return Some((val, i, num_end));
            }
            i = num_end;
        } else {
            i = skip_digit_dot_run(bytes, i);
        }
    }
    None
}

fn normalize_part_digits(raw: &str) -> String {
    if let Some((int_p, frac_p)) = raw.split_once('.') {
        let i = int_p.trim_start_matches('0');
        let f = frac_p.trim_end_matches('0');
        let i = if i.is_empty() { "0" } else { i };
        if f.is_empty() {
            i.to_string()
        } else {
            format!("{i}.{f}")
        }
    } else {
        let trimmed = raw.trim_start_matches('0');
        if trimmed.is_empty() { "0" } else { trimmed }.to_string()
    }
}

fn find_part(
    lower: &str,
    number_end: Option<usize>,
    consumed: &[(usize, usize)],
    skip_brackets: &[(usize, usize)],
) -> Option<String> {
    // 1. Earliest explicit `part` / `parts` / `pt` keyword outside brackets.
    let mut best: Option<(usize, String)> = None;
    for kw in ["parts", "part", "pt"] {
        let mut search = 0usize;
        while let Some(rel) = lower[search..].find(kw) {
            let idx = search + rel;
            let end = idx + kw.len();
            search = end;
            if !is_boundary_before_str(lower, idx) || overlaps((idx, end), consumed) || overlaps((idx, end), skip_brackets) {
                continue;
            }
            if lower[end..].chars().next().is_some_and(char::is_alphabetic) {
                continue;
            }
            let tail = &lower[end..];
            let mut off = 0usize;
            for (i, c) in tail.char_indices() {
                if is_gap_char(c) {
                    off = i + c.len_utf8();
                } else {
                    break;
                }
            }
            let after_gap = &tail[off..];
            let prev_before_dot = off == 0;
            if let Some((_, num_off, num_end)) = read_number_at(tail, true, prev_before_dot) {
                let raw = &tail[num_off..num_end];
                let norm = if let Some(rest) = raw.strip_prefix('.') {
                    format!("0.{rest}")
                } else {
                    raw.to_string()
                };
                if best.as_ref().is_none_or(|(bi, _)| idx < *bi) {
                    best = Some((idx, normalize_part_digits(&norm)));
                }
                continue;
            }
            let ab = after_gap.as_bytes();
            if let Some(&b) = ab.first()
                && b.is_ascii_lowercase()
                && is_boundary_after(ab, 1)
                // Reject prose phrases like "Part a New Start" or "Part I've Seen".
                && !after_gap[1..].starts_with('\'')
                && !after_gap[1..].trim_start().chars().next().is_some_and(char::is_alphanumeric)
                && best.as_ref().is_none_or(|(bi, _)| idx < *bi)
            {
                best = Some((idx, (b as char).to_string()));
            }
        }
    }
    if let Some((_, part)) = best {
        return Some(part);
    }
    // 2. Dotted third segment (`1.2.3`) or attached single letter (`12a`, excluding `p`/`k`/`m`/`v`/`s`/`x`).
    if let Some(end) = number_end {
        let tail = &lower[end..];
        let tb = tail.as_bytes();
        if tb.first() == Some(&b'.') && tb.get(1).is_some_and(u8::is_ascii_digit) {
            let mut len = 1usize;
            while len < tb.len() && tb[len].is_ascii_digit() {
                len += 1;
            }
            return Some(normalize_part_digits(&tail[1..len]));
        }
        if let Some(&b) = tb.first()
            && b.is_ascii_lowercase()
            && !matches!(b, b'p' | b'k' | b'm' | b'v' | b's' | b'x')
            && is_boundary_after(tb, 1)
        {
            return Some((b as char).to_string());
        }
    }
    None
}

fn contains_word(lower: &str, phrase: &str) -> bool {
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(phrase) {
        let idx = search + rel;
        let end = idx + phrase.len();
        search = end;
        if is_boundary_before_str(lower, idx) && is_boundary_after_str(lower, end) {
            return true;
        }
    }
    false
}

fn is_standalone_kind_word(lower: &str, word: &str) -> bool {
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(word) {
        let idx = search + rel;
        let end = idx + word.len();
        search = end;
        if !is_boundary_before_str(lower, idx) || !is_boundary_after_str(lower, end) {
            continue;
        }
        // For "special" / "extra", reject noun phrases like "Special Forces" or "Extra Mile".
        let after = lower[end..].trim_start();
        let next_is_word = after.chars().next().is_some_and(char::is_alphabetic);
        if !next_is_word {
            return true;
        }
        let before = lower[..idx].trim_end();
        let at_label_start = before.is_empty() || before.ends_with(['-', ':', '\u{2013}', '\u{2014}', '(', '[']);
        let next_is_edition = ["edition", "chapter", "episode", "issue", "story", "part"]
            .iter()
            .any(|w| after.starts_with(w) && after[w.len()..].chars().next().is_none_or(|c| !c.is_alphabetic()));
        if at_label_start && next_is_edition {
            return true;
        }
    }
    false
}

fn detect_kind(lower: &str) -> ChapterKind {
    if contains_word(lower, "prologue") {
        ChapterKind::Prologue
    } else if contains_word(lower, "oneshot") || contains_word(lower, "one-shot") || contains_word(lower, "one shot") {
        ChapterKind::Oneshot
    } else if contains_word(lower, "epilogue") {
        ChapterKind::Epilogue
    } else if contains_word(lower, "side story")
        || contains_word(lower, "sidestory")
        || contains_word(lower, "side-story")
        || contains_word(lower, "gaiden")
        || lower.contains("番外")
    {
        ChapterKind::SideStory
    } else if contains_word(lower, "omake") || lower.contains("おまけ") {
        ChapterKind::Omake
    } else if contains_word(lower, "bonus") {
        ChapterKind::Bonus
    } else if is_standalone_kind_word(lower, "special")
        || (contains_word(lower, "sp") && find_keyword_number(lower, "sp", &[], &[]).is_some())
    {
        ChapterKind::Special
    } else if is_standalone_kind_word(lower, "extra")
        || (contains_word(lower, "ex") && find_keyword_number(lower, "ex", &[], &[]).is_some())
    {
        ChapterKind::Extra
    } else {
        ChapterKind::Chapter
    }
}

/// Parses chapter name, optional authoritative source `chapterNumber`, and optional `scanlator`.
pub fn parse_chapter(name: &str, source_number: Option<f64>, source_scanlator: Option<&str>) -> ParsedChapter {
    let norm = normalize_fullwidth(name);
    let lower = norm.to_lowercase();
    let brackets = find_bracket_spans(&lower);

    let scanlator = source_scanlator
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // Keep language strictly tied to scanlator `[lang] Group` so title tags like `[RAW]`/`[END]` never break dedup.
    let lang = scanlator.as_deref().and_then(group_language);

    let mut consumed = Vec::new();
    let volume = find_volume(&lower, &brackets).map(|(v, s, e)| {
        consumed.push((s, e));
        normalize_zero(v)
    });

    let valid_source_num = source_number
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(normalize_zero);
    let (parsed_num, num_end) = match find_chapter_number(&lower, &consumed, &brackets) {
        Some((n, s, e)) => {
            consumed.push((s, e));
            (Some(normalize_zero(n)), Some(e))
        }
        None => (None, None),
    };
    let number = valid_source_num.or(parsed_num);
    let part_num_end = match (valid_source_num, parsed_num) {
        (Some(sn), Some(pn)) if (sn - pn).abs() >= 0.001 => None,
        (Some(_), None) => None,
        _ => num_end,
    };
    let part = find_part(&lower, part_num_end, &consumed, &brackets);
    let kind = detect_kind(&lower);

    ParsedChapter {
        volume,
        number,
        part,
        kind,
        lang,
        scanlator,
    }
}

/// Convenience wrapper parsing only a chapter name string.
pub fn parse_name(name: &str) -> ParsedChapter {
    parse_chapter(name, None, None)
}

/// The source's chapter number when finite and `>= 0` (with `-0.0` normalized), else parsed from its name.
pub fn chapter_number(c: &Value) -> Option<f64> {
    c["chapterNumber"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(normalize_zero)
        .or_else(|| c["name"].as_str().and_then(name_number))
}

/// Reads the chapter number from a chapter title/filename string.
pub fn name_number(name: &str) -> Option<f64> {
    parse_name(name).number
}

/// Fixed-point integer key (`n * 1000` rounded) for duplicate grouping and sorting.
pub fn number_key(c: &Value) -> Option<i64> {
    let n = chapter_number(c)?;
    if !n.is_finite() || n < 0.0 || n >= (i64::MAX as f64 / 2000.0) {
        return None;
    }
    Some((n * 1000.0).round() as i64)
}

/// Parses a chapter JSON value into full metadata.
pub fn parse_value(c: &Value) -> ParsedChapter {
    parse_chapter(
        c["name"].as_str().unwrap_or_default(),
        c["chapterNumber"].as_f64(),
        c["scanlator"].as_str(),
    )
}

#[derive(Debug)]
enum NatToken<'a> {
    Word(&'a str),
    Num {
        int_trimmed: &'a str,
        frac_trimmed: &'a str,
        raw_int_len: usize,
        raw_frac_len: usize,
    },
}

fn is_sep_char(c: char) -> bool {
    c.is_whitespace() || matches!(c, '.' | '_' | '-' | ':' | '\u{2013}' | '\u{2014}' | '\u{2212}' | '\u{30FB}')
}

fn tokenize_natural(norm: &str) -> Vec<NatToken<'_>> {
    let bytes = norm.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut after_decimal_dot = false;
    while i < norm.len() {
        let ch = norm[i..].chars().next().unwrap();
        // Standalone leading dot before digits (`.5`, ` .5`, not `Vol.2` or `Ch.5`) parses as `0.<digits>`.
        let is_leading_decimal = ch == '.'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && !after_decimal_dot
            && (i == 0 || norm[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric()));
        if is_leading_decimal {
            let f_start = i + 1;
            let mut f_end = f_start;
            while f_end < bytes.len() && bytes[f_end].is_ascii_digit() {
                f_end += 1;
            }
            let frac_slice = &norm[f_start..f_end];
            tokens.push(NatToken::Num {
                int_trimmed: "",
                frac_trimmed: frac_slice.trim_end_matches('0'),
                raw_int_len: 0,
                raw_frac_len: frac_slice.len(),
            });
            i = f_end;
            after_decimal_dot = i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit();
            continue;
        }
        if is_sep_char(ch) {
            if ch != '.' {
                after_decimal_dot = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if ch.is_ascii_digit() {
            let int_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let int_slice = &norm[int_start..i];
            let mut frac_slice = "";
            // First dot in a numeric chain (`10.05`, `10.05.001`, `1.2.3`) is decimal; later `.digits` stay integers.
            if !after_decimal_dot && i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                let mut f_end = i + 1;
                while f_end < bytes.len() && bytes[f_end].is_ascii_digit() {
                    f_end += 1;
                }
                frac_slice = &norm[i + 1..f_end];
                i = f_end;
                after_decimal_dot = i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit();
            } else if after_decimal_dot {
                after_decimal_dot = i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit();
            }
            tokens.push(NatToken::Num {
                int_trimmed: int_slice.trim_start_matches('0'),
                frac_trimmed: frac_slice.trim_end_matches('0'),
                raw_int_len: int_slice.len(),
                raw_frac_len: frac_slice.len(),
            });
        } else {
            after_decimal_dot = false;
            let start = i;
            i += ch.len_utf8();
            while i < norm.len() {
                let c = norm[i..].chars().next().unwrap();
                if is_sep_char(c) || c.is_ascii_digit() {
                    break;
                }
                i += c.len_utf8();
            }
            tokens.push(NatToken::Word(&norm[start..i]));
        }
    }
    tokens
}

fn fold_latin_char(c: char) -> &'static str {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'č' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ğ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => "i",
        'ł' => "l",
        'ñ' | 'ń' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'œ' => "oe",
        'ř' | 'ŕ' => "r",
        'ś' | 'š' | 'ş' => "s",
        'ß' => "ss",
        'ť' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => "",
    }
}

fn fallback_word_cmp(a: &str, b: &str) -> Ordering {
    let fold = |s: &str| {
        let low = s.to_lowercase();
        let mut out = String::with_capacity(low.len());
        for c in low.chars() {
            let f = fold_latin_char(c);
            if f.is_empty() {
                out.push(c);
            } else {
                out.push_str(f);
            }
        }
        out
    };
    fold(a).cmp(&fold(b)).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
}

#[cfg(windows)]
fn locale_word_cmp(a: &str, b: &str) -> Ordering {
    use windows::Win32::Globalization::{CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringEx, NORM_IGNORECASE};
    use windows::core::PCWSTR;
    if a == b {
        return Ordering::Equal;
    }
    let ua: Vec<u16> = a.encode_utf16().collect();
    let ub: Vec<u16> = b.encode_utf16().collect();
    // `PCWSTR::null()` is Win32 `LOCALE_NAME_USER_DEFAULT`.
    let res = unsafe { CompareStringEx(PCWSTR::null(), NORM_IGNORECASE, &ua, &ub, None, None, None) };
    if res == CSTR_LESS_THAN {
        Ordering::Less
    } else if res == CSTR_GREATER_THAN {
        Ordering::Greater
    } else if res == CSTR_EQUAL {
        Ordering::Equal
    } else {
        fallback_word_cmp(a, b)
    }
}

#[cfg(not(windows))]
fn locale_word_cmp(a: &str, b: &str) -> Ordering {
    fallback_word_cmp(a, b)
}

/// Natural locale-aware ordering:
/// - full-width digits/dots/spaces normalized (`第２話` < `第１０話`)
/// - decimal-aware numeric runs (`"10.05"` < `"10.1"` < `"10.5"`, multi-dot `"1.2.3"` < `"1.2.10"`)
/// - separator equivalence (`"Vol. 1"` < `"Vol 2"`, `"Vol 1"` < `"Vol. 1"` < `"Vol.1"`)
/// - locale-aware word collation (`CompareStringEx` on Windows, Unicode diacritic fold elsewhere)
/// - deterministic tie-breaker by raw digit-run length (`"Ch 2"` < `"Ch 02"`), then raw string.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let na = normalize_fullwidth(a);
    let nb = normalize_fullwidth(b);
    let ta = tokenize_natural(&na);
    let tb = tokenize_natural(&nb);

    for (xa, xb) in ta.iter().zip(tb.iter()) {
        let ord = match (xa, xb) {
            (
                NatToken::Num { int_trimmed: ia, frac_trimmed: fa, .. },
                NatToken::Num { int_trimmed: ib, frac_trimmed: fb, .. },
            ) => ia
                .len()
                .cmp(&ib.len())
                .then_with(|| ia.cmp(ib))
                .then_with(|| fa.cmp(fb)),
            (NatToken::Word(wa), NatToken::Word(wb)) => locale_word_cmp(wa, wb),
            (NatToken::Num { .. }, NatToken::Word(_)) => Ordering::Less,
            (NatToken::Word(_), NatToken::Num { .. }) => Ordering::Greater,
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    let len_ord = ta.len().cmp(&tb.len());
    if len_ord != Ordering::Equal {
        return len_ord;
    }
    for (xa, xb) in ta.iter().zip(tb.iter()) {
        if let (
            NatToken::Num { raw_int_len: ia, raw_frac_len: fa, .. },
            NatToken::Num { raw_int_len: ib, raw_frac_len: fb, .. },
        ) = (xa, xb)
        {
            let ord = ia.cmp(ib).then_with(|| fa.cmp(fb));
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
    a.cmp(b)
}

fn split_dir_stem_ext(s: &str) -> (&str, &str, &str) {
    let (dir, file) = match s.rfind(['/', '\\']) {
        Some(pos) => (&s[..=pos], &s[pos + 1..]),
        None => ("", s),
    };
    if let Some(dot) = file.rfind('.')
        && dot > 0
    {
        let ext = &file[dot + 1..];
        if (1..=8).contains(&ext.len())
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && ext.bytes().any(|b| b.is_ascii_alphabetic())
        {
            return (dir, &file[..dot], ext);
        }
    }
    (dir, file, "")
}

/// Filename/entry-aware natural ordering so extensions never compete with stem suffixes
/// (keeps `"001.png" < "001_2.png" < "001a.png"` instead of sorting `"001a.png"` before `"001.png"`).
pub fn natural_cmp_filename(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (da, sa, ea) = split_dir_stem_ext(a);
    let (db, sb, eb) = split_dir_stem_ext(b);
    natural_cmp(da, db)
        .then_with(|| natural_cmp(sa, sb))
        .then_with(|| natural_cmp(ea, eb))
        .then_with(|| a.cmp(b))
}

/// Path-aware wrapper around [`natural_cmp_filename`].
pub fn natural_cmp_path(a: &std::path::Path, b: &std::path::Path) -> Ordering {
    natural_cmp_filename(&a.to_string_lossy(), &b.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn word_boundaries_and_volume_exclusion() {
        // Old naive `find("ch")` matched "Mar[ch]" -> 2026.0.
        let p = parse_name("March 2026 - Ch. 12");
        assert_eq!(p.number, Some(12.0));
        assert_eq!(p.volume, None);
        assert_eq!(p.kind, ChapterKind::Chapter);

        // Old fallback grabbed `2` from "Vol 2".
        let p = parse_name("Vol 2 Chapter");
        assert_eq!(p.volume, Some(2.0));
        assert_eq!(p.number, None);

        let p = parse_name("Vol. 3");
        assert_eq!(p.volume, Some(3.0));
        assert_eq!(p.number, None);

        let p = parse_name("Vol. 2 Extra");
        assert_eq!(p.volume, Some(2.0));
        assert_eq!(p.number, None);
        assert_eq!(p.kind, ChapterKind::Extra);

        let p = parse_name("Vol.2 Ch.10.5");
        assert_eq!(p.volume, Some(2.0));
        assert_eq!(p.number, Some(10.5));

        let p = parse_name("Re:Zero v02 c015.5");
        assert_eq!(p.volume, Some(2.0));
        assert_eq!(p.number, Some(15.5));

        // Revision tag `v2` must not become volume.
        let p = parse_name("Ch. 12 v2");
        assert_eq!(p.volume, None);
        assert_eq!(p.number, Some(12.0));

        let p = parse_name("[v2] Ch. 12");
        assert_eq!(p.volume, None);
        assert_eq!(p.number, Some(12.0));

        // Keywords inside ordinary English words must not match.
        assert_eq!(name_number("Child of the 3rd Moon"), Some(3.0));
        assert_eq!(name_number("Epic 4"), Some(4.0));
        assert_eq!(name_number("Search 7 - Ch. 12"), Some(12.0));
        assert_eq!(name_number("86 - Ch. 12"), Some(12.0));
        assert_eq!(name_number("Ch. 5 - 3 Years Later"), Some(5.0));
    }

    #[test]
    fn fullwidth_parts_kinds_and_languages() {
        let p = parse_name("第３巻　第１２．５話");
        assert_eq!(p.volume, Some(3.0));
        assert_eq!(p.number, Some(12.5));

        let p = parse_name("Episode １０．０５");
        assert_eq!(p.number, Some(10.05));

        let p = parse_chapter("Ch. 12 Part 2", None, Some("[EN] Team A"));
        assert_eq!(p.number, Some(12.0));
        assert_eq!(p.part.as_deref(), Some("2"));
        assert_eq!(p.lang.as_deref(), Some("en"));
        assert_eq!(p.scanlator.as_deref(), Some("[EN] Team A"));

        let p = parse_name("Ch. 12a");
        assert_eq!(p.number, Some(12.0));
        assert_eq!(p.part.as_deref(), Some("a"));

        assert_eq!(parse_name("Ch. 12th").part, None);
        assert_eq!(parse_name("Ch. 12 - Part of the Plan").part, None);
        assert_eq!(parse_name("Ch. 1.2.3").number, Some(1.2));
        assert_eq!(parse_name("Ch. 1.2.3").part.as_deref(), Some("3"));

        assert_eq!(parse_name("Prologue").kind, ChapterKind::Prologue);
        assert_eq!(parse_name("One-Shot").kind, ChapterKind::Oneshot);
        assert_eq!(parse_name("Epilogue").kind, ChapterKind::Epilogue);
        assert_eq!(parse_name("Ch. 12.5 — Side Story").kind, ChapterKind::SideStory);
        assert_eq!(parse_name("Omake 1").kind, ChapterKind::Omake);
        assert_eq!(parse_name("Bonus").kind, ChapterKind::Bonus);
        assert_eq!(parse_name("Special 2").kind, ChapterKind::Special);
        assert_eq!(parse_name("Chapter 12: Special Forces").kind, ChapterKind::Chapter);
        assert_eq!(parse_name("Extra").kind, ChapterKind::Extra);

        // Authoritative source number overrides name number while keeping metadata.
        let p = parse_chapter("Vol. 4 Ch. 99 Part 2", Some(42.5), Some("[es-la] Group"));
        assert_eq!(p.volume, Some(4.0));
        assert_eq!(p.number, Some(42.5));
        assert_eq!(p.part.as_deref(), Some("2"));
        assert_eq!(p.lang.as_deref(), Some("es-la"));

        assert_eq!(group_language("[en] A").as_deref(), Some("en"));
        assert_eq!(group_language("[ES-LA] B").as_deref(), Some("es-la"));
        assert_eq!(group_language("[zh-Hant] C").as_deref(), Some("zh-hant"));
        assert_eq!(group_language("[zh-hans-cn] X").as_deref(), Some("zh-hans-cn"));
        assert_eq!(group_language("[es-419] Y").as_deref(), Some("es-419"));
        assert_eq!(group_language("[as-we-go] D"), None);
        assert_eq!(group_language("[Official] E"), None);

        let rev_year = parse_name("Ch. 12 v2 2026");
        assert_eq!(rev_year.volume, None);
        assert_eq!(rev_year.number, Some(12.0));

        // Non-finite or negative numbers fall back to name parsing.
        assert_eq!(chapter_number(&json!({"chapterNumber": -1.0, "name": "Ch. 7"})), Some(7.0));
        assert_eq!(number_key(&json!({"chapterNumber": 10.05})), Some(10050));
        assert_eq!(number_key(&json!({"chapterNumber": 10.5})), Some(10500));
        assert!(parse_decimal("１２．３４").is_some_and(|v| (v - 12.34).abs() < 1e-9));
        assert_eq!(parse_decimal("-5"), None);
        assert_eq!(parse_decimal("9".repeat(400).as_str()), None);
    }

    #[test]
    fn natural_cmp_handles_decimals_vol_separators_fullwidth_and_locale() {
        let mut decimals = vec!["10.5", "10.50", "10.05", "10.1", "10.0", "10"];
        decimals.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(decimals, vec!["10", "10.0", "10.05", "10.1", "10.5", "10.50"]);
        assert_eq!(natural_cmp("10.05", "10.5"), Ordering::Less);

        // Old ASCII compare put "Vol 2" before "Vol. 1" because ' ' < '.'.
        let mut vols = vec!["Vol 2", "Vol. 1", "Vol 10", "Vol. 2", "Vol 1", "Vol.1"];
        vols.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(vols, vec!["Vol 1", "Vol. 1", "Vol.1", "Vol 2", "Vol. 2", "Vol 10"]);

        // Full-width digits sort numerically.
        assert_eq!(natural_cmp("第２話", "第１０話"), Ordering::Less);

        // Multi-dot versions remain segment-numeric after first decimal (`10.05.001 < 10.5.001`).
        assert_eq!(natural_cmp("v1.2.3", "v1.2.10"), Ordering::Less);
        assert_eq!(natural_cmp("10.05.001", "10.5.001"), Ordering::Less);
        assert_eq!(natural_cmp("1.2", "1.2.3"), Ordering::Less);
        assert_eq!(natural_cmp("1.2..3", "1.2.3"), Ordering::Less);

        // Filename-aware ordering keeps extensions out of stem suffix comparison.
        let mut files = vec!["001a.png", "001.png", "001_2.png", "002.jpg", "010.png"];
        files.sort_by(|a, b| natural_cmp_filename(a, b));
        assert_eq!(files, vec!["001.png", "001_2.png", "001a.png", "002.jpg", "010.png"]);

        // Separated int/frac tie-break keeps `"10.5" < "10.50" < "010.5"` and `".5" < "0.5"`.
        let mut tie = vec!["010.5", "10.50", "10.5"];
        tie.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(tie, vec!["10.5", "10.50", "010.5"]);
        assert_eq!(natural_cmp(".5", "0.5"), Ordering::Less);

        // Overflowing digit runs must not parse trailing 308 digits.
        let huge = "9".repeat(400);
        assert_eq!(name_number(&huge), None);
        assert_eq!(name_number(&format!("{huge}話")), None);

        // Revision tags, earliest keyword match, standalone dot, brackets, parts, -0.0, Unicode boundary, and title [RAW].
        assert_eq!(parse_name("v2 2026").volume, None);
        assert_eq!(parse_name("Title v2 - 1080p").volume, None);
        assert_eq!(parse_name("12 v2 2026").volume, None);
        assert_eq!(parse_name("12 v2 2026").number, Some(12.0));
        assert_eq!(name_number("Ch. 12 - Episode 2"), Some(12.0));
        assert_eq!(name_number("Ch. 12: Chapter 3 of the Arc"), Some(12.0));
        assert_eq!(name_number("Ep. 10 - Ch. 2"), Some(10.0));
        assert_eq!(parse_name("Ch. 12 Pt. 1 - Part 3").part.as_deref(), Some("1"));
        assert_eq!(name_number("Ch. .5"), Some(0.5));
        assert_eq!(name_number("Ch..5"), Some(0.5));
        assert_eq!(parse_name("[Vol. 2] Ch. 10").volume, Some(2.0));
        assert_eq!(parse_name("[Ch. 12] Title").number, Some(12.0));
        assert_eq!(parse_name("[Group Pt 2] Ch. 12").part, None);
        assert_eq!(parse_name("Ch. 12 Part 01").part.as_deref(), Some("1"));
        assert_eq!(parse_name("Ch. 12p").part, None);
        assert_eq!(parse_name("Ch. 12 - Part a New Start").part, None);
        assert_eq!(parse_name("Ch. 12 - Part I've Seen").part, None);
        assert_eq!(parse_chapter("Section 3a", Some(12.0), None).part, None);
        assert_eq!(parse_name("[RAW] Ch. 12").lang, None);
        assert_eq!(name_number("caféch 99 - Ch. 2"), Some(2.0));
        assert_eq!(name_number("2026 # 12"), Some(12.0));
        assert_eq!(name_number("第1章 第12話"), Some(12.0));
        assert_eq!(parse_name("a3巻").volume, None);
        assert_eq!(parse_name("a3巻 - Ch. 12").volume, None);
        assert_eq!(parse_name("a3巻 - Ch. 12").number, Some(12.0));
        assert!(chapter_number(&json!({"chapterNumber": -0.0})).is_some_and(|n| n.to_bits() == 0.0f64.to_bits()));
        assert_eq!(parse_decimal("+5"), None);
        assert_eq!(parse_decimal("1e5"), None);

        // Existing local.rs ordering contract ("Ch 2" before "Ch 02").
        let mut chs = vec!["Ch 10", "Ch 2", "Ch 1", "ch 20", "Ch 02"];
        chs.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(chs, vec!["Ch 1", "Ch 2", "Ch 02", "Ch 10", "ch 20"]);

        // Locale-aware diacritic ordering ("cafe" < "café" < "caff").
        let mut words = vec!["caff", "café", "cafe"];
        words.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(words, vec!["cafe", "café", "caff"]);
    }
}
