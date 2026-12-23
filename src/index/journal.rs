use super::{Vaults, sync_notes};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path};

fn open() -> io::Result<Connection> {
    let db = super::sqlite::open_private(crate::config_path()?.with_file_name("changes.sqlite3"))?;
    db.execute_batch("PRAGMA journal_mode=WAL;
 CREATE TABLE IF NOT EXISTS current(vault TEXT,path TEXT,hash BLOB,PRIMARY KEY(vault,path));
 CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY AUTOINCREMENT,vault TEXT,path TEXT,kind TEXT,stamp TEXT);").map_err(io::Error::other)?;
    Ok(db)
}

pub(super) type Snapshot = BTreeMap<String, [u8; 32]>;
pub(crate) enum Journal {
    Live,
    Pending(Vec<(String, Snapshot)>),
}

impl Journal {
    pub(crate) fn publish(self) -> io::Result<()> {
        if let Self::Pending(snapshots) = self {
            let mut db = open()?;
            for (vault, hashes) in snapshots {
                record(&mut db, &vault, hashes).map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    pub(super) fn tracked_notes(
        &mut self,
        vaults: &Vaults,
        root: &Path,
        previous: bool,
        mut write: impl FnMut(&str, &str, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let hashes = scan(vaults, root, previous, |path, body, hash| {
            write(path, &body, &hash)
        })?;
        self.save(root, hashes)
    }

    pub(super) fn save(&mut self, root: &Path, hashes: Snapshot) -> io::Result<()> {
        let vault = root.canonicalize()?.to_string_lossy().into_owned();
        match self {
            Self::Live => record(&mut open()?, &vault, hashes).map_err(io::Error::other),
            Self::Pending(snapshots) => {
                snapshots.push((vault, hashes));
                Ok(())
            }
        }
    }
}

pub(super) fn scan(
    vaults: &Vaults,
    root: &Path,
    previous: bool,
    mut write: impl FnMut(&str, String, [u8; 32]) -> io::Result<()>,
) -> io::Result<Snapshot> {
    let mut hashes = Snapshot::new();
    sync_notes(vaults, root, previous, |path, body| {
        let hash = Sha256::digest(body.as_bytes()).into();
        write(path, body, hash)?;
        hashes.insert(path.to_owned(), hash);
        Ok(())
    })?;
    Ok(hashes)
}

fn record(db: &mut Connection, vault: &str, hashes: Snapshot) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    let mut old = tx
        .prepare("SELECT path,hash FROM current WHERE vault=?")?
        .query_map([vault], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let now = jiff::Timestamp::now().to_string();
    {
        let mut event = tx.prepare("INSERT INTO events(vault,path,kind,stamp) VALUES(?,?,?,?)")?;
        let mut upsert = tx.prepare("INSERT OR REPLACE INTO current VALUES(?,?,?)")?;
        for (path, hash) in hashes {
            let kind = match old.remove(&path) {
                Some(v) if v == hash => continue,
                Some(_) => "updated",
                None => "added",
            };
            upsert.execute(params![vault, path, hash.as_slice()])?;
            event.execute(params![vault, path, kind, now])?;
        }
        for path in old.keys() {
            tx.execute(
                "DELETE FROM current WHERE vault=? AND path=?",
                params![vault, path],
            )?;
            event.execute(params![vault, path, "removed", now])?;
        }
    }
    tx.commit()
}

pub fn changes(vaults: &Vaults, args: &Value) -> io::Result<String> {
    let after = args["after"].as_i64().unwrap_or(0).max(0);
    let limit = args["limit"].as_i64().unwrap_or(50).clamp(1, 500);
    let roots = super::search::selected_roots(vaults, args["vault"].as_str().unwrap_or_default());
    let db = open()?;
    let mut stmt=db.prepare("SELECT id,vault,path,kind,stamp FROM events WHERE id>? AND vault IN (SELECT value FROM json_each(?)) ORDER BY id LIMIT ?").map_err(io::Error::other)?;
    let mut rows=stmt.query_map(params![after,json!(roots).to_string(),limit+1],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"vault":r.get::<_,String>(1)?,"path":r.get::<_,String>(2)?,"kind":r.get::<_,String>(3)?,"time":r.get::<_,String>(4)?}))).and_then(|it|it.collect::<rusqlite::Result<Vec<_>>>()).map_err(io::Error::other)?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows.last().and_then(|r| r["id"].as_i64()).unwrap_or(after);
    Ok(json!({"changes":rows,"next_after":next,"has_more":more}).to_string())
}
