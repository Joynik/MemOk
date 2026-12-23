use jsonc_parser::{ParseOptions, parse_to_serde_value};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env_remove("OPENCODE_CONFIG")
        .env_remove("PI_CODING_AGENT_DIR")
        .args(args)
        .output()
        .unwrap()
}

fn assert_ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn read_json(path: &Path) -> Value {
    parse_to_serde_value(&fs::read_to_string(path).unwrap(), &ParseOptions::default()).unwrap()
}

#[test]
fn setup_previews_then_saves_without_clobbering_existing_settings() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let vault = root.join("vault one");
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    let path = root.join(".config/memok/config.toml");
    let args = [
        "init",
        "--vault",
        vault.to_str().unwrap(),
        "--backend",
        "postgres",
        "--database-url",
        "postgresql://user:fixture-secret@localhost/memok",
        "--dashboard-port",
        "9123",
        "--client",
        "codex",
        "--client-write",
        "claude-code",
    ];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    let result = assert_ok(cli(root, &dry));
    assert!(!result.contains("fixture-secret"));
    assert!(!path.exists());
    assert!(!root.join(".codex/config.toml").exists());
    assert_ok(cli(root, &args));
    let text = fs::read_to_string(&path).unwrap();
    let cfg: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(cfg["index"]["backend"].as_str(), Some("postgres"));
    assert_eq!(cfg["dashboard"]["port"].as_integer(), Some(9123));
    assert_eq!(cfg["vaults"].as_array().unwrap().len(), 1);
    assert_ok(cli(root, &args));
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    let codex: toml::Table =
        toml::from_str(&fs::read_to_string(root.join(".codex/config.toml")).unwrap()).unwrap();
    assert_eq!(
        codex["mcp_servers"]["memok"]["args"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let claude = read_json(&root.join(".claude.json"));
    assert_eq!(
        claude["mcpServers"]["memok"]["args"],
        json!(["run", "--allow-write"])
    );
}

#[test]
fn registers_all_clients_and_disconnects_only_memok() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let desktop = if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    };
    let clients = [
        ("claude-code", ".claude.json", "mcpServers"),
        ("claude-desktop", desktop, "mcpServers"),
        ("opencode", ".config/opencode/opencode.jsonc", "mcp"),
        ("pi", ".pi/agent/mcp.json", "mcpServers"),
    ];
    fs::create_dir_all(root.join(".codex")).unwrap();
    fs::write(
        root.join(".codex/config.toml"),
        "# keep comment\n[mcp_servers.other]\ncommand = \"other\"\n",
    )
    .unwrap();
    assert_ok(cli(root, &["connect", "codex"]));
    for (client, path, key) in clients {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let fixture = if client == "opencode" {
            "{\n // keep this comment\n \"mcp\": {\"other\":{\"type\":\"local\",\"command\":[\"other\"]}},\n}\n".into()
        } else {
            serde_json::to_string(&json!({key:{"other":{"command":"other"}},"preserve":true}))
                .unwrap()
        };
        fs::write(&path, fixture).unwrap();
        assert_ok(cli(root, &["connect", client]));
        let first = read_json(&path);
        assert_eq!(
            first[key]["memok"]["command"].is_array(),
            client == "opencode"
        );
        assert_ok(cli(root, &["connect", client, "--allow-write"]));
        let upgraded = read_json(&path);
        let argv = if client == "opencode" {
            &upgraded[key]["memok"]["command"]
        } else {
            &upgraded[key]["memok"]["args"]
        };
        assert_eq!(argv.as_array().unwrap().last().unwrap(), "--allow-write");
        assert_eq!(first[key]["other"], upgraded[key]["other"]);
    }
    assert_ok(cli(root, &["disconnect"]));
    for (_, path, key) in clients {
        let path = root.join(path);
        let config = read_json(&path);
        assert!(config[key].get("memok").is_none());
        assert!(config[key]["other"].is_object());
        if key == "mcp" {
            assert!(
                fs::read_to_string(path)
                    .unwrap()
                    .contains("// keep this comment")
            );
        }
    }
    let codex = fs::read_to_string(root.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("# keep comment") && codex.contains("[mcp_servers.other]"));
    assert!(!codex.contains("[mcp_servers.memok]"));
}

#[test]
fn rejects_foreign_memok_entries_and_invalid_config_without_overwriting() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let config = root.join(".claude.json");
    let foreign = r#"{"mcpServers":{"memok":{"command":"someone-else","args":["serve"]}}}"#;
    fs::write(&config, foreign).unwrap();
    assert!(!cli(root, &["connect", "claude-code"]).status.success());
    assert_ok(cli(root, &["disconnect", "claude-code"]));
    assert_eq!(fs::read_to_string(&config).unwrap(), foreign);
    fs::write(&config, "{invalid").unwrap();
    assert!(!cli(root, &["connect", "claude-code"]).status.success());
    assert_eq!(fs::read_to_string(&config).unwrap(), "{invalid");
}

#[test]
fn setup_rejects_invalid_model_choices_before_saving() {
    let home = tempfile::tempdir().unwrap();
    let vault = home.path().join("notes");
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    for (backend, model) in [("sqlite", "local:unknown"), ("qdrant", "none")] {
        let result = cli(
            home.path(),
            &[
                "init",
                "--vault",
                vault.to_str().unwrap(),
                "--backend",
                backend,
                "--embedding-model",
                model,
            ],
        );
        assert!(!result.status.success());
        assert!(!home.path().join(".config/memok/config.toml").exists());
    }
}

#[test]
fn new_configs_default_to_sqlite_e5_and_preserve_explicit_choices() {
    for (backend, model) in [
        ("sqlite", "local:e5-small"),
        ("qdrant", "local:minilm"),
        ("postgres", "qwen3-embedding:0.6b"),
        ("sqlite", "none"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let vault = root.join("notes");
        fs::create_dir_all(vault.join(".obsidian")).unwrap();
        let path = root.join(".config/memok/config.toml");
        let check = || {
            let config: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(config["index"]["backend"].as_str(), Some(backend));
            assert_eq!(config["ollama"]["model"].as_str(), Some(model));
        };
        let mut args = vec!["init", "--vault", vault.to_str().unwrap()];
        if model == "local:e5-small" {
            assert_ok(cli(root, &["config", "path"]));
            check();
        } else {
            args.extend(["--backend", backend, "--embedding-model", model]);
        }
        assert_ok(cli(root, &args));
        check();
        assert_ok(cli(root, &args[..3]));
        check();
    }
}

#[test]
fn fresh_status_does_not_fetch_weights_and_init_keeps_databases_private() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let vault = root.join("notes");
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    fs::write(vault.join("one.md"), "one").unwrap();
    let dir = root.join(".config/memok");
    assert_ok(cli(root, &["init", "--vault", vault.to_str().unwrap()]));
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let status = assert_ok(cli(root, &["status"]));
    assert!(status.contains("local:e5-small") && !dir.join("models").exists());
    assert_ok(cli(root, &["init", "--embedding-model", "none"]));
    assert_ok(cli(root, &["reindex"]));
    for name in ["memok.sqlite3", "changes.sqlite3"] {
        assert_eq!(
            fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let path = dir.join("config.toml");
    let original = fs::read(&path).unwrap();
    let rejected = cli(root, &["init", "--embedding-model", "local:minilm"]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("memok migrate"));
    assert_eq!(fs::read(path).unwrap(), original);
}
