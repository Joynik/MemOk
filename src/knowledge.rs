use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[derive(Default, Serialize, Deserialize)]
pub struct Knowledge {
    pub fields: BTreeMap<String, Value>,
    pub facts: Vec<Fact>,
    pub relations: Vec<Relation>,
    #[serde(skip)]
    pub targets: BTreeSet<String>,
    #[serde(skip)]
    pub errors: Vec<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Fact {
    pub line: usize,
    pub category: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Relation {
    pub line: usize,
    pub kind: String,
    pub target: String,
}

struct Heading<'a> {
    title: &'a str,
    level: usize,
    start: usize,
    body: usize,
}
pub(crate) fn yaml_end(line: &str) -> bool {
    matches!(line.trim_end(), "---" | "...")
}

fn parse(text: &str, indexing: bool) -> (Knowledge, Vec<Heading<'_>>) {
    let mut data = Knowledge::default();
    let mut headings = Vec::new();
    let mut offset = 0;
    let mut yaml = None;
    let mut fence = crate::text::CodeFence::default();
    let mut paragraph = None;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += line.len();
        let raw = line.trim_end();
        if i == 0 && raw == "---" {
            yaml = Some(offset);
            continue;
        }
        if let Some(begin) = yaml {
            if indexing {
                collect_links(raw, &mut data.targets);
            }
            if yaml_end(raw) {
                match serde_yaml_ng::from_str::<Option<BTreeMap<String, Value>>>(
                    &text[begin..start],
                ) {
                    Ok(fields) => data.fields = fields.unwrap_or_default(),
                    Err(e) => data.errors.push(e.to_string()),
                }
                yaml = None;
            }
            continue;
        }
        if fence.consume(raw) {
            paragraph = None;
            continue;
        }
        let s = raw.trim_start();
        if !indexing {
            // A Setext underline promotes the preceding paragraph to a heading.
            if let Some(begin) = paragraph
                && let Some(marker @ (b'=' | b'-')) = s.bytes().next()
                && s.bytes().all(|b| b == marker)
            {
                headings.push(Heading {
                    title: text[begin..start].trim(),
                    level: if marker == b'=' { 1 } else { 2 },
                    start: begin,
                    body: offset,
                });
                paragraph = None;
                continue;
            }
            if let Some(level) = crate::text::heading_level(s) {
                let rest = &s[level..];
                let stripped = rest.trim_end_matches('#');
                let title = if stripped.ends_with([' ', '\t']) {
                    stripped
                } else {
                    rest
                };
                headings.push(Heading {
                    title: title.trim(),
                    level,
                    start,
                    body: offset,
                });
                paragraph = None;
            } else if s.is_empty() || s.starts_with(['>', '-', '*', '+']) {
                paragraph = None;
            } else {
                paragraph.get_or_insert(start);
            }
            if !s.starts_with(['-', '*']) {
                continue;
            }
        } else {
            collect_links(s, &mut data.targets);
        }
        let Some(item) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) else {
            continue;
        };
        if let Some((category, body)) = item.strip_prefix('[').and_then(|x| x.split_once("] ")) {
            let category = category.trim();
            if !matches!(category, "" | "x" | "X")
                && !category.starts_with('[')
                && !body.trim().is_empty()
            {
                let (Ok(valid_from), Ok(valid_until)) =
                    (fact_date(body, "from:"), fact_date(body, "until:"))
                else {
                    data.errors
                        .push(format!("Invalid fact date on line {}", i + 1));
                    continue;
                };
                if valid_from
                    .as_ref()
                    .zip(valid_until.as_ref())
                    .is_some_and(|(a, b)| a > b)
                {
                    data.errors
                        .push(format!("Reversed fact dates on line {}", i + 1));
                    continue;
                }
                if !indexing {
                    continue;
                }
                data.facts.push(Fact {
                    line: i + 1,
                    category: category.into(),
                    valid_from,
                    valid_until,
                    text: body.trim().into(),
                });
            }
        } else if indexing
            && let Some((kind, rest)) = item.split_once(" [[")
            && let Some((target, _)) = rest.split_once("]]")
        {
            let target = link_target(target);
            if !kind.is_empty() && !target.is_empty() {
                data.relations.push(Relation {
                    line: i + 1,
                    kind: kind.into(),
                    target: target.into(),
                });
            }
        }
    }
    if yaml.is_some() {
        data.errors.push("Unclosed YAML front matter".into())
    }
    if fence.is_open() {
        data.errors.push("Unclosed code fence".into())
    }
    (data, headings)
}
fn collect_links(line: &str, targets: &mut BTreeSet<String>) {
    for link in line
        .split("[[")
        .skip(1)
        .filter_map(|rest| rest.split_once("]]"))
    {
        let target = link_target(link.0).replace('\\', "/").to_lowercase();
        if !target.is_empty() {
            targets.insert(target.strip_suffix(".md").unwrap_or(&target).to_owned());
        }
    }
}

