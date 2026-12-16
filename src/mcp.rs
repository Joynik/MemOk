use crate::{index, index_worker::Worker, vault::Vaults};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

pub(crate) fn parse_settings(text: &str) -> io::Result<(Vaults, Option<index::Config>)> {
    let raw: toml::Table = toml::from_str(text).map_err(io::Error::other)?;
    let config = raw
        .contains_key("index")
        .then(|| toml::from_str(text).map_err(io::Error::other))
        .transpose()?;
    Ok((toml::from_str(text).map_err(io::Error::other)?, config))
}

fn settings(path: &Path) -> io::Result<(Vaults, Option<index::Config>)> {
    parse_settings(&std::fs::read_to_string(path)?)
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
                        ("search_vault", Some(current)) => {
                            index::search(current, &vaults, &params["arguments"], path)
                        }
                        ("list_indexed_notes", Some(current)) => index::list(current, &vaults),
                        ("get_note_connections", current) => {
                            index::connections(current, &vaults, &params["arguments"])
                        }
                        ("reindex_vault", Some(_)) if vaults.roots().is_empty() => {
                            Ok("No vault configured. Set vaults in config.toml.".into())
                        }
                        ("reindex_vault", Some(_)) => worker.reindex(&vaults),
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
    matches!(name, "append_content" | "write_file")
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
    tools.retain(|tool| allow_write || !is_write(tool["name"].as_str().unwrap_or_default()));

    if indexed {
        tools.extend([
            json!({"name":"search_vault","description":"Search indexed notes by meaning, keywords, or both","inputSchema":{
                "type":"object","required":["query"],"properties":{
                    "query":{"type":"string"},"mode":{"type":"string","enum":["hybrid","semantic","keyword"],"default":"hybrid"},
                    "limit":{"type":"integer","default":5},"min_similarity":{"type":"number","default":0},
                    "vault":{"type":"string"},"graph_expand":{"type":"boolean","default":false}
                }
            }}),
            json!({"name":"list_indexed_notes","description":"List indexed notes and timestamps","inputSchema":{"type":"object","properties":{}}}),
            json!({"name":"reindex_vault","description":"Update the note index in the background","inputSchema":{"type":"object","properties":{}}}),
        ]);
    }
    tools
}
