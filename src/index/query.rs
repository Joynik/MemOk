//! Explicit Boolean mode scans current Markdown, independently of the vector store.
use super::{Hit, Search};
use crate::{knowledge::Knowledge, text::fold, vault::Vaults};
use std::{io, path::Path};

enum Term {
    Text(String),
    Tag(String),
}
type Groups = Vec<Vec<(bool, Term)>>;

fn parse(query: &str) -> io::Result<Groups> {
    let bad = || io::Error::other("Expected terms, quoted phrases, tag:name, AND, OR or NOT");
    let mut groups = vec![];
    let mut group = Vec::new();
    let mut negative = false;
    let mut need_term = true;
    let mut rest = query.trim();
    while !rest.is_empty() {
        let quoted = rest.starts_with('"');
        let (word, next) = if quoted {
            rest[1..].split_once('"').ok_or_else(bad)?
        } else {
            rest.split_once(char::is_whitespace).unwrap_or((rest, ""))
        };
        rest = next.trim_start();
        if word.is_empty() {
            return Err(bad());
        }
        match word {
            "AND" | "OR" if !quoted => {
                if need_term {
                    return Err(bad());
                }
                if word == "OR" {
                    groups.push(std::mem::take(&mut group))
                }
                need_term = true;
            }
            "NOT" if !quoted => {
                if negative {
                    return Err(bad());
                }
                negative = true;
                need_term = true;
            }
            _ => {
                let term = if !quoted && let Some(tag) = word.strip_prefix("tag:") {
                    if tag.is_empty() {
                        return Err(bad());
                    }
                    Term::Tag(tag.into())
                } else {
                    Term::Text(fold(word))
                };
                group.push((negative, term));
                negative = false;
                need_term = false;
            }
        }
    }
    if need_term {
        return Err(bad());
    }
    groups.push(group);
    Ok(groups)
}

pub fn within(path: &str, folder: &str, multiple: bool) -> bool {
    let relative = if multiple {
        path.split_once('/').map_or(path, |(_, p)| p)
    } else {
        path
    };
    folder.is_empty() || Path::new(relative).starts_with(folder)
}

pub fn scan(vaults: &Vaults, search: &Search<'_>, folder: &str) -> io::Result<Vec<Hit>> {
    let groups = parse(search.query)?;
    let tags = groups
        .iter()
        .flatten()
        .any(|(_, t)| matches!(t, Term::Tag(_)));
    let mut results = vec![];
    for root in vaults.roots() {
        let Ok(canonical) = root.canonicalize() else {
            continue;
        };
        let vault = canonical.to_string_lossy().into_owned();
        if !search.roots.contains(&vault) {
            continue;
        }
        for entry in vaults.notes_in(root, Path::new(folder))? {
            let (path, text) = entry?;
            let lower = fold(&text);
            let data = tags.then(|| Knowledge::from(text.as_str()));
            let found = groups.iter().find(|group| {
                group.iter().all(|(negative, term)| {
                    *negative
                        != match term {
                            Term::Text(word) => lower.contains(word),
                            Term::Tag(tag) => data.as_ref().is_some_and(|note| note.has_tag(tag)),
                        }
                })
            });
            if let Some(group) = found {
                let start = group
                    .iter()
                    .find_map(|(negative, term)| match term {
                        Term::Text(word) if !negative => {
                            crate::text::matches(&text, &lower, word, 1)
                                .first()
                                .map(|(start, _)| start.saturating_sub(100))
                        }
                        _ => None,
                    })
                    .unwrap_or(0);
                results.push(Hit {
                    vault: vault.clone(),
                    path,
                    score: 1.,
                    preview: text.chars().skip(start).take(600).collect(),
                });
                if results.len() == search.limit {
                    return Ok(results);
                }
            }
        }
    }
    Ok(results)
}

#[test]
fn rejects_incomplete_expressions() {
    for q in ["OR term", "x AND", "NOT NOT x", "tag:", "\"broken"] {
        assert!(parse(q).is_err(), "{q}")
    }
}
