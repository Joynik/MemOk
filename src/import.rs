//! Import exported conversations, never credentials or a live account.
use crate::vault::Vaults;
use serde_json::Value;
use std::{collections::HashSet, io, path::Path};
use uuid::Uuid;

fn messages(chat: &Value) -> io::Result<Vec<&Value>> {
    if let Some(map) = chat["mapping"].as_object() {
        let mut id = chat["current_node"]
            .as_str()
            .ok_or_else(|| io::Error::other("ChatGPT conversation has no current node"))?;
        let mut seen = HashSet::new();
        let mut history = vec![];
        loop {
            if !seen.insert(id) {
                return Err(io::Error::other("Cycle in ChatGPT conversation"));
            }
            let node = map
                .get(id)
                .ok_or_else(|| io::Error::other("Missing conversation node"))?;
            if node["message"].is_object() {
                history.push(&node["message"])
            }
            match node["parent"].as_str() {
                Some(parent) => id = parent,
                None => break,
            }
        }
        history.reverse();
        Ok(history)
    } else {
        chat["chat_messages"]
            .as_array()
            .or_else(|| chat["messages"].as_array())
            .map(|rows| rows.iter().collect())
            .ok_or_else(|| io::Error::other("Expected ChatGPT or Claude conversation JSON"))
    }
}

fn render(chat: &Value, capture: bool) -> io::Result<Option<(String, String)>> {
    let title = chat["title"]
        .as_str()
        .or_else(|| chat["name"].as_str())
        .unwrap_or("Conversation");
    let mut body = String::new();
    let mut decisions = std::collections::BTreeSet::new();
    for message in messages(chat)? {
        let role = match message["author"]["role"]
            .as_str()
            .or_else(|| message["sender"].as_str())
            .or_else(|| message["role"].as_str())
        {
            Some("user" | "human") => "User",
            Some("assistant") => "Assistant",
            _ => continue,
        };
        if message["metadata"]["is_visually_hidden_from_conversation"] == true {
            continue;
        }
        let content = &message["content"];
        let text = message["text"]
            .as_str()
            .filter(|t| !t.is_empty())
            .or_else(|| content.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                content["parts"]
                    .as_array()
                    .or_else(|| content.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.as_str().or_else(|| part["text"].as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        let text = crate::privacy::public_text(text);
        if text.trim().is_empty() {
            continue;
        }
        body.push_str(&format!("\n## {role}\n\n"));
        let mut fence = crate::text::CodeFence::default();
        for line in text.lines() {
            body.push_str("> ");
            body.push_str(line);
            body.push('\n');
            if capture && role == "User" && !fence.consume(line) {
                let trimmed = line.trim();
                if let Some(value) = ["Decision:", "Решение:", "- [decision] "]
                    .iter()
                    .find_map(|p| trimmed.strip_prefix(p))
                    && !value.trim().is_empty()
                {
                    decisions.insert(value.trim().to_owned());
                }
            }
        }
    }
    if body.is_empty() {
        return Ok(None);
    }
    let key = ["conversation_id", "uuid", "id"]
        .iter()
        .find_map(|key| chat[*key].as_str())
        .unwrap_or(&body);
    let id = Uuid::new_v5(&Uuid::NAMESPACE_URL, key.as_bytes());
    if !decisions.is_empty() {
        body.push_str("\n## Decisions\n");
        for decision in decisions {
            body.push_str(&format!("- [decision] {decision}\n"));
        }
    }
    Ok(Some((
        format!("chat-{id}.md"),
        format!(
            "---\ntype: conversation\n---\n# {}\n{body}",
            if crate::privacy::sensitive(title) {
                "Conversation"
            } else {
                title
            }
            .replace(['\r', '\n'], " ")
        ),
    )))
}

pub fn run(config: &Path, args: &[String]) -> io::Result<()> {
    let [file, flag, folder, rest @ ..] = args else {
        return Err(io::Error::other(
            "Use import-chats FILE --into FOLDER [--capture-decisions] [--dry-run]",
        ));
    };
    let dry = rest.iter().any(|v| v == "--dry-run");
    let capture = rest.iter().any(|v| v == "--capture-decisions");
    if flag != "--into"
        || rest.len() != usize::from(dry) + usize::from(capture)
        || folder.trim().is_empty()
    {
        return Err(io::Error::other(
            "Use import-chats FILE --into FOLDER [--capture-decisions] [--dry-run]",
        ));
    }
    let vaults: Vaults =
        toml::from_str(&std::fs::read_to_string(config)?).map_err(io::Error::other)?;
    let value: Value = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(file)?))
        .map_err(io::Error::other)?;
    let chats = value
        .as_array()
        .map_or(std::slice::from_ref(&value), Vec::as_slice);
    let mut added = 0;
    let mut skipped = 0;
    let mut seen = HashSet::new();
    for chat in chats {
        if let Some((name, content)) = render(chat, capture)?
            && seen.insert(name.clone())
            && vaults.import_new(&format!("{folder}/{name}"), &content, dry)?
        {
            added += 1
        } else {
            skipped += 1
        }
    }
    println!(
        "{} {added} conversations, skipped {skipped}",
        if !dry { "Imported" } else { "Would import" }
    );
    Ok(())
}

#[test]
fn capture_only_marked_user_decisions_without_secrets() {
    let chat = serde_json::json!({"chat_messages":[
        {"sender":"human","text":"Decision: local storage\nDecision: local storage\nDecision: password=unsafe\n<private>secret note</private>\n```\nDecision: example\n```"},
        {"sender":"assistant","text":"Decision: cloud storage"}]});
    let (_, body) = render(&chat, true).unwrap().unwrap();
    assert_eq!(body.matches("- [decision]").count(), 1);
    assert!(body.contains("- [decision] local storage"));
    assert!(!body.contains("unsafe") && !body.contains("secret note"));
    assert!(
        !render(&chat, false)
            .unwrap()
            .unwrap()
            .1
            .contains("## Decisions")
    );
}
