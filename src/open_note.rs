use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

fn expand(path: &str) -> io::Result<PathBuf> {
    if path == "~" || path.starts_with("~/") {
        let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
        return Ok(PathBuf::from(home).join(path.strip_prefix("~/").unwrap_or_default()));
    }
    Ok(path.into())
}

pub fn run(args: &[String]) -> io::Result<()> {
    let mut vault = None;
    let mut base = PathBuf::from(".");
    let mut notes = Vec::new();
    let mut dry_run = false;
    let mut positional = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if positional {
            notes.push(arg);
            continue;
        }
        match arg.as_str() {
            "--vault" => {
                vault =
                    Some(expand(args.next().ok_or_else(|| {
                        io::Error::other("Pass a path after --vault")
                    })?)?)
            }
            "--base" => {
                base = expand(
                    args.next()
                        .ok_or_else(|| io::Error::other("Pass a directory after --base"))?,
                )?
            }
            "--dry-run" => dry_run = true,
            "--" => positional = true,
            arg if arg.starts_with('-') => {
                return Err(io::Error::other(format!("Unknown option: {arg}")));
            }
            _ => notes.push(arg),
        }
    }
    let vault = vault
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("Pass an absolute vault path with --vault"))?
        .canonicalize()?;
    if !vault.join(".obsidian").is_dir() {
        return Err(io::Error::other("The vault has no .obsidian directory"));
    }
    let base = vault.join(base).canonicalize()?;
    if !base.is_dir() || !base.starts_with(&vault) {
        return Err(io::Error::other("--base must be inside the vault"));
    }
    if notes.is_empty() {
        return Err(io::Error::other("Pass at least one existing Markdown note"));
    }
    let approved = notes
        .into_iter()
        .map(|note| prepare(&vault, &base, note))
        .collect::<io::Result<Vec<_>>>()?;
    for (path, hash, uri) in &approved {
        if dry_run {
            println!("{uri}");
        } else {
            if Sha256::digest(fs::read(path)?).as_slice() != hash {
                return Err(io::Error::other("Note changed after validation"));
            }
            let status = if cfg!(target_os = "macos") {
                Command::new("open")
                    .args(["-a", "Obsidian", uri])
                    .status()?
            } else {
                Command::new("xdg-open").arg(uri).status()?
            };
            if !status.success() {
                return Err(io::Error::other("Obsidian could not open the note"));
            }
        }
    }
    if !dry_run {
        for (path, hash, _) in &approved {
            if Sha256::digest(fs::read(path)?).as_slice() != hash {
                return Err(io::Error::other("Note changed during desktop dispatch"));
            }
        }
        println!("Dispatched {} Obsidian tab requests", approved.len());
    }
    Ok(())
}

fn prepare(vault: &Path, base: &Path, note: &str) -> io::Result<(PathBuf, [u8; 32], String)> {
    let path = base.join(expand(note)?).canonicalize()?;
    if !path.starts_with(vault)
        || !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err(io::Error::other(format!(
            "Expected an existing Markdown note inside the vault: {note}"
        )));
    }
    let text = path
        .to_str()
        .filter(|path| !path.contains('#'))
        .ok_or_else(|| io::Error::other("Obsidian path must be UTF-8 and cannot contain #"))?;
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("path", text)
        .append_pair("paneType", "tab")
        .finish()
        .replace('+', "%20");
    let uri = format!("obsidian://open?{query}");
    let hash: [u8; 32] = Sha256::digest(fs::read(&path)?).into();
    Ok((path, hash, uri))
}
