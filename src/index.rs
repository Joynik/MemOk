use crate::{ollama, vault::Vaults};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    time::Duration,
};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Settings {
    pub backend: String,
    #[serde(default = "postgres_schema")]
    pub postgres_schema: String,
    pub postgres_url: Option<String>,
    #[serde(default = "default_search_language")]
    pub search_language: String,
    #[serde(default)]
    qdrant_url: String,
    #[serde(default)]
    qdrant_collection: String,
    qdrant_api_key: Option<String>,
}

#[derive(Deserialize)]
pub struct Config {
    #[serde(default = "automatic_indexing")]
    pub auto_index: bool,
    #[serde(default)]
    pub watch_mode: WatchMode,
    #[serde(default = "poll_interval")]
    pub poll_interval_seconds: u64,
    pub ollama: ollama::Settings,
    pub index: Settings,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WatchMode {
    #[default]
    Auto,
    Poll,
    Native,
}

fn poll_interval() -> u64 {
    10
}

fn postgres_schema() -> String {
    "memok".into()
}

fn default_search_language() -> String {
    "russian".into()
}

fn automatic_indexing() -> bool {
    true
}

pub struct Qdrant {
    http: ureq::Agent,
    collection: String,
    api_key: Option<String>,
}

#[derive(Deserialize)]
struct Point {
    id: Value,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    path: String,
    vault: String,
    hash: String,
    model: String,
    indexed_at: String,
    kind: String,
    text: Option<String>,
    graph: Option<GraphNote>,
}

#[derive(Deserialize)]
struct Page {
    points: Vec<Point>,
    next_page_offset: Option<Value>,
}

impl Qdrant {
    pub fn connect(config: &Settings) -> io::Result<Self> {
        if config.backend != "qdrant" {
            return Err(io::Error::other(
                "Reindex currently requires the Qdrant backend",
            ));
        }
        if config.qdrant_collection.is_empty()
            || !config
                .qdrant_collection
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(io::Error::other("Invalid Qdrant collection name"));
        }
        Ok(Self {
            http: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into(),
            collection: format!(
                "{}/collections/{}",
                config.qdrant_url.trim_end_matches('/'),
                config.qdrant_collection
            ),
            api_key: config.qdrant_api_key.clone(),
        })
    }

    fn request(&self, method: &str, suffix: &str, body: Value) -> io::Result<Value> {
        self.request_with_limit(method, suffix, body, 10 * 1024 * 1024)
    }

