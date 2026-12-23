#[derive(Default)]
pub struct CodeFence(Option<(char, usize)>);

impl CodeFence {
    // Return true for fenced lines, fence delimiters and indented code.
    pub fn consume(&mut self, raw: &str) -> bool {
        if raw.starts_with("    ") || raw.starts_with('\t') {
            return true;
        }
        let s = raw.trim_start();
        if let Some((marker, len)) = self.0 {
            if raw.len() - s.len() <= 3 && s.len() >= len && s.chars().all(|c| c == marker) {
                self.0 = None;
            }
            return true;
        }
        if s.starts_with("```") || s.starts_with("~~~") {
            let marker = s.as_bytes()[0] as char;
            self.0 = Some((marker, s.len() - s.trim_start_matches(marker).len()));
        }
        self.is_open()
    }
    pub fn is_open(&self) -> bool {
        self.0.is_some()
    }
}

pub fn heading_level(s: &str) -> Option<usize> {
    let rest = s.trim_start_matches('#');
    let n = s.len() - rest.len();
    ((1..=6).contains(&n) && (rest.is_empty() || rest.starts_with([' ', '\t']))).then_some(n)
}

pub fn passages(text: &str) -> Vec<&str> {
    let mut output = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    let mut fence = CodeFence::default();
    for line in text.split_inclusive('\n') {
        let raw = line.trim_end();
        if !fence.consume(raw) && pos > start && heading_level(raw.trim_start()).is_some() {
            split_long(&text[start..pos], &mut output);
            start = pos;
        }
        pos += line.len();
    }
    split_long(&text[start..], &mut output);
    output
}
fn split_long<'a>(mut text: &'a str, output: &mut Vec<&'a str>) {
    const LENGTH: usize = 1200;
    const OVERLAP: usize = 200;

    while let Some((end, _)) = text.char_indices().nth(LENGTH) {
        let prefix = &text[..end];
        let window = prefix.char_indices().rev().nth(159).unwrap().0;
        let end = prefix[window..]
            .rfind([' ', '\n'])
            .map_or(end, |i| window + i + 1);
        let part = &text[..end];
        output.push(part);
        let next = part.char_indices().rev().nth(OVERLAP - 1).unwrap().0;
        text = &text[next..];
    }
    output.push(text);
}

pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ς' { 'σ' } else { c })
        .collect()
}

pub fn literal_matches(text: &str, needle: &str, limit: usize) -> Vec<(usize, usize)> {
    matches(text, &fold(text), needle, limit)
}

// Map only the requested matches back to original character positions.
// A single character may expand into several lowercase characters.
pub fn matches(text: &str, lower: &str, needle: &str, limit: usize) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }

    let mut matches = lower.match_indices(needle).take(limit).peekable();
    let mut ranges = Vec::new();
    let mut offset = 0;
    let mut start = 0;
    for (position, letter) in text.chars().enumerate() {
        if matches.peek().is_none() {
            break;
        }
        let end = offset + letter.to_lowercase().map(char::len_utf8).sum::<usize>();
        while let Some(&(index, _)) = matches.peek() {
            if index >= end {
                break;
            }
            if index >= offset {
                start = position;
            }
            if index + needle.len() > end {
                break;
            }
            ranges.push((start, position + 1));
            matches.next();
        }
        offset = end;
    }
    ranges
}

#[test]
fn heading_boundaries_keep_code_examples_intact() {
    let a = "# Один\n```md\n## Example\n```\n";
    let b = "## Два\n🌿";
    assert_eq!(
        passages(&format!("{a}{b}"))
            .iter()
            .map(|p| p.trim())
            .collect::<Vec<_>>(),
        [a.trim(), b]
    );
}
