use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[test]
fn reindex_and_search_across_all_modes_then_remove_deleted_notes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let home = tempfile::tempdir().unwrap();
    let vault = home.path().join("vault");
    let config = home.path().join(".config/memok");
    fs::create_dir_all(vault.join("Archive")).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(vault.join("test.md"), "界".repeat(1300)).unwrap();
    fs::write(vault.join("Archive/old.md"), "Skipped").unwrap();
    fs::write(
        config.join("config.toml"),
        format!(
            "vaults = [{:?}]\nexcluded_directories = [\"Archive\"]\nauto_index = false\n[ollama]\nurl = \"http://{address}\"\nmodel = \"qwen3-embedding:test\"\n[index]\nbackend = \"qdrant\"\nqdrant_url = \"http://{address}\"\nqdrant_collection = \"memok\"\n",
            vault.to_str().unwrap()
        ),
    ).unwrap();

    let offline = Arc::new(AtomicBool::new(false));
    let server_offline = Arc::clone(&offline);
    let server = thread::spawn(move || {
        let mut initialized = false;
        let mut points = BTreeMap::<String, Value>::new();
        let mut saw_write = false;
        let mut saw_delete = false;
        let mut query_count = 0;
        let mut embed_count = 0;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !saw_delete {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("Expected another request: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let (method, path, body) = request(&mut stream);
            let (status, result) = match (method.as_str(), path.as_str()) {
                ("POST", "/api/embed") if server_offline.load(Ordering::Acquire) => {
                    (503, json!({}))
                }
                ("POST", "/api/embed") => {
                    embed_count += 1;
                    assert!(matches!(
                        body["model"].as_str(),
                        Some("qwen3-embedding:test" | "other:test")
                    ));
                    let vectors = vec![[0.25, 0.75]; body["input"].as_array().unwrap().len()];
                    (200, json!({"embeddings":vectors}))
                }
                ("GET", "/collections/memok") if !initialized => (404, json!({})),
                ("GET", "/collections/memok") => (
                    200,
                    json!({"result":{"config":{
                        "params":{"vectors":{"dense":{"size":2,"distance":"Cosine"}},"sparse_vectors":{"bm25":{"modifier":"idf"}}},
                        "metadata":{"memok_model":"qwen3-embedding:test","memok_search_profile":"bm25-russian-v1"}
                    }}}),
                ),
                ("PUT", "/collections/memok") => {
                    assert_eq!(
                        body["vectors"],
                        json!({"dense":{"size":2,"distance":"Cosine"}})
                    );
                    assert_eq!(body["sparse_vectors"], json!({"bm25":{"modifier":"idf"}}));
                    assert_eq!(body["metadata"]["memok_model"], "qwen3-embedding:test");
                    initialized = true;
                    (200, json!({"result":true}))
                }
                ("POST", "/collections/memok/points/scroll") => (
                    200,
                    json!({"result":{"points":points.values().collect::<Vec<_>>(),"next_page_offset":null}}),
                ),
                ("PUT", "/collections/memok/points?wait=true") => {
                    let batch = body["points"].as_array().unwrap();
                    if batch[0]["payload"]["kind"] == "passage" {
                        assert_eq!(batch.len(), 2);
                        let first = batch[0]["vector"]["bm25"]["text"].as_str().unwrap();
                        let second = batch[1]["vector"]["bm25"]["text"].as_str().unwrap();
                        assert_eq!(first.chars().count(), 1200);
                        assert_eq!(second.chars().count(), 300);
                        assert!(first.ends_with(&second[..600]));
                    } else {
                        assert_eq!(batch.len(), 1);
                        assert_eq!(
                            batch[0]["payload"]["text"]
                                .as_str()
                                .unwrap()
                                .chars()
                                .count(),
                            1300
                        );
                    }
                    for point in batch {
                        assert_eq!(point["payload"]["path"], "test.md");
                        assert_eq!(point["vector"]["dense"], json!([0.25, 0.75]));
                        points.insert(point["id"].as_str().unwrap().to_owned(), point.clone());
                    }
                    saw_write = true;
                    (200, json!({"result":{"status":"completed"}}))
                }
                ("POST", "/collections/memok/points/query") => {
                    match query_count {
                        0 => {
                            assert_eq!(body["using"], "bm25");
                            assert_eq!(body["query"]["model"], "qdrant/bm25");
                            assert_eq!(embed_count, 2, "keyword search must work without Ollama");
                        }
                        1 => {
                            assert_eq!(body["using"], "dense");
                            assert_eq!(body["query"], json!([0.25, 0.75]));
                        }
                        2 => {
                            assert_eq!(body["query"], json!({"fusion":"rrf"}));
                            assert_eq!(body["prefetch"][0]["using"], "dense");
                            assert_eq!(body["prefetch"][1]["using"], "bm25");
                        }
                        _ => panic!("Too many search requests"),
                    }
                    query_count += 1;
                    let hits: Vec<_> = points
                        .values()
                        .filter(|point| point["payload"]["kind"] == "passage")
                        .map(|point| json!({"score":0.8,"payload":point["payload"]}))
                        .collect();
                    (200, json!({"result":{"points":hits}}))
                }
                ("POST", "/collections/memok/points") => {
                    let ids = body["ids"].as_array().unwrap();
                    assert_eq!(ids.len(), 1, "both passages should fetch the same note");
                    (200, json!({"result":[points[ids[0].as_str().unwrap()]]}))
                }
                ("POST", "/collections/memok/points/delete?wait=true") => {
                    assert_eq!(query_count, 3);
                    assert!(saw_write);
                    for id in body["points"].as_array().unwrap() {
                        assert!(points.remove(id.as_str().unwrap()).is_some());
                    }
                    assert!(points.is_empty());
                    saw_delete = true;
                    (200, json!({"result":{"status":"completed"}}))
                }
                _ => panic!("Unexpected request {method} {path}"),
            };
            let result = result.to_string();
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}", result.len()).unwrap();
        }
    });

    let reindex = || {
        let output = Command::new(env!("CARGO_BIN_EXE_memok"))
            .env("HOME", home.path())
            .arg("reindex")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(reindex().contains("Indexed 1 notes"));
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("run")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = mcp.stdin.take().unwrap();
    let mut output = BufReader::new(mcp.stdout.take().unwrap());
    for (id, mode) in ["keyword", "semantic", "hybrid"].into_iter().enumerate() {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"search_vault","arguments":{"query":"sample","mode":mode,"vault":"vault"}
            }})
        )
        .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response["result"].get("isError").is_none(), "{response}");
        let report = response["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(report.matches("**test.md**").count(), 1);
        assert_eq!(
            report.matches('界').count(),
            if mode == "keyword" { 600 } else { 1300 }
        );
    }
    let state = config.join("index-state.json");
    let initial = wait_for_state(&state, |report| report["status"] == "ready");
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"reindex_vault","arguments":{}
        }})
    )
    .unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], 3);
    assert!(response["result"].get("isError").is_none(), "{response}");
    wait_for_state(&state, |report| {
        report["status"] == "ready"
            && report["detail"] == "1 notes updated"
            && report["updated_at"] != initial["updated_at"]
    });

    drop(input);
    assert!(mcp.wait().unwrap().success());
    let settings = config.join("config.toml");
    let content = fs::read_to_string(&settings).unwrap();
    fs::write(
        &settings,
        content.replace("qwen3-embedding:test", "other:test"),
    )
    .unwrap();
    let mismatch = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!mismatch.status.success());
    assert!(
        String::from_utf8_lossy(&mismatch.stderr).contains("different or missing MemOk profile")
    );
    fs::write(
        settings,
        content.replace(
            "auto_index = false",
            "auto_index = true\nwatch_mode = \"poll\"\npoll_interval_seconds = 1",
        ),
    )
    .unwrap();
    offline.store(true, Ordering::Release);
    let mut worker = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("run")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_state(&state, |report| {
        report["status"] == "failed"
            && report["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("503"))
    });
    offline.store(false, Ordering::Release);
    let ready = wait_for_state(&state, |report| {
        report["status"] == "ready" && report["detail"] == "0 notes updated"
    });
    fs::remove_file(vault.join("test.md")).unwrap();
    wait_for_state(&state, |report| {
        report["status"] == "ready" && report["updated_at"] != ready["updated_at"]
    });
    server.join().unwrap();
    drop(worker.stdin.take());
    assert!(worker.wait().unwrap().success());
}

fn wait_for_state(path: &std::path::Path, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let report: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        if check(&report) {
            return report;
        }
        assert!(
            Instant::now() < deadline,
            "Unexpected index status: {report}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn request(stream: &mut TcpStream) -> (String, String, Value) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let path = parts.next().unwrap().to_owned();
    let mut length = 0;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().unwrap();
        }
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (method, path, body)
}