fn link_target(link: &str) -> &str {
    link.split(['|', '#']).next().unwrap_or_default().trim()
}

impl From<&str> for Knowledge {
    fn from(text: &str) -> Self {
        parse(text, true).0
    }
}

pub fn validate(text: &str, args: &Value) -> io::Result<String> {
    let (mut data, headings) = parse(text, false);
    let sections: Vec<_> = headings.iter().map(|h| h.title).collect();
    for (key, entries) in [
        ("required_fields", args.get("required_fields")),
        ("required_sections", args.get("required_sections")),
    ] {
        if let Some(entries) = entries {
            let list: Vec<String> =
                serde_json::from_value(entries.clone()).map_err(io::Error::other)?;
            for name in list {
                if key == "required_fields" {
                    if data.fields.get(&name).is_none_or(|v| {
                        v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty())
                    }) {
                        data.errors.push(format!("Missing field: {name}"))
                    }
                } else {
                    match sections.iter().filter(|s| **s == name).count() {
                        0 => data.errors.push(format!("Missing section: {name}")),
                        1 => (),
                        _ => data.errors.push(format!("Duplicate section: {name}")),
                    }
                }
            }
        }
    }
    Ok(json!({"valid":data.errors.is_empty(),"errors":data.errors,"fields":data.fields.keys().collect::<Vec<_>>(),"sections":sections}).to_string())
}

pub fn section_range(text: &str, section: &str) -> io::Result<std::ops::Range<usize>> {
    let (data, headings) = parse(text, false);
    if !data.errors.is_empty() {
        return Err(io::Error::other(data.errors.join(", ")));
    }
    let mut matches = headings.iter().filter(|h| h.title == section);
    let heading = matches
        .next()
        .ok_or_else(|| io::Error::other("Section not found"))?;
    if matches.next().is_some() {
        return Err(io::Error::other("Ambiguous section"));
    }
    let end = headings
        .iter()
        .find(|h| h.start >= heading.body && h.level <= heading.level)
        .map_or(text.len(), |h| h.start);
    Ok(heading.body..end)
}

pub fn read_slice<'a>(text: &'a str, args: &Value) -> io::Result<&'a str> {
    let text = if let Some(name) = args["section"].as_str() {
        &text[section_range(text, name)?]
    } else {
        text
    };
    let number = |key: &str, default: usize| match args.get(key) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .filter(|&n| n > 0)
            .map(|n| n as usize)
            .ok_or_else(|| io::Error::other(format!("Expected positive {key}"))),
    };
    let first = number("start_line", 1)?;
    let last = number("end_line", usize::MAX)?;
    if last < first {
        return Err(io::Error::other("Invalid line range"));
    }
    let mut offsets = text.match_indices('\n').map(|(i, _)| i + 1);
    let start = if first == 1 {
        0
    } else {
        offsets.nth(first - 2).unwrap_or(text.len())
    };
    let end = if last == usize::MAX {
        text.len()
    } else {
        offsets.nth(last - first).unwrap_or(text.len())
    };
    Ok(&text[start..end])
}

pub fn infer(notes: impl Iterator<Item = io::Result<String>>) -> io::Result<Value> {
    let mut fields = BTreeMap::<String, usize>::new();
    let mut sections = BTreeMap::<String, usize>::new();
    let mut count = 0;
    let mut invalid = 0;
    for text in notes {
        let text = text?;
        let (data, headings) = parse(&text, false);
        if !data.errors.is_empty() {
            invalid += 1;
            continue;
        }
        count += 1;
        for (field, v) in data.fields {
            if !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()) {
                *fields.entry(field).or_default() += 1
            }
        }
        let mut titles = BTreeMap::new();
        for h in headings {
            *titles.entry(h.title).or_insert(0) += 1;
        }
        for (name, n) in titles {
            if n == 1 {
                *sections.entry(name.to_string()).or_default() += 1
            }
        }
    }
    let common = |map: &BTreeMap<String, usize>| {
        map.iter()
            .filter(|(_, n)| **n == count)
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    Ok(
        json!({"samples":count,"invalid":invalid,"required_fields":common(&fields),"required_sections":common(&sections),"fields":fields,"sections":sections}),
    )
}

