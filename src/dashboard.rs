use crate::{index, migrate, vault::Vaults};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};
use subtle::ConstantTimeEq;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use uuid::Uuid;

const HTML: &str = include_str!("dashboard_ui/index.html");
const CSS: &str = include_str!("dashboard_ui/dashboard.css");
const JS: &str = include_str!("dashboard_ui/dashboard.js");
const I18N: &str = include_str!("dashboard_ui/i18n.js");

#[derive(Default, Deserialize)]
struct Settings {
    dashboard: Option<DashboardSettings>,
}

#[derive(Deserialize)]
struct DashboardSettings {
    port: u16,
}

#[derive(PartialEq)]
struct InventoryKey {
    config: Option<SystemTime>,
    state: Option<SystemTime>,
}

struct Dashboard {
    path: PathBuf,
    token: String,
    instance: Uuid,
    port: u16,
    ollama: Mutex<Option<Child>>,
    http: ureq::Agent,
    inventory: Arc<Mutex<Option<(InventoryKey, Instant, Value)>>>,
}

pub fn serve(path: &Path, port: Option<u16>) -> io::Result<()> {
    let config: Settings = toml::from_str(&fs::read_to_string(path)?).map_err(io::Error::other)?;
    let port = port
        .or(config.dashboard.map(|settings| settings.port))
        .unwrap_or(8765);
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let control = crate::runtime::Control::dashboard(path)?;
    let server = Arc::new(Server::http(address).map_err(io::Error::other)?);
    let address = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| io::Error::other("Missing dashboard address"))?;
    let state = Arc::new(Dashboard {
        path: path.into(),
        token: Uuid::new_v4().simple().to_string(),
        instance: Uuid::new_v4(),
        port: address.port(),
        ollama: Mutex::new(None),
        inventory: Arc::new(Mutex::new(None)),
        http: ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into(),
    });
    println!("Dashboard running at http://{address}");
    use std::io::Write;
    io::stdout().flush()?;
    for _ in 0..4 {
        let server = Arc::clone(&server);
        let state = Arc::clone(&state);
        thread::spawn(move || receive(&server, &state));
    }
    control.listen(&format!("DASHBOARD {}", address.port()))
}

fn receive(server: &Server, state: &Dashboard) {
    while let Ok(mut request) = server.recv() {
        let response = state.route(&mut request);
        let _ = request.respond(response);
    }
}

type Reply = Response<io::Cursor<Vec<u8>>>;

