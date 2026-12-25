use super::{
    GraphNote, GraphNotes, Hit, IndexedNote, PASSAGE_BATCH, Search, Settings, SyncReport, passages,
    sync_vaults,
};
use crate::{ollama, vault::Vaults};
use serde::Deserialize;
use serde_json::{Value, json};

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::Duration,
};
use uuid::Uuid;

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
    origin: Option<String>,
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

    fn ensure_collection(&self, settings: &ollama::Settings, dimension: usize) -> io::Result<()> {
        let model = &settings.model;
        let collection = match self.request("GET", "", Value::Null) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let created = self.request(
                    "PUT",
                    "",
                    json!({"vectors":{"dense":{"size":dimension,"distance":"Cosine"}},
                        "sparse_vectors":{"bm25":{"modifier":"idf"}},
                        "metadata":{"memok_model":model,"memok_origin":settings.profile(dimension),"memok_search_profile":"bm25-russian-v1"}}),
                );
                match self.request("GET", "", Value::Null) {
                    Ok(collection) => collection,
                    Err(error) => return Err(created.err().unwrap_or(error)),
                }
            }
            result => result?,
        };
        let stored = Self::profile_dimension(&collection, model)?;
        if collection["config"]["metadata"]["memok_origin"].is_string() {
            self.checked_dimension(&collection, settings)?;
        }
        if stored != dimension {
            return Err(io::Error::other(
                "Qdrant embedding dimension changed; run memok migrate",
            ));
        }
        Ok(())
    }

    fn checked_dimension(
        &self,
        collection: &Value,
        settings: &ollama::Settings,
    ) -> io::Result<usize> {
        let dim = Self::profile_dimension(collection, &settings.model)?;
        let expected = settings.profile(dim);
        if let Some(stored) = collection["config"]["metadata"]["memok_origin"].as_str() {
            if stored != expected {
                return Err(io::Error::other(
                    "Qdrant embedding origin changed. Run Safe Rebuild.",
                ));
            }
        } else if ollama::uses_ollama(&settings.model) {
            self.legacy_origin(settings, dim, false)?;
        }
        Ok(dim)
    }

    // Older servers can omit collection metadata. Only bind a profile
    // after verifying every published note and incomplete generation.
    fn legacy_origin(
        &self,
        settings: &ollama::Settings,
        dim: usize,
        verified: bool,
    ) -> io::Result<()> {
        let db = super::sqlite::open_private(
            crate::config_path()?.with_file_name("qdrant-origins.sqlite3"),
        )?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS origins(id TEXT PRIMARY KEY, signature TEXT)")
            .map_err(io::Error::other)?;
        let id = point_id(&(&self.collection, &settings.model))?;
        let expected = settings.profile(dim);
        if verified {
            db.execute(
                "INSERT OR REPLACE INTO origins VALUES(?,?)",
                (&id, &expected),
            )
            .map_err(io::Error::other)?;
        }
        if db
            .query_row("SELECT signature FROM origins WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })
            .ok()
            .as_deref()
            != Some(&expected)
        {
            return Err(io::Error::other(
                "Qdrant embedding origin unverified. Run Safe Rebuild.",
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

    pub(super) fn graph_notes(&self) -> io::Result<GraphNotes> {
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

    fn visit_points(&self, notes_only: bool, visit: impl FnMut(Point)) -> io::Result<()> {
        let mut body = json!({
            "limit":256, "with_vector":false,
            "with_payload":["path","vault","hash","model","indexed_at","kind"]
        });
        if notes_only {
            body["filter"] = json!({"must":[{"key":"kind","match":{"value":"note"}}]});
        }
        self.scroll_each(body, visit)
    }

    pub(super) fn inventory(&self) -> io::Result<Vec<IndexedNote>> {
        let mut notes = Vec::new();
        let result = self.visit_points(true, |point| {
            let payload = point.payload;
            if payload.kind == "note" {
                notes.push(IndexedNote {
                    vault: payload.vault,
                    path: payload.path,
                    indexed_at: payload.indexed_at,
                });
            }
        });
        match result {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
            _ => result.map(|_| notes),
        }
    }

    pub(super) fn prune(&self, paths: &BTreeMap<String, BTreeSet<String>>) -> io::Result<usize> {
        let mut notes = 0;
        let mut ids = Vec::new();
        // Deleting while scrolling could invalidate the cursor. Finish the scan first.
        let result = self.visit_points(false, |point| {
            let payload = point.payload;
            if paths
                .get(&payload.vault)
                .is_some_and(|known| !known.contains(&payload.path))
            {
                notes += usize::from(payload.kind == "note");
                ids.push(point.id);
            }
        });
        if let Err(error) = result {
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(0)
            } else {
                Err(error)
            };
        }
        self.delete(ids)?;
        Ok(notes)
    }

    pub fn verify_saved(&self, settings: &ollama::Settings) -> io::Result<()> {
        self.checked_dimension(&self.request("GET", "", Value::Null)?, settings)
            .map(|_| ())
    }

    pub fn note_count(&self) -> io::Result<usize> {
        let mut count = 0;
        self.visit_points(true, |point| {
            count += usize::from(point.payload.kind == "note")
        })?;
        Ok(count)
    }

    pub fn sync(
        &self,
        vaults: &Vaults,
        ollama: &ollama::Settings,
        force: bool,
        dimension: usize,
        journal: &mut super::Journal,
    ) -> io::Result<SyncReport> {
        let mut encoder = super::encoder::Encoder::new(ollama, dimension, force);
        self.ensure_collection(ollama, dimension)?;
        // The first passage of each generation also tracks interrupted writes.
        struct Revision {
            hash: String,
            model: String,
            published: bool,
            stale: bool,
        }
        let mut old = BTreeMap::<_, BTreeMap<_, Revision>>::new();
        let origin = ollama.profile(dimension);
        let mut mismatch = false;
        self.scroll_each(
            json!({
                "limit":256, "with_vector":false,
                "filter":{"should":[{"key":"kind","match":{"value":"note"}},
                                    {"key":"passage","match":{"value":0}}]},
                "with_payload":["path","vault","hash","model","indexed_at","kind","origin"]
            }),
            |point| {
                let payload = point.payload;
                mismatch |= payload.origin.as_deref() != Some(&origin);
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
        if ollama::uses_ollama(&ollama.model) {
            if mismatch {
                return Err(io::Error::other(
                    "Qdrant embedding origin changed or unknown. Run Safe Rebuild.",
                ));
            }
            self.legacy_origin(ollama, dimension, true)?;
        }
        Ok(sync_vaults(vaults, |root, vault, changed| {
            let mut existing_notes = old.remove(vault).unwrap_or_default();
            let previously_indexed = !existing_notes.is_empty();
            let hashes = super::journal::scan(
                vaults,
                root,
                previously_indexed,
                force,
                |path, text, digest| {
                    let existing = existing_notes.remove(path);
                    let hash = crate::hex_digest(&digest);
                    let stale = existing.as_ref().is_some_and(|revision| {
                        revision.stale || revision.hash != hash || revision.model != ollama.model
                    });
                    if !force && !stale && existing.is_some_and(|revision| revision.published) {
                        return Ok(());
                    }
                    let text = text.load()?;
                    let text = text.as_str();
                    let passages = passages(text);
                    let indexed_at = jiff::Timestamp::now().to_string();
                    let mut first_vector = None;
                    for (batch_index, batch) in passages.chunks(PASSAGE_BATCH).enumerate() {
                        let vectors = encoder.encode(batch)?;
                        let mut points = Vec::with_capacity(batch.len());
                        for (offset, (text, vector)) in batch.iter().zip(vectors).enumerate() {
                            let passage = batch_index * PASSAGE_BATCH + offset;
                            if passage == 0 {
                                first_vector = Some(vector.clone());
                            }
                            if vector.len() != dimension {
                                return Err(io::Error::other(
                                    "Ollama changed vector dimension during indexing",
                                ));
                            }

                            points.push(json!({
                                "id":point_id(&(&vault,&path,&hash,&ollama.model,passage))?,
                                "vector":{"dense":vector,"bm25":bm25(text)},"payload":{
                                    "kind":"passage","vault":vault,"path":path,"passage":passage,
                                    "hash":hash,"model":ollama.model,"origin":origin,"indexed_at":indexed_at
                                }
                            }));
                        }
                        self.request("PUT", "/points?wait=true", json!({"points":points}))?;
                    }
                    let note_id = point_id(&(&vault, &path))?;
                    self.request(
                    "PUT",
                    "/points?wait=true",
                    json!({"points":[{
                        "id":note_id,"vector":{"dense":first_vector.ok_or_else(|| io::Error::other("Missing note vector"))?},
                        "payload":{"kind":"note","vault":vault,"path":path,"text":text,
                            "graph":GraphNote::from(text),
                            "hash":hash,"model":ollama.model,"origin":origin,"indexed_at":indexed_at}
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
                },
            )?;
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
            journal.save(root, hashes)
        }))
    }

    pub(super) fn search_hits(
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
            collection => self.checked_dimension(&collection?, settings)?,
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

fn bm25(text: &str) -> Value {
    json!({"text":if text.trim().is_empty() { " " } else { text },
        "model":"qdrant/bm25","options":{"language":"russian"}})
}

fn point_id(value: &impl serde::Serialize) -> io::Result<String> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    Ok(Uuid::new_v5(&Uuid::NAMESPACE_URL, &bytes).to_string())
}

#[test]
fn interrupted_prune_does_not_delete_partial_results() {
    use std::thread;
    use tiny_http::{Response, Server};
    let server = Server::http("127.0.0.1:0").unwrap();
    let store = Qdrant {
        collection: format!("http://{}/test", server.server_addr()),
        http: ureq::Agent::new_with_defaults(),
        api_key: None,
    };
    let worker = thread::spawn(move || {
        let recv = || {
            server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
        };
        let first = recv();
        assert_eq!(first.url(), "/test/points/scroll");
        let payload = json!({"vault":"v","path":"gone.md","kind":"note","hash":"h","model":"m","indexed_at":"time"});
        let points: Vec<_> = (0..256)
            .map(|id| json!({"id":id,"payload":payload}))
            .collect();
        first
            .respond(Response::from_string(
                json!({"result":{"points":points,"next_page_offset":256}}).to_string(),
            ))
            .unwrap();
        let mut second = recv();
        assert_eq!(second.url(), "/test/points/scroll");
        let body: Value = serde_json::from_reader(second.as_reader()).unwrap();
        assert_eq!(body["offset"], 256);
        second.respond(Response::empty(500)).unwrap();
    });
    let paths = BTreeMap::from([("v".into(), BTreeSet::new())]);
    assert!(store.prune(&paths).is_err());
    worker.join().unwrap();
}
