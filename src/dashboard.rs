use crate::{index, migrate, pg_index, vault::Vaults};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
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

struct Dashboard {
    path: PathBuf,
    token: String,
    instance: Uuid,
    port: u16,
    pending: Arc<AtomicBool>,
    ollama: Mutex<Option<Child>>,
    http: ureq::Agent,
    inventory: Mutex<Option<(Option<SystemTime>, Instant, Value)>>,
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
        pending: Arc::new(AtomicBool::new(false)),
        ollama: Mutex::new(None),
        inventory: Mutex::new(None),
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
    while let Ok(request) = server.recv() {
        let response = state.route(&request);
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
    fn route(&self, request: &Request) -> Reply {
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
                self.post(path)
            }
            _ => reply(405, json!({"error":"Method not allowed"})),
        }
    }

    fn load(&self) -> io::Result<(index::Config, Vaults)> {
        let text = fs::read_to_string(&self.path)?;
        Ok((
            toml::from_str(&text).map_err(io::Error::other)?,
            toml::from_str(&text).map_err(io::Error::other)?,
        ))
    }

    fn busy(&self) -> bool {
        self.pending.load(Ordering::Acquire)
            || index::lock(&self.path).is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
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
        let (config, vaults) = match self.load() {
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
                match index::Search::parse(&vaults, &args)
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
        let (config, vaults) = match self.load() {
            Ok(settings) => settings,
            Err(error) => return reply(500, json!({"ok":false,"message":error.to_string()})),
        };
        match path {
            "/api/ollama/start" => {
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
            "/api/prune" => match index::prune(&config, &vaults, &self.path) {
                Ok(deleted) => reply(200, json!({"ok":true,"deleted":deleted})),
                Err(error) => operation_error(error),
            },
            "/api/reindex" | "/api/reindex/full" => {
                if vaults.roots().is_empty() {
                    return reply(400, json!({"ok":false,"message":"No vault configured"}));
                }
                if self.busy() || self.pending.swap(true, Ordering::AcqRel) {
                    return reply(409, json!({"ok":false,"message":"Reindex already running"}));
                }
                let full = path.ends_with("/full");
                let path = self.path.clone();
                let pending = Arc::clone(&self.pending);
                let task = thread::Builder::new()
                    .name("memok-dashboard-index".into())
                    .spawn(move || {
                        let result = if full {
                            migrate::rebuild(&path)
                        } else {
                            index::sync(&config, &vaults, &path, false).map(|_| ())
                        };
                        if let Err(error) = result {
                            eprintln!("memok: dashboard reindex failed: {error}");
                        }
                        pending.store(false, Ordering::Release);
                    });
                if let Err(error) = task {
                    self.pending.store(false, Ordering::Release);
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
        let mut stats = json!({
            "db_ok":false,"db_label":if pg {"PostgreSQL"} else {"Qdrant"},
            "vector_label":if pg {"pgvector"} else {"Embedding model"},
            "embedding_model":config.ollama.model,"can_start_ollama":local_ollama(&config.ollama.url),
            "ollama_ok":false,"model_loaded":false,"indexed_count":0,"vault_file_count":0,
            "unindexed_count":0,"recent_notes":[],"last_indexed":null,"db_size_human":"—",
            "pg_version":"—","pgvector_version":"—","reindex_busy":self.busy()
        });
        if let Ok(models) = self.ollama_models(&config.ollama.url) {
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
        if pg
            && let Ok((version, vector, bytes)) =
                pg_index::Store::connect(&config.index).and_then(|mut store| store.versions())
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
        let config_modified = modified(&self.path);
        let mut snapshot = self
            .inventory
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((key, updated, data)) = snapshot.as_ref()
            && *key == config_modified
            && updated.elapsed() < Duration::from_secs(60)
        {
            return data.clone();
        }
        let mut stats = json!({});
        let paths = index::current_paths(vaults);
        if let Ok(paths) = &paths {
            stats["vault_file_count"] =
                json!(paths.values().map(|paths| paths.len()).sum::<usize>());
        }
        match index::inventory(config) {
            Ok(mut notes) => {
                stats["db_ok"] = json!(true);
                notes.sort_by(|left, right| right.indexed_at.cmp(&left.indexed_at));
                stats["indexed_count"] = json!(notes.len());
                stats["last_indexed"] = json!(notes.first().map(|note| &note.indexed_at));
                if let Ok(paths) = paths {
                    let indexed = notes
                        .iter()
                        .filter(|note| {
                            paths
                                .get(&note.vault)
                                .is_some_and(|paths| paths.contains(&note.path))
                        })
                        .count();
                    stats["matched_note_count"] = json!(indexed);
                    stats["unindexed_count"] = json!(
                        paths
                            .values()
                            .map(|paths| paths.len())
                            .sum::<usize>()
                            .saturating_sub(indexed)
                    );
                    stats["orphaned_embeddings"] = json!(notes.len() - indexed);
                }
                notes.truncate(20);
                stats["recent_notes"] = json!(notes);
            }
            Err(error) => stats["db_error"] = json!(error.to_string()),
        }
        *snapshot = Some((config_modified, Instant::now(), stats.clone()));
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