    fn request_with_limit(
        &self,
        method: &str,
        suffix: &str,
        body: Value,
        limit: u64,
    ) -> io::Result<Value> {
        let url = format!("{}{suffix}", self.collection);
        let result = match method {
            "GET" => {
                let mut request = self.http.get(&url);
                if let Some(key) = &self.api_key {
                    request = request.header("api-key", key);
                }
                request.call()
            }
            "DELETE" => {
                let mut request = self.http.delete(&url);
                if let Some(key) = &self.api_key {
                    request = request.header("api-key", key);
                }
                request.call()
            }
            "PUT" => {
                let mut request = self.http.put(&url);
                if let Some(key) = &self.api_key {
                    request = request.header("api-key", key);
                }
                request.send_json(body)
            }
            _ => {
                let mut request = self.http.post(&url);
                if let Some(key) = &self.api_key {
                    request = request.header("api-key", key);
                }
                request.send_json(body)
            }
        };
        match result {
            Err(ureq::Error::StatusCode(404)) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Qdrant collection is missing",
            )),
            Err(error) => Err(io::Error::other(error)),
            Ok(mut response) => {
                let bytes = response
                    .body_mut()
                    .with_config()
                    .limit(limit)
                    .read_to_vec()
                    .map_err(|error| {
                        if matches!(error, ureq::Error::BodyExceedsLimit(_)) {
                            io::Error::new(io::ErrorKind::FileTooLarge, error)
                        } else {
                            io::Error::other(error)
                        }
                    })?;
                let mut envelope: Value =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                envelope
                    .as_object_mut()
                    .and_then(|value| value.remove("result"))
                    .ok_or_else(|| io::Error::other("Missing Qdrant result"))
            }
        }
    }

    fn ensure_collection(&self, model: &str, dimension: usize) -> io::Result<()> {
        let collection = match self.request("GET", "", Value::Null) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let created = self.request(
                    "PUT",
                    "",
                    json!({"vectors":{"dense":{"size":dimension,"distance":"Cosine"}},
                        "sparse_vectors":{"bm25":{"modifier":"idf"}},
                        "metadata":{"memok_model":model,"memok_search_profile":"bm25-russian-v1"}}),
                );
                match self.request("GET", "", Value::Null) {
                    Ok(collection) => collection,
                    Err(error) => return Err(created.err().unwrap_or(error)),
                }
            }
            result => result?,
        };
        let stored = Self::profile_dimension(&collection, model)?;
        if stored != dimension {
            return Err(io::Error::other(
                "Qdrant embedding dimension changed; run memok migrate",
            ));
        }
        Ok(())
    }

    fn profile_dimension(collection: &Value, model: &str) -> io::Result<usize> {
        let config = &collection["config"];
        if config["metadata"]["memok_model"] != model
            || config["metadata"]["memok_search_profile"] != "bm25-russian-v1"
        {
            return Err(io::Error::other(
                "Qdrant collection has a different or missing MemOk profile; run memok migrate or rebuild the index",
            ));
        }
        let params = &config["params"];
        let dense = &params["vectors"]["dense"];
        dense["size"]
            .as_u64()
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| {
                *size > 0
                    && dense["distance"] == "Cosine"
                    && params["sparse_vectors"]["bm25"]["modifier"] == "idf"
            })
            .ok_or_else(|| {
                io::Error::other("Qdrant collection uses a different vector configuration")
            })
    }

    fn points(&self) -> io::Result<Vec<Point>> {
        self.scroll(json!({
            "limit": 256, "with_vector": false,
            "with_payload": ["path", "vault", "hash", "model", "indexed_at", "kind"]
        }))
    }

    fn scroll(&self, body: Value) -> io::Result<Vec<Point>> {
        let mut points = Vec::new();
        self.scroll_each(body, |point| points.push(point))?;
        Ok(points)
    }

    fn scroll_each(&self, mut body: Value, mut visit: impl FnMut(Point)) -> io::Result<()> {
        let mut limit = body["limit"].as_u64().expect("scroll limit");
        loop {
            let budget = if limit == 1 { 64 } else { 10 } * 1024 * 1024;
            let result = self.request_with_limit("POST", "/points/scroll", body.clone(), budget);
            if matches!(&result, Err(error) if error.kind() == io::ErrorKind::FileTooLarge)
                && limit > 1
            {
                limit /= 2;
                body["limit"] = json!(limit);
                continue;
            }
            let page: Page = serde_json::from_value(result?).map_err(io::Error::other)?;
            page.points.into_iter().for_each(&mut visit);
            if let Some(offset) = page.next_page_offset {
                body["offset"] = offset;
            } else {
                return Ok(());
            }
        }
    }

    fn fetch_notes(&self, ids: &[&str], notes: &mut BTreeMap<String, Value>) -> io::Result<()> {
        let result = self.request_with_limit("POST", "/points", json!({
            "ids":ids, "with_payload":["path","vault","hash","model","text"], "with_vector":false
        }), 64 * 1024 * 1024);
        let mut result = match result {
            Err(error) if ids.len() > 1 && error.kind() == io::ErrorKind::FileTooLarge => {
                let (left, right) = ids.split_at(ids.len() / 2);
                self.fetch_notes(left, notes)?;
                return self.fetch_notes(right, notes);
            }
            other => other?,
        };
        for note in result
            .as_array_mut()
            .ok_or_else(|| io::Error::other("Missing Qdrant notes"))?
        {
            let payload = note["payload"].take();
            let id = point_id(&(&payload["vault"], &payload["path"]))?;
            notes.insert(id, payload);
        }
        Ok(())
    }

    fn graph_notes(&self) -> io::Result<GraphNotes> {
        let mut notes = GraphNotes::new();
        let result = (|| {
            self.scroll_each(
                json!({
                    "limit":256, "with_vector":false,
                    "with_payload":["path","vault","hash","model","indexed_at","kind","graph"],
                    "filter":{"must":[{"key":"kind","match":{"value":"note"}}],
                        "must_not":[{"is_empty":{"key":"graph"}}]}
                }),
                |point| {
                    let payload = point.payload;
                    if let Some(graph) = payload.graph {
                        notes.insert((payload.vault, payload.path), graph);
                    }
                },
            )?;
            self.scroll_each(
                json!({
                    "limit":32, "with_vector":false,
                    "with_payload":["path","vault","hash","model","indexed_at","kind","text"],
                    "filter":{"must":[{"key":"kind","match":{"value":"note"}},
                        {"is_empty":{"key":"graph"}}]}
                }),
                |point| {
                    let payload = point.payload;
                    if let Some(text) = payload.text {
                        notes.insert(
                            (payload.vault, payload.path),
                            GraphNote::from(text.as_str()),
                        );
                    }
                },
            )
        })();
        match result {
            Ok(()) => Ok(notes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(GraphNotes::new()),
            Err(error) => Err(error),
        }
    }

    pub fn exists(&self) -> io::Result<bool> {
        match self.request("GET", "", Value::Null) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn drop_collection(&self) -> io::Result<()> {
        match self.request("DELETE", "", Value::Null) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn inventory(&self) -> io::Result<Vec<IndexedNote>> {
        let points = match self.scroll(json!({
            "limit": 256, "with_vector": false,
            "with_payload": ["path", "vault", "hash", "model", "indexed_at", "kind"],
            "filter": {"must": [{"key": "kind", "match": {"value": "note"}}]}
        })) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            points => points?,
        };
        Ok(points
            .into_iter()
            .filter(|point| point.payload.kind == "note")
            .map(|point| IndexedNote {
                vault: point.payload.vault,
                path: point.payload.path,
                indexed_at: point.payload.indexed_at,
            })
            .collect())
    }

    fn prune(&self, paths: &BTreeMap<String, BTreeSet<String>>) -> io::Result<usize> {
        let points = match self.points() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            points => points?,
        };
        let mut notes = 0;
        let ids = points
            .into_iter()
            .filter_map(|point| {
                let path = &point.payload.path;
                let existing = paths.get(&point.payload.vault)?;
                if existing.contains(path) {
                    return None;
                }
                if point.payload.kind == "note" {
                    notes += 1;
                }
                Some(point.id)
            })
            .collect();
        self.delete(ids)?;
        Ok(notes)
    }

    pub fn note_count(&self) -> io::Result<usize> {
        Ok(self
            .points()?
            .into_iter()
            .filter(|point| point.payload.kind == "note")
            .count())
    }

    pub fn sync(
        &self,
        vaults: &Vaults,
        ollama: &ollama::Settings,
        force: bool,
        dimension: usize,
    ) -> io::Result<SyncReport> {
        let client = ollama::Ollama::new(ollama);
        self.ensure_collection(&ollama.model, dimension)?;
        // The first passage of each generation also tracks interrupted writes.
        struct Revision {
            hash: String,
            model: String,
            published: bool,
            stale: bool,
        }
        let mut old = BTreeMap::<_, BTreeMap<_, Revision>>::new();
        self.scroll_each(
            json!({
                "limit":256, "with_vector":false,
                "filter":{"should":[{"key":"kind","match":{"value":"note"}},
                                    {"key":"passage","match":{"value":0}}]},
                "with_payload":["path","vault","hash","model","indexed_at","kind"]
            }),
            |point| {
                let payload = point.payload;
                let revision = old
                    .entry(payload.vault)
                    .or_default()
                    .entry(payload.path)
                    .or_insert_with(|| Revision {
                        hash: payload.hash.clone(),
                        model: payload.model.clone(),
                        published: false,
                        stale: false,
                    });
                revision.published |= payload.kind == "note";
                revision.stale |= revision.hash != payload.hash || revision.model != payload.model;
            },
        )?;
        Ok(sync_vaults(vaults, |root, vault, changed| {
            let mut existing_notes = old.remove(vault).unwrap_or_default();
            let previously_indexed = !existing_notes.is_empty();
            sync_notes(vaults, root, previously_indexed, |path, text| {
                let existing = existing_notes.remove(path);
                let mut hash = String::with_capacity(64);
                for byte in Sha256::digest(text.as_bytes()) {
                    use std::fmt::Write;
                    write!(&mut hash, "{byte:02x}").expect("writing to a string cannot fail");
                }
                let stale = existing.as_ref().is_some_and(|revision| {
                    revision.stale || revision.hash != hash || revision.model != ollama.model
                });
                if !force && !stale && existing.is_some_and(|revision| revision.published) {
                    return Ok(());
                }
                let passages = passages(text);
                let indexed_at = jiff::Timestamp::now().to_string();
                let mut points = Vec::with_capacity(passages.len());
                let vectors = client.embed_passages(&passages)?;
                for (passage, (text, vector)) in passages.iter().zip(vectors).enumerate() {
                    if vector.len() != dimension {
                        return Err(io::Error::other(
                            "Ollama changed vector dimension during indexing",
                        ));
                    }

                    points.push(json!({
                        "id":point_id(&(&vault,&path,&hash,&ollama.model,passage))?,
                        "vector":{"dense":vector,"bm25":bm25(text)},"payload":{
                            "kind":"passage","vault":vault,"path":path,"passage":passage,
                            "hash":hash,"model":ollama.model,"indexed_at":indexed_at
                        }
                    }));
                }
                for batch in points.chunks(64) {
                    self.request("PUT", "/points?wait=true", json!({"points":batch}))?;
                }
                let note_id = point_id(&(&vault, &path))?;
                self.request(
                    "PUT",
                    "/points?wait=true",
                    json!({"points":[{
                        "id":note_id,"vector":{"dense":points[0]["vector"]["dense"]},
                        "payload":{"kind":"note","vault":vault,"path":path,"text":text,
                            "graph":GraphNote::from(text),
                            "hash":hash,"model":ollama.model,"indexed_at":indexed_at}
                    }]}),
                )?;
                if stale {
                    self.request(
                        "POST",
                        "/points/delete?wait=true",
                        json!({"filter":{
                            "must":[{"key":"vault","match":{"value":vault}},
                                    {"key":"path","match":{"value":path}},
                                    {"key":"kind","match":{"value":"passage"}}],
                            "must_not":[{"must":[{"key":"hash","match":{"value":hash}},
                                                {"key":"model","match":{"value":ollama.model}}]}]
                        }}),
                    )?;
                }
                *changed += 1;
                Ok(())
            })?;
            for paths in existing_notes.into_keys().collect::<Vec<_>>().chunks(256) {
                self.request(
                    "POST",
                    "/points/delete?wait=true",
                    json!({"filter":{"must":[
                        {"key":"vault","match":{"value":vault}},
                        {"key":"path","match":{"any":paths}}
                    ]}}),
                )?;
            }
            Ok(())
        }))
    }

    fn search_hits(
        &self,
        settings: &ollama::Settings,
        search: &Search<'_>,
    ) -> io::Result<Vec<Hit>> {
        let Search {
            query,
            mode,
            limit,
            roots,
            ..
        } = search;
        let dimension = match self.request("GET", "", Value::Null) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            collection => Self::profile_dimension(&collection?, &settings.model)?,
        };
        let filter = json!({"must":[{"key":"kind","match":{"value":"passage"}},
            {"key":"vault","match":{"any":roots}},{"key":"model","match":{"value":settings.model}}]});
        let depth = (limit * 8).max(40);
        let mut body = json!({
            "limit":depth, "with_payload":["vault","path","hash","model","passage"]
        });
        if *mode == "keyword" {
            body["query"] = bm25(query);
            body["using"] = json!("bm25");
            body["filter"] = filter;
        } else {
            let vectors = ollama::Ollama::new(settings).embed(&[query], true)?;
            if vectors[0].len() != dimension {
                return Err(io::Error::other(
                    "Qdrant embedding dimension changed; run memok migrate",
                ));
            }
            if *mode == "semantic" {
                body["query"] = json!(vectors[0]);
                body["using"] = json!("dense");
                body["filter"] = filter;
            } else {
                body["prefetch"] = json!([
                    {"query":vectors[0],"using":"dense","filter":filter,"limit":depth*2},
                    {"query":bm25(query),"using":"bm25","filter":filter,"limit":depth*2}
                ]);
                body["query"] = json!({"fusion":"rrf"});
            }
        }
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        let mut offset = 0;
        loop {
            if offset != 0 {
                body["offset"] = json!(offset);
                if let Some(prefetch) = body["prefetch"].as_array_mut() {
                    for query in prefetch {
                        query["limit"] = json!((offset + depth) * 2);
                    }
                }
            }
            let hits = match self.request("POST", "/points/query", body.clone()) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                hits => hits?,
            };
            let hits = hits["points"]
                .as_array()
                .ok_or_else(|| io::Error::other("Missing Qdrant search hits"))?;
            let mut candidates = Vec::new();
            let mut below_minimum = false;
            for hit in hits {
                let payload = &hit["payload"];
                let score = hit["score"].as_f64().unwrap_or_default();
                let score = if *mode == "keyword" {
                    score / (1. + score)
                } else {
                    score
                };
                if score < search.minimum {
                    below_minimum = true;
                    break;
                }
                let id = point_id(&(&payload["vault"], &payload["path"]))?;
                if !seen.contains(&id) {
                    candidates.push((id, score, payload));
                }
            }
            for batch in candidates.chunks(16) {
                let ids: BTreeSet<_> = batch
                    .iter()
                    .map(|(id, _, _)| id.as_str())
                    .filter(|id| !seen.contains(*id))
                    .collect();
                if ids.is_empty() {
                    continue;
                }
                let mut notes = BTreeMap::new();
                self.fetch_notes(&ids.into_iter().collect::<Vec<_>>(), &mut notes)?;
                for (id, score, payload) in batch {
                    let Some(note) = notes.get(id) else {
                        continue;
                    };
                    if seen.contains(id) {
                        continue;
                    }
                    if note["hash"] != payload["hash"] || note["model"] != payload["model"] {
                        continue;
                    }
                    let (Some(path), Some(vault), Some(text)) = (
                        note["path"].as_str(),
                        note["vault"].as_str(),
                        note["text"].as_str(),
                    ) else {
                        continue;
                    };
                    let passage = payload["passage"].as_u64().unwrap_or_default() as usize;
                    if let Some(preview) = search.preview(text, passage) {
                        seen.insert(id.clone());
                        found.push(Hit {
                            vault: vault.into(),
                            path: path.into(),
                            preview,
                            score: *score,
                        });
                        if found.len() == *limit {
                            return Ok(found);
                        }
                    }
                }
            }
            if below_minimum || hits.len() < depth {
                break;
            }
            offset += hits.len();
        }
        Ok(found)
    }

    fn delete(&self, ids: Vec<Value>) -> io::Result<()> {
        for batch in ids.chunks(256) {
            self.request("POST", "/points/delete?wait=true", json!({"points":batch}))?;
        }
        Ok(())
    }
}

