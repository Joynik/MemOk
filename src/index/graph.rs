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
    targets: BTreeSet<String>,
}

impl From<&str> for GraphNote {
    fn from(text: &str) -> Self {
        let targets = text
            .split("[[")
            .skip(1)
            .filter_map(|text| text.split_once("]]"))
            .map(|(link, _)| {
                let target = link.split(['|', '#']).next().unwrap_or_default().trim();
                target
                    .strip_suffix(".md")
                    .unwrap_or(target)
                    .replace('\\', "/")
                    .to_lowercase()
            })
            .collect();
        Self {
            preview: text.chars().take(300).collect(),
            targets,
        }
    }
}

pub(super) fn graph_notes(config: &Config, vaults: &Vaults) -> io::Result<GraphNotes> {
    let mut notes = match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)?.graph_notes(),
        "postgres" => crate::index::postgres::Store::connect(&config.index)?.graph_notes(),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    let roots = vaults.canonical_roots();
    notes.retain(|(vault, _), _| roots.contains(std::path::Path::new(vault)));
    Ok(notes)
}

pub(super) fn expand_links<'a>(
    notes: &'a GraphNotes,
    sources: &[NoteKey],
    hops: usize,
    multiple_vaults: bool,
) -> Vec<(&'a NoteKey, &'a NoteKey)> {
    use std::path::Path;
    let mut names = BTreeMap::<String, BTreeSet<&NoteKey>>::new();
    for key in notes.keys() {
        let path = Path::new(&key.1);
        let relative = if multiple_vaults {
            let root = Path::new(&key.0);
            root.file_name()
                .and_then(|name| path.strip_prefix(name).ok())
                .or_else(|| path.strip_prefix(Vaults::identifier(root)).ok())
                .unwrap_or(path)
        } else {
            path
        };
        let full = relative.with_extension("");
        if let Some(stem) = full.file_name() {
            names
                .entry(stem.to_string_lossy().to_lowercase())
                .or_default()
                .insert(key);
        }
        names
            .entry(full.to_string_lossy().to_lowercase())
            .or_default()
            .insert(key);
    }
    let mut edges = BTreeMap::<&NoteKey, BTreeSet<&NoteKey>>::new();
    for (key, note) in notes {
        for target in &note.targets {
            if let Some(choices) = names.get(target)
                && choices.len() == 1
                && let Some(&other) = choices.first()
            {
                edges.entry(key).or_default().insert(other);
                edges.entry(other).or_default().insert(key);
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
        for &note in edges.get(via).into_iter().flatten() {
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
    let hops = args["hops"].as_i64().unwrap_or(1).clamp(1, 2) as usize;
    let (root, path) = vaults.resolve(input)?;
    let label = vaults.label(root, &path);
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let notes = config
        .map(|config| graph_notes(config, vaults))
        .transpose()?
        .unwrap_or_default();
    let links = expand_links(
        &notes,
        &[(root.to_string_lossy().into_owned(), label)],
        hops,
        vaults.roots().len() > 1,
    );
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
