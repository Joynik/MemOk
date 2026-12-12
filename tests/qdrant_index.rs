use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[test]
fn reindex_search_and_preserve_index_until_an_empty_vault_is_explicitly_pruned() {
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
    let note_writes = Arc::new(AtomicUsize::new(0));
    let server_note_writes = Arc::clone(&note_writes);
    let server = thread::spawn(move || {
        let mut switched_calls = 0;
        let mut initialized = false;
        let mut points = BTreeMap::<String, Value>::new();
        let mut saw_write = false;
        let mut saw_delete = false;
        let mut query_count = 0;
        let mut paged = false;
        let mut extra_note = None;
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
            let path = if path.starts_with("/collections/switched") {
                switched_calls += 1;
                assert_eq!(query_count, 3);
                path.replace("/collections/switched", "/collections/memok")
            } else {
                path
            };
            let (status, result) = match (method.as_str(), path.as_str()) {
                ("POST", "/api/embed") if server_offline.load(Ordering::Acquire) => {
                    (503, json!({}))
                }
                ("POST", "/api/embed")
                    if body["input"].as_array().unwrap().iter().any(|input| {
                        input.as_str().unwrap().contains("unembeddable-test-note")
                    }) =>
                {
                    (400, json!({}))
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
                ("POST", "/collections/memok/points/scroll") => {
                    let markers = body["filter"]["should"].is_array();
                    if !saw_write {
                        assert!(markers);
                    }
                    let selected: Vec<_> = points
                        .values()
                        .filter(|p| {
                            !markers
                                || p["payload"]["kind"] == "note"
                                || p["payload"]["passage"] == 0
                        })
                        .collect();
                    (
                        200,
                        json!({"result":{"points":selected,"next_page_offset":null}}),
                    )
                }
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
                        server_note_writes.fetch_add(1, Ordering::Release);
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
                ("POST", "/collections/memok/points/query") if body["offset"] == 40 => {
                    assert_eq!(query_count, 1);
                    paged = true;
                    let mut payload = points
                        .values()
                        .find(|p| p["payload"]["kind"] == "passage")
                        .unwrap()["payload"]
                        .clone();
                    payload["path"] = json!("second.md");
                    let mut note = payload.clone();
                    note["text"] = json!("second result");
                    extra_note = Some(note);
                    (
                        200,
                        json!({"result":{"points":[{"score":0.7,"payload":payload}]}}),
                    )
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
                    if query_count == 1 {
                        (200, json!({"result":{"points":vec![hits[0].clone(); 40]}}))
                    } else if query_count == 2 {
                        let mut second = hits[0].clone();
                        second["payload"]["path"] = json!("third.md");
                        second["payload"]["passage"] = json!(0);
                        let mut note = second["payload"].clone();
                        note["text"] = json!("third result");
                        extra_note = Some(note);
                        (200, json!({"result":{"points":[hits[0],second,hits[1]]}}))
                    } else {
                        let mut page = vec![hits[0].clone(); 40];
                        page[39]["score"] = json!(0.1);
                        (200, json!({"result":{"points":page}}))
                    }
                }
                ("POST", "/collections/memok/points") => {
                    let ids = body["ids"].as_array().unwrap();
                    if query_count == 2 {
                        assert_eq!(ids.len(), 2, "fetch both distinct notes in one request");
                        let original = points
                            .values()
                            .find(|p| p["payload"]["kind"] == "note")
                            .unwrap();
                        let note = extra_note.take().unwrap();
                        (200, json!({"result":[{"payload":note},original]}))
                    } else {
                        assert_eq!(ids.len(), 1, "both passages should fetch the same note");
                        if let Some(note) = extra_note.take() {
                            (200, json!({"result":[{"payload":note}]}))
                        } else {
                            (200, json!({"result":[points[ids[0].as_str().unwrap()]]}))
                        }
                    }
                }
                ("POST", "/collections/memok/points/delete?wait=true") => {
                    assert_eq!(query_count, 3);
                    assert!(
                        switched_calls >= 3,
                        "MCP inventory and worker must switch collections"
                    );
                    assert!(paged);
                    assert!(saw_write);
                    if let Some(conditions) = body["filter"]["must_not"][0]["must"].as_array() {
                        assert_eq!(body["filter"]["must"][2]["match"]["value"], "passage");
                        let hash = &conditions[0]["match"]["value"];
                        points.retain(|_, point| point["payload"]["hash"] == *hash);
                        assert_eq!(points.len(), 3);
                    } else {
                        for id in body["points"].as_array().unwrap() {
                            assert!(points.remove(id.as_str().unwrap()).is_some());
                        }
                        saw_delete = points.is_empty();
                    }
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
                "name":"search_vault","arguments":{"query":"sample","mode":mode,"vault":"vault","min_similarity":0.2}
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
        assert_eq!(report.contains("**third.md**"), mode == "semantic");
        assert_eq!(report.contains("**second.md**"), mode == "keyword");
        assert_eq!(
            report.matches('界').count(),
            if mode == "keyword" { 600 } else { 1300 }
        );
    }
    let settings = config.join("config.toml");
    let original = fs::read_to_string(&settings).unwrap();
    let switched = original.replace(
        "qdrant_collection = \"memok\"",
        "qdrant_collection = \"switched\"",
    );
    assert_ne!(original, switched);
    let other = home.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(
        &settings,
        switched.replace(vault.to_str().unwrap(), other.to_str().unwrap()),
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":99,"method":"tools/call",
        "params":{"name":"list_indexed_notes","arguments":{}}})
    )
    .unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert!(line.contains("No notes indexed yet"), "{line}");
    fs::write(&settings, switched).unwrap();
    let state = config.join("index-state.json");
    let initial = wait_for_state(&state, |report| report["status"] == "ready");
    let mut reindex_request = |id| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"reindex_vault","arguments":{}
            }})
        )
        .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response["result"].get("isError").is_none(), "{response}");
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(config.join("index.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(reindex_request(3).contains("Re-index already in progress"));
    assert_eq!(note_writes.load(Ordering::Acquire), 1);
    drop(lock);
    assert!(reindex_request(4).contains("Re-indexing started in background"));
    wait_for_state(&state, |report| {
        report["status"] == "ready"
            && report["detail"] == "0 notes updated"
            && report["updated_at"] != initial["updated_at"]
    });
    assert_eq!(note_writes.load(Ordering::Acquire), 1);

    fs::write(&settings, original).unwrap();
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
    let before = note_writes.load(Ordering::Acquire);
    fs::write(vault.join("test.md"), format!("改{}", "界".repeat(1299))).unwrap();
    fs::write(vault.join("broken.md"), "unembeddable-test-note").unwrap();
    writeln!(
        worker.stdin.as_mut().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"reindex_vault","arguments":{}
        }})
    )
    .unwrap();
    let failed = wait_for_state(&state, |report| {
        report["status"] == "failed"
            && report["detail"] == "1 notes updated"
            && report["updated_at"] != ready["updated_at"]
    });
    let retried = wait_for_state(&state, |report| {
        report["status"] == "failed" && report["updated_at"] != failed["updated_at"]
    });
    assert_eq!(retried["detail"], "0 notes updated");
    assert_eq!(note_writes.load(Ordering::Acquire), before + 1);
    fs::remove_file(vault.join("broken.md")).unwrap();
    let ready = wait_for_state(&state, |report| report["status"] == "ready");

    fs::remove_file(vault.join("test.md")).unwrap();
    wait_for_state(&state, |report| {
        report["status"] == "failed"
            && report["updated_at"] != ready["updated_at"]
            && report["failures"][vault.to_str().unwrap()]
                .as_str()
                .is_some_and(|error| error.contains("vault appears empty"))
    });
    drop(worker.stdin.take());
    assert!(worker.wait().unwrap().success());

    let mut dashboard = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .args(["dashboard", "serve", "0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(dashboard.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let base = line.trim().strip_prefix("Dashboard running at ").unwrap();
    let result = (|| -> Result<Value, Box<dyn std::error::Error>> {
        let html = ureq::get(base).call()?.body_mut().read_to_string()?;
        let token = html
            .split_once("name=\"memok-token\" content=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        Ok(ureq::post(format!("{base}/api/prune"))
            .header("Authorization", format!("Bearer {token}"))
            .send_empty()?
            .body_mut()
            .read_json()?)
    })();
    let _ = dashboard.kill();
    dashboard.wait().unwrap();
    assert_eq!(result.unwrap()["deleted"], 1);
    server.join().unwrap();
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
