use super::{
    Config, Qdrant,
    graph::{GraphNotes, expand_links, neighborhood},
    passages,
};
use crate::{ollama, vault::Vaults};
use serde_json::Value;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
#[derive(Clone)]
pub struct Search<'a> {
    pub query: &'a str,
    pub mode: &'a str,
    pub limit: usize,
    pub minimum: f64,
    pub roots: Vec<String>,
    vault_filter: &'a str,
    expand: bool,
    explain: bool,
    evidence: BTreeMap<(String, String), Value>,
    level: crate::summary::Level,
}

#[derive(serde::Serialize)]
pub struct Hit {
    pub vault: String,
    pub path: String,
    #[serde(rename = "content")]
    pub preview: String,
    #[serde(rename = "similarity")]
    pub score: f64,
}

// Common function words must not outweigh the embedding for natural-language questions.
// Preserve literal keyword queries, including searches for an individual preposition.
pub(super) fn lexical_terms(query: &str, hybrid: bool) -> Vec<String> {
    let mut terms: Vec<_> = query
        .split_whitespace()
        .take(64)
        .map(crate::text::fold)
        .collect();
    if hybrid {
        const COMMON: &str = "в во на за из из-за к ко у с со по для от до о об при под над или а и не как что где когда какой какая какие какое чем это ли же бы a an the of in on to for and is how where what when";
        let common = |term: &str| {
            let word = term.trim_matches(|c: char| !c.is_alphanumeric());
            COMMON.split_whitespace().any(|t| t == word)
        };
        if terms.iter().any(|t| !common(t)) {
            terms.retain(|t| !common(t));
        }
    }
    terms
}

// A single word match is weak evidence for a multi-word E5 query.
// Let meaning carry partial matches and reserve the text bonus for complete matches.
pub(super) fn require_all_terms(model: &str, mode: &str) -> bool {
    model == "local:e5-small" && mode == "hybrid"
}

// E5 scores occupy a narrow range. Cap the influence of lexical matches.
pub(super) fn lexical_weight(model: &str, terms: usize) -> f64 {
    if model == "local:e5-small" {
        0.05 / terms.max(1) as f64
    } else {
        0.3
    }
}

pub(super) fn selected_roots(vaults: &Vaults, vault_filter: &str) -> Vec<String> {
    vaults
        .roots()
        .iter()
        .filter_map(|root| {
            let canonical = root.canonicalize().ok()?;
            (vault_filter.is_empty()
                || (vault_filter.starts_with('@') && Vaults::identifier(root) == vault_filter)
                || root.to_str() == Some(vault_filter)
                || canonical.to_str() == Some(vault_filter)
                || root.file_name().and_then(|name| name.to_str()) == Some(vault_filter))
            .then(|| canonical.to_string_lossy().into_owned())
        })
        .collect()
}

impl<'a> Search<'a> {
    pub fn for_config(config: &Config, vaults: &Vaults, args: &'a Value) -> io::Result<Self> {
        let mut search = Self::parse(vaults, args)?;
        if config.text_only() {
            if search.mode == "semantic" {
                return Err(io::Error::other(
                    "Semantic search requires an embedding model",
                ));
            }
            search.mode = "keyword";
        }
        Ok(search)
    }

    pub fn parse(vaults: &Vaults, args: &'a Value) -> io::Result<Self> {
        let query = args["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return Err(io::Error::other("Please provide a search query"));
        }
        let limit = args["limit"].as_i64().unwrap_or(5).clamp(1, 20) as usize;
        let mode = args["mode"].as_str().unwrap_or("hybrid");
        let minimum = args["min_similarity"]
            .as_f64()
            .unwrap_or_default()
            .clamp(0., 1.);
        let vault_filter = args["vault"].as_str().unwrap_or_default().trim();
        let roots = selected_roots(vaults, vault_filter);
        let mode = match mode {
            "semantic" | "keyword" => mode,
            _ => "hybrid",
        };
        Ok(Self {
            query,
            mode,
            limit,
            minimum,
            roots,
            vault_filter,
            level: crate::summary::Level::parse(args)?,
            explain: args["explain"] == true,
            evidence: BTreeMap::new(),
            expand: args["graph_expand"] == true,
        })
    }

    pub fn no_vaults(&self) -> String {
        if self.vault_filter.is_empty() {
            "No vaults configured".into()
        } else {
            format!("No vault matching '{}' found", self.vault_filter)
        }
    }

