//! Extractive, bounded previews. Never send note content to a summarization service.
use serde_json::Value;
use std::io;

#[derive(Clone, Copy, PartialEq)]
pub enum Level {
    Brief,
    Overview,
    Full,
}

impl Level {
    pub fn parse(args: &Value) -> io::Result<Self> {
        match args.get("level").map(Value::as_str) {
            None | Some(Some("L2")) => Ok(Self::Full),
            Some(Some("L0")) => Ok(Self::Brief),
            Some(Some("L1")) => Ok(Self::Overview),
            _ => Err(io::Error::other("Expected level L0, L1 or L2")),
        }
    }

    pub fn extract(self, text: &str, query: &str) -> String {
        debug_assert!(self != Self::Full);
        let mut lines = text.lines().peekable();
        if lines.peek() == Some(&"---") {
            lines.next();
            lines
                .by_ref()
                .find(|s| matches!(s.trim_end(), "---" | "..."));
        }
        let mut title = None;
        let mut first = None;
        let mut selected = None;
        let mut highlights = Vec::new();
        let mut fence = crate::text::CodeFence::default();
        for raw in lines {
            if fence.consume(raw) {
                continue;
            }
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if crate::text::heading_level(line).is_some() {
                title.get_or_insert(line.trim_start_matches('#').trim());
            } else {
                first.get_or_insert(line);
            }
            if !query.is_empty() && selected.is_none() && crate::text::fold(line).contains(query) {
                selected = Some(line);
            }
            if self == Self::Overview
                && highlights.len() < 6
                && ["- [", "* [", "#"].iter().any(|p| line.starts_with(p))
            {
                highlights.push(line);
            }
            if (self == Self::Brief || highlights.len() == 6)
                && (selected.is_some() || (query.is_empty() && first.is_some()))
            {
                break;
            }
        }
        let lead = selected.or(first).or(title).unwrap_or_default();
        let mut sentences = lead.split_inclusive(['.', '!', '?', '。', '！', '？']);
        let first = sentences.next().unwrap_or_default();
        let sentence = if selected.is_some() && !crate::text::fold(first).contains(query) {
            sentences
                .find(|s| crate::text::fold(s).contains(query))
                .unwrap_or(first)
        } else {
            first
        }
        .trim();
        let offset = if !query.is_empty() && sentence.len() > 180 {
            crate::text::matches(sentence, &crate::text::fold(sentence), query, 1)
                .first()
                .map_or(0, |(start, _)| start.saturating_sub(60))
        } else {
            0
        };
        let mut result: String = sentence.chars().skip(offset).take(180).collect();
        for line in highlights {
            if line != lead {
                result.push('\n');
                result.extend(line.chars().take(110));
            }
        }
        result
    }
}

pub fn bound(mut text: String, args: &Value) -> io::Result<String> {
    if let Some(n) = args.get("max_chars") {
        let limit = n
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| io::Error::other("Expected positive max_chars"))?
            as usize;
        if text.len() > limit
            && let Some((i, _)) = text.char_indices().nth(limit)
        {
            text.truncate(i)
        }
    }
    Ok(text)
}

#[test]
fn brief_search_keeps_late_matches_and_respects_unicode_limits() {
    let text = format!(
        "---\ntitle: Example\n---\n# Rail\nFirst sentence. {} ПоЕзД уходит в семь.",
        "ж".repeat(600)
    );
    let brief = Level::Brief.extract(&text, "поезд");
    assert!(brief.contains("ПоЕзД уходит в семь."));
    assert!(brief.chars().count() <= 180);
    assert_eq!(
        bound(brief, &serde_json::json!({"max_chars":3})).unwrap(),
        "жжж"
    );
}

#[test]
fn semantic_brief_uses_one_sentence_even_without_literal_terms() {
    assert_eq!(
        Level::Brief.extract("First sentence. Second sentence.", "synonym"),
        "First sentence."
    );
}
