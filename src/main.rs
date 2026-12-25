mod clients;
mod config;
mod dashboard;
mod import;
mod index;
mod index_worker;
mod knowledge;
mod local_model;
mod mcp;
mod memory;
mod menu;
mod migrate;
mod ollama;
mod open_note;
mod privacy;
mod release;
mod runtime;
mod search_metrics;
mod setup;
mod skill;
mod storage;
mod summary;
mod text;
mod vault;
mod workspace;

use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const HELP: &str = "\
MemOk

  memok init [--vault PATH] [--backend qdrant|postgres|sqlite] [--embedding-model MODEL] [--check] [--dry-run]
  memok init [--archive DIRECTORY] [--include-archive] [--clear-exclusions]
  memok connect CLIENT|all [--allow-write] [--full] [--dry-run]
  memok disconnect [CLIENT|all] [--dry-run]
  Clients: codex, claude-code, claude-desktop, opencode, pi, antigravity
  memok skill install [--dry-run]
  memok run [--allow-write] [--full]
  memok stop
  memok status
  memok vaults
  memok open --vault PATH [--base DIRECTORY] [--dry-run] NOTE ...
  memok logs [--lines N] [--follow] [--dashboard]
  memok dashboard [--no-open | stop | restart | serve [PORT]]
  memok migrate [--embedding-model MODEL] [--backend BACKEND] [--dry-run] [--yes]
  memok doctor
  memok import-chats FILE --into FOLDER [--capture-decisions] [--dry-run]
  memok reindex
  memok config path
  memok config edit
  memok --version
  memok version
  memok update
";

const DEFAULT_CONFIG: &str = r#"vaults = []
excluded_directories = ["Archive"]
auto_index = true
memory_auto_accept = false
watch_mode = "auto"
poll_interval_seconds = 10

[ollama]
url = "http://127.0.0.1:11434"
model = "local:e5-small"
batch_size = 16
workers = 1
timeout_seconds = 30
# rerank_model = "your-ollama-generation-model"
# rerank_candidates = 20

[index]
backend = "sqlite"
qdrant_url = "http://127.0.0.1:6333"
qdrant_collection = "memok"
postgres_url = "postgresql://localhost/memok"
search_language = "russian"

[dashboard]
port = 8765
"#;

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to a string cannot fail");
    }
    out
}

fn config_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    Ok(PathBuf::from(home).join(".config/memok/config.toml"))
}

fn config_directory(path: &Path) -> io::Result<()> {
    let directory = path.parent().expect("config path has a parent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
}

fn create_config(path: &Path) -> io::Result<()> {
    config_directory(path)?;
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(DEFAULT_CONFIG.as_bytes())?;
            file.sync_all()
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.file_type().is_file() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "config is not a regular file",
                ))
            }
        }
        Err(error) => Err(error),
    }
}

