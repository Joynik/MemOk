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
}

impl Client {
    pub const ALL: [Self; 5] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::OpenCode,
        Self::Pi,
    ];

    pub fn parse(name: &str) -> io::Result<Self> {
        match name {
            "codex" => Ok(Self::Codex),
            "claude-code" => Ok(Self::ClaudeCode),
            "claude-desktop" => Ok(Self::ClaudeDesktop),
            "opencode" => Ok(Self::OpenCode),
            "pi" => Ok(Self::Pi),
            _ => Err(io::Error::other(
                "Choose codex, claude-code, claude-desktop, opencode, or pi",
            )),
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
            Self::Pi => std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".pi/agent"))
                .join("mcp.json"),
        })
    }

    pub fn apply(self, write: Option<bool>, dry_run: bool) -> io::Result<()> {
        let path = self.path()?;
        let existing = read_config(&path)?;
        if write.is_none() && existing.is_none() {
            return Ok(());
        }
        let binary = std::env::current_exe()?;
        let binary = binary
            .to_str()
            .ok_or_else(|| io::Error::other("MemOk executable path must be UTF-8"))?;
        let args = if write == Some(true) {
            &["run", "--allow-write"][..]
        } else {
            &["run"][..]
        };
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

fn ours(command: Option<&str>, args: Option<Vec<&str>>) -> bool {
    command.is_some_and(|command| {
        Path::new(command)
            .file_name()
            .is_some_and(|name| name == NAME)
    }) && args
        .as_deref()
        .is_some_and(|args| matches!(args, ["run"] | ["run", "--allow-write"]))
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
        if !ours(command, current_args.clone()) {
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
        if !ours(old_binary, old_args.clone()) {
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

pub fn connect(args: &[String]) -> io::Result<()> {
    let (client, options) = args
        .split_first()
        .ok_or_else(|| io::Error::other("Pass an MCP client name"))?;
    if options
        .iter()
        .any(|arg| !matches!(arg.as_str(), "--allow-write" | "--dry-run"))
    {
        return Err(io::Error::other(
            "Use connect CLIENT [--allow-write] [--dry-run]",
        ));
    }
    Client::parse(client)?.apply(
        Some(options.iter().any(|arg| arg == "--allow-write")),
        options.iter().any(|arg| arg == "--dry-run"),
    )
}

pub fn disconnect(args: &[String]) -> io::Result<()> {
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let names: Vec<_> = args.iter().filter(|arg| *arg != "--dry-run").collect();
    match names.as_slice() {
        [] => {
            let mut errors = Vec::new();
            for client in Client::ALL {
                if let Err(error) = client.apply(None, dry_run) {
                    errors.push(format!("{client}: {error}"));
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(io::Error::other(errors.join("\n")))
            }
        }
        [name] => Client::parse(name)?.apply(None, dry_run),
        _ => Err(io::Error::other("Use disconnect [CLIENT] [--dry-run]")),
    }
}
