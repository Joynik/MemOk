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

pub fn access(vaults: &Vaults, args: &Value, write: bool) -> io::Result<String> {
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
        if !write && args["history"] == true {
            history.push(event)
        }
    }
    if !write {
        let mut response = json!({"filepath":path,"conflict":current.len()>1,"current":current});
        if args["history"] == true {
            response["history"] = json!(history)
        }
        return Ok(response.to_string());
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
    if (action == Action::Reject && known.is_none())
        || (action != Action::Reject
            && (action == Action::Add || current.len() == 1)
            && known.is_some_and(|s| s.iter().any(|v| v == source)))
    {
        return Ok(json!({"filepath":path,"saved":false}).to_string());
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
    vaults.call(
        "append_content",
        &json!({"filepath":path,"content":content}),
    )?;
    Ok(json!({"filepath":path,"saved":true}).to_string())
}
