//! Validate saved indexes against the configured store before activating or retiring them.
use crate::index::{self, Config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};
use toml_edit::{DocumentMut, value};

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    id: String,
    backend: String,
    name: String,
    model: String,
    signature: String,
    time: String,
}

fn name(config: &Config) -> &str {
    let s = &config.index;
    match s.backend.as_str() {
        "sqlite" => s.sqlite_name.as_deref().unwrap_or("memok"),
        "postgres" => &s.postgres_schema,
        _ => &s.qdrant_collection,
    }
}
fn server(config: &Config) -> &str {
    match config.index.backend.as_str() {
        "postgres" => config.index.postgres_url.as_deref().unwrap_or_default(),
        "qdrant" => config.index.qdrant_url.trim_end_matches('/'),
        _ => "",
    }
}
fn server_label(config: &Config) -> Option<String> {
    match config.index.backend.as_str() {
        "postgres" => {
            let settings = server(config).parse::<postgres::Config>().ok()?;
            let hosts = settings
                .get_hosts()
                .iter()
                .enumerate()
                .map(|(i, host)| {
                    let port = settings
                        .get_ports()
                        .get(i)
                        .or_else(|| settings.get_ports().first())
                        .copied()
                        .unwrap_or(5432);
                    match host {
                        postgres::config::Host::Tcp(name) => format!("{name}:{port}"),
                        postgres::config::Host::Unix(_) => format!("localhost:{port}"),
                    }
                })
                .collect::<Vec<_>>();
            Some(format!(
                "{}/{}",
                hosts.join(", "),
                settings.get_dbname().unwrap_or_default()
            ))
        }
        "qdrant" => Some(
            server(config)
                .split_once("://")?
                .1
                .split(['/', '?', '#'])
                .next()?
                .rsplit('@')
                .next()?
                .into(),
        ),
        _ => None,
    }
}

fn identity(config: &Config) -> String {
    key(&config.index.backend, server(config), name(config))
}
fn key(backend: &str, endpoint: &str, index_name: &str) -> String {
    let s = json!([backend, endpoint, index_name.to_ascii_lowercase()]);
    crate::hex_digest(&Sha256::digest(s.to_string()))
}

fn archive(path: &Path) -> io::Result<Vec<Saved>> {
    let text = crate::clients::read_config(&path.with_file_name("index-history.json"))?;
    Ok(serde_json::from_str(text.as_deref().unwrap_or("[]"))?)
}
fn save(path: &Path, items: &[Saved]) -> io::Result<()> {
    let file = path.with_file_name("index-history.json");
    let old = crate::clients::read_config(&file)?;
    crate::clients::replace_config(&file, old.as_deref(), &serde_json::to_string_pretty(items)?)
}
pub fn remember(path: &Path, config: &Config) -> io::Result<()> {
    let id = identity(config);
    let mut items = archive(path)?;
    items.retain(|x| x.id != id);
    items.push(Saved {
        id,
        backend: config.index.backend.clone(),
        name: name(config).into(),
        model: config.ollama.model.clone(),
        signature: config.ollama.profile(0),
        time: jiff::Timestamp::now().to_string(),
    });
    save(path, &items)
}
fn draft(original: &str, item: &Saved) -> io::Result<(String, Config)> {
    let mut doc: DocumentMut = original.parse().map_err(io::Error::other)?;
    let key = match item.backend.as_str() {
        "sqlite" => "sqlite_name",
        "qdrant" => "qdrant_collection",
        "postgres" => "postgres_schema",
        _ => return Err(io::Error::other("Unknown backend")),
    };
    doc["index"]["backend"] = value(&item.backend);
    doc["index"][key] = value(&item.name);
    doc["ollama"]["model"] = value(&item.model);
    let text = doc.to_string();
    let config: Config = toml::from_str(&text).map_err(io::Error::other)?;
    config.validate_model()?;
    if identity(&config) != item.id || config.ollama.profile(0) != item.signature {
        return Err(io::Error::other("Storage or embedding endpoint changed"));
    }
    Ok((text, config))
}
fn size(path: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(path) else {
        return 0;
    };
    if m.is_file() {
        return m.len();
    }
    if !m.is_dir() {
        return 0;
    }
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| size(&e.path()))
        .sum()
}
fn sqlite_bytes(path: &Path) -> u64 {
    ["", "-wal", "-shm"]
        .iter()
        .map(|s| {
            size(&path.with_file_name(format!(
                "{}{s}",
                path.file_name().unwrap().to_string_lossy()
            )))
        })
        .sum()
}
fn bytes(c: &Config) -> Option<u64> {
    (c.index.backend == "sqlite")
        .then(|| index::sqlite::path(&c.index).ok().map(|p| sqlite_bytes(&p)))
        .flatten()
}
fn generated(name: &str) -> bool {
    name.strip_prefix("memok_")
        .and_then(|s| s.split_once('_'))
        .is_some_and(|(stamp, pid)| {
            stamp.len() >= 18 && stamp.parse::<u128>().is_ok() && pid.parse::<u32>().is_ok()
        })
}

