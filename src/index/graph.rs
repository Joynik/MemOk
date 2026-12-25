use super::{Config, Qdrant};
use crate::vault::Vaults;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
};

pub(super) type NoteKey = (String, String);
pub(crate) type GraphNotes = BTreeMap<NoteKey, GraphNote>;

#[derive(Deserialize, serde::Serialize)]
pub(crate) struct GraphNote {
    pub(super) preview: String,
    pub(super) targets: BTreeSet<String>,
    #[serde(default)]
    pub(super) knowledge: crate::knowledge::Knowledge,
}

impl GraphNote {
    pub(super) fn context_text(&self, path: &str) -> String {
        let mut fields = vec![path, self.preview.as_str()];
        for fact in &self.knowledge.facts {
            fields.extend([fact.category.as_str(), fact.text.as_str()]);
        }
        for link in &self.knowledge.relations {
            fields.extend([link.kind.as_str(), link.target.as_str()]);
        }
        crate::text::fold(&fields.join("\n"))
    }
}
impl From<&str> for GraphNote {
    fn from(text: &str) -> Self {
        let mut knowledge = crate::knowledge::Knowledge::from(text);
        let targets = std::mem::take(&mut knowledge.targets);
        Self {
            preview: text.chars().take(300).collect(),
            targets,
            knowledge,
        }
    }
}

