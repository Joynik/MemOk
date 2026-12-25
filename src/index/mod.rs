mod feedback;
pub use feedback::rate;
mod encoder;
mod facts;
mod query;
pub use facts::search_facts;
mod graph;
mod journal;
pub(crate) use journal::Journal;
pub use journal::changes;
pub(crate) mod postgres;
mod qdrant;
mod search;
pub(crate) mod sqlite;
mod sync;

pub(crate) use crate::config::{Config, Settings, WatchMode, load};
use crate::{text::passages, vault::Vaults};
use graph::{GraphNote, GraphNotes};
pub use graph::{connections, context, doctor, resolve_link};
pub use qdrant::Qdrant;
pub(crate) use search::diagnose;
pub use search::{Hit, Search, search, tracked_search};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
pub(crate) use sync::{
    SyncReport, lock, run_store, sync, sync_interactive, sync_locked, sync_vaults, worker_lock,
};

#[cfg(test)]
use sync::sync_notes;

const PASSAGE_BATCH: usize = 64;

#[derive(serde::Serialize)]
pub struct IndexedNote {
    pub vault: String,
    pub path: String,
    pub indexed_at: String,
}

pub(crate) fn active_roots(v: &Vaults) -> Vec<String> {
    search::selected_roots(v, "")
}

pub fn current_paths(vaults: &Vaults) -> io::Result<BTreeMap<String, BTreeSet<String>>> {
    let mut files = BTreeMap::new();
    for (root, paths) in scan_paths(vaults) {
        files.insert(root, paths?);
    }
    Ok(files)
}

pub(crate) fn scan_paths(
    vaults: &Vaults,
) -> impl Iterator<Item = (String, io::Result<BTreeSet<String>>)> {
    let mut seen = BTreeSet::new();
    vaults
        .roots()
        .iter()
        .filter_map(move |root| match root.canonicalize() {
            Ok(path) => {
                let key = path.to_string_lossy().into_owned();
                seen.insert(path).then(|| (key, vaults.index_paths(root)))
            }
            Err(e) => Some((root.display().to_string(), Err(e))),
        })
}

