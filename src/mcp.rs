use crate::{index, index_worker::Worker, vault::Vaults};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn settings(path: &Path) -> io::Result<(Vaults, Option<index::Config>)> {
    crate::config::parse(&std::fs::read_to_string(path)?)
}

pub fn serve(allow_write: bool, mut full: bool, path: &Path) -> io::Result<()> {
    let mut actor = "MCP".to_string();
    let catalog = std::cell::OnceCell::new();
    let indexed_tools = || catalog.get_or_init(|| tools(allow_write, true));
    let control = crate::runtime::Control::mcp(path)?;
    control.handle_mcp_stop(path.to_owned())?;
    crate::runtime::log(path, false, "MCP server started");
    let mut output = io::stdout().lock();
    settings(path)?;
    let worker = Worker::start(path.into())?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(_) => {
                send(&mut output, &error(&Value::Null, -32700, "Parse error"))?;
                continue;
            }
        };
        let method = request["method"].as_str();
        let id = &request["id"];
        if request["jsonrpc"] != "2.0" || method.is_none() {
            send(&mut output, &error(id, -32600, "Invalid request"))?;
            continue;
        }
        if request.get("id").is_none() {
            continue;
        }
        let params = &request["params"];
        let result = match method.unwrap_or_default() {
            "initialize" => {
                if let Some(s) = params["clientInfo"]["name"].as_str() {
                    actor = s.chars().filter(|c| !c.is_control()).take(100).collect();
                }
                if params["clientInfo"]["name"]
                    .as_str()
                    .is_some_and(|name| name.to_ascii_lowercase().contains("codex"))
                {
                    full = crate::clients::codex_individual_tools(full)?;
                }
                let supported = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
                let version = params["protocolVersion"]
                    .as_str()
                    .filter(|version| supported.contains(version))
                    .unwrap_or("2025-11-25");
                json!({
                    "protocolVersion": version, "capabilities": {"tools": {}},
                    "serverInfo": {"name": "memok", "version": env!("CARGO_PKG_VERSION")}
                })
            }
            "ping" => json!({}),
            "tools/list" => match settings(path) {
                Ok((_, None)) => json!({"tools":tools(allow_write,false)}),
                Ok((_, Some(_))) if full => json!({"tools":indexed_tools()}),
                Ok((_, Some(_))) => json!({"tools":compact(indexed_tools())}),
                Err(err) => {
                    send(&mut output, &error(id, -32603, &err.to_string()))?;
                    continue;
                }
            },
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let result = settings(path).and_then(|(vaults, config)| {
                    let mut args = &params["arguments"];
                    let mut name = name;
                    if !full && config.is_some() && matches!(name, "memok_read" | "memok_write") {
                        let operation = args["operation"].as_str().unwrap_or_default();
                        let tool = indexed_tools()
                            .iter()
                            .find(|tool| {
                                tool["name"] == operation && group(operation) == Some(name)
                            })
                            .ok_or_else(|| io::Error::other("Unknown or unavailable operation"))?;
                        let Some(input) = args.get("arguments") else {
                            return serde_json::to_string(tool).map_err(io::Error::other);
                        };
                        if !input.is_object() {
                            return Err(io::Error::other("Expected an arguments object"));
                        }
                        name = operation;
                        args = input;
                    }
                    if is_write(name) && !allow_write {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Write access is disabled",
                        ));
                    }
                    match (name, config.as_ref()) {
                        ("get_file", current) => vaults.get_file(args, current),
                        ("search_vault", Some(current)) => {
                            index::search(current, &vaults, args, path)
                        }
                        ("recall_memory", Some(_)) => crate::memory::access(&vaults, args, false),
                        ("list_proposals", Some(_)) => {
                            crate::workspace::proposals(&vaults).map(|v| v.to_string())
                        }
                        ("doctor", Some(current)) => index::doctor(current, &vaults),
                        ("search_facts", Some(current)) => {
                            index::search_facts(current, &vaults, args)
                        }
                        ("changes", Some(_)) => index::changes(&vaults, args),
                        ("build_context", Some(current)) => index::context(current, &vaults, args),
                        ("list_indexed_notes", Some(current)) => index::list(current, &vaults),
                        ("get_note_connections", current) => {
                            index::connections(current, &vaults, args)
                        }
                        ("reindex_vault", Some(_)) if vaults.roots().is_empty() => {
                            Ok("No vault configured. Set vaults in config.toml.".into())
                        }
                        ("reindex_vault", Some(_)) => worker.reindex(&vaults),
                        _ if is_write(name) => {
                            let _guard = crate::workspace::lock(path)?;
                            if let Some(config) = config.as_ref() {
                                if name == "propose_memory" {
                                    return crate::workspace::propose(
                                        &vaults,
                                        args,
                                        config.memory_auto_accept,
                                    )
                                    .map(|v| v.to_string());
                                }
                                if name == "resolve_proposal" {
                                    return crate::workspace::resolve(&vaults, args)
                                        .map(|v| v.to_string());
                                }
                            }
                            if name == "search_feedback" && config.is_some() {
                                index::rate(&vaults, args, path)
                            } else if name == "remember" && config.is_some() {
                                crate::memory::access(&vaults, args, true)
                            } else {
                                crate::workspace::change(&vaults, name, args, &actor)
                            }
                        }
                        _ => vaults.call(name, args),
                    }
                });
                match result {
                    Ok(text) => {
                        let mut response = json!({"content":[{"type":"text"}]});
                        response["content"][0]["text"] = Value::String(text);
                        response
                    }
                    Err(error) => json!({
                        "isError": true, "content": [{"type": "text", "text": error.to_string()}]
                    }),
                }
            }
            _ => {
                send(&mut output, &error(id, -32601, "Method not found"))?;
                continue;
            }
        };
        send(
            &mut output,
            &Response {
                jsonrpc: "2.0",
                id,
                result,
            },
        )?;
    }
    Ok(())
}

