//! Bounded, content-addressed cache shared by all index writers.
use crate::ollama::{Ollama, Settings};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::io;

pub(super) struct Encoder<'a> {
    client: Ollama<'a>,
    cache: Option<Connection>,
    profile: Sha256,
    dimension: usize,
    force: bool,
}

fn open() -> io::Result<Connection> {
    let db =
        super::sqlite::open_private(crate::config_path()?.with_file_name("embeddings.sqlite3"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
 CREATE TABLE IF NOT EXISTS vectors(key BLOB PRIMARY KEY, value BLOB NOT NULL);",
    )
    .map_err(io::Error::other)?;
    Ok(db)
}

impl<'a> Encoder<'a> {
    pub fn new(settings: &'a Settings, dimension: usize, force: bool) -> Self {
        let mut profile = Sha256::new();
        profile.update(b"passage-v1");
        for field in [&settings.model, &settings.url] {
            profile.update(field.len().to_le_bytes());
            profile.update(field.as_bytes());
        }
        profile.update(dimension.to_le_bytes());
        let cache = if dimension == 0 {
            None
        } else {
            open()
                .inspect_err(|e| eprintln!("memok: vector cache unavailable: {e}"))
                .ok()
        };
        Self {
            client: Ollama::new(settings),
            cache,
            profile,
            dimension,
            force,
        }
    }

    pub fn encode(&mut self, batch: &[&str]) -> io::Result<Vec<Vec<f32>>> {
        let keys: Vec<[u8; 32]> = batch
            .iter()
            .map(|s| {
                self.profile
                    .clone()
                    .chain_update(s.as_bytes())
                    .finalize()
                    .into()
            })
            .collect();
        let mut out = vec![Vec::new(); batch.len()];
        if !self.force
            && let Some(db) = &self.cache
        {
            let result = (|| -> rusqlite::Result<()> {
                let mut stmt = db.prepare_cached("SELECT value FROM vectors WHERE key=?")?;
                for (key, slot) in keys.iter().zip(&mut out) {
                    if let Some(bytes) = stmt
                        .query_row([key.as_slice()], |row| row.get::<_, Vec<u8>>(0))
                        .optional()?
                        && bytes.len() == 4 * self.dimension
                    {
                        let v: Vec<_> = bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .copied()
                            .map(f32::from_le_bytes)
                            .collect();
                        if v.iter().all(|x| x.is_finite()) {
                            *slot = v
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                eprintln!("memok: skipping vector cache: {e}");
                self.cache = None;
            }
        }
        let mut seen = std::collections::HashMap::new();
        let mut missing = Vec::new();
        let mut copies = Vec::new();
        for (i, v) in out.iter().enumerate() {
            if v.is_empty() {
                let first = *seen.entry(keys[i]).or_insert(i);
                if first == i {
                    missing.push(i)
                } else {
                    copies.push((i, first))
                }
            }
        }
        if missing.is_empty() {
            return Ok(out);
        }
        let inputs: Vec<_> = missing.iter().map(|&i| batch[i]).collect();
        let fresh = self.client.embed_passages(&inputs)?;
        if fresh.len() != missing.len() || fresh.iter().any(|v| v.len() != self.dimension) {
            return Err(io::Error::other(
                "Embedding dimension changed during indexing",
            ));
        }
        for (&i, v) in missing.iter().zip(fresh) {
            out[i] = v
        }
        for (i, first) in copies {
            out[i] = out[first].clone();
        }
        if let Some(db) = &mut self.cache {
            let result = (|| -> rusqlite::Result<()> {
                let tx = db.transaction()?;
                {
                    let mut insert =
                        tx.prepare_cached("INSERT OR REPLACE INTO vectors VALUES(?,?)")?;
                    for &i in &missing {
                        let bytes: Vec<_> = out[i].iter().flat_map(|x| x.to_le_bytes()).collect();
                        insert.execute(params![keys[i].as_slice(), bytes])?;
                    }
                }
                // Limit stored vectors to roughly 256 MiB for the current model.
                let limit = (256 * 1024 * 1024 / (self.dimension * 4 + 64)) as i64;
                tx.execute(
                    "DELETE FROM vectors WHERE rowid <= (SELECT max(rowid) FROM vectors)-?",
                    [limit],
                )?;
                tx.commit()
            })();
            if let Err(e) = result {
                eprintln!("memok: vector cache write failed: {e}");
                self.cache = None;
            }
        }
        Ok(out)
    }
}
