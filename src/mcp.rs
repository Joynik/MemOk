use crate::{index, index_worker::Worker, vault::Vaults};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn settings(path: &Path) -> io::Result<(Vaults, Option<index::Config>)> {
    crate::config::parse(&std::fs::read_to_string(path)?)
}

pub fn serve(allow_write: bool, path: &Path) -> io::Result<()> {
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
                Ok((_, config)) => json!({"tools": tools(allow_write, config.is_some())}),
                Err(err) => {
                    send(&mut output, &error(id, -32603, &err.to_string()))?;
                    continue;
                }
            },
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let result = if is_write(name) && !allow_write {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Write access is disabled",
                    ))
                } else {
                    settings(path).and_then(|(vaults, config)| match (name, config.as_ref()) {
                        ("get_file", current) => vaults.get_file(&params["arguments"], current),
                        ("search_vault", Some(current)) => {
                            index::search(current, &vaults, &params["arguments"], path)
                        }
                        ("recall_memory", Some(_)) => {
                            crate::memory::access(&vaults, &params["arguments"], false)
                        }
                        ("doctor", Some(current)) => index::doctor(current, &vaults),
                        ("search_facts", Some(current)) => {
                            index::search_facts(current, &vaults, &params["arguments"])
                        }
                        ("changes", Some(_)) => index::changes(&vaults, &params["arguments"]),
                        ("build_context", Some(current)) => {
                            index::context(current, &vaults, &params["arguments"])
                        }
                        ("list_indexed_notes", Some(current)) => index::list(current, &vaults),
                        ("get_note_connections", current) => {
                            index::connections(current, &vaults, &params["arguments"])
                        }
                        ("reindex_vault", Some(_)) if vaults.roots().is_empty() => {
                            Ok("No vault configured. Set vaults in config.toml.".into())
                        }
                        ("reindex_vault", Some(_)) => worker.reindex(&vaults),
                        _ if is_write(name) => {
                            let guard = std::fs::File::options()
                                .create(true)
                                .append(true)
                                .open(path.with_file_name("write.lock"))?;
                            guard.lock()?;
                            if name == "search_feedback" && config.is_some() {
                                index::rate(&vaults, &params["arguments"], path)
                            } else if name == "remember" && config.is_some() {
                                crate::memory::access(&vaults, &params["arguments"], true)
                            } else {
                                vaults.call(name, &params["arguments"])
                            }
                        }
                        _ => vaults.call(name, &params["arguments"]),
                    })
                };
                match result {
                    Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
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
            &json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )?;
    }
    Ok(())
}

fn is_write(name: &str) -> bool {
    matches!(
        name,
        "search_feedback"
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

fn send(output: &mut impl Write, value: &Value) -> io::Result<()> {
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
        ] {
            let mut props = json!({"scope":{"type":"string","enum":["user","agent","project"]},"owner":{"type":"string"},"key":{"type":"string"}});
            let mut required = vec!["scope", "owner", "key"];
            if name == "remember" {
                required.extend(["value", "source"]);
                props["value"] = json!({"type":"string"});
                props["source"] = json!({"type":"string"});
                props["action"] = json!({"type":"string","enum":["add","correct","reject"]});
            } else {
                props["history"] = json!({"type":"boolean"});
            }
            tools.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","required":required,"properties":props}}))
        }
        tools.extend([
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