fn is_write(name: &str) -> bool {
    matches!(
        name,
        "search_feedback"
            | "propose_memory"
            | "resolve_proposal"
            | "remember"
            | "append_content"
            | "write_file"
            | "edit_note"
            | "move_note"
    )
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[derive(serde::Serialize)]
struct Response<'a> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: Value,
}

fn send(output: &mut impl Write, value: &impl serde::Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    writeln!(output)?;
    output.flush()
}

fn tools(allow_write: bool, indexed: bool) -> Vec<Value> {
    let mut tools: Vec<Value> =
        serde_json::from_str(include_str!("vault_tools.json")).expect("valid tool schemas");

    if indexed {
        let knowledge: Vec<Value> =
            serde_json::from_str(include_str!("knowledge_tools.json")).expect("valid tool schemas");
        tools.extend(knowledge);
        for (name, desc) in [
            (
                "remember",
                "Save a confirmed fact with its source. Use correct to supersede all alternatives or reject to retire one.",
            ),
            (
                "recall_memory",
                "Read consolidated evidence and conflicting values for a scoped key. Request history for past corrections.",
            ),
            (
                "propose_memory",
                "Queue an evidence-backed candidate for review. Automatic acceptance is opt-in.",
            ),
        ] {
            let mut props = json!({"scope":{"type":"string","enum":["user","agent","project"]},"owner":{"type":"string"},"key":{"type":"string"}});
            let mut required = vec!["scope", "owner", "key"];
            if name != "recall_memory" {
                required.extend(["value", "source"]);
                props["value"] = json!({"type":"string"});
                props["source"] = json!({"type":"string"});
                if name == "remember" {
                    props["action"] = json!({"type":"string","enum":["add","correct","reject"]});
                }
            } else {
                props["history"] = json!({"type":"boolean"});
            }
            tools.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","required":required,"properties":props}}))
        }
        tools.extend([
            json!({"name":"list_proposals","description":"List pending candidates and current evidence.","inputSchema":{"type":"object","properties":{}}}),
            json!({"name":"resolve_proposal","description":"After user approval, accept a candidate, correct all alternatives or reject it.","inputSchema":{"type":"object","required":["id","decision"],"properties":{"id":{"type":"integer"},"revision":{"type":"string","description":"Required for correct. Use the reviewed revision from list_proposals."},"decision":{"type":"string","enum":["accept","correct","reject"]}}}}),
            json!({"name":"search_feedback","description":"After explicit user feedback, promote, demote or reset a path for the same query.","inputSchema":{"type":"object","required":["query","filepath","rating"],"properties":{"query":{"type":"string"},"filepath":{"type":"string"},"rating":{"type":"string","enum":["up","down","clear"]}}}}),
            json!({"name":"search_vault","description":"Search indexed notes by meaning, keywords, or both","inputSchema":{
                "type":"object","required":["query"],"properties":{
                    "query":{"type":"string"},"folder":{"type":"string","description":"Relative folder. Uses live Boolean search with AND, OR, NOT, quoted phrases and tag:name."},"mode":{"type":"string","enum":["hybrid","semantic","keyword","boolean"],"default":"hybrid"},
                    "limit":{"type":"integer","default":5},"min_similarity":{"type":"number","default":0},
                    "explain":{"type":"boolean","description":"Show search mode and literal query terms found in each preview."},"vault":{"type":"string"},"graph_expand":{"type":"boolean","default":false}
                }
            }}),
            json!({"name":"list_indexed_notes","description":"List indexed notes and timestamps","inputSchema":{"type":"object","properties":{}}}),
            json!({"name":"reindex_vault","description":"Update the note index in the background","inputSchema":{"type":"object","properties":{}}}),
        ]);
    }
    for tool in &mut tools {
        if matches!(tool["name"].as_str(), Some("get_file" | "search_vault")) {
            let props = &mut tool["inputSchema"]["properties"];
            props["level"] = json!({"type":"string","enum":["L0","L1","L2"],"description":"Start with L0 (sentence), L1 for highlights, L2 for original note or matching passage."});
            props["max_chars"] = json!({"type":"integer","minimum":1});
        }
    }
    tools.retain(|tool| allow_write || !is_write(tool["name"].as_str().unwrap_or_default()));
    tools
}

