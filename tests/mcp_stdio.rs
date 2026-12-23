use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_memok");

struct Session {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u32,
}

impl Session {
    fn connect(home: &TempDir, write: bool) -> Self {
        let mut command = Command::new(BIN);
        command.arg("run");
        if write {
            command.arg("--allow-write");
        }
        let mut child = command
            .env("HOME", home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut session = Self {
            child,
            input,
            output,
            id: 0,
        };
        let result = session.request("initialize", json!({"protocolVersion":"2025-11-25"}));
        assert_eq!(result["protocolVersion"], "2025-11-25");
        assert_eq!(result["serverInfo"]["name"], "memok");
        writeln!(
            session.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        session
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(result: &Value) -> &str {
    assert!(result.get("isError").is_none(), "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

fn fixture() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let vault = home.path().join("vault");
    let config = home.path().join(".config/memok");
    fs::create_dir_all(vault.join("Archive")).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!(
            "vaults = [{:?}]\nexcluded_directories = [\"Archive\"]\n",
            vault.to_str().unwrap()
        ),
    )
    .unwrap();
    fs::write(vault.join("a.md"), "Привет мир [[b]]").unwrap();
    fs::write(vault.join("b.md"), "Second note").unwrap();
    fs::write(vault.join("Archive/old.md"), "Привет").unwrap();
    fs::write(home.path().join("outside.md"), "Private").unwrap();
    symlink(home.path().join("outside.md"), vault.join("escape.md")).unwrap();
    home
}

#[test]
fn first_run_preserves_custom_config() {
    let home = tempfile::tempdir().unwrap();
    let run = || {
        Command::new(BIN)
            .env("HOME", home.path())
            .args(["config", "path"])
            .output()
            .unwrap()
    };
    let path = home.path().join(".config/memok/config.toml");
    let output = run();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        path.to_str().unwrap()
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(&path).unwrap().contains("vaults = []"));
    fs::write(&path, "vaults = [\"/custom\"]\n").unwrap();
    assert!(run().status.success());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "vaults = [\"/custom\"]\n"
    );
}

#[test]
fn reads_searches_and_lists_connections_over_stdio() {
    let home = fixture();
    let mut mcp = Session::connect(&home, false);
    let tools = mcp.request("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 6);
    assert!(text(&mcp.tool("list_files", json!({}))).contains("a.md"));
    assert_eq!(
        text(&mcp.tool("get_file", json!({"filepath":"b.md"}))),
        "Second note"
    );
    let batch = mcp.tool(
        "get_files_batch",
        json!({"filepaths":["b.md","missing.md"]}),
    );
    assert!(text(&batch).contains("--- missing.md ---\n[File not found]"));
    let search = mcp.tool("simple_search", json!({"query":"ПРИВЕТ"}));
    assert!(text(&search).contains("**a.md**"));
    assert!(!text(&search).contains("old.md"));
    let linked = mcp.tool("get_note_connections", json!({"filepath":"b.md"}));
    assert!(text(&linked).contains("linked notes are not yet indexed"));
    let recent = mcp.tool("recent_changes", json!({"days":1}));
    assert!(text(&recent).contains("b.md"));
    assert!(!text(&recent).contains("old.md"));
}

#[test]
fn blocks_clearly_outside_paths_and_requires_write_permission() {
    let home = fixture();
    let args = json!({"filepath":"folder/new.md","content":"---\ncreated: 2021-01-01\n---\nbody"});
    let mut readonly = Session::connect(&home, false);
    assert_eq!(readonly.tool("write_file", args.clone())["isError"], true);
    assert!(!home.path().join("vault/folder").exists());

    let mut writer = Session::connect(&home, true);
    let tools = writer.request("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 8);
    for path in ["../outside.md", "escape.md"] {
        assert_eq!(
            writer.tool("get_file", json!({"filepath":path}))["isError"],
            true
        );
        assert_eq!(
            writer.tool("append_content", json!({"filepath":path,"content":"oops"}))["isError"],
            true
        );
    }
    assert_eq!(
        fs::read_to_string(home.path().join("outside.md")).unwrap(),
        "Private"
    );
    assert!(text(&writer.tool("write_file", args)).contains("Wrote"));
    assert!(
        text(&writer.tool(
            "append_content",
            json!({"filepath":"folder/new.md","content":" appended"})
        ))
        .contains("Appended")
    );
    let note = fs::read_to_string(home.path().join("vault/folder/new.md")).unwrap();
    assert!(note.contains("created: 2021-01-01"));
    assert!(note.contains("updated:"));
    assert!(note.ends_with("body appended"));
}

#[test]
fn note_reads_normalize_line_endings_and_skip_invalid_utf8() {
    let home = fixture();
    fs::write(
        home.path().join("vault/legacy.md"),
        b"First\r\nInvalid: \xff\rLast",
    )
    .unwrap();
    let mut mcp = Session::connect(&home, false);
    assert_eq!(
        text(&mcp.tool("get_file", json!({"filepath":"legacy.md"}))),
        "First\nInvalid: \nLast"
    );
    assert_eq!(
        text(&mcp.tool("simple_search", json!({"query":"   "}))),
        "Please provide a search query."
    );
}

#[test]
fn literal_search_and_recent_changes_use_the_primary_vault() {
    let home = fixture();
    let primary = home.path().join("vault");
    let secondary = home.path().join("secondary");
    fs::create_dir(&secondary).unwrap();
    fs::write(secondary.join("secondary.md"), "secondary only").unwrap();
    fs::write(
        home.path().join(".config/memok/config.toml"),
        format!("vaults = [{primary:?}, {secondary:?}]\n"),
    )
    .unwrap();

    let mut mcp = Session::connect(&home, false);
    assert_eq!(
        text(&mcp.tool("simple_search", json!({"query":"secondary only"}))),
        "No matches for: secondary only"
    );
    let recent = mcp.tool("recent_changes", json!({"days":1}));
    assert!(text(&recent).contains("vault/a.md"));
    assert!(!text(&recent).contains("secondary.md"));
    assert_eq!(
        text(&mcp.tool("get_file", json!({"filepath":"secondary/secondary.md"}))),
        "secondary only"
    );
}

#[test]
fn live_settings_change_file_destination_and_tool_list() {
    let home = fixture();
    let mut session = Session::connect(&home, true);
    let path = home.path().join(".config/memok/config.toml");
    let next = home.path().join("next");
    fs::create_dir(&next).unwrap();
    fs::write(next.join("a.md"), "ΟΣ").unwrap();
    let has_index = |session: &mut Session| {
        session.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "search_vault")
    };
    assert!(!has_index(&mut session));
    fs::write(&path,format!("vaults=[{next:?}]\nauto_index=false\n[ollama]\nurl='unused'\nmodel='test'\n[index]\nbackend='qdrant'")).unwrap();
    assert!(has_index(&mut session));
    for query in ["ΟΣ", "ος", "οσ"] {
        assert!(text(&session.tool("simple_search", json!({"query":query}))).contains("a.md"));
    }
    text(&session.tool("append_content", json!({"filepath":"a.md","content":"!"})));
    assert_eq!(fs::read_to_string(next.join("a.md")).unwrap(), "ΟΣ!");
    assert_eq!(
        fs::read_to_string(home.path().join("vault/a.md")).unwrap(),
        "Привет мир [[b]]"
    );
    fs::write(&path, "vaults=[").unwrap();
    assert_eq!(
        session.tool("write_file", json!({"filepath":"a.md","content":"bad"}))["isError"],
        true
    );
    assert_eq!(fs::read_to_string(next.join("a.md")).unwrap(), "ΟΣ!");
    fs::write(&path, "vaults=[]").unwrap();
    assert!(!has_index(&mut session));
}

#[test]
fn recent_keeps_newest_then_lexical_ties() {
    let home = fixture();
    let vault = home.path().join("vault");
    let now = std::time::SystemTime::now();
    for (name, age) in [("a.md", 10), ("b.md", 10), ("z.md", 1)] {
        fs::File::create(vault.join(name))
            .unwrap()
            .set_modified(now - std::time::Duration::from_secs(age))
            .unwrap();
    }
    let mut session = Session::connect(&home, false);
    let reply = session.tool("recent_changes", json!({"limit":2}));
    let result = text(&reply);
    assert!(result.find("z.md").unwrap() < result.find("a.md").unwrap());
    assert!(!result.contains("b.md"));
}

#[test]
fn background_worker_reloads_auto_index_without_mcp_requests() {
    use std::time::Duration;
    let home = fixture();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let _session = Session::connect(&home, false);
    let path = home.path().join(".config/memok/config.toml");
    let root = home.path().join("replacement");
    fs::create_dir(&root).unwrap();
    let config = format!(
        "vaults=[{root:?}]\nauto_index=true\nwatch_mode='native'\n[ollama]\nurl='http://{}'\nmodel='test'\n[index]\nbackend='qdrant'",
        server.server_addr()
    );
    fs::write(&path, &config).unwrap();
    let request = server
        .recv_timeout(Duration::from_secs(6))
        .unwrap()
        .expect("new root should trigger indexing");
    assert_eq!(request.url(), "/api/embed");
    fs::write(&path, config.replace("auto_index=true", "auto_index=false")).unwrap();
    request
        .respond(tiny_http::Response::from_string(
            r#"{"embeddings":[[0.25,0.75]]}"#,
        ))
        .unwrap();
    fs::write(root.join("change.md"), "changed").unwrap();
    assert!(
        server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .is_none()
    );
}

#[test]
fn adding_a_vault_cannot_redirect_an_existing_relative_write() {
    let home = fixture();
    let primary = home.path().join("vault");
    let other = home.path().join("Private");
    fs::create_dir(primary.join("Private")).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(primary.join("Private/a.md"), "work draft").unwrap();
    fs::write(other.join("a.md"), "personal").unwrap();
    let mut client = Session::connect(&home, true);
    let result = client.tool("simple_search", json!({"query":"work draft"}));
    let path = text(&result).split("**").nth(1).unwrap();
    fs::write(
        home.path().join(".config/memok/config.toml"),
        format!("vaults=[{primary:?},{other:?}]"),
    )
    .unwrap();
    for tool in ["append_content", "write_file"] {
        assert_eq!(
            client.tool(tool, json!({"filepath":path,"content":"changed"}))["isError"],
            true
        );
    }
    assert_eq!(fs::read_to_string(other.join("a.md")).unwrap(), "personal");
    assert_eq!(
        fs::read_to_string(primary.join("Private/a.md")).unwrap(),
        "work draft"
    );
}

#[test]
fn same_named_vaults_return_distinct_reusable_paths() {
    let home = fixture();
    let a = home.path().join("vault");
    let b = home.path().join("other/vault");
    fs::create_dir_all(&b).unwrap();
    fs::write(b.join("a.md"), "other").unwrap();
    let config = home.path().join(".config/memok/config.toml");
    fs::write(&config, format!("vaults=[{a:?},{b:?}]")).unwrap();
    let mut session = Session::connect(&home, true);
    let result = session.tool("simple_search", json!({"query":"Привет мир"}));
    let path = text(&result).split("**").nth(1).unwrap();
    fs::write(&config, format!("vaults=[{b:?},{a:?}]")).unwrap();
    assert_eq!(
        text(&session.tool("get_file", json!({"filepath":path}))),
        "Привет мир [[b]]"
    );
    text(&session.tool("append_content", json!({"filepath":path,"content":"!"})));
    assert_eq!(
        fs::read_to_string(a.join("a.md")).unwrap(),
        "Привет мир [[b]]!"
    );
    assert_eq!(fs::read_to_string(b.join("a.md")).unwrap(), "other");
    fs::write(&config, format!("vaults=[{b:?}]")).unwrap();
    assert_eq!(
        session.tool("write_file", json!({"filepath":path,"content":"x"}))["isError"],
        true
    );
}

fn sqlite_fixture() -> TempDir {
    let home = fixture();
    let result = Command::new(BIN)
        .env("HOME", home.path())
        .args([
            "init",
            "--backend",
            "sqlite",
            "--embedding-model",
            "none",
            "--check",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let config = home.path().join(".config/memok/config.toml");
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    table.insert("auto_index".into(), false.into());
    fs::write(config, toml::to_string(&table).unwrap()).unwrap();
    home
}

fn rebuild(home: &TempDir) {
    let output = Command::new(BIN)
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn sqlite_offline_context_filters_facts_and_replaces_obsolete_terms() {
    let home = sqlite_fixture();
    let path = home.path().join("vault/a.md");
    fs::write(&path,"---\ntags: [rust]\nupdated: '2026-12-01'\ntype: project\n---\n# Notes\n- [decision] Привет\n- depends_on [[b]]\n```\n- [decision] fake\n```").unwrap();
    rebuild(&home);
    let mut reader = Session::connect(&home, false);
    let explained = reader.tool("search_vault", json!({"query":"привет","explain":true}));
    assert!(text(&explained).contains("keyword; preview contains привет"));
    assert!(text(&reader.tool("search_vault", json!({"query":"привет"}))).contains("a.md"));
    let result=reader.tool("build_context",json!({"tag":"rust","metadata":{"type":"project"},"since":"2026-11-30","category":"decision","relation":"depends_on"}));
    let body = text(&result);
    assert!(
        body.contains("L7 [decision] Привет")
            && body.contains("depends_on [[b]]")
            && !body.contains("fake"),
        "{body}"
    );
    assert!(text(&reader.tool("build_context", json!({"until":"2025-01-01"}))).is_empty());
    assert!(
        text(&reader.tool("build_context", json!({"filepath":"b.md"}))).contains("a.md (via b.md)")
    );
    assert_eq!(
        text(&reader.tool("build_context", json!({"max_chars":20})))
            .chars()
            .count(),
        20
    );
    fs::write(&path, "Replacement").unwrap();
    rebuild(&home);
    assert!(!text(&reader.tool("search_vault", json!({"query":"привет"}))).contains("a.md"));
    assert!(text(&reader.tool("search_vault", json!({"query":"Replacement"}))).contains("a.md"));
}

#[test]
fn structured_edits_preserve_neighbors_and_refuse_ambiguous_or_unwritable_targets() {
    let home = sqlite_fixture();
    let path = home.path().join("vault/a.md");
    let original = "---\r\ntype: task\r\n---\r\n# A\r\n## B\r\nold\r\n# C\r\nold\r\n";
    fs::write(&path, original).unwrap();
    let mut reader = Session::connect(&home, false);
    let edit = json!({"filepath":"a.md","section":"B","content":"new"});
    assert_eq!(reader.tool("edit_note", edit.clone())["isError"], true);
    let result = reader.tool(
        "validate_note",
        json!({"filepath":"a.md","required_fields":["type","owner"],"required_sections":["B","D"]}),
    );
    let validation: Value = serde_json::from_str(text(&result)).unwrap();
    assert_eq!(
        validation["errors"],
        json!(["Missing field: owner", "Missing section: D"])
    );
    let mut writer = Session::connect(&home, true);
    assert_eq!(
        writer.tool(
            "edit_note",
            json!({"filepath":"a.md","find":"old","content":"lost"})
        )["isError"],
        true
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    text(&writer.tool("edit_note", edit));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replacen("old", "new", 1)
    );
    assert_eq!(
        writer.tool("move_note", json!({"filepath":"a.md","destination":"b.md"}))["isError"],
        true
    );
    text(&writer.tool(
        "move_note",
        json!({"filepath":"a.md","destination":"renamed.md"}),
    ));
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(path.with_file_name("renamed.md")).unwrap(),
        original.replacen("old", "new", 1)
    );
}

#[test]
fn sqlite_migration_keeps_text_index_and_ranks_real_vectors() {
    let home = sqlite_fixture();
    rebuild(&home);
    let file = home.path().join(".config/memok/config.toml");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    table["ollama"]["url"] = format!("http://{}", server.server_addr()).into();
    fs::write(&file, toml::to_string(&table).unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        for _ in 0..5 {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .unwrap();
            let data: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let inputs = data["input"].as_array().unwrap();
            let vectors: Vec<_> = inputs
                .iter()
                .map(|s| {
                    if s.as_str().unwrap().contains("Привет") {
                        [0., 1.]
                    } else {
                        [1., 0.]
                    }
                })
                .collect();
            request
                .respond(tiny_http::Response::from_string(
                    json!({"embeddings":vectors}).to_string(),
                ))
                .unwrap();
        }
    });
    let result = Command::new(BIN)
        .env("HOME", home.path())
        .args(["migrate", "--embedding-model", "demo", "--yes"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(file.with_file_name("memok.sqlite3").exists());
    let mut reader = Session::connect(&home, false);
    for mode in ["semantic", "hybrid"] {
        let result = reader.tool(
            "search_vault",
            json!({"query":"Second","mode":mode,"limit":1}),
        );
        assert!(text(&result).contains("b.md"), "{result}");
    }
    worker.join().unwrap();
}

#[test]
fn context_reviews_explicit_conflicts_and_honors_byte_budget() {
    let home = sqlite_fixture();
    let vault = home.path().join("vault");
    fs::write(
        vault.join("a.md"),
        "---\nupdated: '2020-01-01'\n---\n- [decision] Язык=Rust",
    )
    .unwrap();
    fs::write(vault.join("b.md"), "- [decision] Язык=Swift").unwrap();
    rebuild(&home);
    let mut reader = Session::connect(&home, false);
    let result = reader.tool(
        "build_context",
        json!({"query":"ЯЗЫК","review":true,"stale_before":"2025-01-01"}),
    );
    assert!(text(&result).contains("differs from a.md L4"), "{result}");
    assert!(text(&result).contains("stale update date"));
    let result = reader.tool("build_context", json!({"query":"ЯЗЫК","max_tokens":32}));
    assert!(!text(&result).is_empty() && text(&result).len() <= 32);
}

#[test]
fn review_context_only_reports_matching_evidence() {
    let home = sqlite_fixture();
    let vault = home.path().join("vault");
    for (path, language) in [("a.md", "Rust"), ("b.md", "Swift")] {
        fs::write(vault.join(path),format!("- [decision] database=SQLite\n- [private] language={language}\n- depends_on [[other]]")).unwrap();
    }
    rebuild(&home);
    let mut reader = Session::connect(&home, false);
    let result = reader.tool(
        "build_context",
        json!({"category":"decision","review":true}),
    );
    let output = text(&result);
    assert!(output.contains("database=SQLite"));
    assert!(
        !output.contains("language") && !output.contains("depends_on"),
        "{output}"
    );
}

#[test]
fn review_moves_preserve_index_visibility_and_ignore_example_links() {
    let home = sqlite_fixture();
    let vault = home.path().join("vault");
    fs::write(vault.join("a.md"), "~~~md\n[[b]]\n~~~\nactual").unwrap();
    let mut writer = Session::connect(&home, true);
    text(&writer.tool(
        "move_note",
        json!({"filepath":"a.md","destination":"new.MD"}),
    ));
    rebuild(&home);
    assert!(text(&writer.tool("search_vault", json!({"query":"actual"}))).contains("new.MD"));
    assert!(
        !text(&writer.tool("get_note_connections", json!({"filepath":"b.md"}))).contains("new.MD")
    );
}

#[test]
fn review_edits_preserve_empty_sibling_headings_and_reject_overlaps() {
    let home = sqlite_fixture();
    let path = home.path().join("vault/a.md");
    let mut writer = Session::connect(&home, true);
    fs::write(&path, "# A\nold\n#\naaa\n").unwrap();
    text(&writer.tool(
        "edit_note",
        json!({"filepath":"a.md","section":"A","content":"new"}),
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "# A\nnew\n#\naaa\n");
    assert_eq!(
        writer.tool(
            "edit_note",
            json!({"filepath":"a.md","find":"aa","content":"x"})
        )["isError"],
        true
    );
}

#[test]
fn review_rejects_invalid_dates_in_context() {
    let home = sqlite_fixture();
    fs::write(
        home.path().join("vault/a.md"),
        "---\nupdated: '2026-02-31'\n---\ninvalid",
    )
    .unwrap();
    rebuild(&home);
    let mut reader = Session::connect(&home, false);
    assert_eq!(
        reader.tool("build_context", json!({"since":"yesterday"}))["isError"],
        true
    );
    assert!(
        !text(&reader.tool("build_context", json!({"since":"2026-01-01"}))).contains("invalid")
    );
}

#[test]
fn review_preserves_underlined_siblings_and_limits_direct_context() {
    let home = sqlite_fixture();
    let path = home.path().join("vault/a.md");
    fs::write(&path, "# A\nold\n\nNext\n====\n[[b]]\n").unwrap();
    let mut writer = Session::connect(&home, true);
    text(&writer.tool(
        "edit_note",
        json!({"filepath":"a.md","section":"A","content":"new"}),
    ));
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("new\n\nNext\n====\n[[b]]\n"), "{saved}");
    rebuild(&home);
    let result = writer.tool("build_context", json!({"filepath":"a.md","hops":0}));
    assert!(text(&result).contains("a.md (direct)") && !text(&result).contains("b.md (via"));
    assert_eq!(
        writer.tool(
            "build_context",
            json!({"filepath":"a.md","hops":0,"vault":"missing"})
        )["isError"],
        true
    );
}

fn json_tool(session: &mut Session, name: &str, args: Value) -> Value {
    serde_json::from_str(text(&session.tool(name, args))).unwrap()
}

#[test]
fn partial_read_protects_the_full_revision_across_writers() {
    let home = sqlite_fixture();
    let file = home.path().join("vault/a.md");
    fs::write(&file, "# Plan\r\nFirst\r\nПривет\r\n# Other\r\nOld").unwrap();
    let mut client = Session::connect(&home, true);
    let partial = json_tool(
        &mut client,
        "get_file",
        json!({"filepath":"a.md","section":"Plan","start_line":2,"end_line":2,"max_chars":3,"include_checksum":true}),
    );
    assert_eq!(partial["content"], "При");
    let all = json_tool(
        &mut client,
        "get_file",
        json!({"filepath":"a.md","include_checksum":true}),
    );
    assert_eq!(partial["checksum"], all["checksum"]);
    let changed = "# Plan\nFirst\nПривет\n# Other\nNew";
    fs::write(&file, changed).unwrap();
    for name in ["edit_note", "move_note", "append_content", "write_file"] {
        let result=client.tool(name,json!({"filepath":"a.md","destination":"moved.md","content":"new","section":"Plan","expected_checksum":partial["checksum"]}));
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(fs::read_to_string(&file).unwrap(), changed);
    }
    let latest = json_tool(
        &mut client,
        "get_file",
        json!({"filepath":"a.md","include_checksum":true}),
    );
    text(&client.tool("edit_note",json!({"filepath":"a.md","section":"Plan","content":"Ready","expected_checksum":latest["checksum"]})));
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "# Plan\nReady\n# Other\nNew"
    );
}

#[test]
fn filtered_search_schema_and_health_use_the_same_visible_notes() {
    let home = sqlite_fixture();
    let vault = home.path().join("vault");
    fs::create_dir(vault.join("Plans")).unwrap();
    for (ignore, path) in [(".gitignore", "private.md"), (".memokignore", "skip.md")] {
        fs::write(vault.join(ignore), path).unwrap();
        fs::write(vault.join(path), "private").unwrap();
    }
    let note = "---\ntags: [rust]\n---\n# Plan\n- [decision] green tea from:2026-01-01 until:2026-01-31\n[[missing]]";
    for path in ["a.md", "Plans/tea.md"] {
        fs::write(vault.join(path), note).unwrap();
    }
    fs::write(vault.join("b.md"), "- [decision] tea from:2026-02-30").unwrap();
    rebuild(&home);
    let mut session = Session::connect(&home, false);
    let health = json_tool(&mut session, "doctor", json!({}));
    assert_eq!(health["indexed"], 3, "{health}");
    assert_eq!(health["duplicates"].as_array().unwrap().len(), 1);
    assert_eq!(health["links"].as_array().unwrap().len(), 2);
    assert_eq!(
        json_tool(&mut session, "validate_note", json!({"filepath":"b.md"}))["valid"],
        false
    );
    let schema = json_tool(
        &mut session,
        "infer_schema",
        json!({"filepaths":["a.md","Plans/tea.md","b.md"]}),
    );
    assert_eq!(schema["required_sections"], json!(["Plan"]));
    assert_eq!(schema["required_fields"], json!(["tags"]));
    assert_eq!(schema["invalid"], 1);
    let result=session.tool("search_vault",json!({"query":"coffee OR \"green tea\" AND tag:rust NOT milk","mode":"boolean","folder":"Plans"}));
    assert!(
        text(&result).contains("Plans/tea.md") && !text(&result).contains("**a.md"),
        "{result}"
    );
    for (day, n) in [
        ("2025-12-31", 0),
        ("2026-01-01", 1),
        ("2026-01-31", 1),
        ("2026-02-01", 0),
    ] {
        let hits = json_tool(
            &mut session,
            "search_facts",
            json!({"query":"tea","category":"decision","folder":"Plans","valid_at":day}),
        );
        assert_eq!(hits.as_array().unwrap().len(), n, "{hits}");
    }
}

#[test]
fn journal_resumes_after_restart_and_ignores_identical_content() {
    let home = sqlite_fixture();
    rebuild(&home);
    let page = json_tool(
        &mut Session::connect(&home, false),
        "changes",
        json!({"limit":1}),
    );
    assert_eq!(page["has_more"], true, "{page}");
    let page = json_tool(
        &mut Session::connect(&home, false),
        "changes",
        json!({"after":page["next_after"]}),
    );
    assert_eq!(page["changes"].as_array().unwrap().len(), 1);
    rebuild(&home);
    fs::write(home.path().join("vault/a.md"), "new").unwrap();
    fs::remove_file(home.path().join("vault/b.md")).unwrap();
    rebuild(&home);
    let delta = json_tool(
        &mut Session::connect(&home, false),
        "changes",
        json!({"after":page["next_after"]}),
    );
    assert_eq!(delta["changes"].as_array().unwrap().len(), 2, "{delta}");
    assert_eq!(delta["changes"][0]["kind"], "updated");
    assert_eq!(delta["changes"][1]["kind"], "removed");
}

#[test]
fn chat_import_respects_active_branch_and_preserves_user_edits() {
    let home = fixture();
    let export = home.path().join("export.json");
    let dest = home.path().join("vault/Chats");
    fs::write(&export,json!([
        {"current_node":"b","mapping":{"a":{"message":{"author":{"role":"user"},"content":{"parts":["Question"]}}},"b":{"parent":"a","message":{"author":{"role":"assistant"},"content":{"parts":["Answer"]}}},"c":{"message":{"author":{"role":"assistant"},"content":{"parts":["Discarded"]}}}}},
        {"name":"Claude","chat_messages":[{"sender":"human","text":"Hello"}]}
    ]).to_string()).unwrap();
    let run = |dry: bool| {
        let mut cmd = Command::new(BIN);
        cmd.env("HOME", home.path())
            .arg("import-chats")
            .arg(&export)
            .args(["--into", "Chats"]);
        if dry {
            cmd.arg("--dry-run");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(run(true).contains("Would import 2"));
    assert!(!dest.exists());
    assert!(run(false).contains("Imported 2"));
    let paths: Vec<_> = fs::read_dir(dest)
        .unwrap()
        .map(|p| p.unwrap().path())
        .collect();
    assert_eq!(paths.len(), 2);
    let combined = paths
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect::<String>();
    assert!(
        combined.contains("Question")
            && combined.contains("Answer")
            && combined.contains("Hello")
            && !combined.contains("Discarded")
    );
    fs::write(&paths[0], "manual").unwrap();
    assert!(run(false).contains("skipped 2"));
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "manual");
}

#[test]
fn semantic_facts_reuse_cached_vectors_across_processes_and_isolate_models() {
    let home = sqlite_fixture();
    fs::write(
        home.path().join("vault/a.md"),
        "- [fact] cat\n- [fact] tree\n- [fact] cat",
    )
    .unwrap();
    rebuild(&home);
    let file = home.path().join(".config/memok/config.toml");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    table["ollama"]["url"] = format!("http://{}", server.server_addr()).into();
    let worker = std::thread::spawn(move || {
        let mut sent = vec![];
        for _ in 0..5 {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .unwrap();
            let data: Value = serde_json::from_reader(request.as_reader()).unwrap();
            let embeddings: Vec<_> = data["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| if s == "tree" { [1., 0.] } else { [0., 1.] })
                .collect();
            sent.push(data["input"].clone());
            request
                .respond(tiny_http::Response::from_string(
                    json!({"embeddings":embeddings}).to_string(),
                ))
                .unwrap();
        }
        sent
    });
    for model in ["fixture-a", "fixture-a", "fixture-b"] {
        table["ollama"]["model"] = model.into();
        fs::write(&file, toml::to_string(&table).unwrap()).unwrap();
        let hits = json_tool(
            &mut Session::connect(&home, false),
            "search_facts",
            json!({"query":"kitten","mode":"semantic"}),
        );
        assert_eq!(hits[0]["fact"]["text"], "cat");
        assert_eq!(hits[1]["fact"]["text"], "cat");
        assert_eq!(hits[2]["fact"]["text"], "tree");
    }
    assert_eq!(
        json!(worker.join().unwrap()),
        json!([
            ["kitten"],
            ["cat", "tree"],
            ["kitten"],
            ["kitten"],
            ["cat", "tree"]
        ])
    );
}

#[test]
fn review_ignores_validity_metadata_and_combines_date_with_relation() {
    let home = sqlite_fixture();
    fs::write(home.path().join("vault/a.md"),"- [decision] db=SQLite from:2026-01-01\n- [decision] db=SQLite until:2026-12-31\n- depends_on [[b]]").unwrap();
    rebuild(&home);
    let mut session = Session::connect(&home, false);
    let result = session.tool(
        "build_context",
        json!({"review":true,"valid_at":"2026-06-01","relation":"depends_on"}),
    );
    let body = text(&result);
    assert!(
        body.contains("depends_on") && body.contains("db=SQLite") && !body.contains("differs"),
        "{body}"
    );
}

#[test]
fn boolean_search_skips_unavailable_sibling_vault() {
    let home = sqlite_fixture();
    let config = home.path().join(".config/memok/config.toml");
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    table["vaults"]
        .as_array_mut()
        .unwrap()
        .push(home.path().join("offline").to_str().unwrap().into());
    fs::write(config, toml::to_string(&table).unwrap()).unwrap();
    let mut reader = Session::connect(&home, false);
    let result = reader.tool(
        "search_vault",
        json!({"mode":"boolean","vault":"vault","query":"Привет"}),
    );
    assert!(text(&result).contains("a.md"));
}

#[test]
fn rejected_migration_does_not_report_removals() {
    let home = sqlite_fixture();
    rebuild(&home);
    let initial = json_tool(&mut Session::connect(&home, false), "changes", json!({}));
    let cfg = home.path().join(".config/memok/config.toml");
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
    table["ollama"]["model"] = "previous".into();
    fs::write(cfg, toml::to_string(&table).unwrap()).unwrap();
    for file in ["a.md", "b.md"] {
        fs::remove_file(home.path().join("vault").join(file)).unwrap();
    }
    let migration = Command::new(BIN)
        .env("HOME", home.path())
        .args(["migrate", "--embedding-model", "none", "--yes"])
        .output()
        .unwrap();
    assert!(!migration.status.success());
    assert!(
        String::from_utf8_lossy(&migration.stderr).contains("appears empty"),
        "{migration:?}"
    );
    let delta = json_tool(
        &mut Session::connect(&home, false),
        "changes",
        json!({"after":initial["next_after"]}),
    );
    assert_eq!(delta["changes"], json!([]));
}

#[test]
fn sqlite_batches_keep_passages_with_their_notes_and_isolate_bad_rows() {
    let home = sqlite_fixture();
    rebuild(&home);
    let db = rusqlite::Connection::open(home.path().join(".config/memok/memok.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_one BEFORE INSERT ON notes WHEN new.path='sample33.md'
        BEGIN SELECT RAISE(ABORT,'bad row'); END;",
    )
    .unwrap();
    for i in 0..70 {
        fs::write(
            home.path().join(format!("vault/sample{i}.md")),
            format!("# Entry\nmarker{i}.\n\n## Details\nmarker{i}."),
        )
        .unwrap();
    }
    let result = Command::new(BIN)
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("sample33.md"));
    let count = || {
        db.query_row("SELECT count(DISTINCT n.id) FROM notes n JOIN parts p ON n.id=p.note
        WHERE n.path GLOB 'sample*.md' AND instr(p.body,'marker'||substr(n.path,7,length(n.path)-9)||'.')>0",
        [],|r|r.get::<_,i64>(0)).unwrap()
    };
    assert_eq!(count(), 69);
    db.execute_batch("DROP TRIGGER reject_one").unwrap();
    rebuild(&home);
    assert_eq!(count(), 70);
}

#[test]
fn sqlite_reports_each_failed_path_once_across_batches() {
    let home = sqlite_fixture();
    rebuild(&home);
    let db = rusqlite::Connection::open(home.path().join(".config/memok/memok.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_samples BEFORE INSERT ON notes WHEN new.path LIKE 'broken%'
        BEGIN SELECT RAISE(ABORT,'invalid note'); END;",
    )
    .unwrap();
    for i in 0..70 {
        fs::write(home.path().join(format!("vault/broken{i}.md")), "content").unwrap();
    }
    let output = Command::new(BIN)
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    for i in 0..70 {
        assert_eq!(
            error
                .matches(&format!("broken{i}.md: invalid note"))
                .count(),
            1,
            "{error}"
        );
    }
    assert_eq!(error.matches("broken").count(), 70, "{error}");
}

#[test]
fn layers_preserve_sources_and_hide_private_content() {
    let home = sqlite_fixture();
    let path = home.path().join("vault/a.md");
    fs::write(&path, format!("---\npermalink: main/train\n---\n# Rail\nExpress leaves at dawn.\n<private>hiddenmarker</private>\n- [decision] Use platform two.\n{}", "body ".repeat(200))).unwrap();
    rebuild(&home);
    let mut m = Session::connect(&home, false);
    let get = |level| json!({"filepath":"memory://main/train","level":level});
    let short = m.tool("get_file", get("L0"));
    assert_eq!(text(&short), "Express leaves at dawn.");
    let medium = m.tool("get_file", get("L1"));
    assert!(text(&medium).contains("platform two"));
    let full = m.tool("get_file", get("L2"));
    assert!(text(&full).len() > 900 && !text(&full).contains("hiddenmarker"));
    let hits = m.tool(
        "search_vault",
        json!({"query":"Express","level":"L0","max_chars":80}),
    );
    assert!(text(&hits).contains("a.md") && text(&hits).chars().count() <= 80);
    assert!(!text(&m.tool("search_vault", json!({"query":"hiddenmarker"}))).contains("a.md"));
    assert!(m.tool("get_file", get("L3"))["isError"] == true);
    fs::rename(&path, home.path().join("vault/train.md")).unwrap();
    rebuild(&home);
    assert_eq!(text(&m.tool("get_file", get("L0"))), text(&short));
}

#[test]
fn scoped_memory_keeps_evidence_conflicts_and_corrections() {
    let home = sqlite_fixture();
    let mut m = Session::connect(&home, true);
    let mut args =
        json!({"scope":"project","owner":"demo","key":"storage","value":"SQLite","source":"a.md"});
    assert!(Session::connect(&home, false).tool("remember", args.clone())["isError"] == true);
    text(&m.tool("remember", args.clone()));
    text(&m.tool("remember", args.clone()));
    args["source"] = json!("b.md");
    text(&m.tool("remember", args.clone()));
    args["value"] = json!("PostgreSQL");
    text(&m.tool("remember", args.clone()));
    let read = json!({"scope":"project","owner":"demo","key":"storage","history":true});
    let state = json_tool(&mut m, "recall_memory", read.clone());
    assert_eq!(state["history"].as_array().unwrap().len(), 3);
    assert_eq!(state["current"]["SQLite"].as_array().unwrap().len(), 2);
    assert_eq!(state["conflict"], true);
    args["action"] = json!("correct");
    text(&m.tool("remember", args.clone()));
    let state = json_tool(&mut m, "recall_memory", read);
    assert_eq!(state["conflict"], false);
    assert_eq!(state["history"].as_array().unwrap().len(), 4);
    assert!(state["current"].get("SQLite").is_none());
    assert_eq!(
        json_tool(
            &mut m,
            "recall_memory",
            json!({"scope":"agent","owner":"demo","key":"storage"})
        )["current"],
        json!({})
    );
    args["owner"] = json!("../escape");
    assert!(m.tool("remember", args)["isError"] == true);
}

#[test]
fn feedback_changes_only_the_rated_query_and_can_be_cleared() {
    let home = sqlite_fixture();
    for path in ["a.md", "b.md"] {
        fs::write(home.path().join("vault").join(path), "rail timetable").unwrap()
    }
    rebuild(&home);
    let mut m = Session::connect(&home, true);
    let query = json!({"query":"rail","limit":1});
    let first = m.tool("search_vault", query.clone());
    let other = if text(&first).contains("a.md") {
        "b.md"
    } else {
        "a.md"
    };
    let vote = json!({"query":"rail","filepath":other,"rating":"up"});
    assert_eq!(
        Session::connect(&home, false).tool("search_feedback", vote.clone())["isError"],
        true
    );
    text(&m.tool("search_feedback", vote.clone()));
    assert!(text(&m.tool("search_vault", query.clone())).contains(other));
    assert!(!text(&m.tool("search_vault", json!({"query":"timetable","limit":1}))).contains(other));
    text(&m.tool(
        "search_feedback",
        json!({"query":"rail","filepath":other,"rating":"clear"}),
    ));
    assert_eq!(text(&m.tool("search_vault", query)), text(&first));
}

#[test]
fn ambiguous_or_stale_permalinks_never_return_the_wrong_source() {
    let home = sqlite_fixture();
    let vault = home.path().join("vault");
    let entry = "---\npermalink: docs/shared\n---\nCommon";
    for name in ["a.md", "b.md"] {
        fs::write(vault.join(name), entry).unwrap();
    }
    rebuild(&home);
    let mut session = Session::connect(&home, false);
    let args = json!({"filepath":"memory://docs/shared"});
    assert_eq!(session.tool("get_file", args.clone())["isError"], true);
    fs::write(vault.join("b.md"), "Second").unwrap();
    rebuild(&home);
    assert!(text(&session.tool("get_file", args.clone())).contains("Common"));
    fs::write(vault.join("a.md"), "Different note").unwrap();
    assert_eq!(session.tool("get_file", args)["isError"], true);
}

#[test]
fn redacted_notes_are_safe_from_incomplete_replacements() {
    let home = fixture();
    let path = home.path().join("vault/a.md");
    let body = "Public note\npassword: hiddenmarker\n<private>personal</private>";
    fs::write(&path, body).unwrap();
    let mut m = Session::connect(&home, true);
    let output = m.tool("get_file", json!({"filepath":"a.md"}));
    assert!(!text(&output).contains("hiddenmarker") && !text(&output).contains("personal"));
    assert_eq!(
        m.tool(
            "write_file",
            json!({"filepath":"a.md","content":"Public note"})
        )["isError"],
        true
    );
    assert_eq!(fs::read_to_string(path).unwrap(), body);
}

#[test]
fn scoped_ledger_stays_out_of_search_even_if_ignore_rules_include_hidden_files() {
    let home = sqlite_fixture();
    fs::write(
        home.path().join("vault/.memokignore"),
        "!.memok-memory/\n!.memok-memory/**\n",
    )
    .unwrap();
    let mut session = Session::connect(&home, true);
    let record = json!({"scope":"project","owner":"sample","key":"test","value":"ledgerneedle","source":"a.md"});
    text(&session.tool("remember", record));
    rebuild(&home);
    for (name, empty) in [
        ("simple_search", "No matches for: ledgerneedle"),
        ("search_vault", "No matching indexed notes"),
    ] {
        let result = session.tool(name, json!({"query":"ledgerneedle"}));
        assert_eq!(text(&result), empty, "{name}: {result}");
    }
}

#[test]
fn scoped_memory_rejects_credentials_and_handles_ambiguous_vault_names() {
    let home = sqlite_fixture();
    let config = home.path().join(".config/memok/config.toml");
    let second = home.path().join("other");
    fs::create_dir(&second).unwrap();
    fs::create_dir(home.path().join("vault/vault")).unwrap();
    let mut data: toml::Table = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    data["vaults"]
        .as_array_mut()
        .unwrap()
        .push(second.display().to_string().into());
    fs::write(config, toml::to_string(&data).unwrap()).unwrap();
    let mut session = Session::connect(&home, true);
    let mut args =
        json!({"scope":"agent","owner":"a","key":"status","value":"safe","source":"a.md"});
    text(&session.tool("remember", args.clone()));
    args["value"] = json!("BEARER sample");
    assert_eq!(session.tool("remember", args.clone())["isError"], true);
    let state = json_tool(&mut session, "recall_memory", args);
    assert_eq!(state["current"], json!({"safe":["a.md"]}));
    let body =
        fs::read_to_string(home.path().join("vault/.memok-memory/agent/a/status.md")).unwrap();
    assert!(!body.contains("BEARER"));
}

#[test]
fn feedback_respects_rerank_budget_and_short_response_limit() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let home = sqlite_fixture();
    for i in 0..8 {
        fs::write(home.path().join(format!("vault/doc{i}.md")), "railroad").unwrap();
    }
    rebuild(&home);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let config = home.path().join(".config/memok/config.toml");
    let mut data: toml::Table = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    data["ollama"] = toml::Value::Table(
        toml::from_str(&format!(
            "url='http://{}'\nmodel='stub'\nrerank_model='judge'\nrerank_candidates=3",
            server.server_addr()
        ))
        .unwrap(),
    );
    fs::write(config, toml::to_string(&data).unwrap()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let worker = std::thread::spawn(move || {
        while let Some(req) = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
        {
            assert_eq!(req.url(), "/api/generate");
            count.fetch_add(1, Ordering::SeqCst);
            req.respond(tiny_http::Response::from_string(r#"{"response":"0.7"}"#))
                .unwrap();
        }
    });
    let mut m = Session::connect(&home, true);
    text(&m.tool(
        "search_feedback",
        json!({"query":"railroad","filepath":"doc1.md","rating":"up"}),
    ));
    text(&m.tool(
        "search_vault",
        json!({"query":"railroad","mode":"keyword","limit":1}),
    ));
    worker.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let msg = m.tool(
        "search_vault",
        json!({"query":"railroad","vault":"missing","max_chars":7}),
    );
    assert!(text(&msg).chars().count() <= 7);
}

#[test]
fn compact_catalog_describes_and_runs_extras_without_granting_write_access() {
    let home = sqlite_fixture();
    let mut reader = Session::connect(&home, false);
    let list = reader.request("tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    assert!(tools.len() <= 7);
    assert!(tools.iter().any(|t| t["name"] == "memok_read"));
    assert!(!list.to_string().contains("write_file"));
    let schema = reader.tool("memok_read", json!({"operation":"list_files"}));
    assert!(text(&schema).contains("dirpath"));
    let via = reader.tool(
        "memok_read",
        json!({"operation":"list_files","arguments":{}}),
    );
    assert_eq!(via, reader.tool("list_files", json!({})));
    let write =
        json!({"operation":"write_file","arguments":{"filepath":"new.md","content":"changed"}});
    for tool in ["memok_read", "memok_write"] {
        assert_eq!(reader.tool(tool, write.clone())["isError"], true);
    }
    let mut writer = Session::connect(&home, true);
    assert_eq!(writer.tool("memok_read", write.clone())["isError"], true);
    assert!(
        text(&writer.tool("memok_write", json!({"operation":"write_file"}))).contains("filepath")
    );
    assert!(!home.path().join("vault/new.md").exists());
    text(&writer.tool("memok_write", write));
    assert!(
        fs::read_to_string(home.path().join("vault/new.md"))
            .unwrap()
            .contains("changed")
    );
}

#[test]
fn full_and_filtered_codex_sessions_advertise_individual_tools() {
    let home = sqlite_fixture();
    let root = home.path();
    let codex = root.join(".codex");
    fs::create_dir(&codex).unwrap();
    fs::write(
        codex.join("config.toml"),
        "[mcp_servers.memok]\ncommand='memok'\nargs=['run']\ndisabled_tools=['write_file']\n",
    )
    .unwrap();
    let list = |client: &str, flags: &[&str]| {
        let mut child = Command::new(BIN)
            .arg("run")
            .arg("--allow-write")
            .args(flags)
            .env("HOME", root)
            .env("CODEX_HOME", &codex)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":client,"version":"1"}}})).unwrap();
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
        )
        .unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let reply: Value =
            serde_json::from_slice(output.stdout.split(|&b| b == b'\n').nth(1).unwrap()).unwrap();
        reply["result"]["tools"].clone()
    };
    let full = list("test", &["--full"]);
    assert!(
        full.as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "write_file")
    );
    assert!(!full.to_string().contains("memok_write"));
    assert_eq!(list("codex_cli_rs", &[]), full);
    assert_ne!(list("test", &[]), full);
}