fn managed(item: &Saved) -> bool {
    generated(&item.name) || (item.backend == "sqlite" && item.name == "memok")
}

fn local_profile(file: &Path) -> io::Result<(String, usize, Option<String>)> {
    if !fs::symlink_metadata(file)?.is_file() {
        return Err(io::Error::other("Invalid index file"));
    }
    let db = index::sqlite::open_reader(file)?;
    let (model, dim) = db
        .query_row(
            "SELECT model,dim FROM profile WHERE id=1
         AND (SELECT user_version FROM pragma_user_version)=1
         AND (SELECT count(*) FROM sqlite_schema
              WHERE type='table' AND name IN ('notes','parts','words'))=3",
            [],
            |r| Ok((r.get(0)?, r.get::<_, u32>(1)? as usize)),
        )
        .map_err(io::Error::other)?;
    let origin = db
        .query_row("SELECT signature FROM vector_origin WHERE id=1", [], |r| {
            r.get(0)
        })
        .ok();
    Ok((model, dim, origin))
}

fn catalog(path: &Path, current: &Config) -> io::Result<Vec<Saved>> {
    let mut entries = archive(path)?;
    let mut seen: std::collections::BTreeSet<_> =
        entries.iter().map(|item| item.id.clone()).collect();
    seen.insert(identity(current));
    for file in fs::read_dir(
        path.parent()
            .ok_or_else(|| io::Error::other("Missing config directory"))?,
    )? {
        let file = file?;
        let filename = file.file_name();
        let Some(name) = filename.to_str().and_then(|n| n.strip_suffix(".sqlite3")) else {
            continue;
        };
        if name != "memok" && !generated(name) {
            continue;
        }
        let id = key("sqlite", "", name);
        if !seen.insert(id.clone()) {
            continue;
        }
        let Ok((model, _, _)) = local_profile(&file.path()) else {
            continue;
        };
        let mut settings = current.ollama.clone();
        settings.model = model.clone();
        let time = jiff::Timestamp::try_from(file.metadata()?.modified()?)
            .map_err(io::Error::other)?
            .to_string();
        entries.push(Saved {
            id,
            backend: "sqlite".into(),
            name: name.into(),
            model,
            time,
            signature: settings.profile(0),
        });
    }
    entries.sort_by(|a, b| a.time.cmp(&b.time));
    Ok(entries)
}

fn local_state(config: &Config) -> io::Result<bool> {
    let file = index::sqlite::path(&config.index)?;
    let (model, dim, origin) = local_profile(&file)?;
    if model != config.ollama.model {
        return Err(io::Error::other("Index profile changed"));
    }
    Ok(!crate::ollama::uses_ollama(&model)
        || origin.as_deref() == Some(&config.ollama.profile(dim)))
}

fn vector_count(file: &Path) -> io::Result<i64> {
    if !file.try_exists()? {
        return Ok(0);
    }
    index::sqlite::open_reader(file)?
        .query_row("SELECT count(*) FROM vectors", [], |row| row.get(0))
        .map_err(io::Error::other)
}