pub fn lock(path: &std::path::Path) -> io::Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_file_name("index.lock"))?;
    lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "Index already running in another process",
        ),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(lock)
}

#[derive(Default)]
pub struct SyncReport {
    changed: usize,
    succeeded: usize,
    failures: BTreeMap<String, String>,
}

impl SyncReport {
    pub fn complete(self) -> io::Result<usize> {
        if self.failures.is_empty() {
            return Ok(self.changed);
        }
        let failures = self
            .failures
            .into_iter()
            .map(|(vault, error)| format!("{vault}: {error}"))
            .collect::<Vec<_>>()
            .join("\n");
        Err(io::Error::other(format!(
            "{} notes updated; vault indexing failed:\n{failures}",
            self.changed
        )))
    }
}

pub fn sync_notes(
    vaults: &Vaults,
    root: &std::path::Path,
    previously_indexed: bool,
    mut sync: impl FnMut(&str, &str) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let identity = || std::fs::metadata(root).map(|metadata| (metadata.dev(), metadata.ino()));
    let before = identity()?;
    let mut failures = Vec::new();
    let mut saw_note = false;
    for note in vaults.index_notes(root)? {
        match note {
            Ok((path, body)) => {
                saw_note = true;
                if let Err(error) = sync(&path, &body) {
                    failures.push(format!("{path}: {error}"));
                }
            }
            Err(error) => failures.push(error.to_string()),
        }
    }
    if identity()? != before {
        return Err(io::Error::other("Vault changed during scanning"));
    }
    if failures.is_empty() && previously_indexed && !saw_note {
        return Err(io::Error::other(
            "Previously indexed vault appears empty. Check its mount before pruning.",
        ));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(failures.join("\n")))
    }
}

