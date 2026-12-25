//! Private, machine-local review queue and bounded file revisions.
use crate::{
    memory,
    vault::{Vaults, checksum},
};
use cap_std::{ambient_authority, fs::Dir};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, io, path::Path};

pub fn lock(path: &Path) -> io::Result<fs::File> {
    let guard = fs::File::options()
        .create(true)
        .append(true)
        .open(path.with_file_name("write.lock"))?;
    guard.lock()?;
    Ok(guard)
}

fn db() -> io::Result<Connection> {
    let db = crate::index::sqlite::open_private(
        crate::config_path()?.with_file_name("review-data.sqlite3"),
    )?;
    db.execute_batch("PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS proposals(id INTEGER PRIMARY KEY AUTOINCREMENT,vault TEXT,stamp TEXT,data TEXT,UNIQUE(vault,data));
        CREATE TABLE IF NOT EXISTS revisions(
           id INTEGER PRIMARY KEY AUTOINCREMENT,vault TEXT,path TEXT,stamp TEXT,actor TEXT,
           operation TEXT,original TEXT,edited TEXT,destination TEXT);").map_err(io::Error::other)?;
    Ok(db)
}

fn primary(v: &Vaults) -> io::Result<String> {
    Ok(v.roots()
        .first()
        .ok_or_else(|| io::Error::other("Missing vault"))?
        .canonicalize()?
        .display()
        .to_string())
}

fn duplicate(current: &Value, data: &Value) -> bool {
    current[data["value"].as_str().unwrap_or_default()]
        .as_array()
        .is_some_and(|sources| sources.contains(&data["source"]))
}

fn conflict(current: &Value, data: &Value) -> bool {
    current
        .as_object()
        .is_some_and(|m| m.keys().any(|k| k != &data["value"]))
}

pub fn propose(v: &Vaults, args: &Value, auto: bool) -> io::Result<Value> {
    let data = memory::proposal(args)?;
    let state = memory::read(v, &data)?;
    let current = &state["current"];
    let conflict = conflict(current, &data);
    if duplicate(current, &data) {
        return Ok(json!({"duplicate":true,"conflict":conflict}));
    }
    if auto && !conflict {
        return Ok(serde_json::from_str(&memory::access(v, &data, true)?)?);
    }
    let vault = primary(v)?;
    let conn = db()?;
    let id: i64 = conn
        .query_row(
            "INSERT INTO proposals(vault,stamp,data) VALUES(?,?,?)
         ON CONFLICT(vault,data) DO UPDATE SET data=excluded.data RETURNING id",
            params![vault, jiff::Timestamp::now().to_string(), data.to_string()],
            |r| r.get(0),
        )
        .map_err(io::Error::other)?;
    Ok(json!({"id":id,"conflict":conflict,"current":current,"revision":state["revision"]}))
}

pub fn proposals(v: &Vaults) -> io::Result<Value> {
    let conn = db()?;
    let mut q = conn
        .prepare("SELECT id,stamp,data FROM proposals WHERE vault=? ORDER BY id")
        .map_err(io::Error::other)?;
    let mut items = vec![];
    let rows = q
        .query_map([primary(v)?], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(io::Error::other)?;
    for row in rows {
        let (id, time, data) = row.map_err(io::Error::other)?;
        let mut item = match serde_json::from_str::<Value>(&data) {
            Ok(value) if value.is_object() => value,
            _ => {
                items.push(json!({"id":id,"time":time,"error":format!("Invalid proposal #{id}")}));
                continue;
            }
        };
        match memory::read(v, &item) {
            Ok(mut state) => {
                if duplicate(&state["current"], &item) {
                    continue;
                }
                item["conflict"] = json!(conflict(&state["current"], &item));
                item["current"] = state["current"].take();
                item["revision"] = state["revision"].take();
            }
            Err(error) => {
                item["error"] = json!(format!(
                    "{}/{}/{}/{}.md: {error}",
                    memory::DIRECTORY,
                    item["scope"].as_str().unwrap_or_default(),
                    item["owner"].as_str().unwrap_or_default(),
                    item["key"].as_str().unwrap_or_default()
                ))
            }
        }
        item["id"] = json!(id);
        item["time"] = json!(time);
        items.push(item);
    }
    Ok(Value::Array(items))
}

pub fn resolve(v: &Vaults, args: &Value) -> io::Result<Value> {
    let conn = db()?;
    let vault = primary(v)?;
    let id = id(args)?;
    let raw: String = conn
        .query_row(
            "SELECT data FROM proposals WHERE id=? AND vault=?",
            params![id, vault],
            |r| r.get(0),
        )
        .map_err(|e| {
            if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                memory::changed()
            } else {
                io::Error::other(e)
            }
        })?;
    let mut data: Value = serde_json::from_str(&raw)?;
    if args["decision"] == "correct" && !args["revision"].is_string() {
        return Err(io::Error::other(
            "Pass the revision from list_proposals to replace alternatives",
        ));
    }
    if let Some(revision) = args.get("revision") {
        data["revision"] = revision.clone();
    }
    match args["decision"].as_str() {
        Some("accept" | "correct") => {
            if args["decision"] == "correct" {
                data["action"] = json!("correct")
            }
            memory::access(v, &data, true)?;
        }
        Some("reject") => {
            if let Some(revision) = args.get("revision")
                && memory::read(v, &data)?["revision"] != *revision
            {
                return Err(memory::changed());
            }
        }
        _ => return Err(io::Error::other("Choose accept, correct or reject")),
    }
    conn.execute(
        "DELETE FROM proposals WHERE id=? AND vault=?",
        params![id, vault],
    )
    .map_err(io::Error::other)?;
    Ok(json!({"resolved":id}))
}

fn id(args: &Value) -> io::Result<i64> {
    args["id"]
        .as_i64()
        .ok_or_else(|| io::Error::other("Missing id"))
}

fn content(dir: &Dir, path: &Path) -> io::Result<Option<String>> {
    match dir.symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.len() > 128 * 1024 * 1024 => {
            Err(io::Error::other("Note exceeds revision storage limit"))
        }
        Ok(m) if m.is_file() => dir.read_to_string(path).map(Some),
        Ok(_) => Err(io::Error::other("Expected a regular file")),
        Err(e) => Err(e),
    }
}