// The same classification drives discovery and dispatch. Keep read and write
// operations separate so a read-only tool can never invoke a writer.
pub(crate) fn group(name: &str) -> Option<&'static str> {
    match name {
        "search_vault" | "get_file" | "recall_memory" | "remember" | "edit_note" => None,
        _ if is_write(name) => Some("memok_write"),
        _ => Some("memok_read"),
    }
}

fn compact(catalog: &[Value]) -> Vec<Value> {
    let mut core = Vec::with_capacity(7);
    let mut read = Vec::new();
    let mut write = Vec::new();
    for tool in catalog {
        let name = tool["name"].as_str().expect("tool name");
        match group(name) {
            None => core.push(tool.clone()),
            Some("memok_read") => read.push(name),
            Some(_) => write.push(name),
        }
    }
    for (name, operations) in [("memok_read", read), ("memok_write", write)] {
        if !operations.is_empty() {
            core.push(json!({"name":name,"description":"Omit arguments to see the operation schema. Supply arguments (even {}) to execute.","inputSchema":{"type":"object","required":["operation"],"properties":{"operation":{"type":"string","enum":operations},"arguments":{"type":"object"}}}}));
        }
    }
    core
}

#[test]
fn compact_catalog_preserves_each_permitted_operation_once() {
    use std::collections::BTreeSet;
    for write in [false, true] {
        let full = tools(write, true);
        let compact = compact(&full);
        let mut exposed = BTreeSet::new();
        for entry in &compact {
            let name = entry["name"].as_str().unwrap();
            if matches!(name, "memok_read" | "memok_write") {
                for op in entry["inputSchema"]["properties"]["operation"]["enum"]
                    .as_array()
                    .unwrap()
                {
                    let op = op.as_str().unwrap();
                    assert_eq!(is_write(op), name == "memok_write");
                    assert!(exposed.insert(op));
                }
            } else {
                assert!(full.contains(entry));
                assert!(exposed.insert(name));
            }
        }
        assert_eq!(
            exposed,
            full.iter().map(|t| t["name"].as_str().unwrap()).collect()
        );
        assert!(
            serde_json::to_vec(&compact).unwrap().len() * 2
                < serde_json::to_vec(&full).unwrap().len()
        );
    }
}