pub fn sync_vaults(
    vaults: &Vaults,
    mut sync: impl FnMut(&std::path::Path, &str, &mut usize) -> io::Result<()>,
) -> SyncReport {
    let mut report = SyncReport::default();
    let mut seen = BTreeSet::new();
    for root in vaults.roots() {
        let result = root.canonicalize().and_then(|canonical| {
            if seen.insert(canonical.clone()) {
                sync(root, &canonical.to_string_lossy(), &mut report.changed)?;
                report.succeeded += 1;
            }
            Ok(())
        });
        if let Err(error) = result {
            report
                .failures
                .insert(root.display().to_string(), error.to_string());
        }
    }
    report
}

pub fn load(path: &std::path::Path) -> io::Result<(Config, Vaults)> {
    let text = std::fs::read_to_string(path)?;
    Ok((
        toml::from_str(&text).map_err(io::Error::other)?,
        toml::from_str(&text).map_err(io::Error::other)?,
    ))
}

pub fn sync(path: &std::path::Path, force: bool) -> io::Result<usize> {
    let _lock = lock(path)?;
    sync_locked(path, force, |settings| {
        ollama::Ollama::new(settings).dimension()
    })
}

pub(crate) fn sync_locked(
    path: &std::path::Path,
    force: bool,
    probe: impl FnOnce(&ollama::Settings) -> io::Result<usize>,
) -> io::Result<usize> {
    let (config, vaults) = load(path)?;
    if vaults.roots().is_empty() {
        return Err(io::Error::other("Set vaults in config.toml"));
    }
    use crate::index_worker::State;
    if let Err(error) = State::save(path, "indexing", None) {
        eprintln!("memok: could not save index state: {error}");
    }
    let result = probe(&config.ollama).and_then(|dimension| match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)
            .and_then(|store| store.sync(&vaults, &config.ollama, force, dimension)),
        "postgres" => crate::pg_index::Store::connect(&config.index)
            .and_then(|mut store| store.sync(&vaults, &config.ollama, force, dimension)),
        _ => Err(io::Error::other("Unknown index backend")),
    });
    let state = match &result {
        Ok(report) => {
            let status = if report.failures.is_empty() {
                "ready"
            } else if report.succeeded > 0 {
                "partial_error"
            } else {
                "failed"
            };
            State::save_with_failures(
                path,
                status,
                Some(format!("{} notes updated", report.changed)),
                &report.failures,
            )
        }
        Err(error) => State::save(path, "failed", Some(error.to_string())),
    };
    if let Err(error) = state {
        eprintln!("memok: could not save index state: {error}");
    }
    result.and_then(SyncReport::complete)
}