pub fn prune(path: &std::path::Path) -> io::Result<usize> {
    let _lock = lock(path)?;
    let (config, vaults) = load(path)?;
    let paths = current_paths(&vaults)?;
    let count = match config.index.backend.as_str() {
        "sqlite" => sqlite::Store::connect(&config.index)?.prune(&paths),
        "qdrant" => Qdrant::connect(&config.index)?.prune(&paths),
        "postgres" => crate::index::postgres::Store::connect(&config.index)?.prune(&paths),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    journal::prune(&vaults, &paths)?;
    Ok(count)
}

pub fn inventory(config: &Config, vaults: &Vaults) -> io::Result<Vec<IndexedNote>> {
    let roots = vaults.canonical_roots();
    let mut notes = all_notes(config)?;
    notes.retain(|note| roots.contains(std::path::Path::new(&note.vault)));
    Ok(notes)
}

pub(crate) fn all_notes(config: &Config) -> io::Result<Vec<IndexedNote>> {
    match config.index.backend.as_str() {
        "sqlite" => sqlite::Store::connect(&config.index)?.inventory(),
        "qdrant" => Qdrant::connect(&config.index)?.inventory(),
        "postgres" => crate::index::postgres::Store::connect(&config.index)?.inventory(),
        _ => Err(io::Error::other("Unknown index backend")),
    }
}

pub fn list(config: &Config, vaults: &Vaults) -> io::Result<String> {
    let mut notes = inventory(config, vaults)?
        .into_iter()
        .map(|note| {
            let timestamp: jiff::Timestamp = note.indexed_at.parse().map_err(io::Error::other)?;
            Ok((timestamp, note.path))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if notes.is_empty() {
        return Ok("No notes indexed yet. Run reindex_vault to start.".into());
    }
    notes.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    let mut lines = vec![format!("**{} notes indexed**\n", notes.len())];
    for (timestamp, path) in notes {
        lines.push(format!(
            "- {path}  _(indexed {})_",
            timestamp.strftime("%Y-%m-%d %H:%M")
        ));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::{Hit, Vaults, passages, search::rerank, sync_notes};
    use crate::ollama;

    #[test]
    fn keyword_preview_includes_late_match() {
        let vaults: Vaults = toml::from_str("vaults = []").unwrap();
        let args = serde_json::json!({"query":"Привет", "mode":"keyword"});
        let search = super::Search::parse(&vaults, &args).unwrap();
        let text = format!("{}ПРИВЕТ", "界".repeat(1400));
        assert!(search.preview(&text, 0).unwrap().ends_with("ПРИВЕТ"));
    }

    #[test]
    fn absolute_vault_filter_selects_only_one_of_two_same_named_vaults() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first/Notes");
        let second = root.path().join("second/Notes");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let vaults: Vaults = toml::from_str(&format!("vaults = [{first:?}, {second:?}]")).unwrap();
        let selected = second.canonicalize().unwrap();
        let args = serde_json::json!({"query":"test","vault":selected});
        let search = super::Search::parse(&vaults, &args).unwrap();
        assert_eq!(search.roots, [selected.to_string_lossy()]);
    }

    #[test]
    fn empty_fallback_directory_cannot_authorize_automatic_pruning() {
        let root = tempfile::tempdir().unwrap();
        let vaults: Vaults = toml::from_str("").unwrap();
        assert!(sync_notes(&vaults, root.path(), true, |_, _| unreachable!()).is_err());
        assert!(sync_notes(&vaults, root.path(), false, |_, _| unreachable!()).is_ok());
    }

    #[test]
    fn failed_note_does_not_stop_indexing_other_notes_in_the_same_vault() {
        let root = tempfile::tempdir().unwrap();
        for note in ["a.md", "b.md", "c.md"] {
            std::fs::write(root.path().join(note), note).unwrap();
        }
        let vaults: Vaults = toml::from_str(&format!("vaults = [{:?}]", root.path())).unwrap();
        let mut indexed = Vec::new();
        let error = sync_notes(&vaults, root.path(), false, |path, body| {
            if path == "b.md" {
                return Err(std::io::Error::other("test embedding error"));
            }
            indexed.push(body);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(indexed, ["a.md", "c.md"]);
        assert_eq!(error.to_string(), "b.md: test embedding error");
    }

    #[test]
    fn graph_omits_ambiguous_targets_and_follows_unique_cross_vault_paths() {
        let source = ("/first".into(), "first/main.md".into());
        let bridge = ("/second".into(), "second/folder/related.md".into());
        let neighbor = ("/second".into(), "second/last.md".into());
        let notes = super::GraphNotes::from([
            (
                source.clone(),
                "[[related]] [[folder/related|alias]]".into(),
            ),
            (bridge.clone(), "[[last]]".into()),
            (neighbor.clone(), "".into()),
            (("/first".into(), "first/related.md".into()), "".into()),
        ]);
        assert_eq!(
            super::graph::expand_links(&notes, std::slice::from_ref(&source), 2, true),
            [(&bridge, &source), (&neighbor, &bridge),]
        );
        assert_eq!(
            super::graph::expand_links(&notes, std::slice::from_ref(&neighbor), 2, true),
            [(&bridge, &neighbor), (&source, &bridge),]
        );
    }

    #[test]
    fn preserves_empty_notes_and_unicode_overlap() {
        assert_eq!(passages(""), vec![""]);
        let note = "界".repeat(1300);
        let chunks = passages(&note);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.chars().count())
                .collect::<Vec<_>>(),
            vec![1200, 300]
        );
        assert_eq!(chunks[1], &note[3000..]);
    }

    #[test]
    fn ends_a_passage_at_a_nearby_word_boundary() {
        let text = format!("{} {}", "a".repeat(1100), "b".repeat(200));
        assert_eq!(passages(&text)[0], &text[..1101]);
    }

    #[test]
    fn ollama_reorders_candidates_and_preserves_similarity() {
        use std::{thread, time::Duration};
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let settings = ollama::Settings {
            url: format!("http://{}", server.server_addr()),
            model: "embedding".into(),
            rerank_model: Some("judge".into()),
            rerank_candidates: 20,
            batch_size: 16,
            workers: 1,
            timeout_seconds: 30,
        };
        let service = thread::spawn(move || {
            for (document, status, score) in [
                ("first".to_owned(), 200, "score 0.2"),
                ("界".repeat(400), 200, "1.5"),
                ("third".to_owned(), 500, "0.9"),
                ("fourth".to_owned(), 200, "NaN"),
            ] {
                let mut request = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.url(), "/api/generate");
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert_eq!(body["model"], "judge");
                assert_eq!(body["stream"], false);
                let prompt = body["prompt"].as_str().unwrap();
                assert!(prompt.contains("Query: topic"));
                assert!(prompt.ends_with(&format!("Document: {document}\n\nScore:")));
                request
                    .respond(
                        tiny_http::Response::from_string(
                            serde_json::json!({"response": score}).to_string(),
                        )
                        .with_status_code(status),
                    )
                    .unwrap();
            }
        });
        let hits = [
            "first".into(),
            "界".repeat(401),
            "third".into(),
            "fourth".into(),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, preview)| Hit {
            vault: "vault".into(),
            path: index.to_string(),
            preview,
            score: 0.9 - index as f64 * 0.1,
        })
        .collect();
        let ollama = ollama::Ollama::new(&settings);
        let ranked = rerank(hits, 1, |hit| {
            ollama.relevance("judge", "topic", &hit.preview)
        });
        assert_eq!(
            ranked
                .iter()
                .map(|hit| hit.path.as_str())
                .collect::<Vec<_>>(),
            ["1", "0", "2", "3"]
        );
        assert_eq!(ranked[0].score, 0.8);
        service.join().unwrap();
    }
}