fn response(status: u16, kind: &'static str, body: impl Into<Vec<u8>>) -> Reply {
    let mut response = Response::from_data(body).with_status_code(StatusCode(status));
    for (name, value) in [
        ("Content-Type", kind),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
        (
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        response.add_header(Header::from_bytes(name, value).expect("static valid header"));
    }
    response
}

fn reply(status: u16, value: Value) -> Reply {
    response(status, "application/json; charset=utf-8", value.to_string())
}

impl Dashboard {
    fn route(&self, request: &mut Request) -> Reply {
        let header = |name| {
            request
                .headers()
                .iter()
                .find(|header| header.field.equiv(name))
                .map(|header| header.value.as_str())
        };
        let host = format!("127.0.0.1:{}", self.port);
        let localhost = format!("localhost:{}", self.port);
        if header("Host").is_none_or(|value| value != host && value != localhost) {
            return reply(403, json!({"error":"Invalid dashboard Host"}));
        }
        let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        match request.method() {
            Method::Get => self.get(path, query),
            Method::Post => {
                let origin = header("Origin");
                let local_origin = format!("http://{host}");
                let localhost_origin = format!("http://{localhost}");
                if origin.is_some_and(|value| value != local_origin && value != localhost_origin) {
                    return reply(
                        403,
                        json!({"ok":false,"message":"Invalid dashboard origin"}),
                    );
                }
                let token = header("Authorization")
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .unwrap_or_default();
                if !bool::from(self.token.as_bytes().ct_eq(token.as_bytes())) {
                    return reply(401, json!({"ok":false,"message":"unauthorized"}));
                }
                if path == "/api/workspace" {
                    use std::io::Read;
                    let mut bytes = Vec::new();
                    if request
                        .as_reader()
                        .take(65537)
                        .read_to_end(&mut bytes)
                        .is_err()
                        || bytes.len() > 65536
                    {
                        return reply(400, json!({"error":"Expected up to 64 KiB"}));
                    }
                    let result = serde_json::from_slice::<Value>(&bytes)
                        .map_err(io::Error::other)
                        .and_then(|args| self.workspace(&args));
                    return match result {
                        Ok(value) => reply(200, value),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            reply(409, json!({"error":e.to_string()}))
                        }
                        Err(e) => reply(400, json!({"error":e.to_string()})),
                    };
                }
                self.post(path)
            }
            _ => reply(405, json!({"error":"Method not allowed"})),
        }
    }

    fn workspace(&self, args: &Value) -> io::Result<Value> {
        use crate::workspace;
        let op = args["op"].as_str().unwrap_or_default();
        let _guard = if matches!(op, "resolve" | "decide" | "restore") {
            Some(workspace::lock(&self.path)?)
        } else {
            None
        };
        let (config, v) = index::load(&self.path)?;
        let primary = || {
            v.roots()
                .first()
                .ok_or_else(|| io::Error::other("Missing vault"))?
                .canonicalize()
                .map(|root| Vaults::identifier(&root))
        };
        if matches!(op, "decide" | "resolve" | "memory_history")
            && (args["vault"] != primary()? || !args["revision"].is_string())
        {
            return Err(crate::memory::changed());
        }
        match op {
            "memory_history" => {
                let mut key = args.clone();
                key["history"] = json!(true);
                let mut data = crate::memory::read(&v, &key)?;
                if data["revision"] != args["revision"] {
                    return Err(crate::memory::changed());
                }
                Ok(data["history"].take())
            }
            "memory" => Ok(
                json!({"vault":primary()?,"entries":crate::memory::list(&v)?,"proposals":workspace::proposals(&v)?}),
            ),
            "resolve" => workspace::resolve(&v, args),
            "decide" => {
                let mut data = args.clone();
                if !matches!(data["action"].as_str(), Some("correct" | "reject" | "add")) {
                    return Err(io::Error::other("Invalid decision"));
                }
                data["source"] = json!("Dashboard");
                crate::memory::decide(&v, &data)
            }
            "diagnose" | "compare" => {
                let search = index::Search::for_config(&config, &v, args)?;
                let hits = index::tracked_search(&config, &search, &self.path)?;
                let details =
                    index::diagnose(&config, &v, &search, &hits, &self.path, op == "compare")?;
                Ok(json!({"results":hits,"details":details}))
            }
            "storage" => crate::storage::inventory(&self.path),
            "rollback" | "delete_index" | "clear_vectors" => {
                let result = crate::storage::manage(&self.path, args)?;
                self.inventory
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                Ok(result)
            }
            "history" => workspace::history(&v, args),
            "preview" | "restore" => workspace::revision(&v, args, op == "restore"),
            _ => Err(io::Error::other("Unknown workspace operation")),
        }
    }

    fn busy(&self) -> bool {
        index::lock(&self.path).is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    }

    fn get(&self, path: &str, query: &str) -> Reply {
        match path {
            "/" => {
                return response(
                    200,
                    "text/html; charset=utf-8",
                    HTML.replace("{{TOKEN}}", &self.token)
                        .replace("{{VERSION}}", concat!("v", env!("CARGO_PKG_VERSION"))),
                );
            }
            "/dashboard.css" => return response(200, "text/css; charset=utf-8", CSS),
            "/dashboard.js" => return response(200, "text/javascript; charset=utf-8", JS),
            "/i18n.js" => return response(200, "text/javascript; charset=utf-8", I18N),
            "/api/health" => {
                return reply(
                    200,
                    json!({"ok":true,"instance":self.instance.to_string(),"version":env!("CARGO_PKG_VERSION")}),
                );
            }
            "/api/reindex/status" => return reply(200, json!({"busy":self.busy()})),
            "/metrics" => {
                return response(
                    200,
                    "text/plain; version=0.0.4; charset=utf-8",
                    crate::search_metrics::prometheus(&self.path),
                );
            }
            _ => {}
        }
        let (config, vaults) = match index::load(&self.path) {
            Ok(settings) => settings,
            Err(error) => return reply(500, json!({"error":error.to_string()})),
        };
        match path {
            "/api/vaults" => reply(
                200,
                json!({"vaults":vaults.roots().iter().map(|root|
                json!({"name":root.file_name().unwrap_or_default().to_string_lossy(),
                    "path":root.canonicalize().unwrap_or_else(|_| root.clone())})
            ).collect::<Vec<_>>()}),
            ),
            "/api/stats" => reply(200, self.stats(&config, &vaults)),
            "/api/search" => {
                let fields: BTreeMap<_, _> = form_urlencoded::parse(query.as_bytes()).collect();
                let query = fields
                    .get("q")
                    .map(|value| value.trim())
                    .unwrap_or_default();
                if query.is_empty() {
                    return reply(400, json!({"error":"missing ?q="}));
                }
                let args = json!({
                    "query":query,"mode":fields.get("mode"),"vault":fields.get("vault"),
                    "limit":fields.get("limit").and_then(|value|value.parse::<i64>().ok()),
                    "min_similarity":fields.get("min_similarity").and_then(|value|value.parse::<f64>().ok())
                });
                match index::Search::for_config(&config, &vaults, &args)
                    .and_then(|search| index::tracked_search(&config, &search, &self.path))
                {
                    Ok(hits) => reply(200, json!({"results":hits})),
                    Err(error) => reply(500, json!({"error":error.to_string()})),
                }
            }
            _ => reply(404, json!({"error":"Not found"})),
        }
    }

    fn post(&self, path: &str) -> Reply {
        let (config, vaults) = match index::load(&self.path) {
            Ok(settings) => settings,
            Err(error) => return reply(500, json!({"ok":false,"message":error.to_string()})),
        };
        match path {
            "/api/ollama/start" => {
                if !crate::ollama::uses_ollama(&config.ollama.model) {
                    return reply(
                        403,
                        json!({"ok":false,"message":"Ollama is disabled for this model"}),
                    );
                }
                if !local_ollama(&config.ollama.url) {
                    return reply(403, json!({"ok":false,"message":"Ollama URL is not local"}));
                }
                let mut child = self
                    .ollama
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if child
                    .as_mut()
                    .is_some_and(|child| child.try_wait().is_ok_and(|exit| exit.is_none()))
                    || self.ollama_models(&config.ollama.url).is_ok()
                {
                    return reply(200, json!({"ok":true,"message":"Ollama already running"}));
                }
                match Command::new("ollama")
                    .arg("serve")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(process) => {
                        *child = Some(process);
                        reply(200, json!({"ok":true,"message":"Ollama started"}))
                    }
                    Err(error) => reply(500, json!({"ok":false,"message":error.to_string()})),
                }
            }
            "/api/prune" => match index::prune(&self.path) {
                Ok(deleted) => {
                    self.inventory
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .take();
                    reply(200, json!({"ok":true,"deleted":deleted}))
                }
                Err(error) => operation_error(error),
            },
            "/api/reindex" | "/api/reindex/full" => {
                if vaults.roots().is_empty() {
                    return reply(400, json!({"ok":false,"message":"No vault configured"}));
                }
                let lock = match index::lock(&self.path) {
                    Ok(lock) => lock,
                    Err(error) => return operation_error(error),
                };
                let full = path.ends_with("/full");
                let path = self.path.clone();
                let inventory = Arc::clone(&self.inventory);
                let task = thread::Builder::new()
                    .name("memok-dashboard-index".into())
                    .spawn(move || {
                        let result = if full {
                            migrate::rebuild(&path, &lock)
                        } else {
                            index::sync_locked(&path, false, false, |settings| {
                                crate::ollama::Ollama::new(settings).dimension()
                            })
                            .map(|_| ())
                        };
                        if let Err(error) = result {
                            eprintln!("memok: dashboard reindex failed: {error}");
                        }
                        inventory.lock().unwrap_or_else(|e| e.into_inner()).take();
                        drop(lock);
                    });
                if let Err(error) = task {
                    return operation_error(error);
                }
                reply(202, json!({"ok":true,"message":"started"}))
            }
            _ => reply(404, json!({"ok":false,"message":"Not found"})),
        }
    }

    fn ollama_models(&self, url: &str) -> io::Result<Value> {
        self.http
            .get(format!("{}/api/tags", url.trim_end_matches('/')))
            .call()
            .map_err(io::Error::other)?
            .body_mut()
            .read_json()
            .map_err(io::Error::other)
    }

    fn stats(&self, config: &index::Config, vaults: &Vaults) -> Value {
        let pg = config.index.backend == "postgres";
        let local = config.ollama.model.starts_with("local:");
        let mut stats = json!({
            "db_ok":false,"db_label":if pg {"PostgreSQL"} else if config.index.backend=="sqlite" {"SQLite"} else {"Qdrant"},
            "vector_label":if pg {"pgvector"} else if config.index.backend=="sqlite" {"sqlite-vec"} else {"Embedding model"},
            "local_model":local,"text_only":config.text_only(),"embedding_model":config.ollama.model,"can_start_ollama":!local && !config.text_only() && local_ollama(&config.ollama.url),
            "ollama_ok":false,"model_loaded":false,"indexed_count":null,"vault_file_count":null,
            "unindexed_count":null,"recent_notes":[],"last_indexed":null,"db_size_human":"—",
            "pg_version":"—","pgvector_version":"—","reindex_busy":self.busy()
        });
        if !local
            && !config.text_only()
            && let Ok(models) = self.ollama_models(&config.ollama.url)
        {
            stats["ollama_ok"] = json!(true);
            stats["model_loaded"] =
                json!(
                    models["models"]
                        .as_array()
                        .is_some_and(|models| models.iter().any(|model| model["name"]
                            .as_str()
                            .is_some_and(|name| name == config.ollama.model
                                || name.strip_suffix(":latest")
                                    == Some(config.ollama.model.as_str()))))
                );
        }
        if config.index.backend == "sqlite" {
            if let Ok(version) = index::sqlite::check() {
                stats["pgvector_version"] = json!(version.trim_start_matches('v'));
                stats["pg_version"] = json!(format!("SQLite {}", rusqlite::version()));
            }
            if let Ok(info) = index::sqlite::path(&config.index).and_then(std::fs::metadata) {
                stats["db_size_human"] = json!(format!("{:.1} MiB", info.len() as f64 / 1048576.));
            }
        }
        if pg
            && let Ok((version, vector, bytes)) = index::postgres::Store::connect(&config.index)
                .and_then(|mut store| store.versions())
        {
            stats["pg_version"] = json!(version);
            stats["pgvector_version"] = json!(vector.unwrap_or_else(|| "—".into()));
            stats["db_size_human"] = json!(format!("{:.1} MiB", bytes as f64 / 1048576.));
        }
        if let Some(fields) = self.inventory_stats(config, vaults).as_object() {
            stats
                .as_object_mut()
                .expect("stats object")
                .extend(fields.clone());
        }
        stats["search_metrics"] = crate::search_metrics::snapshot(&self.path);
        if let Ok(Some(state)) = crate::index_worker::State::load(&self.path) {
            stats["index_state"] = json!(state.description());
            stats["index_error"] = json!(state.operation_error());
            stats["index_failures"] = json!(state.failures);
        }
        stats
    }
    fn inventory_stats(&self, config: &index::Config, vaults: &Vaults) -> Value {
        let modified = |path: &Path| fs::metadata(path).and_then(|data| data.modified()).ok();
        let current = InventoryKey {
            config: modified(&self.path),
            state: modified(&self.path.with_file_name("index-state.json")),
        };
        let mut snapshot = self
            .inventory
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((key, updated, data)) = snapshot.as_ref()
            && *key == current
            && updated.elapsed() < Duration::from_secs(60)
        {
            return data.clone();
        }
        let mut stats = json!({});
        let mut errors = BTreeMap::new();
        let mut paths = BTreeMap::new();
        for (root, result) in index::scan_paths(vaults) {
            match result {
                Ok(files) => {
                    paths.insert(root, files);
                }
                Err(error) => {
                    errors.insert(root, error.to_string());
                }
            }
        }
        let count = paths.values().map(|paths| paths.len()).sum::<usize>();
        if errors.is_empty() {
            stats["vault_file_count"] = json!(count);
        } else {
            stats["vault_errors"] = json!(errors);
            stats["available_files"] = json!(count);
        }
        match index::inventory(config, vaults) {
            Ok(mut notes) => {
                stats["db_ok"] = json!(true);
                stats["indexed_count"] = json!(notes.len());
                if errors.is_empty() {
                    let indexed = notes
                        .iter()
                        .filter(|note| {
                            paths
                                .get(&note.vault)
                                .is_some_and(|paths| paths.contains(&note.path))
                        })
                        .count();
                    stats["matched_note_count"] = json!(indexed);
                    stats["unindexed_count"] = json!(count.saturating_sub(indexed));
                    stats["orphaned_embeddings"] = json!(notes.len() - indexed);
                }
                retain_recent(&mut notes);
                stats["last_indexed"] = json!(notes.first().map(|note| &note.indexed_at));
                stats["recent_notes"] = json!(notes);
            }
            Err(error) => stats["db_error"] = json!(error.to_string()),
        }
        *snapshot = errors
            .is_empty()
            .then(|| (current, Instant::now(), stats.clone()));
        stats
    }
}