#[derive(Clone)]
pub struct Search<'a> {
    pub query: &'a str,
    pub mode: &'a str,
    pub limit: usize,
    pub minimum: f64,
    pub roots: Vec<String>,
    vault_filter: &'a str,
    expand: bool,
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

impl<'a> Search<'a> {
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
        let roots: Vec<_> = vaults
            .roots()
            .iter()
            .filter_map(|root| {
                let canonical = root.canonicalize().ok()?;
                (vault_filter.is_empty()
                    || root.to_str() == Some(vault_filter)
                    || canonical.to_str() == Some(vault_filter)
                    || root.file_name().and_then(|name| name.to_str()) == Some(vault_filter))
                .then(|| canonical.to_string_lossy().into_owned())
            })
            .collect();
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
            let query = self.query.to_lowercase();
            let find = |term| {
                crate::vault::literal_matches(text, term, 1)
                    .first()
                    .copied()
            };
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

    fn render(&self, hits: Vec<Hit>, notes: &GraphNotes, multiple_vaults: bool) -> String {
        let mut sources = Vec::new();
        let mut parts = Vec::new();
        for hit in hits {
            if hit.score < self.minimum || sources.contains(&(hit.vault.clone(), hit.path.clone()))
            {
                continue;
            }
            sources.push((hit.vault, hit.path.clone()));
            parts.push(format!(
                "**{}** _(similarity: {:.2})_\n\n{}\n",
                hit.path,
                hit.score,
                compact_preview(&hit.preview)
            ));
            if parts.len() == self.limit {
                break;
            }
        }
        if parts.is_empty() {
            return "No matching indexed notes".into();
        }
        if self.expand {
            let mut neighbors = Vec::new();
            for (note, via) in expand_links(notes, &sources, 1, multiple_vaults) {
                let preview: String = notes[note].preview.clone();
                neighbors.push(format!(
                    "**{}** _(linked via {})_\n\n{}\n",
                    note.1,
                    via.1,
                    compact_preview(&preview)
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

type NoteKey = (String, String);
pub(crate) type GraphNotes = BTreeMap<NoteKey, GraphNote>;

#[derive(Deserialize, serde::Serialize)]
pub(crate) struct GraphNote {
    preview: String,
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

fn graph_notes(config: &Config, vaults: &Vaults) -> io::Result<GraphNotes> {
    let mut notes = match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)?.graph_notes(),
        "postgres" => crate::pg_index::Store::connect(&config.index)?.graph_notes(),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    let roots: BTreeSet<_> = vaults
        .roots()
        .iter()
        .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
        .collect();
    notes.retain(|(vault, _), _| roots.contains(std::path::Path::new(vault)));
    Ok(notes)
}

fn expand_links<'a>(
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
            Path::new(&key.0)
                .file_name()
                .and_then(|name| path.strip_prefix(name).ok())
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
        return Ok("Please provide a search query.".into());
    }
    let search = Search::parse(vaults, args)?;
    if search.roots.is_empty() {
        return Ok(search.no_vaults());
    }
    let hits = tracked_search(config, &search, path)?;
    let notes = if search.expand && !hits.is_empty() {
        graph_notes(config, vaults)?
    } else {
        BTreeMap::new()
    };
    Ok(search.render(hits, &notes, vaults.roots().len() > 1))
}

pub fn tracked_search(
    config: &Config,
    search: &Search<'_>,
    path: &std::path::Path,
) -> io::Result<Vec<Hit>> {
    let started = std::time::Instant::now();
    let outcome = search_hits(config, search);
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

fn search_hits(config: &Config, search: &Search<'_>) -> io::Result<Vec<Hit>> {
    if search.roots.is_empty() {
        return Ok(vec![]);
    }
    let model = config
        .ollama
        .rerank_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty());
    let mut candidates = search.clone();
    if model.is_some() {
        candidates.limit = search
            .limit
            .max(config.ollama.rerank_candidates.clamp(1, 100));
    }
    let hits = match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)?.search_hits(&config.ollama, &candidates),
        "postgres" => {
            crate::pg_index::Store::connect(&config.index)?.search_hits(&config.ollama, &candidates)
        }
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
    hits.truncate(search.limit);
    Ok(hits)
}

fn rerank(hits: Vec<Hit>, workers: usize, relevance: impl Fn(&Hit) -> f64 + Sync) -> Vec<Hit> {
    let scores = ollama::ordered_map(&hits, workers, relevance);
    let mut scored: Vec<_> = scores.into_iter().zip(hits).collect();
    scored.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    scored.into_iter().map(|(_, hit)| hit).collect()
}

#[derive(serde::Serialize)]
pub struct IndexedNote {
    pub vault: String,
    pub path: String,
    pub indexed_at: String,
}

pub fn current_paths(vaults: &Vaults) -> io::Result<BTreeMap<String, BTreeSet<String>>> {
    let mut paths = BTreeMap::new();
    for root in vaults.roots() {
        let canonical = root.canonicalize()?.to_string_lossy().into_owned();
        paths.entry(canonical).or_insert(vaults.index_paths(root)?);
    }
    Ok(paths)
}

pub fn prune(path: &std::path::Path) -> io::Result<usize> {
    let _lock = lock(path)?;
    let (config, vaults) = load(path)?;
    let paths = current_paths(&vaults)?;
    match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)?.prune(&paths),
        "postgres" => crate::pg_index::Store::connect(&config.index)?.prune(&paths),
        _ => Err(io::Error::other("Unknown index backend")),
    }
}

pub fn inventory(config: &Config, vaults: &Vaults) -> io::Result<Vec<IndexedNote>> {
    let roots: BTreeSet<_> = vaults
        .roots()
        .iter()
        .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
        .collect();
    let mut notes = match config.index.backend.as_str() {
        "qdrant" => Qdrant::connect(&config.index)?.inventory(),
        "postgres" => crate::pg_index::Store::connect(&config.index)?.inventory(),
        _ => Err(io::Error::other("Unknown index backend")),
    }?;
    notes.retain(|note| roots.contains(std::path::Path::new(&note.vault)));
    Ok(notes)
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

fn bm25(text: &str) -> Value {
    json!({"text":if text.trim().is_empty() { " " } else { text },
        "model":"qdrant/bm25","options":{"language":"russian"}})
}

fn point_id(value: &impl serde::Serialize) -> io::Result<String> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    Ok(Uuid::new_v5(&Uuid::NAMESPACE_URL, &bytes).to_string())
}

pub fn passages(text: &str) -> Vec<&str> {
    const LENGTH: usize = 1200;
    const OVERLAP: usize = 200;
    let offsets: Vec<_> = text
        .char_indices()
        .map(|(index, _)| index)
        .chain([text.len()])
        .collect();
    let len = offsets.len() - 1;
    if len == 0 {
        return vec![""];
    }
    let mut output = Vec::new();
    let mut start = 0;
    loop {
        let mut end = (start + LENGTH).min(len);
        if end < len {
            let window = &text[offsets[end - 160]..offsets[end]];
            if let Some(index) = window.rfind([' ', '\n']) {
                end = end - 160 + window[..index].chars().count() + 1;
            }
        }
        output.push(&text[offsets[start]..offsets[end]]);
        if end == len {
            return output;
        }
        start = end - OVERLAP;
    }
}

#[cfg(test)]
mod tests {
    use super::{Hit, Vaults, ollama, passages, rerank, sync_notes};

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
            indexed.push(body.to_owned());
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
            super::expand_links(&notes, std::slice::from_ref(&source), 2, true),
            [(&bridge, &source), (&neighbor, &bridge),]
        );
        assert_eq!(
            super::expand_links(&notes, std::slice::from_ref(&neighbor), 2, true),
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
