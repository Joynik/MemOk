use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue, CstRootNode},
    parse_to_serde_value,
};
use serde_json::Value;
use std::{
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use toml_edit::{Array, DocumentMut, Item, Table, value};

const NAME: &str = "memok";

#[derive(Clone, Copy)]
pub enum Client {
    Codex,
    ClaudeCode,
    ClaudeDesktop,
    OpenCode,
    Pi,
    Antigravity,
}

impl Client {
    pub const ALL: [Self; 6] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::OpenCode,
        Self::Pi,
        Self::Antigravity,
    ];

    pub fn parse(name: &str) -> io::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|client| client.id() == name)
            .ok_or_else(|| {
                io::Error::other(
                    "Choose codex, claude-code, claude-desktop, opencode, pi, or antigravity",
                )
            })
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::ClaudeDesktop => "claude-desktop",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
        }
    }

    fn path(self) -> io::Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("HOME is not set"))?;
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Ok(match self {
            Self::Codex => std::env::var_os("CODEX_HOME")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
            Self::ClaudeCode => home.join(".claude.json"),
            Self::ClaudeDesktop if cfg!(target_os = "macos") => {
                home.join("Library/Application Support/Claude/claude_desktop_config.json")
            }
            Self::ClaudeDesktop => xdg.join("Claude/claude_desktop_config.json"),
            Self::OpenCode => {
                if let Some(config) =
                    std::env::var_os("OPENCODE_CONFIG").filter(|path| !path.is_empty())
                {
                    PathBuf::from(config)
                } else {
                    let directory = xdg.join("opencode");
                    let jsonc = directory.join("opencode.jsonc");
                    if jsonc.exists() {
                        jsonc
                    } else {
                        directory.join("opencode.json")
                    }
                }
            }
            Self::Antigravity => home.join(".gemini/config/mcp_config.json"),
            Self::Pi => std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".pi/agent"))
                .join("mcp.json"),
        })
    }

    pub fn apply(self, write: Option<bool>, full: bool, dry_run: bool) -> io::Result<()> {
        let path = self.path()?;
        let existing = read_config(&path)?;
        if write.is_none() && existing.is_none() {
            return Ok(());
        }
        let full = if matches!(self, Self::Codex) && write.is_some() {
            codex_mode(existing.as_deref(), full)?
        } else {
            full
        };
        let binary = registration_binary(std::env::current_exe()?);
        let binary = binary
            .to_str()
            .ok_or_else(|| io::Error::other("MemOk executable path must be UTF-8"))?;
        let mut argv = vec!["run"];
        if full {
            argv.push("--full");
        }
        if write == Some(true) {
            argv.push("--allow-write");
        }
        let args = argv.as_slice();
        let changed = match self {
            Self::Codex => update_toml(
                existing.as_deref().unwrap_or(""),
                binary,
                args,
                write.is_some(),
            ),
            _ => update_json(
                self,
                existing.as_deref().unwrap_or("{}\n"),
                binary,
                args,
                write.is_some(),
            ),
        }?;
        if let Some(text) = changed {
            if !dry_run {
                replace_config(&path, existing.as_deref(), &text)?;
            }
            println!(
                "{}{} MemOk {} {}",
                if dry_run { "Would " } else { "" },
                if write.is_some() {
                    "connect"
                } else {
                    "disconnect"
                },
                if write.is_some() { "to" } else { "from" },
                self
            );
        }
        Ok(())
    }
}

impl fmt::Display for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
            Self::Antigravity => "Antigravity",
        })
    }
}

