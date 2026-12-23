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

pub(super) fn open_private(file: PathBuf) -> io::Result<Connection> {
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
    let db = open_file(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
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
            return Ok(Self(db));
        }
        if version != 0 {
            return Err(io::Error::other("Unsupported SQLite index version"));
        }
        db.execute_batch(include_str!("sqlite.sql"))
            .map_err(io::Error::other)?;
        Ok(Self(db))
    }

    fn verify(&self, model: &str, dim: usize) -> io::Result<()> {
        let valid: bool = self
            .0
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profile WHERE model=? AND dim=?)",
                params![model, dim as i64],
                |r| r.get(0),
            )
            .map_err(io::Error::other)?;
        if !valid {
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
        self.verify(&settings.model, dim)?;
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
            journal.tracked_notes(vaults, root, !existing.is_empty(), |path, body, hash| {
                if existing.remove(path).as_deref() == Some(hash) && !force {
                    return Ok(());
                }
                let note = GraphNote::from(body);
                let graph = serde_json::to_string(&note).map_err(io::Error::other)?;
                let tx = self.0.transaction().map_err(io::Error::other)?;
                let id: i64 = tx
                    .query_row(
                        "INSERT OR REPLACE INTO notes(vault,path,hash,graph,indexed_at,context)
                     VALUES(?,?,?,?,?,?) RETURNING id",
                        params![
                            vault,
                            path,
                            hash,
                            graph,
                            jiff::Timestamp::now().to_string(),
                            note.context_text(path)
                        ],
                        |r| r.get(0),
                    )
                    .map_err(io::Error::other)?;
                {
                    let mut insert = tx
                        .prepare_cached("INSERT INTO parts(note,body,embedding) VALUES(?,?,?)")
                        .map_err(io::Error::other)?;
                    for batch in passages(body).chunks(super::PASSAGE_BATCH) {
                        let vectors = if dim == 0 {
                            Vec::new()
                        } else {
                            encoder.encode(batch)?
                        };
                        for (i, text) in batch.iter().enumerate() {
                            let bytes = if dim == 0 {
                                None
                            } else {
                                let vector =
                                    vectors.get(i).filter(|v| v.len() == dim).ok_or_else(|| {
                                        io::Error::other("Embedding dimension changed")
                                    })?;
                                Some(blob(vector))
                            };
                            insert
                                .execute(params![id, text, bytes])
                                .map_err(io::Error::other)?;
                        }
                    }
                }
                tx.commit().map_err(io::Error::other)?;
                *changed += 1;
                Ok(())
            })?;
            if !existing.is_empty() {
                self.remove(existing.keys().map(|path| (vault, path.as_str())))?;
            }
            Ok(())
        }))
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
        let tokens = super::search::lexical_terms(search.query, search.mode == "hybrid");
        let weight = if search.mode == "hybrid" {
            super::search::lexical_weight(&settings.model, tokens.len())
        } else {
            0.0
        };
        let terms = tokens
            .into_iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let roots = serde_json::to_string(&search.roots).map_err(io::Error::other)?;
        let vector = if search.mode == "keyword" {
            None
        } else {
            let populated:bool=self.0.query_row("SELECT EXISTS(SELECT 1 FROM notes WHERE vault IN (SELECT value FROM json_each(?)))",[&roots],|row|row.get(0)).map_err(io::Error::other)?;
            if !populated {
                return Ok(Vec::new());
            }
            let vectors = ollama::Ollama::new(settings).embed(&[search.query], true)?;
            self.verify(&settings.model, vectors[0].len())?;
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
            "WITH lexical AS MATERIALIZED (
 SELECT rowid AS part, -rank AS relevance FROM words WHERE words MATCH ?1 AND ?2>0
 ), scored AS (
 SELECT p.id,p.note,
 coalesce(1-vec_distance_cosine(p.embedding,?3),0) AS similarity,
 coalesce(l.relevance/(l.relevance+0.000001),0) AS keyword
 FROM parts p LEFT JOIN lexical l ON p.id=l.part
 JOIN notes n ON n.id=p.note WHERE n.vault IN (SELECT value FROM json_each(?4))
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
