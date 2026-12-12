use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn memok(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memok"));
    command.env("HOME", home);
    command
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct DashboardHome(tempfile::TempDir);

impl Drop for DashboardHome {
    fn drop(&mut self) {
        let _ = memok(self.0.path()).args(["dashboard", "stop"]).output();
    }
}

fn initialize(home: &Path, port: u16) {
    success(memok(home).args(["config", "path"]).output().unwrap());
    let path = home.join(".config/memok/config.toml");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replace("port = 8765", &format!("port = {port}"));
    fs::write(path, config).unwrap();
}

#[test]
fn dashboard_lifecycle_is_independent_and_ignores_unrelated_port() {
    let home = DashboardHome(tempfile::tempdir().unwrap());
    let unrelated = TcpListener::bind("127.0.0.1:0").unwrap();
    let unrelated_address = unrelated.local_addr().unwrap();
    initialize(home.0.path(), unrelated_address.port());
    let cmd = |args: &[&str]| memok(home.0.path()).args(args).output().unwrap();
    assert!(!cmd(&["dashboard", "--no-open"]).status.success());
    assert!(success(cmd(&["dashboard", "stop"])).contains("not running"));
    assert!(TcpStream::connect(unrelated_address).is_ok());
    let path = home.0.path().join(".config/memok/config.toml");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replace(&format!("port = {}", unrelated_address.port()), "port = 0");
    fs::write(path, config).unwrap();

    let start = |args: &[&str]| {
        let line = success(cmd(args));
        line.trim()
            .strip_prefix("Dashboard running at ")
            .unwrap()
            .to_owned()
    };
    let health = |url: &str| -> Value {
        ureq::get(format!("{url}/api/health"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    let first = start(&["dashboard", "--no-open"]);
    let instance = health(&first)["instance"].clone();
    assert_eq!(start(&["dashboard", "--no-open"]), first);
    assert_eq!(health(&first)["instance"], instance);
    let restarted = start(&["dashboard", "restart", "--no-open"]);
    assert_ne!(health(&restarted)["instance"], instance);
    assert!(success(cmd(&["dashboard", "stop"])).contains("Dashboard stopped"));
    assert!(success(cmd(&["dashboard", "stop"])).contains("not running"));
    assert!(success(cmd(&["logs", "--dashboard", "--lines", "1"])).contains("Dashboard running"));
    assert!(TcpStream::connect(unrelated_address).is_ok());
}

fn mcp(home: &Path) -> Process {
    let mut process = Process(
        memok(home)
            .arg("run")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    writeln!(
        process.0.stdin.as_mut().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","method":"ping","id":1})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(process.0.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], 1);
    process
}

#[test]
fn stop_only_affects_mcp_sessions_in_this_configuration() {
    let home = tempfile::tempdir().unwrap();
    let other_home = tempfile::tempdir().unwrap();
    initialize(home.path(), 0);
    initialize(other_home.path(), 0);
    let mut first = mcp(home.path());
    let mut second = mcp(home.path());
    let mut other = mcp(other_home.path());
    assert!(success(memok(home.path()).arg("stop").output().unwrap()).contains("Stopped 2"));
    let deadline = Instant::now() + Duration::from_secs(5);
    for process in [&mut first, &mut second] {
        loop {
            if let Some(status) = process.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(25));
        }
    }
    assert!(other.0.try_wait().unwrap().is_none());
    assert!(
        success(
            memok(home.path())
                .args(["logs", "--lines", "1"])
                .output()
                .unwrap()
        )
        .contains("MCP stop requested")
    );
    assert!(success(memok(home.path()).arg("stop").output().unwrap()).contains("Stopped 0"));
}

#[test]
fn opening_notes_validates_all_paths_before_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let vault = home.path().join("My Vault");
    let base = vault.join("Notes");
    fs::create_dir_all(vault.join(".obsidian")).unwrap();
    fs::create_dir_all(&base).unwrap();
    let note = base.join("A + B.md");
    fs::write(&note, "Example").unwrap();
    let outside = home.path().join("outside.md");
    fs::write(&outside, "Outside").unwrap();
    std::os::unix::fs::symlink(&outside, base.join("escape.md")).unwrap();
    let output = |notes: &[&str]| {
        memok(home.path())
            .args([
                "open",
                "--vault",
                vault.to_str().unwrap(),
                "--base",
                "Notes",
                "--dry-run",
            ])
            .args(notes)
            .output()
            .unwrap()
    };
    let uri = success(output(&["A + B.md"]));
    assert!(uri.contains("My%20Vault%2FNotes%2FA%20%2B%20B.md&paneType=tab"));
    let invalid = output(&["A + B.md", "escape.md"]);
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert_eq!(fs::read_to_string(note).unwrap(), "Example");
}

#[test]
fn no_arguments_print_help_when_stdin_is_not_a_terminal() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("memok run [--allow-write]"));
    assert!(output.stderr.is_empty());
}
