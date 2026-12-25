//! A scoped Markdown ledger. Only explicit corrections retire prior evidence.
use crate::vault::Vaults;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

#[derive(Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Action {
    Add,
    Correct,
    Reject,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    time: String,
    action: Action,
    value: String,
    source: String,
}

pub const DIRECTORY: &str = ".memok-memory";

fn field<'a>(args: &'a Value, key: &str, max: usize) -> io::Result<&'a str> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= max
                && !s.chars().any(char::is_control)
                && !crate::privacy::sensitive(s)
        })
        .ok_or_else(|| io::Error::other(format!("Invalid or sensitive {key}")))
}

fn slug(args: &Value, key: &str) -> io::Result<String> {
    let name = field(args, key, 96)?;
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(io::Error::other(format!(
            "Expected letters, numbers, - or _ in {key}"
        )));
    }
    Ok(name.to_lowercase())
}

pub fn proposal(args: &Value) -> io::Result<Value> {
    Ok(
        json!({"scope":field(args,"scope",16)?,"owner":slug(args,"owner")?,"key":slug(args,"key")?,
        "value":field(args,"value",2048)?,"source":field(args,"source",512)?}),
    )
}

pub fn list(vaults: &Vaults) -> io::Result<Value> {
    use cap_std::{ambient_authority, fs::Dir};
    let root = vaults
        .roots()
        .first()
        .ok_or_else(|| io::Error::other("Missing vault"))?;
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let mut items = Vec::new();
    for scope in ["user", "agent", "project"] {
        let folder = format!("{DIRECTORY}/{scope}");
        let owners = match dir.read_dir(&folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for owner in owners {
            let owner = owner?;
            if !owner.file_type()?.is_dir() {
                continue;
            }
            let name = owner.file_name();
            for file in dir.read_dir(std::path::Path::new(&folder).join(&name))? {
                let file = file?;
                if !file.file_type()?.is_file() {
                    continue;
                }
                let file_name = file.file_name();
                let Some(key) = file_name.to_str().and_then(|s| s.strip_suffix(".md")) else {
                    continue;
                };
                let mut item = json!({"scope":scope,"owner":name.to_string_lossy(),"key":key});
                match read(vaults, &item) {
                    Ok(state) => {
                        let stamp = state["updated"]
                            .as_str()
                            .and_then(|s| s.parse::<jiff::Timestamp>().ok());
                        item["stale"] =
                            json!(stamp.is_some_and(|t| jiff::Timestamp::now().as_second()
                                - t.as_second()
                                > 90 * 86400));
                        item["state"] = state;
                    }
                    Err(e) => {
                        item["error"] =
                            json!(format!("{folder}/{}/{key}.md: {e}", name.to_string_lossy()))
                    }
                }
                items.push(item)
            }
        }
    }
    items.sort_by_cached_key(|i| {
        (
            i["state"]["conflict"] != true,
            i["scope"].to_string(),
            i["owner"].to_string(),
            i["key"].to_string(),
        )
    });
    Ok(Value::Array(items))
}

pub fn access(vaults: &Vaults, args: &Value, write: bool) -> io::Result<String> {
    update(vaults, args, write, false).map(|data| data.to_string())
}

pub fn read(vaults: &Vaults, args: &Value) -> io::Result<Value> {
    update(vaults, args, false, false)
}

pub fn decide(vaults: &Vaults, args: &Value) -> io::Result<Value> {
    update(vaults, args, true, true)
}

pub fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "Memory changed. Refresh the list.",
    )
}

fn update(vaults: &Vaults, args: &Value, write: bool, review: bool) -> io::Result<Value> {
    let scope = field(args, "scope", 16)?;
    if !matches!(scope, "project" | "agent" | "user") {
        return Err(io::Error::other("Unknown scope"));
    }
    let owner = slug(args, "owner")?;
    let key = slug(args, "key")?;
    let root = vaults
        .roots()
        .first()
        .ok_or_else(|| io::Error::other("Missing vault"))?;
    let relative = format!("{DIRECTORY}/{scope}/{owner}/{key}.md");
    let path = if vaults.roots().len() > 1 {
        format!("{}/{relative}", Vaults::identifier(root))
    } else {
        relative
    };
    let body = match vaults.read(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut current = BTreeMap::<String, Vec<String>>::new();
    let mut history = Vec::new();
    let mut count = 0;
    let mut updated = None;
    let revision = crate::vault::checksum(body.as_bytes());
    if (review || (write && args.get("revision").is_some())) && args["revision"] != revision {
        return Err(changed());
    }
    for line in body.lines().filter(|l| !l.trim().is_empty()) {
        let raw = line
            .strip_prefix("- [memory] ")
            .ok_or_else(|| io::Error::other("Unexpected memory file format"))?;
        let event: Entry =
            serde_json::from_str(raw).map_err(|_| io::Error::other("Invalid memory record"))?;
        match event.action {
            Action::Correct => current.retain(|k, _| k == &event.value),
            Action::Reject => {
                current.remove(&event.value);
            }
            Action::Add => {}
        }
        if event.action != Action::Reject {
            let sources = current.entry(event.value.clone()).or_default();
            if !sources.contains(&event.source) {
                sources.push(event.source.clone())
            }
        }
        count += 1;
        if !write && args["history"] != true {
            updated = Some(event.time);
        } else if !write {
            history.push(event)
        }
    }
    if !write {
        let mut response = json!({"filepath":path,"conflict":current.len()>1,"current":current,
            "event_count":count, "updated":updated.as_ref().or_else(|| history.last().map(|e| &e.time)), "revision":revision});
        if args["history"] == true {
            response["history"] = json!(history)
        }
        return Ok(response);
    }
    let value = field(args, "value", 2048)?;
    let source = field(args, "source", 512)?;
    let action = match args.get("action").map(Value::as_str) {
        None | Some(Some("add")) => Action::Add,
        Some(Some("correct")) => Action::Correct,
        Some(Some("reject")) => Action::Reject,
        _ => return Err(io::Error::other("Unknown memory action")),
    };
    let known = current.get(value);
    if review && known.is_none() {
        return Err(changed());
    }
    if (action == Action::Reject && known.is_none())
        || (!review
            && action != Action::Reject
            && (action == Action::Add || current.len() == 1)
            && known.is_some_and(|s| s.iter().any(|v| v == source)))
    {
        return Ok(json!({"filepath":path,"saved":false}));
    }
    let event = Entry {
        time: jiff::Timestamp::now().to_string(),
        value: value.into(),
        source: source.into(),
        action,
    };
    let prefix = if body.is_empty() || body.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let content = format!("{prefix}- [memory] {}\n", serde_json::to_string(&event)?);
    use cap_std::{
        ambient_authority,
        fs::{Dir, OpenOptions},
    };
    use std::io::Write;
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let (_, rel) = vaults.resolve(&path)?;
    let parent = rel
        .parent()
        .ok_or_else(|| io::Error::other("Missing parent"))?;
    dir.create_dir_all(parent)?;
    if dir.canonicalize(parent)? != parent || dir.symlink_metadata(&rel).is_ok_and(|m| !m.is_file())
    {
        return Err(io::Error::other("Invalid memory path"));
    }
    let mut file = dir.open_with(&rel, OpenOptions::new().create(true).append(true))?;
    use cap_std::fs::MetadataExt;
    if file.metadata()?.nlink() != 1 {
        return Err(io::Error::other("Expected an unlinked memory file"));
    }
    file.write_all(content.as_bytes())?;
    file.sync_data()?;
    Ok(json!({"filepath":path,"saved":true}))
}
