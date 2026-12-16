pub fn passages(mut text: &str) -> Vec<&str> {
    const LENGTH: usize = 1200;
    const OVERLAP: usize = 200;
    let mut output = Vec::new();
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
    output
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
