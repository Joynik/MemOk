use super::{
    GraphNote, GraphNotes, Hit, IndexedNote, Search, Settings, SyncReport, passages, sync_vaults,
};
use crate::{ollama, vault::Vaults};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension,
    auto_extension::{RawAutoExtension, register_auto_extension},
    params,
};

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
};

pub fn path(settings: &Settings) -> io::Result<PathBuf> {
    let name = settings.sqlite_name.as_deref().unwrap_or("memok");
    if ["changes", "embeddings"]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
        || name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(io::Error::other("Invalid SQLite index name"));
    }
    Ok(crate::config_path()?.with_file_name(format!("{name}.sqlite3")))
}

pub(crate) fn create_private(file: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    Ok(())
}

// SQLite NOFOLLOW also rejects symlinks in parent components (e.g. /var on macOS).
// Resolve the configuration directory, leaving the database itself protected.
fn open_file(file: &std::path::Path, flags: OpenFlags) -> io::Result<Connection> {
    let parent = file
        .parent()
        .ok_or_else(|| io::Error::other("Missing SQLite directory"))?
        .canonicalize()?;
    let name = file
        .file_name()
        .ok_or_else(|| io::Error::other("Missing SQLite filename"))?;
    Connection::open_with_flags(parent.join(name), flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(io::Error::other)
}

pub(crate) fn open_reader(file: &std::path::Path) -> io::Result<Connection> {
    open_file(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub(crate) fn open_private(file: PathBuf) -> io::Result<Connection> {
    match create_private(&file) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    open_file(&file, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub fn check_profile(settings: &Settings, model: &str) -> io::Result<()> {
    let file = path(settings)?;
    if !file.try_exists()? {
        return Ok(());
    }
    let db = open_reader(&file)?;
    if db
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(io::Error::other)?
        == 0
    {
        return Ok(());
    }
    let stored = db
        .query_row("SELECT model FROM profile WHERE id=1", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()
        .map_err(io::Error::other)?;
    if stored.as_deref().is_some_and(|active| active != model) {
        return Err(io::Error::other(
            "Existing SQLite index uses another model. Run memok migrate --embedding-model MODEL instead.",
        ));
    }
    Ok(())
}

fn register() -> io::Result<()> {
    // SAFETY: sqlite-vec exports the SQLite extension ABI but declares an untyped
    // entry point in its Rust bindings. The statically linked code lives for the process.
    unsafe {
        register_auto_extension(std::mem::transmute::<*const (), RawAutoExtension>(
            sqlite_vec::sqlite3_vec_init as *const (),
        ))
    }
    .map_err(io::Error::other)
}
pub fn check() -> io::Result<String> {
    register()?;
    Connection::open_in_memory()
        .and_then(|db| db.query_row("SELECT vec_version()", [], |row| row.get(0)))
        .map_err(io::Error::other)
}
pub struct Store(Connection);
#[path = "sqlite_links.rs"]
mod links;

struct PendingNote {
    path: String,
    body: String,
    hash: [u8; 32],
}

impl Store {
    pub fn connect(settings: &Settings) -> io::Result<Self> {
        register()?;
        let file = path(settings)?;
        let db = open_private(file)?;
        db.execute_batch("PRAGMA foreign_keys=ON;")
            .map_err(io::Error::other)?;
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        if version == 1 {
            links::ensure(&db)?;
            return Ok(Self(db));
        }
        if version != 0 {
            return Err(io::Error::other("Unsupported SQLite index version"));
        }
        db.execute_batch(include_str!("sqlite.sql"))
            .map_err(io::Error::other)?;
        links::ensure(&db)?;
        Ok(Self(db))
    }

    fn verify(&self, settings: &ollama::Settings, dim: usize) -> io::Result<()> {
        let valid: bool = self
            .0
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profile WHERE model=? AND dim=?)",
                params![settings.model, dim as i64],
                |r| r.get(0),
            )
            .map_err(io::Error::other)?;
        if !valid
            || (ollama::uses_ollama(&settings.model)
                && self
                    .0
                    .query_row("SELECT signature FROM vector_origin WHERE id=1", [], |r| {
                        r.get::<_, String>(0)
                    })
                    .ok()
                    .as_deref()
                    != Some(&settings.profile(dim)))
        {
            return Err(io::Error::other(
                "SQLite embedding profile mismatch. Run memok migrate.",
            ));
        }
        Ok(())
    }

    pub fn sync(
        &mut self,
        vaults: &Vaults,
        settings: &ollama::Settings,
        force: bool,
        dim: usize,
        journal: &mut super::Journal,
    ) -> io::Result<SyncReport> {
        self.0
            .execute(
                "INSERT OR IGNORE INTO profile VALUES(1,?,?)",
                params![settings.model, dim as i64],
            )
            .map_err(io::Error::other)?;
        self.0.execute_batch("CREATE TABLE IF NOT EXISTS vector_origin(id INTEGER PRIMARY KEY,signature TEXT NOT NULL)").map_err(io::Error::other)?;
        self.0.execute("INSERT OR IGNORE INTO vector_origin SELECT 1,? WHERE NOT EXISTS (SELECT 1 FROM notes)",[settings.profile(dim)]).map_err(io::Error::other)?;
        self.verify(settings, dim)?;
        let mut encoder = super::encoder::Encoder::new(settings, dim, force);
        Ok(sync_vaults(vaults, |root, vault, changed| {
            let mut existing = self
                .0
                .prepare("SELECT path,hash FROM notes WHERE vault=?")
                .and_then(|mut stmt| {
                    stmt.query_map([vault], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                    })?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()
                })
                .map_err(io::Error::other)?;
            // Migrations isolate remote requests. Live updates batch short notes.
            let limit = if ollama::uses_ollama(&settings.model)
                && matches!(journal, super::Journal::Pending(_))
            {
                1
            } else {
                super::PASSAGE_BATCH
            };
            let mut pending = Vec::with_capacity(limit);
            let mut bytes = 0;
            let mut failures = Vec::new();
            let mut flush = |notes: &mut Vec<PendingNote>| {
                if notes.is_empty() {
                    return;
                }
                let mut write = |batch: &[PendingNote]| {
                    self.write_notes(vault, batch, (dim != 0).then_some(&mut encoder))?;
                    *changed += batch.len();
                    Ok::<_, io::Error>(())
                };
                if let Err(error) = write(notes) {
                    // Only retry row constraints. A full disk or unavailable model
                    // affects the entire batch, not just the last path scanned.
                    let constraint = error
                        .get_ref()
                        .and_then(|e| e.downcast_ref::<rusqlite::Error>())
                        .and_then(rusqlite::Error::sqlite_error_code)
                        == Some(rusqlite::ErrorCode::ConstraintViolation);
                    if notes.len() == 1 {
                        failures.push(format!("{}: {error}", notes[0].path));
                    } else if constraint || ollama::uses_ollama(&settings.model) {
                        for note in notes.iter() {
                            if let Err(error) = write(std::slice::from_ref(note)) {
                                failures.push(format!("{}: {error}", note.path));
                            }
                        }
                    } else {
                        failures.push(format!(
                            "Batch of {} notes starting at {}: {error}",
                            notes.len(),
                            notes[0].path
                        ));
                    }
                }
                notes.clear();
            };
            let hashes = super::journal::scan(
                vaults,
                root,
                !existing.is_empty(),
                force,
                |path, body, hash| {
                    if existing.remove(path).as_deref() == Some(hash.as_slice()) && !force {
                        return Ok(());
                    }
                    let body = body.load()?;
                    const BYTE_LIMIT: usize = 64 * 1024;
                    if !pending.is_empty() && bytes + body.len() > BYTE_LIMIT {
                        flush(&mut pending);
                        bytes = 0;
                    }
                    bytes += body.len();
                    pending.push(PendingNote {
                        path: path.into(),
                        body,
                        hash,
                    });
                    if pending.len() >= limit || bytes >= BYTE_LIMIT {
                        bytes = 0;
                        flush(&mut pending);
                    }
                    Ok(())
                },
            );
            flush(&mut pending);
            // Do not let a failed tail batch hide earlier scan or write errors.
            if !failures.is_empty() {
                if let Err(error) = hashes {
                    failures.push(error.to_string());
                }
                return Err(io::Error::other(failures.join("\n")));
            }
            let hashes = hashes?;
            if !existing.is_empty() {
                self.remove(existing.keys().map(|path| (vault, path.as_str())))?;
            }
            journal.save(root, hashes)
        }))
    }

    fn write_notes(
        &mut self,
        vault: &str,
        notes: &[PendingNote],
        mut encoder: Option<&mut super::encoder::Encoder<'_>>,
    ) -> io::Result<()> {
        let tx = self.0.transaction().map_err(io::Error::other)?;
        {
            let mut add_note = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO notes(vault,path,hash,graph,indexed_at,context)
            VALUES(?,?,?,?,?,?) RETURNING id",
                )
                .map_err(io::Error::other)?;
            let mut add_part = tx
                .prepare_cached("INSERT INTO parts(note,body,embedding) VALUES(?,?,?)")
                .map_err(io::Error::other)?;
            let mut ids = Vec::with_capacity(notes.len());
            let stamp = jiff::Timestamp::now().to_string();
            for note in notes {
                let data = GraphNote::from(note.body.as_str());
                let graph = serde_json::to_string(&data).map_err(io::Error::other)?;
                let id: i64 = add_note
                    .query_row(
                        params![
                            vault,
                            note.path,
                            note.hash.as_slice(),
                            graph,
                            stamp,
                            data.context_text(&note.path)
                        ],
                        |row| row.get(0),
                    )
                    .map_err(io::Error::other)?;
                links::insert(&tx, id, vault, &note.path, &data)?;
                ids.push(id);
            }
            // Keep only one vector batch alive even for a multi-megabyte note.
            let mut parts = ids.into_iter().zip(notes).flat_map(|(id, note)| {
                passages(&note.body).into_iter().map(move |body| (id, body))
            });
            loop {
                let batch: Vec<_> = parts.by_ref().take(super::PASSAGE_BATCH).collect();
                if batch.is_empty() {
                    break;
                }
                let vectors = if let Some(model) = encoder.as_mut() {
                    Some(model.encode(&batch.iter().map(|(_, text)| *text).collect::<Vec<_>>())?)
                } else {
                    None
                };
                for (i, (id, body)) in batch.into_iter().enumerate() {
                    let bytes = vectors.as_ref().map(|v| blob(&v[i]));
                    add_part
                        .execute(params![id, body, bytes])
                        .map_err(io::Error::other)?;
                }
            }
        }
        tx.commit().map_err(io::Error::other)
    }

    fn remove<'a>(&mut self, keys: impl Iterator<Item = (&'a str, &'a str)>) -> io::Result<usize> {
        let tx = self.0.transaction().map_err(io::Error::other)?;
        let mut count = 0;
        {
            let mut stmt = tx
                .prepare_cached("DELETE FROM notes WHERE vault=? AND path=?")
                .map_err(io::Error::other)?;
            for key in keys {
                count += stmt.execute(key).map_err(io::Error::other)?;
            }
        }
        tx.commit().map_err(io::Error::other)?;
        Ok(count)
    }
    pub fn prune(&mut self, paths: &BTreeMap<String, BTreeSet<String>>) -> io::Result<usize> {
        let notes = self.inventory()?;
        self.remove(
            notes
                .iter()
                .filter(|n| {
                    paths
                        .get(&n.vault)
                        .is_some_and(|set| !set.contains(&n.path))
                })
                .map(|n| (n.vault.as_str(), n.path.as_str())),
        )
    }
    pub fn note_count(&self) -> io::Result<usize> {
        let count: i64 = self
            .0
            .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        usize::try_from(count).map_err(io::Error::other)
    }

    pub fn inventory(&self) -> io::Result<Vec<IndexedNote>> {
        self.0
            .prepare("SELECT vault,path,indexed_at FROM notes")
            .and_then(|mut stmt| {
                stmt.query_map([], |r| {
                    Ok(IndexedNote {
                        vault: r.get(0)?,
                        path: r.get(1)?,
                        indexed_at: r.get(2)?,
                    })
                })?
                .collect()
            })
            .map_err(io::Error::other)
    }
    pub(super) fn permalinks(&self, roots: &[String], link: &str) -> io::Result<Vec<String>> {
        let mut stmt = self
            .0
            .prepare(
                r#"SELECT path FROM notes
            WHERE vault IN (SELECT value FROM json_each(?1))
              AND instr(graph,'"permalink":')>0
              AND json_extract(graph,'$.knowledge.fields.permalink')=?2 LIMIT 2"#,
            )
            .map_err(io::Error::other)?;
        stmt.query_map(params![serde_json::to_string(roots)?, link], |row| {
            row.get(0)
        })
        .map_err(io::Error::other)?
        .collect::<rusqlite::Result<_>>()
        .map_err(io::Error::other)
    }

    pub fn graph_note(&self, vault: &str, path: &str) -> io::Result<GraphNote> {
        let graph: String = self
            .0
            .query_row(
                "SELECT graph FROM notes WHERE vault=? AND path=?",
                [vault, path],
                |row| row.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    io::Error::other("No indexed note for this path and vault")
                }
                other => io::Error::other(other),
            })?;
        serde_json::from_str(&graph).map_err(io::Error::other)
    }

    pub fn graph_notes(&self) -> io::Result<GraphNotes> {
        let mut stmt = self
            .0
            .prepare("SELECT vault,path,graph FROM notes")
            .map_err(io::Error::other)?;
        let rows = stmt
            .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get::<_, String>(2)?)))
            .map_err(io::Error::other)?;
        rows.map(|row| {
            let (key, text) = row.map_err(io::Error::other)?;
            Ok((key, serde_json::from_str(&text).map_err(io::Error::other)?))
        })
        .collect()
    }

    pub fn visit_context(
        &self,
        roots: &[String],
        query: &str,
        mut visit: impl FnMut(&str, GraphNote) -> io::Result<bool>,
    ) -> io::Result<()> {
        let vaults = serde_json::to_string(roots).map_err(io::Error::other)?;
        let mut stmt = self
            .0
            .prepare(
                "SELECT path,graph FROM notes WHERE vault IN (SELECT value FROM json_each(?1))
             AND (?2='' OR instr(context,?2)>0) ORDER BY vault,path",
            )
            .map_err(io::Error::other)?;
        let rows = stmt
            .query_map([&vaults, query], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(io::Error::other)?;
        for row in rows {
            let (path, graph) = row.map_err(io::Error::other)?;
            if !visit(
                &path,
                serde_json::from_str(&graph).map_err(io::Error::other)?,
            )? {
                break;
            }
        }
        Ok(())
    }

    pub fn search_hits(
        &self,
        settings: &ollama::Settings,
        search: &Search<'_>,
    ) -> io::Result<Vec<Hit>> {
        let tokens = if search.mode == "semantic" {
            Vec::new()
        } else {
            super::search::lexical_terms(search.query, search.mode == "hybrid")
        };
        let operator = if super::search::require_all_terms(&settings.model, search.mode) {
            " AND "
        } else {
            " OR "
        };
        let weight = if search.mode == "hybrid" {
            super::search::lexical_weight(&settings.model, tokens.len())
        } else {
            0.0
        };
        let terms = tokens
            .into_iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(operator);
        let roots = serde_json::to_string(&search.roots).map_err(io::Error::other)?;
        let vector = if search.mode == "keyword" {
            None
        } else {
            let populated:bool=self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM notes WHERE vault IN (SELECT value FROM json_each(?)))",
                [&roots],|row|row.get(0)
            ).map_err(io::Error::other)?;
            if !populated {
                return Ok(Vec::new());
            }
            let vectors = ollama::Ollama::new(settings).embed(&[search.query], true)?;
            self.verify(settings, vectors[0].len())?;
            Some(blob(&vectors[0]))
        };
        // Aggregate by note before limiting so long notes do not crowd out other matches.
        let sql = if vector.is_none() {
            "WITH best AS (SELECT p.id,p.note,max(-words.rank) AS score FROM words
 JOIN parts p ON p.id=words.rowid JOIN notes n ON n.id=p.note
 WHERE words MATCH ?1 AND n.vault IN (SELECT value FROM json_each(?4))
 GROUP BY p.note ORDER BY score DESC,p.note LIMIT ?5)
 SELECT n.vault,n.path,p.body,b.score/(b.score+0.000001) FROM best b JOIN notes n ON n.id=b.note JOIN parts p ON p.id=b.id ORDER BY b.score DESC,n.path"
        } else {
            // Scan by note ID so SQLite can aggregate without sorting all embeddings.
            "WITH lexical AS MATERIALIZED (
 SELECT rowid AS part, -rank AS relevance FROM words WHERE words MATCH ?1 AND ?2>0
 ), scored AS (
 SELECT p.id,p.note,
 coalesce(1-vec_distance_cosine(p.embedding,?3),0) AS similarity,
 coalesce(l.relevance/(l.relevance+0.000001),0) AS keyword
 FROM parts p LEFT JOIN lexical l ON p.id=l.part
 WHERE p.note IN (SELECT id FROM notes WHERE vault IN (SELECT value FROM json_each(?4)))
 ), best AS (
 SELECT id,note,max((1-?2)*similarity+?2*keyword) AS score
 FROM scored GROUP BY note ORDER BY score DESC,note LIMIT ?5)
 SELECT n.vault,n.path,p.body,b.score FROM best b JOIN notes n ON n.id=b.note JOIN parts p ON p.id=b.id ORDER BY b.score DESC,n.path"
        };
        self.0
            .prepare(sql)
            .and_then(|mut stmt| {
                stmt.query_map(
                    params![terms, weight, vector, roots, search.limit as i64],
                    |r| {
                        Ok(Hit {
                            vault: r.get(0)?,
                            path: r.get(1)?,
                            preview: r.get(2)?,
                            score: r.get(3)?,
                        })
                    },
                )?
                .collect()
            })
            .map_err(io::Error::other)
    }
}
fn blob(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|v| v.to_ne_bytes()).collect()
}
