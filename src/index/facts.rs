use super::{Config, encoder::Encoder, graph::graph_notes, query::within, search::selected_roots};
use crate::{ollama::Ollama, text::fold, vault::Vaults};
use serde_json::{Value, json};
use std::io;

pub(super) fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (dot, aa, bb) = a.iter().zip(b).fold((0., 0., 0.), |(d, l, r), (&x, &y)| {
        let (x, y) = (f64::from(x), f64::from(y));
        (d + x * y, l + x * x, r + y * y)
    });
    if aa == 0. || bb == 0. {
        0.
    } else {
        dot / (aa * bb).sqrt()
    }
}

pub fn search_facts(config: &Config, vaults: &Vaults, args: &Value) -> io::Result<String> {
    crate::knowledge::check_dates(args)?;
    let query = args["query"].as_str().unwrap_or_default().trim();
    if query.is_empty() {
        return Err(io::Error::other("Provide a fact query"));
    }
    let mode = args["mode"].as_str().unwrap_or("hybrid");
    if !matches!(mode, "keyword" | "hybrid" | "semantic") {
        return Err(io::Error::other("Unknown fact search mode"));
    }
    if config.text_only() && mode == "semantic" {
        return Err(io::Error::other(
            "Semantic search requires an embedding model",
        ));
    }
    let roots = selected_roots(vaults, args["vault"].as_str().unwrap_or_default());
    let folder = args["folder"].as_str().unwrap_or_default();
    let hybrid = mode == "hybrid" && !config.text_only();
    let terms = super::search::lexical_terms(query, hybrid);
    let require_all = super::search::require_all_terms(&config.ollama.model, mode);
    let weight = super::search::lexical_weight(&config.ollama.model, terms.len());
    let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 100) as usize;
    let mut scored = Vec::new();
    let mut semantic = None;
    let mut batch = Vec::with_capacity(super::PASSAGE_BATCH);
    let mut rank = |batch: &mut Vec<(String, crate::knowledge::Fact)>| -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        if semantic.is_none() && mode != "keyword" && !config.text_only() {
            let q = Ollama::new(&config.ollama).embed(&[query], true)?.remove(0);
            let encoder = Encoder::new(&config.ollama, q.len(), false);
            semantic = Some((q, encoder));
        }
        let vectors = if let Some((_, encoder)) = &mut semantic {
            encoder.encode(
                &batch
                    .iter()
                    .map(|(_, f)| f.text.as_str())
                    .collect::<Vec<_>>(),
            )?
        } else {
            vec![]
        };
        for (i, (path, f)) in batch.drain(..).enumerate() {
            let lexical = || {
                let lower = fold(&f.text);
                if hybrid {
                    let words: std::collections::HashSet<_> = lower
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let matched = terms
                        .iter()
                        .filter(|t| words.contains(t.trim_matches(|c: char| !c.is_alphanumeric())))
                        .count();
                    if require_all && matched < terms.len() {
                        return 0.;
                    }
                    return matched as f64 / terms.len() as f64;
                }
                terms
                    .iter()
                    .filter(|term| lower.contains(term.as_str()))
                    .count() as f64
                    / terms.len() as f64
            };
            let score = if let Some((q, _)) = &semantic {
                let sim = cosine(q, &vectors[i]);
                if mode == "semantic" {
                    sim
                } else {
                    (1. - weight) * sim + weight * lexical()
                }
            } else {
                let score = lexical();
                if score == 0. {
                    continue;
                }
                score
            };
            scored.push((score, path, f));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.truncate(limit);
        Ok(())
    };
    let mut visit = |path: &str, note: super::GraphNote| -> io::Result<bool> {
        if within(path, folder, vaults.roots().len() > 1) && note.knowledge.matches(args) {
            for fact in note.knowledge.facts {
                if fact.valid(args) && args["category"].as_str().is_none_or(|c| c == fact.category)
                {
                    batch.push((path.to_owned(), fact));
                    if batch.len() == super::PASSAGE_BATCH {
                        rank(&mut batch)?;
                    }
                }
            }
        }
        Ok(true)
    };
    if config.index.backend == "sqlite" {
        super::sqlite::Store::connect(&config.index)?.visit_context(&roots, "", visit)?;
    } else {
        for ((vault, path), note) in graph_notes(config, vaults)? {
            if roots.contains(&vault) {
                visit(&path, note)?;
            }
        }
    }
    rank(&mut batch)?;
    Ok(json!(
        scored
            .into_iter()
            .map(|(score, path, f)| json!({"score":score,"filepath":path,"fact":f}))
            .collect::<Vec<_>>()
    )
    .to_string())
}