pub fn read_config(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::read_to_string(path).map(Some),
        Ok(_) => Err(io::Error::other(format!(
            "Expected a regular configuration file at {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn replace_config(path: &Path, original: Option<&str>, text: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    if read_config(path)?.as_deref() != original {
        return Err(io::Error::other(format!(
            "Configuration changed while editing {}",
            path.display()
        )));
    }
    if original.is_none() {
        file.persist_noclobber(path).map_err(io::Error::other)?;
    } else {
        file.persist(path).map_err(io::Error::other)?;
    }
    Ok(())
}

// A Homebrew upgrade removes the versioned Cellar directory. Only use
// the prefix link when it resolves to this exact executable.
fn registration_binary(binary: PathBuf) -> PathBuf {
    if let Some(cellar) = binary.ancestors().nth(4)
        && cellar.ends_with("Cellar")
        && binary.ends_with("bin/memok")
        && let Some(prefix) = cellar.parent()
    {
        let link = prefix.join("bin/memok");
        if let (Ok(target), Ok(current)) = (link.canonicalize(), binary.canonicalize())
            && target == current
        {
            return link;
        }
    }
    binary
}

fn codex_mode(source: Option<&str>, full: bool) -> io::Result<bool> {
    let Some(source) = source else {
        return Ok(full);
    };
    let doc = source
        .parse::<toml::Table>()
        .map_err(|_| io::Error::other("Cannot verify Codex tool policies"))?;
    let Some(entry) = doc.get("mcp_servers").and_then(|v| v.get(NAME)) else {
        return Ok(full);
    };
    let filters = ["disabled_tools", "enabled_tools"]
        .into_iter()
        .filter_map(|key| entry.get(key)?.as_array())
        .flatten()
        .filter_map(|v| v.as_str());
    let rules = entry
        .get("tools")
        .and_then(|v| v.as_table())
        .into_iter()
        .flat_map(|table| table.keys().map(String::as_str));
    let mut individual = full;
    let mut grouped = false;
    for name in filters.chain(rules) {
        if matches!(name, "memok_read" | "memok_write") {
            grouped = true;
        } else if crate::mcp::group(name).is_some() {
            individual = true;
        }
    }
    if grouped && individual {
        return Err(io::Error::other(
            "Codex tool rules mix compact groups and individual operations. Choose one tool mode.",
        ));
    }
    Ok(individual)
}

// Existing registrations may predate compact mode.
pub fn codex_individual_tools(full: bool) -> io::Result<bool> {
    let source = read_config(&Client::Codex.path()?)?;
    codex_mode(source.as_deref(), full)
}

#[test]
fn codex_group_policies_must_not_be_bypassed_by_switching_modes() {
    let grouped = "[mcp_servers.memok]\ndisabled_tools=['memok_write','search_vault']";
    assert!(!codex_mode(Some(grouped), false).unwrap());
    assert!(codex_mode(Some(grouped), true).is_err());
    assert!(
        codex_mode(
            Some("[mcp_servers.memok]\ndisabled_tools=['memok_write','list_files']"),
            false
        )
        .is_err()
    );
}

fn ours(binary: &str, command: Option<&str>, args: Option<&[&str]>) -> bool {
    let Some(["run", flags @ ..]) = args else {
        return false;
    };
    command.is_some_and(|cmd| {
        cmd == binary || Path::new(cmd).file_name().is_some_and(|name| name == NAME)
    }) && flags
        .iter()
        .all(|flag| matches!(*flag, "--full" | "--allow-write"))
}

fn update_toml(source: &str, binary: &str, args: &[&str], add: bool) -> io::Result<Option<String>> {
    let mut doc: DocumentMut = source.parse().map_err(io::Error::other)?;
    if doc.get("mcp_servers").is_none() {
        if !add {
            return Ok(None);
        }
        doc["mcp_servers"] = Item::Table(Table::new());
    }
    let servers = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| io::Error::other("Codex mcp_servers must be a table"))?;
    if let Some(existing) = servers.get(NAME) {
        let existing = existing
            .as_table_like()
            .ok_or_else(|| io::Error::other("Existing memok entry is not a table"))?;
        let command = existing.get("command").and_then(Item::as_str);
        let current_args = existing
            .get("args")
            .and_then(Item::as_array)
            .and_then(|args| {
                args.iter()
                    .map(|arg| arg.as_str())
                    .collect::<Option<Vec<_>>>()
            });
        if !ours(binary, command, current_args.as_deref()) {
            if !add {
                return Ok(None);
            }
            return Err(io::Error::other(
                "Codex already has an unrelated entry named memok",
            ));
        }
        if add && command == Some(binary) && current_args.as_deref() == Some(args) {
            return Ok(None);
        }
    } else if !add {
        return Ok(None);
    }
    if add {
        if servers.get(NAME).is_none() {
            servers.insert(NAME, Item::Table(Table::new()));
        }
        let entry = servers
            .get_mut(NAME)
            .and_then(Item::as_table_like_mut)
            .expect("validated table");
        entry.insert("command", value(binary));
        entry.insert("args", value(args.iter().copied().collect::<Array>()));
    } else {
        servers.remove(NAME);
    }
    Ok(Some(doc.to_string()))
}

fn update_json(
    client: Client,
    source: &str,
    binary: &str,
    args: &[&str],
    add: bool,
) -> io::Result<Option<String>> {
    let opencode = matches!(client, Client::OpenCode);
    let field = if opencode { "mcp" } else { "mcpServers" };
    let options = ParseOptions::default();
    let root = CstRootNode::parse(source, &options).map_err(io::Error::other)?;
    let object = root
        .object_value_or_create()
        .ok_or_else(|| io::Error::other("Client configuration must be an object"))?;
    if !add && object.get(field).is_none() {
        return Ok(None);
    }
    let servers = object
        .object_value_or_create(field)
        .ok_or_else(|| io::Error::other("Client MCP configuration must be an object"))?;
    let current = servers.get(NAME);
    let (command, args_value) = if opencode {
        let tokens: Vec<_> = std::iter::once(binary)
            .chain(args.iter().copied())
            .map(CstInputValue::from)
            .collect();
        (CstInputValue::Array(tokens), None)
    } else {
        let tokens = args.iter().copied().map(CstInputValue::from).collect();
        (binary.into(), Some(CstInputValue::Array(tokens)))
    };
    if let Some(current) = current {
        let old: Value = parse_to_serde_value(
            &current
                .value()
                .ok_or_else(|| io::Error::other("Client MCP entry has no value"))?
                .to_string(),
            &options,
        )
        .map_err(io::Error::other)?;
        let (old_binary, old_args) = if opencode {
            let values = old["command"].as_array();
            (
                values.and_then(|args| args.first()?.as_str()),
                values.and_then(|args| {
                    args.iter()
                        .skip(1)
                        .map(Value::as_str)
                        .collect::<Option<Vec<_>>>()
                }),
            )
        } else {
            (
                old["command"].as_str(),
                old["args"]
                    .as_array()
                    .and_then(|args| args.iter().map(Value::as_str).collect::<Option<Vec<_>>>()),
            )
        };
        if !ours(binary, old_binary, old_args.as_deref()) {
            if !add {
                return Ok(None);
            }
            return Err(io::Error::other(format!(
                "{client} already has an unrelated entry named memok"
            )));
        }
        if !add {
            current.remove();
            return Ok(Some(root.to_string()));
        }
        if old_binary == Some(binary) && old_args.as_deref() == Some(args) {
            return Ok(None);
        }
    } else if !add {
        return Ok(None);
    }
    let entry = servers
        .object_value_or_create(NAME)
        .expect("validated entry object");
    set_json(&entry, "command", command);
    if let Some(args) = args_value {
        set_json(&entry, "args", args);
    }
    if opencode {
        set_json(&entry, "type", "local".into());
        if entry.get("enabled").is_none() {
            entry.append("enabled", true.into());
        }
    } else if matches!(client, Client::ClaudeCode) && entry.get("type").is_none() {
        entry.append("type", "stdio".into());
    }
    let mut result = root.to_string();
    if !result.ends_with('\n') {
        result.push('\n');
    }
    Ok(Some(result))
}

fn set_json(object: &jsonc_parser::cst::CstObject, key: &str, value: CstInputValue) {
    if let Some(existing) = object.get(key) {
        existing.set_value(value);
    } else {
        object.append(key, value);
    }
}

pub fn register(args: &[String], connect: bool) -> io::Result<()> {
    let mut target = None;
    let mut full = false;
    let mut write = false;
    let mut dry = false;
    for arg in args {
        match arg.as_str() {
            "--dry-run" => dry = true,
            "--full" if connect => full = true,
            "--allow-write" if connect => write = true,
            name if target.is_none() && !name.starts_with('-') => target = Some(name),
            _ => return Err(io::Error::other("Invalid client or flag. See memok help")),
        }
    }
    let access = connect.then_some(write);
    match target {
        None if connect => return Err(io::Error::other("Pass an MCP client name or all")),
        Some("all") | None => {}
        Some(name) => return Client::parse(name)?.apply(access, full, dry),
    }
    let mut errors = Vec::new();
    for client in Client::ALL {
        if let Err(error) = client.apply(access, full, dry) {
            errors.push(format!("{client}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("\n")))
    }
}