fn safe(text: &str) -> bool {
    !crate::privacy::sensitive(text)
}

// Commit the previous contents before touching the file. If the process stops
// between operations, the durable original remains recoverable.
pub fn change(v: &Vaults, name: &str, args: &Value, actor: &str) -> io::Result<String> {
    let input = args["filepath"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing filepath"))?;
    let (root, path) = v.resolve_write(input)?;
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let original = content(&dir, &path)?;
    let mut checked = json!({"create_only":args["create_only"]==true});
    if let Some(expected) = args.get("expected_checksum") {
        checked["expected_checksum"] = expected.clone();
    }
    let before = original.as_deref().filter(|s| safe(s));
    if let Some(body) = original.as_ref() {
        if before.is_none() && name != "move_note" {
            return Err(io::Error::other(
                "This note has hidden content. Edit it in your local editor.",
            ));
        }
        if checked.get("expected_checksum").is_none() {
            checked["expected_checksum"] = json!(checksum(body.as_bytes()))
        }
    } else {
        checked["create_only"] = json!(true)
    }
    let conn = db()?;
    let vault = root.canonicalize()?.display().to_string();
    let stamp = jiff::Timestamp::now();
    if before.is_some_and(|s| s.len() > 128 * 1024 * 1024) {
        return Err(io::Error::other("Note exceeds revision storage limit"));
    }
    conn.execute(
        "INSERT INTO revisions(vault,path,stamp,actor,operation,original,destination) VALUES(?,?,?,?,?,?,?)",
        params![
            vault,
            path.to_string_lossy(),
            stamp.to_string(),
            actor,
            name,
            before,
            if name=="move_note"{args["destination"].as_str()}else{None}
        ],
    )
    .map_err(io::Error::other)?;
    drop(original);
    let id = conn.last_insert_rowid();
    let result = if name == "restore" {
        let body = args["content"]
            .as_str()
            .ok_or_else(|| io::Error::other("Missing revision"))?;
        crate::vault::replace_checked(&dir, &path, &checked, |file| {
            use std::io::Write;
            file.write_all(body.as_bytes())
        })
        .map(|_| "Restored".into())
    } else {
        v.call_checked(name, args, &checked)
    };
    if result.is_err() {
        conn.execute("DELETE FROM revisions WHERE id=?", [id])
            .map_err(io::Error::other)?;
    } else {
        let edited = if name == "move_note"
            || dir
                .symlink_metadata(&path)
                .is_ok_and(|m| m.len() > 8 * 1024 * 1024)
        {
            None
        } else {
            content(&dir, &path)
                .ok()
                .flatten()
                .filter(|s| s.len() <= 8 * 1024 * 1024 && safe(s))
        };
        let cutoff = stamp.as_second() - 30 * 86400;
        // octet_length reads SQLite's stored byte length without fetching the text.
        let cleanup=conn.execute("UPDATE revisions SET edited=? WHERE id=?",params![edited,id])
            .and_then(|_|conn.execute(
                "DELETE FROM revisions WHERE id<>?1 AND (unixepoch(stamp)<?2 OR id IN (
                 SELECT id FROM (
                   SELECT id,sum(coalesce(octet_length(original),0)+coalesce(octet_length(edited),0))
                     OVER(ORDER BY id DESC) bytes FROM revisions
                 ) WHERE bytes>268435456))",params![id,cutoff]));
        if let Err(e) = cleanup {
            eprintln!("memok: revision cleanup failed: {e}")
        }
    }
    result
}

pub fn history(v: &Vaults, args: &Value) -> io::Result<Value> {
    let roots = crate::index::active_roots(v);
    let conn = db()?;
    let mut stmt = conn
        .prepare(
            "SELECT id,vault,path,stamp,actor,operation,original IS NOT NULL,destination
         FROM revisions WHERE vault IN (SELECT value FROM json_each(?))
         AND id<? AND (?3='' OR instr(path,?3)>0) ORDER BY id DESC LIMIT 101",
        )
        .map_err(io::Error::other)?;
    let before = args["before"].as_i64().unwrap_or(i64::MAX);
    let filter = args["path"].as_str().unwrap_or_default();
    let roots = serde_json::to_string(&roots)?;
    let mut rows = stmt
        .query_map(params![roots, before, filter], |r| {
            Ok(json!({
                "id":r.get::<_,i64>(0)?,
                "vault":r.get::<_,String>(1)?,
                "path":r.get::<_,String>(2)?,
                "time":r.get::<_,String>(3)?,
                "actor":r.get::<_,String>(4)?,
                "operation":r.get::<_,String>(5)?,
                "restorable":r.get::<_,bool>(6)?,
                "destination":r.get::<_,Option<String>>(7)?
            }))
        })
        .and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(io::Error::other)?;
    let has_more = rows.len() > 100;
    rows.truncate(100);
    if args["paged"] == true {
        let latest: Option<i64> = if before == i64::MAX {
            rows.first().and_then(|row| row["id"].as_i64())
        } else {
            conn.query_row(
                "SELECT max(id) FROM revisions WHERE vault IN (SELECT value FROM json_each(?1))
                AND (?2='' OR instr(path,?2)>0)",
                params![roots, filter],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?
        };
        Ok(json!({"rows":rows,"has_more":has_more,"latest":latest}))
    } else {
        Ok(Value::Array(rows))
    }
}

pub fn revision(v: &Vaults, args: &Value, restore: bool) -> io::Result<Value> {
    let (vault, path, before, after): (String, String, Option<String>, Option<String>) = db()?
        .query_row(
            "SELECT vault,path,original,edited FROM revisions WHERE id=?",
            [id(args)?],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(io::Error::other)?;
    let root = v
        .roots()
        .iter()
        .find(|p| p.canonicalize().is_ok_and(|p| p == Path::new(&vault)))
        .ok_or_else(|| io::Error::other("Vault unavailable"))?;
    let input = format!("{}/{}", Vaults::identifier(root), path);
    let (_, relative) = v.resolve_write(&input)?;
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let current = content(&dir, &relative)?;
    if current.as_ref().is_some_and(|s| !safe(s)) {
        return Err(io::Error::other("Note contains hidden content"));
    }
    let revision = current
        .as_ref()
        .map(|s| checksum(s.as_bytes()))
        .unwrap_or_else(|| "missing".into());
    if !restore {
        let mut response = json!({"revision":revision,"truncated":false});
        for (field, value) in [("before", before), ("after", after), ("current", current)] {
            if let Some(mut text) = value {
                // Bound browser memory for both long lines and many short lines.
                let bytes = text.floor_char_boundary(text.len().min(1024 * 1024));
                let end = text[..bytes]
                    .match_indices('\n')
                    .nth(19999)
                    .map_or(bytes, |(i, _)| i + 1);
                if end < text.len() {
                    text.truncate(end);
                    response["truncated"] = Value::Bool(true);
                }
                response[field] = Value::String(crate::privacy::public_text(text));
            } else {
                response[field] = Value::Null;
            }
        }
        return Ok(response);
    }
    if args["revision"] != revision {
        return Err(io::Error::other("Note changed. Reload the preview."));
    }
    let original = before
        .filter(|s| safe(s))
        .ok_or_else(|| io::Error::other("No restorable revision"))?;
    let mut edit = json!({"filepath":input});
    edit["content"] = Value::String(original);
    if current.is_some() {
        edit["expected_checksum"] = json!(revision)
    } else {
        edit["create_only"] = json!(true)
    }
    drop(current);
    drop(after);
    change(v, "restore", &edit, "Dashboard")?;
    Ok(json!({"restored":path}))
}