pub(super) fn graph_notes(config: &Config, vaults: &Vaults) -> io::Result<GraphNotes> {
    let mut notes = match config.index.backend.as_str() {
        "sqlite" => super::sqlite::Store::connect(&config.index)?.graph_notes(),
        "qdrant" => Qdrant::connect(&config.index)?.graph_notes(),
        "postgres" => crate::index::postgres::Store::connect(&config.index)?.graph_notes(),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    let roots = vaults.canonical_roots();
    notes.retain(|(vault, _), _| roots.contains(std::path::Path::new(vault)));
    Ok(notes)
}

pub fn resolve_link(config: &Config, vaults: &Vaults, link: &str) -> io::Result<String> {
    if link.is_empty() {
        return Err(io::Error::other("Empty permalink"));
    }
    let candidates = if config.index.backend == "sqlite" {
        let roots = super::search::selected_roots(vaults, "");
        super::sqlite::Store::connect(&config.index)?.permalinks(&roots, link)?
    } else {
        graph_notes(config, vaults)?
            .into_iter()
            .filter(|(_, note)| {
                note.knowledge
                    .fields
                    .get("permalink")
                    .and_then(Value::as_str)
                    == Some(link)
            })
            .map(|((_, path), _)| path)
            .take(2)
            .collect()
    };
    match candidates.as_slice() {
        [path] => Ok(path.clone()),
        [] => Err(io::Error::other("Unknown permalink. Refresh the index.")),
        _ => Err(io::Error::other("Ambiguous permalink")),
    }
}

pub(super) fn names(root: &str, label: &str, multiple: bool) -> impl Iterator<Item = String> {
    use std::path::Path;
    let path = Path::new(label);
    let root = Path::new(root);
    let relative = if multiple {
        root.file_name()
            .and_then(|name| path.strip_prefix(name).ok())
            .or_else(|| path.strip_prefix(Vaults::identifier(root)).ok())
            .unwrap_or(path)
    } else {
        path
    };
    let full = relative.with_extension("");
    let stem = if full.components().count() > 1 {
        full.file_name().map(|s| s.to_string_lossy().to_lowercase())
    } else {
        None
    };
    stem.into_iter()
        .chain(std::iter::once(full.to_string_lossy().to_lowercase()))
}

fn aliases(
    notes: &GraphNotes,
    multiple_vaults: bool,
) -> std::collections::HashMap<String, Option<&NoteKey>> {
    let mut aliases = std::collections::HashMap::with_capacity(notes.len());
    for key in notes.keys() {
        for name in names(&key.0, &key.1, multiple_vaults) {
            aliases
                .entry(name)
                .and_modify(|slot| {
                    if *slot != Some(key) {
                        *slot = None
                    }
                })
                .or_insert(Some(key));
        }
    }
    aliases
}

pub(super) fn neighborhood(
    config: &Config,
    vaults: &Vaults,
    roots: &[String],
    sources: &[NoteKey],
    hops: usize,
) -> io::Result<GraphNotes> {
    if config.index.backend == "sqlite" {
        return super::sqlite::Store::connect(&config.index)?.neighborhood(
            roots,
            sources,
            hops,
            vaults.roots().len() > 1,
        );
    }
    let mut notes = graph_notes(config, vaults)?;
    notes.retain(|(root, _), _| roots.contains(root));
    Ok(notes)
}

pub fn doctor(config: &Config, vaults: &Vaults) -> io::Result<String> {
    use serde_json::json;
    let notes = graph_notes(config, vaults)?;
    let names = aliases(&notes, vaults.roots().len() > 1);
    let mut missing = vec![];
    let mut stale = vec![];
    let mut broken = vec![];
    let mut duplicates = BTreeMap::<[u8; 32], Vec<String>>::new();
    let mut current = BTreeSet::new();
    let mut malformed = vec![];
    use sha2::{Digest, Sha256};
    for root in vaults.roots() {
        let vault = root.canonicalize()?.to_string_lossy().into_owned();
        for entry in vaults.index_notes(root)? {
            let (path, body) = entry?;
            let key = (vault.clone(), path.clone());
            if !current.insert(key.clone()) {
                continue;
            }
            if !notes.contains_key(&key) {
                missing.push(path.clone())
            }
            if !body.trim().is_empty() {
                duplicates
                    .entry(Sha256::digest(body.as_bytes()).into())
                    .or_default()
                    .push(path.clone())
            }
            let data = crate::knowledge::Knowledge::from(body.as_str());
            if !data.errors.is_empty() {
                malformed.push(json!({"path":path,"errors":data.errors}));
            }
        }
    }
    for (key, note) in &notes {
        if !current.contains(key) {
            stale.push(&key.1)
        }
        for target in &note.targets {
            let reason = match names.get(target) {
                Some(Some(other)) if current.contains(other) => continue,
                Some(None) => "ambiguous",
                _ => "missing",
            };
            broken.push(json!({"path":key.1,"target":target,"reason":reason}));
        }
    }
    let duplicates: Vec<_> = duplicates
        .into_values()
        .filter(|set| set.len() > 1)
        .collect();
    serde_json::to_string_pretty(&json!({"indexed":notes.len(),"files":current.len(),"missing":missing,"stale":stale,"links":broken,"duplicates":duplicates,"malformed":malformed})).map_err(io::Error::other)
}

pub(super) fn expand_links<'a>(
    notes: &'a GraphNotes,
    sources: &[NoteKey],
    hops: usize,
    multiple_vaults: bool,
) -> Vec<(&'a NoteKey, &'a NoteKey)> {
    let names = aliases(notes, multiple_vaults);
    let mut edges =
        std::collections::HashMap::<&NoteKey, Vec<&NoteKey>>::with_capacity(notes.len());
    for (key, note) in notes {
        for target in &note.targets {
            if let Some(&Some(other)) = names.get(target) {
                edges.entry(key).or_default().push(other);
                edges.entry(other).or_default().push(key);
            }
        }
    }
    let mut seen: BTreeSet<_> = sources
        .iter()
        .filter_map(|key| notes.get_key_value(key).map(|(key, _)| key))
        .collect();
    let mut queue: VecDeque<_> = seen.iter().map(|&key| (key, 0)).collect();
    let mut result = Vec::new();
    while let Some((via, depth)) = queue.pop_front() {
        if depth == hops {
            continue;
        }
        let Some(neighbors) = edges.get_mut(via) else {
            continue;
        };
        neighbors.sort_unstable();
        for &note in neighbors.iter() {
            if seen.insert(note) {
                result.push((note, via));
                queue.push_back((note, depth + 1));
            }
        }
    }
    result
}

