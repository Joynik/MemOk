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