    pub fn preview(&self, text: &str, index: usize) -> Option<String> {
        if self.mode == "keyword" {
            let query = crate::text::fold(self.query);
            let lower = crate::text::fold(text);
            let find = |term| crate::text::matches(text, &lower, term, 1).first().copied();
            let offset = find(&query)
                .or_else(|| query.split_whitespace().find_map(find))
                .map_or(0, |(start, _)| start.saturating_sub(100));
            return Some(text.chars().skip(offset).take(600).collect());
        }
        let parts = passages(text);
        parts.get(index)?;
        let first = parts[index.saturating_sub(1)];
        let last = parts[(index + 1).min(parts.len() - 1)];
        let start = first.as_ptr() as usize - text.as_ptr() as usize;
        let end = last.as_ptr() as usize - text.as_ptr() as usize + last.len();
        Some(text[start..end].into())
    }

    fn render(&self, hits: Vec<Hit>, mut notes: GraphNotes, multiple_vaults: bool) -> String {
        let mut sources = Vec::new();
        let mut parts = Vec::new();
        let query = if self.level == crate::summary::Level::Full {
            String::new()
        } else {
            crate::text::fold(self.query)
        };
        let preview = |text: &str| {
            if self.level == crate::summary::Level::Full {
                compact_preview(text)
            } else {
                self.level.extract(text, &query)
            }
        };
        for hit in hits {
            let mut heading = format!("**{}**", hit.path);
            if multiple_vaults
                && hit.path.starts_with('@')
                && let Some((prefix, relative)) = hit.path.split_once('/')
                && uuid::Uuid::parse_str(&prefix[1..]).is_ok()
                && let Some(name) = std::path::Path::new(&hit.vault).file_name()
            {
                heading = format!(
                    "**{}/{relative}**\nMCP path: `{}`",
                    name.to_string_lossy(),
                    hit.path
                );
            }
            if self.explain {
                let terms = self
                    .evidence
                    .get(&(hit.vault.clone(), hit.path.clone()))
                    .and_then(|detail| detail["matched_terms"].as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .take(12)
                    .collect::<Vec<_>>();
                let evidence = if terms.is_empty() {
                    "no literal query terms in preview".to_owned()
                } else {
                    format!("preview contains {}", terms.join(", "))
                };
                heading.push_str(&format!(" [{}; {evidence}]", self.mode));
                if let Some(detail) = self.evidence.get(&(hit.vault.clone(), hit.path.clone())) {
                    heading.push_str(&format!(
                        " [term coverage {:.0}%, vote {}, source line {}",
                        detail["coverage"].as_f64().unwrap_or_default() * 100.,
                        detail["vote"],
                        detail["line"]
                            .as_u64()
                            .map_or_else(|| "unknown".into(), |n| n.to_string())
                    ));
                    if let Some(score) = detail["semantic"].as_f64() {
                        heading.push_str(&format!(", passage cosine {score:.3}"))
                    }
                    heading.push(']');
                }
            }
            parts.push(format!(
                "{heading} _(similarity: {:.2})_\n\n{}\n",
                hit.score,
                preview(&hit.preview)
            ));
            sources.push((hit.vault, hit.path));
        }
        if parts.is_empty() {
            return "No matching indexed notes".into();
        }
        if self.expand {
            // Exclude unrelated vaults before resolving potentially ambiguous links.
            notes.retain(|(root, _), _| self.roots.contains(root));
            let mut neighbors = Vec::new();
            for (note, via) in expand_links(&notes, &sources, 1, multiple_vaults) {
                let linked = &notes[note].preview;
                neighbors.push(format!(
                    "**{}** _(linked via {})_\n\n{}\n",
                    note.1,
                    via.1,
                    preview(linked)
                ));
            }
            if !neighbors.is_empty() {
                parts.push(
                    "\n**Wikilink neighbors** _(connected notes not in top results)_\n".into(),
                );
                parts.extend(neighbors);
            }
        }
        parts.join("\n---\n")
    }
}

fn compact_preview(text: &str) -> String {
    let mut preview = text.trim().to_owned();
    while preview.contains("\n\n\n") {
        preview = preview.replace("\n\n\n", "\n\n");
    }
    preview
}

pub fn search(
    config: &Config,
    vaults: &Vaults,
    args: &Value,
    path: &std::path::Path,
) -> io::Result<String> {
    if args["query"].as_str().unwrap_or_default().trim().is_empty() {
        return crate::summary::bound("Please provide a search query.".into(), args);
    }
    let boolean = args["mode"] == "boolean" || args.get("folder").is_some();
    if boolean
        && args["mode"]
            .as_str()
            .is_some_and(|m| !matches!(m, "boolean" | "keyword"))
    {
        return Err(io::Error::other("Use Boolean or keyword mode with folder"));
    }
    let mut search = Search::for_config(config, vaults, args)?;
    if search.roots.is_empty() {
        return crate::summary::bound(search.no_vaults(), args);
    }
    let hits = if boolean {
        search.mode = "boolean";
        if search.expand {
            return Err(io::Error::other("Graph expansion requires indexed search"));
        }
        super::query::scan(vaults, &search, args["folder"].as_str().unwrap_or_default())?
    } else {
        tracked_search(config, &search, path)?
    };
    if search.explain {
        let details = diagnose(config, vaults, &search, &hits, path, false)?;
        for (hit, detail) in hits.iter().zip(details) {
            search
                .evidence
                .insert((hit.vault.clone(), hit.path.clone()), detail);
        }
    }
    let notes = if search.expand && !hits.is_empty() {
        let sources = hits
            .iter()
            .map(|h| (h.vault.clone(), h.path.clone()))
            .collect::<Vec<_>>();
        neighborhood(config, vaults, &search.roots, &sources, 1)?
    } else {
        BTreeMap::new()
    };
    crate::summary::bound(search.render(hits, notes, vaults.roots().len() > 1), args)
}

// Diagnostics describe the returned passage, independently of backend ranking.
pub(crate) fn diagnose(
    config: &Config,
    vaults: &Vaults,
    search: &Search<'_>,
    hits: &[Hit],
    path: &std::path::Path,
    compare: bool,
) -> io::Result<Vec<Value>> {
    let votes = super::feedback::load(path, search.query).unwrap_or_default();
    let terms = lexical_terms(search.query, search.mode == "hybrid");
    let words = terms
        .iter()
        .flat_map(|term| term.split(|c: char| !c.is_alphanumeric()))
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>();
    let mut rows: Vec<_> = hits
        .iter()
        .map(|hit| {
            let lower = crate::text::fold(&hit.preview);
            let mut matched = BTreeSet::new();
            let mut first = None;
            for (number, line) in lower.split('\n').enumerate() {
                for word in line.split(|c: char| !c.is_alphanumeric()) {
                    if words.contains(word) {
                        matched.insert(word);
                        first.get_or_insert(number);
                    }
                }
            }
            let start = vaults.read(&hit.path).ok().and_then(|text| {
                let (prefix, _) = text.split_once(&hit.preview)?;
                Some(1 + prefix.matches('\n').count())
            });
            let line = start.zip(first).map(|(n, offset)| n + offset);
            json!({"path":hit.path,"line":line,"passage_start":start,"matched_terms":matched,
            "coverage":matched.len() as f64 / words.len().max(1) as f64,
            "vote":super::feedback::vote(&votes,hit),"similarity":hit.score})
        })
        .collect();
    if rows.is_empty() {
        return Ok(rows);
    }
    let mut models = Vec::new();
    if compare {
        models.extend(["local:e5-small", "local:minilm"])
    } else if matches!(search.mode, "semantic" | "hybrid") && !config.text_only() {
        models.push(&config.ollama.model)
    }
    for model in models {
        let mut profile = config.ollama.clone();
        profile.model = model.into();
        let engine = ollama::Ollama::new(&profile);
        let result = (|| -> io::Result<_> {
            let q = engine.embed(&[search.query], true)?.remove(0);
            let vectors = engine
                .embed_passages(&hits.iter().map(|h| h.preview.as_str()).collect::<Vec<_>>())?;
            Ok((q, vectors))
        })();
        match result {
            Ok((q, vectors)) => {
                for (row, vector) in rows.iter_mut().zip(vectors) {
                    if q.len() == vector.len() {
                        let sim = super::facts::cosine(&q, &vector);
                        if compare {
                            row["models"][model] = json!(sim)
                        } else {
                            row["semantic"] = json!(sim)
                        }
                    }
                }
            }
            Err(e) if compare => return Err(e),
            Err(e) => eprintln!("memok: passage diagnostics unavailable: {e}"),
        }
    }
    Ok(rows)
}

pub fn tracked_search(
    config: &Config,
    search: &Search<'_>,
    path: &std::path::Path,
) -> io::Result<Vec<Hit>> {
    let started = std::time::Instant::now();
    let outcome = search_hits(config, search, path);
    if let Err(error) = crate::search_metrics::record(
        path,
        &config.index.backend,
        search.mode,
        outcome.as_ref().ok().map(Vec::len),
        started.elapsed(),
    ) {
        eprintln!("memok: search metrics unavailable: {error}");
    }
    outcome
}

fn search_hits(
    config: &Config,
    search: &Search<'_>,
    path: &std::path::Path,
) -> io::Result<Vec<Hit>> {
    if search.roots.is_empty() {
        return Ok(vec![]);
    }
    let model = config
        .ollama
        .rerank_model
        .as_deref()
        .map(str::trim)
        .filter(|model| ollama::uses_ollama(&config.ollama.model) && !model.is_empty());
    let mut candidates = search.clone();
    if model.is_some() {
        candidates.limit = search
            .limit
            .max(config.ollama.rerank_candidates.clamp(1, 100));
    }
    let votes = super::feedback::load(path, search.query).unwrap_or_default();
    if model.is_none() && !votes.is_empty() {
        candidates.limit = candidates.limit.max(20);
    }
    let hits = match config.index.backend.as_str() {
        "sqlite" => {
            super::sqlite::Store::connect(&config.index)?.search_hits(&config.ollama, &candidates)
        }
        "qdrant" => Qdrant::connect(&config.index)?.search_hits(&config.ollama, &candidates),
        "postgres" => crate::index::postgres::Store::connect(&config.index)?
            .search_hits(&config.ollama, &candidates),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    let mut seen = BTreeSet::new();
    let mut hits: Vec<_> = hits
        .into_iter()
        .filter(|hit| {
            hit.score >= search.minimum && seen.insert((hit.vault.clone(), hit.path.clone()))
        })
        .take(candidates.limit)
        .collect();
    if let Some(model) = model {
        let ollama = ollama::Ollama::new(&config.ollama);
        hits = rerank(hits, config.ollama.workers, |hit| {
            ollama.relevance(model, search.query, &hit.preview)
        });
    }
    super::feedback::apply(&votes, &mut hits);
    hits.truncate(search.limit);
    Ok(hits)
}

pub(super) fn rerank(
    hits: Vec<Hit>,
    workers: usize,
    relevance: impl Fn(&Hit) -> f64 + Sync,
) -> Vec<Hit> {
    let scores = ollama::ordered_map(&hits, workers, relevance);
    let mut scored: Vec<_> = scores.into_iter().zip(hits).collect();
    scored.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    scored.into_iter().map(|(_, hit)| hit).collect()
}

#[test]
fn graph_expansion_respects_the_vault_filter() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    let private = work.join("private");
    std::fs::create_dir(&private).unwrap();
    let vaults: Vaults = toml::from_str(&format!("vaults=[{work:?},{private:?}]")).unwrap();
    let root = work.display().to_string();
    for filtered in [true, false] {
        let notes = GraphNotes::from([
            (
                (root.clone(), "main.md".into()),
                "[[linked]] [[hidden]]".into(),
            ),
            ((root.clone(), "linked.md".into()), "visible".into()),
            (
                (private.display().to_string(), "hidden.md".into()),
                "secret".into(),
            ),
        ]);
        let args =
            json!({"query":"x","vault":if filtered {root.as_str()} else {""},"graph_expand":true});
        let search = Search::parse(&vaults, &args).unwrap();
        let output = search.render(
            vec![Hit {
                vault: root.clone(),
                path: "main.md".into(),
                preview: "x".into(),
                score: 1.,
            }],
            notes,
            true,
        );
        assert!(output.contains("visible"));
        assert_eq!(output.contains("secret"), !filtered);
    }
}

#[test]
fn hybrid_ignores_function_words_but_keeps_literal_queries() {
    assert_eq!(
        lexical_terms("Когда везти кошку на вакцинацию?", true),
        ["везти", "кошку", "вакцинацию?"]
    );
    assert_eq!(lexical_terms("на", true), ["на"]);
    assert_eq!(lexical_terms("на диске", false), ["на", "диске"]);
}