pub fn connections(config: Option<&Config>, vaults: &Vaults, args: &Value) -> io::Result<String> {
    let input = args["filepath"].as_str().unwrap_or_default().trim();
    if input.is_empty() {
        return Ok("Please provide a filepath.".into());
    }
    let hops = args["hops"].as_i64().unwrap_or(1).clamp(1, 5) as usize;
    let (root, path) = vaults.resolve(input)?;
    let label = vaults.label(root, &path);
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let sources = [(root.to_string_lossy().into_owned(), label)];
    let notes = config
        .map(|config| neighborhood(config, vaults, &super::active_roots(vaults), &sources, hops))
        .transpose()?
        .unwrap_or_default();
    let links = expand_links(&notes, &sources, hops, vaults.roots().len() > 1);
    if links.is_empty() {
        return Ok(format!(
            "No linked notes found for {input}. The note may have no wikilinks, or linked notes are not yet indexed."
        ));
    }
    let mut lines = vec![format!(
        "**{} connected note(s)** for `{input}` (hops={hops})\n",
        links.len()
    )];
    for (note, via) in links {
        let excerpt: String = notes[note].preview.chars().take(200).collect();
        let preview = excerpt.trim().split('\n').next().unwrap_or_default();
        lines.push(format!("- **{}** _(via {})_ — {preview}", note.1, via.1));
    }
    Ok(lines.join("\n"))
}

pub fn context(config: &Config, vaults: &Vaults, args: &Value) -> io::Result<String> {
    crate::knowledge::check_dates(args)?;
    let query = crate::text::fold(args["query"].as_str().unwrap_or_default());
    let roots =
        super::search::selected_roots(vaults, args["vault"].as_str().unwrap_or_default().trim());
    let mut result = Context {
        args,
        query: &query,
        output: String::new(),
        facts_seen: BTreeMap::new(),
        remaining: args["max_chars"].as_u64().unwrap_or(4000).clamp(1, 64000) as usize,
        bytes: args["max_tokens"].as_u64().unwrap_or(u64::MAX) as usize,
        limit: args["limit"].as_u64().unwrap_or(10).clamp(1, 100),
    };
    let input = args["filepath"].as_str();
    let hops = args["hops"].as_u64().unwrap_or(1).min(5) as usize;
    // Without traversal, stop reading SQLite rows as soon as the output is full.
    if config.index.backend == "sqlite" && input.is_none() {
        super::sqlite::Store::connect(&config.index)?.visit_context(
            &roots,
            &query,
            |path, note| Ok(result.push(path, None, &note)),
        )?;
        return Ok(result.output);
    }
    let source = input
        .map(|input| -> io::Result<NoteKey> {
            let (root, path) = vaults.resolve(input)?;
            let root_id = root.canonicalize()?.to_string_lossy().into_owned();
            if !roots.contains(&root_id) {
                return Err(io::Error::other("No indexed note for this path and vault"));
            }
            Ok((root_id, vaults.label(root, &path)))
        })
        .transpose()?;
    if config.index.backend == "sqlite"
        && (hops == 0
            || (result.limit == 1
                && query.is_empty()
                && [
                    "metadata", "tag", "category", "relation", "valid_at", "since", "until",
                ]
                .iter()
                .all(|k| args.get(*k).is_none())))
        && let Some((root, path)) = &source
    {
        let note = super::sqlite::Store::connect(&config.index)?.graph_note(root, path)?;
        result.push(path, None, &note);
        return Ok(result.output);
    }
    let notes = neighborhood(config, vaults, &roots, source.as_slice(), hops)?;
    if let Some(key) = source {
        let note = notes
            .get(&key)
            .ok_or_else(|| io::Error::other("No indexed note for this path and vault"))?;
        if result.push(&key.1, None, note) && hops > 0 {
            for (neighbor, via) in expand_links(&notes, &[key], hops, vaults.roots().len() > 1) {
                if !result.push(&neighbor.1, Some(&via.1), &notes[neighbor]) {
                    break;
                }
            }
        }
    } else {
        for ((_, path), note) in &notes {
            if !result.push(path, None, note) {
                break;
            }
        }
    }
    Ok(result.output)
}