fn run() -> io::Result<()> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    let path = config_path()?;
    if args.is_empty() && io::stdin().is_terminal() && io::stderr().is_terminal() {
        create_config(&path)?;
        let Some(selected) = menu::choose(&path)? else {
            return Ok(());
        };
        args = selected;
    }
    match args.as_slice() {
        [command, rest @ ..] if command == "init" => return setup::run(&path, rest),
        [command, rest @ ..] if matches!(command.as_str(), "connect" | "disconnect") => {
            return clients::register(rest, command == "connect");
        }
        [command, rest @ ..] if command == "skill" => return skill::install(rest),
        _ => create_config(&path)?,
    }

    match args.as_slice() {
        [] => print!("{HELP}"),
        [arg] if arg == "--help" || arg == "help" => print!("{HELP}"),
        [arg] if arg == "--version" => {
            println!("memok {}", env!("CARGO_PKG_VERSION"));
        }
        [arg] if matches!(arg.as_str(), "version" | "-v" | "-V") => release::report(false),
        [arg] if arg == "update" => release::report(true),
        [command, rest @ ..]
            if command == "run"
                && rest
                    .iter()
                    .all(|f| matches!(f.as_str(), "--full" | "--allow-write")) =>
        {
            mcp::serve(
                rest.iter().any(|f| f == "--allow-write"),
                rest.iter().any(|f| f == "--full"),
                &path,
            )?;
        }
        [command] if command == "dashboard" => runtime::dashboard_start(&path, true, false)?,
        [command, action] if command == "dashboard" && action == "--no-open" => {
            runtime::dashboard_start(&path, false, false)?
        }
        [command, action] if command == "dashboard" && action == "restart" => {
            runtime::dashboard_start(&path, true, true)?
        }
        [command, action, option]
            if command == "dashboard" && action == "restart" && option == "--no-open" =>
        {
            runtime::dashboard_start(&path, false, true)?
        }
        [command, action] if command == "dashboard" && action == "stop" => {
            println!(
                "{}",
                if runtime::dashboard_stop(&path)? {
                    "Dashboard stopped"
                } else {
                    "Dashboard is not running"
                }
            );
        }
        [command] if command == "stop" => {
            println!("Stopped {} MemOk MCP servers", runtime::stop_mcp(&path)?)
        }
        [command, rest @ ..] if command == "logs" => runtime::logs(&path, rest)?,
        [command, rest @ ..] if command == "open" => open_note::run(rest)?,
        [command] if command == "vaults" => {
            let vaults: vault::Vaults =
                toml::from_str(&fs::read_to_string(&path)?).map_err(io::Error::other)?;
            for root in vaults.roots() {
                println!("{}", root.display());
            }
        }
        [command, action] if command == "dashboard" && action == "serve" => {
            dashboard::serve(&path, None)?
        }
        [command, action, port] if command == "dashboard" && action == "serve" => {
            dashboard::serve(&path, Some(port.parse::<u16>().map_err(io::Error::other)?))?;
        }
        [command, rest @ ..] if command == "migrate" => migrate::run(&path, rest)?,
        [command] if command == "doctor" => {
            let (config, vaults) = index::load(&path)?;
            println!("{}", index::doctor(&config, &vaults)?);
        }
        [command, rest @ ..] if command == "import-chats" => import::run(&path, rest)?,
        [command] if command == "reindex" => {
            let count = if io::stderr().is_terminal() {
                index::sync_interactive(&path, menu::russian(&path))?
            } else {
                index::sync(&path, true)?
            };
            println!("Indexed {count} notes");
        }
        [command] if command == "status" => {
            let text = fs::read_to_string(&path)?;
            #[derive(serde::Deserialize)]
            struct Status {
                #[serde(flatten)]
                vaults: vault::Vaults,
                ollama: ollama::Settings,
            }
            let table: toml::Table = toml::from_str(&text).map_err(io::Error::other)?;
            let config = table.clone().try_into::<index::Config>().ok();
            let Status {
                vaults,
                ollama: settings,
            } = table.try_into().map_err(io::Error::other)?;
            for root in vaults.roots() {
                println!(
                    "Vault: {} ({})",
                    root.display(),
                    if root.is_dir() {
                        "available"
                    } else {
                        "missing"
                    }
                );
            }
            println!("{}", index_worker::State::report(&path)?);
            if let Some(settings) = &config {
                match index::inventory(settings, &vaults) {
                    Ok(notes) => {
                        println!("{}: {} notes indexed", settings.index.backend, notes.len())
                    }
                    Err(error) => println!("{}: {error}", settings.index.backend),
                }
            }
            if let Some(port) = runtime::dashboard_port(&path)? {
                println!("Dashboard: http://127.0.0.1:{port}");
            } else {
                println!("Dashboard: stopped");
            }
            if config.as_ref().is_some_and(index::Config::text_only) {
                println!("SQLite text-only mode");
                return Ok(());
            }
            if settings.model.starts_with("local:") {
                local_model::resolve(&settings.model)?;
                println!("Configured local model {} (not probed)", settings.model);
                return Ok(());
            }
            let dimension = ollama::Ollama::new(&settings).dimension()?;
            println!(
                "Embedding model {} returned {dimension} dimensions",
                settings.model
            );
        }
        [command, action] if command == "config" && action == "path" => {
            println!("{}", path.display());
        }
        [command, action] if command == "config" && action == "edit" => {
            let editor = std::env::var_os("VISUAL")
                .or_else(|| std::env::var_os("EDITOR"))
                .unwrap_or_else(|| "vi".into());
            if !Command::new(editor).arg(&path).status()?.success() {
                return Err(io::Error::other("editor exited unsuccessfully"));
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown command; see memok --help",
            ));
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("memok: {error}");
            ExitCode::FAILURE
        }
    }
}
