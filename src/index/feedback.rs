//! Explicit local votes reorder candidates only. No raw queries or paths on disk.
use super::{Hit, sqlite};
use crate::{text::fold, vault::Vaults};
use rusqlite::params;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io, path::Path};

type Votes = HashMap<[u8; 32], i8>;
const FILE: &str = "search-feedback.sqlite3";

fn note_id(root: &str, path: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(root)
        .chain_update([0])
        .chain_update(path)
        .finalize()
        .into()
}

pub fn rate(vaults: &Vaults, args: &Value, config: &Path) -> io::Result<String> {
    let query = args["query"]
        .as_str()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| io::Error::other("Missing query"))?;
    let path = args["filepath"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing filepath"))?;
    let (root, relative) = vaults.resolve(path)?;
    let note = note_id(
        &root.canonicalize()?.to_string_lossy(),
        &vaults.label(root, &relative),
    );
    let value = match args["rating"].as_str() {
        Some("up") => 1,
        Some("down") => -1,
        Some("clear") => 0,
        _ => return Err(io::Error::other("Invalid rating")),
    };
    let db = sqlite::open_private(config.with_file_name(FILE))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS votes(q BLOB, note BLOB, value INTEGER, PRIMARY KEY(q,note))",
    )
    .map_err(io::Error::other)?;
    let q = Sha256::digest(fold(query));
    if value == 0 {
        db.execute(
            "DELETE FROM votes WHERE q=? AND note=?",
            params![&q[..], note],
        )
        .map_err(io::Error::other)?;
    } else {
        db.execute(
            "INSERT OR REPLACE INTO votes VALUES(?,?,?)",
            params![&q[..], note, value],
        )
        .map_err(io::Error::other)?;
    }
    Ok("Feedback updated".into())
}

pub(super) fn load(config: &Path, query: &str) -> io::Result<Votes> {
    let path = config.with_file_name(FILE);
    if !path.try_exists()? {
        return Ok(Votes::new());
    }
    let db = sqlite::open_reader(&path)?;
    let mut stmt = db
        .prepare("SELECT note,value FROM votes WHERE q=? ORDER BY rowid DESC LIMIT 100")
        .map_err(io::Error::other)?;
    stmt.query_map([&Sha256::digest(fold(query))[..]], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .map_err(io::Error::other)?
    .collect::<rusqlite::Result<_>>()
    .map_err(io::Error::other)
}

pub(super) fn apply(votes: &Votes, hits: &mut [Hit]) {
    if !votes.is_empty() {
        hits.sort_by_cached_key(|h| {
            std::cmp::Reverse(
                votes
                    .get(&note_id(&h.vault, &h.path))
                    .copied()
                    .unwrap_or_default(),
            )
        });
    }
}
