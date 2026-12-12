use crate::vault::Vaults;
use dialoguer::{Input, Select};
use std::{fs, io, path::Path};

const COMMANDS: &[(&str, &[&str])] = &[
    ("Set up MemOk", &["init"]),
    ("Start MCP", &["run"]),
    ("Stop MCP", &["stop"]),
    ("Connect an MCP client", &["connect"]),
    ("Disconnect an MCP client", &["disconnect"]),
    ("Show logs", &["logs"]),
    ("Check service status", &["status"]),
    ("List vaults", &["vaults"]),
    ("Open the dashboard", &["dashboard"]),
    ("Stop the dashboard", &["dashboard", "stop"]),
    ("Open a note in Obsidian", &["open"]),
    ("Reindex vaults", &["reindex"]),
    ("Switch embedding model", &["migrate"]),
    ("Edit configuration", &["config", "edit"]),
    ("Check for updates", &["update"]),
    ("Show version", &["version"]),
    ("Show help", &["help"]),
    ("Quit", &[]),
];

pub fn choose(path: &Path) -> io::Result<Option<Vec<String>>> {
    let labels: Vec<_> = COMMANDS.iter().map(|(label, _)| *label).collect();
    let Some(selection) = select("Choose a MemOk command", &labels)? else {
        return Ok(None);
    };
    let mut args: Vec<_> = COMMANDS[selection]
        .1
        .iter()
        .map(|arg| (*arg).into())
        .collect();
    match COMMANDS[selection].1 {
        [] => return Ok(None),
        ["connect"] | ["disconnect"] => {
            let clients = ["codex", "claude-code", "claude-desktop", "opencode", "pi"];
            let Some(client) = select("Choose an MCP client", &clients)? else {
                return Ok(None);
            };
            args.push(clients[client].into());
        }
        ["migrate"] => args.extend(["--embedding-model".into(), prompt("New embedding model")?]),
        ["open"] => {
            let vaults: Vaults =
                toml::from_str(&fs::read_to_string(path)?).map_err(io::Error::other)?;
            let roots: Vec<_> = vaults
                .roots()
                .iter()
                .map(|root| root.display().to_string())
                .collect();
            let root = match roots.as_slice() {
                [] => prompt("Absolute path to the Obsidian vault")?,
                [root] => root.clone(),
                _ => {
                    let Some(index) = select("Choose a vault", &roots)? else {
                        return Ok(None);
                    };
                    roots[index].clone()
                }
            };
            args.extend([
                "--vault".into(),
                root,
                "--".into(),
                prompt("Markdown note path relative to the vault")?,
            ]);
        }
        _ => {}
    }
    Ok(Some(args))
}

fn select(prompt: &str, items: &[impl std::fmt::Display]) -> io::Result<Option<usize>> {
    Select::new()
        .with_prompt(prompt)
        .items(items)
        .default(0)
        .interact_opt()
        .map_err(io::Error::other)
}

fn prompt(label: &str) -> io::Result<String> {
    Input::new()
        .with_prompt(label)
        .interact_text()
        .map_err(io::Error::other)
}
