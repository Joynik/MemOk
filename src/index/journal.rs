use super::Vaults;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path};

fn open() -> io::Result<Connection> {
    let mut db =
        super::sqlite::open_private(crate::config_path()?.with_file_name("changes.sqlite3"))?;
    db.execute_batch("PRAGMA journal_mode=WAL;
 CREATE TABLE IF NOT EXISTS current(vault TEXT,path TEXT,hash BLOB,PRIMARY KEY(vault,path));
 CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY AUTOINCREMENT,vault TEXT,path TEXT,kind TEXT,stamp TEXT);").map_err(io::Error::other)?;
    if db
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(io::Error::other)?
        == 0
    {
        upgrade_paths(&mut db)?;
    }
    Ok(db)
}

// Version zero stored display labels. A folder can share its vault's name,
// so strip a prefix only when live paths confirm the old layout.
fn upgrade_paths(db: &mut Connection) -> io::Result<()> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    if tx
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(io::Error::other)?
        != 0
    {
        return Ok(());
    }
    let populated = tx
        .query_row("SELECT EXISTS(SELECT 1 FROM current)", [], |r| {
            r.get::<_, bool>(0)
        })
        .map_err(io::Error::other)?;
    if populated {
        let (_, vaults) = crate::config::load(&crate::config_path()?)?;
        for root in vaults.roots() {
            let Ok(canonical) = root.canonicalize() else {
                continue;
            };
            let vault = canonical.to_string_lossy();
            let paths = tx
                .prepare("SELECT path FROM current WHERE vault=? ORDER BY length(path)")
                .and_then(|mut q| {
                    q.query_map([vault.as_ref()], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(io::Error::other)?;
            let Some((prefix, _)) = paths.first().and_then(|p| p.split_once('/')) else {
                continue;
            };
            if prefix != Vaults::identifier(root)
                && root.file_name().and_then(|s| s.to_str()) != Some(prefix)
            {
                continue;
            }
            let label = format!("{prefix}/");
            if !paths.iter().all(|p| p.starts_with(&label)) {
                continue;
            }
            let live: std::collections::BTreeSet<_> = vaults.notes(root).collect();
            if !paths.iter().any(|p| {
                live.contains(Path::new(&p[label.len()..])) && !live.contains(Path::new(p))
            }) {
                continue;
            }
            let mut update = tx
                .prepare("UPDATE current SET path=? WHERE vault=? AND path=?")
                .map_err(io::Error::other)?;
            for path in &paths {
                update
                    .execute(params![&path[label.len()..], vault, path])
                    .map_err(io::Error::other)?;
            }
            tx.execute("UPDATE events SET path=substr(path,length(?1)+1) WHERE vault=?2 AND substr(path,1,length(?1))=?1",params![label,vault]).map_err(io::Error::other)?;
        }
    }
    tx.execute_batch("PRAGMA user_version=1")
        .map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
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

    pub(crate) fn verify(&self, vaults: &Vaults) -> io::Result<()> {
        if let Self::Pending(snapshots) = self {
            for (vault, expected) in snapshots {
                let root = vaults
                    .roots()
                    .iter()
                    .find(|p| p.canonicalize().is_ok_and(|r| r == Path::new(vault)))
                    .ok_or_else(|| io::Error::other("Vault changed during rebuild"))?;
                let actual = scan(vaults, root, false, true, |_, _, _| Ok(()))?;
                if &actual != expected {
                    return Err(io::Error::other(
                        "Notes changed during rebuild. Retry to activate a consistent index.",
                    ));
                }
            }
        }
        Ok(())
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

// The elected worker caches only metadata and digests, never file contents.
// Expire the cache periodically, even on mounts with coarse timestamps.
type Stamp = (u64, u64, u64, i64, i64, i64, i64);
type Entries = BTreeMap<String, (Stamp, [u8; 32])>;
thread_local! {
 static CACHE:std::cell::RefCell<BTreeMap<std::path::PathBuf,(std::time::Instant,Entries)>>=const{std::cell::RefCell::new(BTreeMap::new())};
}

pub(super) struct Body<'a> {
    dir: &'a cap_std::fs::Dir,
    relative: std::path::PathBuf,
    text: Option<String>,
    hash: [u8; 32],
}
impl Body<'_> {
    pub fn load(self) -> io::Result<String> {
        if let Some(s) = self.text {
            return Ok(s);
        }
        let s = crate::vault::decode_note(self.dir.read(&self.relative)?);
        if Sha256::digest(s.as_bytes()).as_slice() != self.hash {
            return Err(io::Error::other("Note changed during scan"));
        }
        Ok(s)
    }
}
pub(super) fn scan(
    vaults: &Vaults,
    root: &Path,
    previous: bool,
    force: bool,
    mut write: impl FnMut(&str, Body<'_>, [u8; 32]) -> io::Result<()>,
) -> io::Result<Snapshot> {
    use cap_std::fs::MetadataExt;
    let dir = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    let key = root.canonicalize()?;
    let (start, old) = CACHE
        .with_borrow_mut(|cache| cache.remove(&key))
        .filter(|(t, _)| !force && t.elapsed().as_secs() < 300)
        .unwrap_or_else(|| (std::time::Instant::now(), Entries::new()));
    let mut next = Entries::new();
    let mut hashes = Snapshot::new();
    super::sync::scan_rows(
        root,
        previous,
        || {
            Ok(vaults.walk_notes(root).map(|entry| {
                let rel = entry?;
                Ok((vaults.label(root, &rel), rel))
            }))
        },
        |path, rel| {
            let m = dir.symlink_metadata(&rel)?;
            if !m.is_file() {
                return Err(io::Error::other("Expected regular note"));
            }
            let stamp = (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            );
            let (text, hash) = if let Some((_, hash)) = old.get(path).filter(|(s, _)| s == &stamp) {
                (None, *hash)
            } else {
                let s = crate::vault::decode_note(dir.read(&rel)?);
                let hash = Sha256::digest(s.as_bytes()).into();
                (Some(s), hash)
            };
            write(
                path,
                Body {
                    dir: &dir,
                    relative: rel,
                    text,
                    hash,
                },
                hash,
            )?;
            if !force {
                next.insert(path.to_owned(), (stamp, hash));
            }
            hashes.insert(relative(vaults, path).to_owned(), hash);
            Ok(())
        },
    )?;
    if !force {
        CACHE.with_borrow_mut(|cache| {
            cache.retain(|_, (t, _)| t.elapsed().as_secs() < 300);
            cache.insert(key, (start, next));
        });
    }
    Ok(hashes)
}

fn relative<'a>(vaults: &Vaults, path: &'a str) -> &'a str {
    if vaults.roots().len() > 1 {
        path.split_once('/').map_or(path, |(_, p)| p)
    } else {
        path
    }
}

pub(super) fn prune(
    vaults: &Vaults,
    paths: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> io::Result<()> {
    let mut db = open()?;
    let tx = db.transaction().map_err(io::Error::other)?;
    let now = jiff::Timestamp::now().to_string();
    for (vault, live) in paths {
        let current = tx
            .prepare("SELECT path FROM current WHERE vault=?")
            .and_then(|mut s| {
                s.query_map([vault], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(io::Error::other)?;
        let rel: std::collections::BTreeSet<_> = live.iter().map(|p| relative(vaults, p)).collect();
        for p in current.into_iter().filter(|p| !rel.contains(p.as_str())) {
            tx.execute(
                "DELETE FROM current WHERE vault=? AND path=?",
                params![vault, p],
            )
            .map_err(io::Error::other)?;
            tx.execute(
                "INSERT INTO events(vault,path,kind,stamp) VALUES(?,?,'removed',?)",
                params![vault, p, now],
            )
            .map_err(io::Error::other)?;
        }
    }
    tx.commit().map_err(io::Error::other)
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
    let labels: BTreeMap<_, _> = vaults
        .roots()
        .iter()
        .filter_map(|root| {
            Some((
                root.canonicalize().ok()?.to_string_lossy().into_owned(),
                root,
            ))
        })
        .collect();
    for row in &mut rows {
        if let Some(root) = row["vault"].as_str().and_then(|s| labels.get(s))
            && let Some(path) = row["path"].as_str()
        {
            row["path"] = json!(vaults.label(root, Path::new(path)));
        }
    }
    let next = rows.last().and_then(|r| r["id"].as_i64()).unwrap_or(after);
    Ok(json!({"changes":rows,"next_after":next,"has_more":more}).to_string())
}