fn operation_error(error: io::Error) -> Reply {
    let status = if error.kind() == io::ErrorKind::WouldBlock {
        409
    } else {
        500
    };
    reply(status, json!({"ok":false,"message":error.to_string()}))
}

fn local_ollama(url: &str) -> bool {
    let Some(authority) = url
        .strip_prefix("http://")
        .and_then(|url| url.split('/').next())
    else {
        return false;
    };
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, "80"));
    matches!(host, "127.0.0.1" | "localhost" | "[::1]") && port.parse::<u16>().is_ok()
}

fn retain_recent(notes: &mut Vec<index::IndexedNote>) {
    const LIMIT: usize = 20;
    let newest = |a: &index::IndexedNote, b: &index::IndexedNote| {
        b.indexed_at
            .cmp(&a.indexed_at)
            .then_with(|| a.vault.cmp(&b.vault))
            .then_with(|| a.path.cmp(&b.path))
    };
    if notes.len() > LIMIT {
        notes.select_nth_unstable_by(LIMIT, newest);
        notes.truncate(LIMIT);
    }
    notes.sort_unstable_by(newest);
}

#[test]
fn dashboard_returns_twenty_newest_in_order() {
    let mut notes = (0..45)
        .map(|i| index::IndexedNote {
            vault: "v".into(),
            path: format!("{i}.md"),
            indexed_at: format!("2026-01-01T00:00:{i:02}Z"),
        })
        .collect();
    retain_recent(&mut notes);
    assert_eq!(notes.len(), 20);
    assert_eq!(notes[0].path, "44.md");
    assert_eq!(notes[19].path, "25.md");
}