pub fn edit(text: &str, args: &Value) -> io::Result<String> {
    let content = args["content"]
        .as_str()
        .ok_or_else(|| io::Error::other("Expected content"))?;
    match (args["section"].as_str(), args["find"].as_str()) {
        (None, Some(find)) if !find.is_empty() => {
            let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let normalize = |s: &str| s.replace("\r\n", "\n").replace('\n', newline);
            let find = normalize(find);
            if text
                .find(&find)
                .is_none_or(|start| Some(start) != text.rfind(&find))
            {
                return Err(io::Error::other(
                    "Specify one unique section or literal find string",
                ));
            }
            Ok(text.replacen(&find, &normalize(content), 1))
        }
        (Some(section), None) if !section.is_empty() => {
            let range = section_range(text, section)?;
            let end = range.end;
            let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let mut out = text[..range.start].to_owned();
            if !out.ends_with('\n') {
                out.push_str(newline)
            }
            out.push_str(&content.replace("\r\n", "\n").replace('\n', newline));
            if !out.ends_with('\n') {
                out.push_str(newline)
            }
            // Preserve a blank separator so a following Setext title does not
            // absorb the replacement paragraph.
            let blank = if newline == "\r\n" {
                "\r\n\r\n"
            } else {
                "\n\n"
            };
            if end < text.len()
                && !out.ends_with(blank)
                && (text[..end].ends_with(blank) || !text[end..].trim_start().starts_with('#'))
            {
                out.push_str(newline)
            }
            out.push_str(&text[end..]);
            Ok(out)
        }
        _ => Err(io::Error::other(
            "Specify one unique section or literal find string",
        )),
    }
}

fn fact_date(text: &str, prefix: &str) -> Result<Option<String>, ()> {
    let mut dates = text
        .split_whitespace()
        .filter_map(|word| word.strip_prefix(prefix))
        .filter(|v| !v.is_empty());
    match dates.next() {
        None => Ok(None),
        Some(v)
            if dates.next().is_none()
                && v.len() == 10
                && v.parse::<jiff::civil::Date>().is_ok() =>
        {
            Ok(Some(v.to_owned()))
        }
        _ => Err(()),
    }
}
impl Fact {
    pub fn valid(&self, args: &Value) -> bool {
        args["valid_at"].as_str().is_none_or(|date| {
            self.valid_from.as_deref().is_none_or(|v| date >= v)
                && self.valid_until.as_deref().is_none_or(|v| date <= v)
        })
    }
}
pub fn check_dates(args: &Value) -> io::Result<()> {
    for key in ["since", "until", "stale_before", "valid_at"] {
        if let Some(v) = args.get(key)
            && !v
                .as_str()
                .is_some_and(|s| s.len() == 10 && s.parse::<jiff::civil::Date>().is_ok())
        {
            return Err(io::Error::other(format!(
                "Expected a valid YYYY-MM-DD date for {key}"
            )));
        }
    }
    if let (Some(start), Some(end)) = (args["since"].as_str(), args["until"].as_str())
        && start > end
    {
        return Err(io::Error::other("since must not follow until"));
    }
    Ok(())
}

impl Knowledge {
    pub fn has_tag(&self, tag: &str) -> bool {
        self.fields.get("tags").is_some_and(|tags| {
            tags == tag || tags.as_array().is_some_and(|v| v.iter().any(|t| t == tag))
        })
    }
    pub fn updated(&self) -> Option<&str> {
        self.fields
            .get("updated")
            .and_then(Value::as_str)
            .and_then(|s| s.get(..10))
            .filter(|s| s.parse::<jiff::civil::Date>().is_ok())
    }
    pub fn matches(&self, args: &Value) -> bool {
        let date = if args.get("since").is_some() || args.get("until").is_some() {
            self.updated()
        } else {
            None
        };
        args["metadata"].as_object().is_none_or(|fields| {
            fields
                .iter()
                .all(|(name, value)| self.fields.get(name) == Some(value))
        }) && args["tag"].as_str().is_none_or(|tag| self.has_tag(tag))
            && args["since"]
                .as_str()
                .is_none_or(|since| date.is_some_and(|d| d >= since))
            && args["until"]
                .as_str()
                .is_none_or(|until| date.is_some_and(|d| d <= until))
    }
}