pub fn inventory(path: &Path) -> io::Result<Value> {
    let original = fs::read_to_string(path)?;
    let (current, _) = crate::config::indexed(&original)?;
    let mut previous = vec![];
    let active = identity(&current);
    for item in catalog(path, &current)?
        .into_iter()
        .rev()
        .filter(|x| x.id != active)
    {
        let config = draft(&original, &item).ok().map(|(_, c)| c);
        let bytes = config.as_ref().and_then(bytes);
        let valid = config.as_ref().and_then(|config| {
            if item.backend == "sqlite" {
                local_state(config).ok()
            } else {
                Some(true)
            }
        });
        previous.push(json!({
            "id":item.id,"name":item.name,"backend":item.backend,"model":item.model,
            "server":config.as_ref().and_then(server_label),"time":item.time,"bytes":bytes,"available":valid==Some(true),
            "removable":valid.is_some() && managed(&item)
        }));
    }
    Ok(json!({
        "active":{"name":name(&current),"model":current.ollama.model,
                  "backend":current.index.backend,"server":server_label(&current),"bytes":bytes(&current)},
        "previous":previous,
        "models":size(&path.with_file_name("models")),
        "vector_count":vector_count(&path.with_file_name("embeddings.sqlite3")).ok(),
        "vectors":sqlite_bytes(&path.with_file_name("embeddings.sqlite3")),
        "history":sqlite_bytes(&path.with_file_name("review-data.sqlite3"))
    }))
}

pub fn manage(path: &Path, args: &Value) -> io::Result<Value> {
    let _lock = index::lock(path)?;
    let original = fs::read_to_string(path)?;
    let (current, vaults) = crate::config::indexed(&original)?;
    if args["op"] == "clear_vectors" {
        let cache = path.with_file_name("embeddings.sqlite3");
        if vector_count(&cache)? > 0 {
            index::sqlite::open_private(cache)?
                .execute_batch("DELETE FROM vectors;VACUUM")
                .map_err(io::Error::other)?;
        }
        return inventory(path);
    }
    let mut items = catalog(path, &current)?;
    let active = identity(&current);
    let item = items
        .iter()
        .find(|x| args["id"] == x.id && x.id != active)
        .ok_or_else(|| io::Error::other("Select an inactive index"))?
        .clone();
    let (text, target) = draft(&original, &item)?;
    let settings = &target.index;
    let delete = args["op"] == "delete_index";
    if delete && !managed(&item) {
        return Err(io::Error::other("Only MemOk indexes can be deleted"));
    }
    if fs::read_to_string(path)? != original {
        return Err(io::Error::other("Configuration changed"));
    }
    match settings.backend.as_str() {
        "sqlite" => {
            let file = index::sqlite::path(settings)?;
            if !local_state(&target)? && !delete {
                return Err(io::Error::other("Embedding endpoint changed"));
            }
            if delete {
                let db = index::sqlite::open_private(file.clone())?;
                let busy: i64 = db
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                    .map_err(io::Error::other)?;
                let extra:bool=db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name NOT IN
                    ('notes','parts','profile','vector_origin','note_links','words','words_data',
                     'words_idx','words_docsize','words_config','sqlite_stat1','sqlite_stat4'))",
                    [],|r|r.get(0)
                ).map_err(io::Error::other)?;
                if extra {
                    return Err(io::Error::other("Unrecognized tables in index"));
                }
                if busy != 0 {
                    return Err(io::Error::other("Index is busy"));
                }
                drop(db);
                fs::remove_file(file)?;
            }
        }
        "postgres" => {
            let mut store = index::postgres::Store::connect(settings)?;
            store.verify_saved(&target.ollama)?;
            store.note_count()?;
            if delete {
                store.drop_schema()?
            }
        }
        "qdrant" => {
            let store = index::Qdrant::connect(settings)?;
            store.verify_saved(&target.ollama)?;
            store.note_count()?;
            if delete {
                store.drop_collection()?
            }
        }
        _ => return Err(io::Error::other("Unsupported index")),
    }
    if delete {
        items.retain(|x| x.id != item.id);
        save(path, &items)?;
    } else {
        let _writers = crate::workspace::lock(path)?;
        let paths = index::current_paths(&vaults)?;
        let notes = index::all_notes(&target)?;
        if notes.iter().any(|note| {
            !paths
                .get(&note.vault)
                .is_some_and(|allowed| allowed.contains(&note.path))
        }) {
            return Err(io::Error::other(
                "Index contains excluded or unavailable notes. Run Safe Rebuild.",
            ));
        }
        remember(path, &current)?;
        crate::clients::replace_config(path, Some(&original), &text)?;
        crate::index_worker::State::save(
            path,
            "restored",
            Some("Previous index activated. Refresh to include newer notes.".into()),
        )?;
    }
    inventory(path)
}
