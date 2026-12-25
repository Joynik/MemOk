//! Keep both directions searchable without reading every note's JSON.
use super::Store;
use crate::index::graph::{self, GraphNote, GraphNotes, NoteKey};
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub(super) fn insert(
    db: &Connection,
    id: i64,
    vault: &str,
    path: &str,
    note: &GraphNote,
) -> io::Result<()> {
    let mut add = db
        .prepare_cached("INSERT OR IGNORE INTO note_links(note,kind,name) VALUES(?,?,?)")
        .map_err(io::Error::other)?;
    for name in &note.targets {
        add.execute(params![id, 0, name])
            .map_err(io::Error::other)?;
    }
    // Which vaults are active can change independently of the index.
    for (kind, multiple) in [(1, false), (2, true)] {
        for name in graph::names(vault, path, multiple) {
            add.execute(params![id, kind, name])
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

pub(super) fn ensure(db: &Connection) -> io::Result<()> {
    let exists = || {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='note_links')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(io::Error::other)
    };
    if exists()? {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    if !exists()? {
        tx.execute_batch("CREATE TABLE note_links(note INTEGER REFERENCES notes(id) ON DELETE CASCADE,kind INTEGER,name TEXT,PRIMARY KEY(note,kind,name)) WITHOUT ROWID;
            CREATE INDEX by_alias ON note_links(kind,name,note);").map_err(io::Error::other)?;
        let mut stmt = tx
            .prepare("SELECT id,vault,path,graph FROM notes")
            .map_err(io::Error::other)?;
        let mut rows = stmt.query([]).map_err(io::Error::other)?;
        while let Some(r) = rows.next().map_err(io::Error::other)? {
            let text: String = r.get(3).map_err(io::Error::other)?;
            insert(
                &tx,
                r.get(0).map_err(io::Error::other)?,
                &r.get::<_, String>(1).map_err(io::Error::other)?,
                &r.get::<_, String>(2).map_err(io::Error::other)?,
                &serde_json::from_str(&text)?,
            )?;
        }
    }
    tx.commit().map_err(io::Error::other)
}

impl Store {
    pub(in crate::index) fn neighborhood(
        &mut self,
        roots: &[String],
        sources: &[NoteKey],
        hops: usize,
        multiple: bool,
    ) -> io::Result<GraphNotes> {
        let tx = self.0.transaction().map_err(io::Error::other)?;
        let scope = serde_json::to_string(roots)?;
        let mut found = BTreeMap::<i64, BTreeSet<String>>::new();
        let mut frontier = BTreeSet::new();
        let mut lookup = tx
            .prepare("SELECT id FROM notes WHERE vault=? AND path=?")
            .map_err(io::Error::other)?;
        for (vault, path) in sources {
            if roots.contains(vault) {
                let ids = lookup
                    .query_map([vault, path], |r| r.get::<_, i64>(0))
                    .map_err(io::Error::other)?;
                for id in ids {
                    let id = id.map_err(io::Error::other)?;
                    frontier.insert(id);
                    found.entry(id).or_default();
                }
            }
        }
        // Resolve ambiguous basenames against all selected vaults, including
        // notes outside the frontier. Never follow an ambiguous link.
        // CROSS JOIN keeps SQLite on the small frontier before looking up
        // aliases. Otherwise it can scan every alias for each hop.
        let mut edges=tx.prepare("SELECT a.note,b.note,b.name FROM json_each(?1) f
          CROSS JOIN note_links a ON a.note=f.value AND a.kind=?3
          CROSS JOIN note_links b ON b.name=a.name AND b.kind=?2
          CROSS JOIN notes n ON n.id=b.note
          WHERE n.vault IN (SELECT value FROM json_each(?4))
          AND NOT EXISTS (SELECT 1 FROM note_links x JOIN notes z ON z.id=x.note
            WHERE x.kind=?5 AND x.name=a.name AND x.note<>CASE WHEN a.kind=0 THEN b.note ELSE a.note END
            AND z.vault IN (SELECT value FROM json_each(?4)))").map_err(io::Error::other)?;
        let kind = if multiple { 2 } else { 1 };
        for _ in 0..hops {
            if frontier.is_empty() {
                break;
            }
            let ids = serde_json::to_string(&frontier)?;
            frontier.clear();
            for (from, to) in [(0, kind), (kind, 0)] {
                let rows = edges
                    .query_map(params![ids, to, from, scope, kind], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(io::Error::other)?;
                for row in rows {
                    let (a, b, name) = row.map_err(io::Error::other)?;
                    if let std::collections::btree_map::Entry::Vacant(e) = found.entry(b) {
                        e.insert(BTreeSet::new());
                        frontier.insert(b);
                    }
                    found
                        .entry(if from == 0 { a } else { b })
                        .or_default()
                        .insert(name);
                }
            }
        }
        let mut select = tx
            .prepare("SELECT vault,path,graph FROM notes WHERE id=?")
            .map_err(io::Error::other)?;
        let mut notes = GraphNotes::new();
        for (id, targets) in found {
            let (key, body): (NoteKey, String) = select
                .query_row([id], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))
                .map_err(io::Error::other)?;
            let mut note: GraphNote = serde_json::from_str(&body)?;
            note.targets = targets;
            notes.insert(key, note);
        }
        Ok(notes)
    }
}
