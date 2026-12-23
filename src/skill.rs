//! Install the bundled skill independently of the MCP configuration.
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
const FILES: [(&str, &str); 3] = [
    ("SKILL.md", include_str!("../skills/memok/SKILL.md")),
    (
        "agents/openai.yaml",
        include_str!("../skills/memok/agents/openai.yaml"),
    ),
    (
        "references/memory.md",
        include_str!("../skills/memok/references/memory.md"),
    ),
];

pub fn install(args: &[String]) -> io::Result<()> {
    let dry = match args {
        [action] if action == "install" => false,
        [action, flag] if action == "install" && flag == "--dry-run" => true,
        _ => return Err(io::Error::other("Use skill install [--dry-run]")),
    };
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| io::Error::other("HOME is not set"))?;
    let parent = PathBuf::from(home).join(".agents/skills");
    let target = parent.join("memok");
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.is_dir() && matches_bundle(&target)? {
                println!("Already installed: {}", target.display());
                return Ok(());
            }
            return Err(io::Error::other(format!(
                "Existing skill left unchanged: {}",
                target.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if dry {
        println!("Would install {}", target.display());
        return Ok(());
    }
    fs::create_dir_all(&parent)?;
    let staging = tempfile::tempdir_in(&parent)?;
    for (name, body) in FILES {
        let path = staging.path().join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, body)?;
    }
    let dir = fs::File::open(&parent)?;
    rustix::fs::renameat_with(
        &dir,
        staging.path().file_name().unwrap(),
        &dir,
        "memok",
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    println!("Installed {}", target.display());
    Ok(())
}

fn matches_bundle(target: &Path) -> io::Result<bool> {
    for (name, expected) in FILES {
        let path = target.join(name);
        if !fs::symlink_metadata(path.parent().unwrap())?.is_dir() {
            return Ok(false);
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() != expected.len() as u64 {
            return Ok(false);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let mut contents = Vec::with_capacity(expected.len());
        file.take(expected.len() as u64 + 1)
            .read_to_end(&mut contents)?;
        if contents != expected.as_bytes() {
            return Ok(false);
        }
    }
    Ok(true)
}