struct Context<'a> {
    args: &'a Value,
    query: &'a str,
    output: String,
    facts_seen: BTreeMap<(String, String), (String, String, usize)>,
    remaining: usize,
    bytes: usize,
    limit: u64,
}

impl Context<'_> {
    // Return false once the requested output budget is exhausted.
    fn push(&mut self, path: &str, via: Option<&str>, note: &GraphNote) -> bool {
        let data = &note.knowledge;
        if !data.matches(self.args) {
            return true;
        }
        let matches = |s: &str| self.query.is_empty() || crate::text::fold(s).contains(self.query);
        let category = self.args["category"].as_str();
        let relation = self.args["relation"].as_str();
        let facts: Vec<_> = data
            .facts
            .iter()
            .filter(|fact| {
                (relation.is_none() || category.is_some() || self.args.get("valid_at").is_some())
                    && fact.valid(self.args)
                    && category.is_none_or(|c| c == fact.category)
                    && (matches(&fact.text) || matches(&fact.category))
            })
            .collect();
        if (category.is_some() || self.args.get("valid_at").is_some()) && facts.is_empty() {
            return true;
        }
        let links: Vec<_> = data
            .relations
            .iter()
            .filter(|link| {
                (category.is_none() || relation.is_some())
                    && relation.is_none_or(|r| r == link.kind)
                    && (matches(&link.target) || matches(&link.kind))
            })
            .collect();
        if relation.is_some() && links.is_empty() {
            return true;
        }
        let preview = facts.is_empty() && links.is_empty();
        if preview && !matches(&note.preview) && !matches(path) {
            return true;
        }
        let mut lines = Vec::new();
        if let Some(before) = self.args["stale_before"].as_str()
            && data.updated().is_some_and(|date| date < before)
        {
            lines.push("Review: stale update date".to_owned());
        }
        if preview {
            lines.push(note.preview.clone());
        }
        for fact in facts {
            if self.args["review"] == true
                && let Some((name, value)) = fact.text.split_once('=')
                && !name.trim().is_empty()
            {
                let value = value
                    .split_whitespace()
                    .filter(|word| {
                        !(word
                            .strip_prefix("from:")
                            .is_some_and(|date| Some(date) == fact.valid_from.as_deref())
                            || word
                                .strip_prefix("until:")
                                .is_some_and(|date| Some(date) == fact.valid_until.as_deref()))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let id = (fact.category.clone(), name.trim().to_owned());
                let (first, path, line) = self
                    .facts_seen
                    .entry(id)
                    .or_insert_with(|| (value.trim().to_owned(), path.to_owned(), fact.line));
                if *first != value.trim() {
                    lines.push(format!(
                        "Review L{}: {} differs from {} L{}",
                        fact.line,
                        name.trim(),
                        path,
                        line
                    ));
                }
            }
            lines.push(format!("L{} [{}] {}", fact.line, fact.category, fact.text));
        }
        for link in links {
            lines.push(format!("L{} {} [[{}]]", link.line, link.kind, link.target));
        }
        let header = match via {
            Some(source) => format!("{path} (via {source})\n"),
            None => format!("{path} (direct)\n"),
        };
        if header.chars().count() >= self.remaining || header.len() >= self.bytes {
            return false;
        }
        self.append(&header);
        for line in lines {
            if !self.append(&line) || !self.append("\n") {
                return false;
            }
        }
        self.limit -= 1;
        self.limit > 0
    }
    fn append(&mut self, text: &str) -> bool {
        let start = self.output.len();
        let end = text.floor_char_boundary(text.len().min(self.bytes));
        self.output.extend(text[..end].chars().take(self.remaining));
        let added = &self.output[start..];
        self.bytes -= added.len();
        self.remaining -= added.chars().count();
        self.bytes > 0 && self.remaining > 0 && added.len() == text.len()
    }
}
