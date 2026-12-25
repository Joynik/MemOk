use crate::text::{fold, literal_matches};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use ignore::WalkBuilder;
use jiff::{Timestamp, ZonedDateTime};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_yaml_ng::{Mapping, Value as Yaml};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(Deserialize)]
pub struct Vaults {
    #[serde(default)]
    vaults: Vec<PathBuf>,
    #[serde(default)]
    excluded_directories: Vec<String>,
}

impl Vaults {
    pub fn roots(&self) -> &[PathBuf] {
        &self.vaults
    }

    pub fn canonical_roots(&self) -> BTreeSet<PathBuf> {
        self.roots()
            .iter()
            .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
            .collect()
    }

    pub(crate) fn identifier(root: &Path) -> String {
        format!(
            "@{}",
            uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_URL,
                root.as_os_str().as_encoded_bytes()
            )
        )
    }

    fn duplicate_name(&self, root: &Path) -> bool {
        self.roots()
            .iter()
            .any(|other| other != root && other.file_name() == root.file_name())
    }

    pub fn should_rescan(&self, path: &Path) -> bool {
        self.vaults.iter().any(|root| {
            let canonical = root.canonicalize();
            path.strip_prefix(root)
                .or_else(|error| match &canonical {
                    Ok(root) => path.strip_prefix(root),
                    Err(_) => Err(error),
                })
                .is_ok_and(|relative| {
                    !relative.components().any(|part| {
                        let name = part.as_os_str().to_string_lossy();
                        if matches!(name.as_ref(), ".gitignore" | ".memokignore") {
                            return false;
                        }
                        name.starts_with('.')
                            || self.excluded_directories.iter().any(|dir| dir == &name)
                    })
                })
        })
    }

    pub fn index_paths(&self, root: &Path) -> io::Result<BTreeSet<String>> {
        Dir::open_ambient_dir(root, ambient_authority())?;
        self.walk_notes(root)
            .map(|path| path.map(|path| self.label(root, &path)))
            .collect()
    }

    pub fn index_notes(
        &self,
        root: &Path,
    ) -> io::Result<impl Iterator<Item = io::Result<(String, String)>>> {
        self.notes_in(root, Path::new(""))
    }

    pub(crate) fn notes_in(
        &self,
        root: &Path,
        folder: &Path,
    ) -> io::Result<impl Iterator<Item = io::Result<(String, String)>>> {
        let directory = Dir::open_ambient_dir(root, ambient_authority())?;
        Ok(self
            .walk_notes(root)
            .filter(move |path| match path {
                Ok(p) => p.starts_with(folder),
                Err(_) => true,
            })
            .map(move |path| {
                let path = path?;
                let bytes = directory.read(&path).map_err(|error| {
                    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
                })?;
                Ok((self.label(root, &path), decode_note(bytes)))
            }))
    }

    pub fn resolve(&self, input: &str) -> io::Result<(&Path, PathBuf)> {
        let mut roots = self.vaults.iter();
        let default = roots
            .next()
            .ok_or_else(|| io::Error::other("Set vaults in config.toml"))?;
        let path = Path::new(input);
        if path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Expected a path inside a vault",
            ));
        }
        if let Some(Component::Normal(name)) = path.components().next()
            && let Some(id) = name.to_str().and_then(|name| name.strip_prefix('@'))
            && uuid::Uuid::parse_str(id).is_ok()
        {
            let root = self
                .roots()
                .iter()
                .find(|root| name == Self::identifier(root).as_str())
                .ok_or_else(|| io::Error::other("Unknown vault identifier"))?;
            return Ok((root, path.components().skip(1).collect()));
        }
        if self.vaults.len() > 1
            && let Some(Component::Normal(name)) = path.components().next()
        {
            let mut candidates = self
                .vaults
                .iter()
                .filter(|root| root.file_name() == Some(name));
            if let Some(root) = candidates.next() {
                if candidates.next().is_some() {
                    return Err(io::Error::other("Vault name is ambiguous"));
                }
                return Ok((root, path.components().skip(1).collect()));
            }
        }
        Ok((default, path.into()))
    }

    pub(crate) fn resolve_write(&self, filepath: &str) -> io::Result<(&Path, PathBuf)> {
        let (root, path) = self.resolve(filepath)?;
        validate_destination(root, &path)?;
        // A former single-vault path can now look like a vault-qualified path.
        if self.roots().len() > 1
            && let Some(Component::Normal(first)) = Path::new(filepath).components().next()
            && Some(first) == root.file_name()
        {
            let primary = Dir::open_ambient_dir(&self.roots()[0], ambient_authority())?;
            match primary.symlink_metadata(first) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
                Ok(_) => {
                    return Err(io::Error::other(format!(
                        "Ambiguous write. Use {}/{} for the selected vault or {}/{} for the primary vault",
                        Self::identifier(root),
                        path.display(),
                        Self::identifier(&self.roots()[0]),
                        filepath
                    )));
                }
            }
        }
        Ok((root, path))
    }

    pub fn label(&self, root: &Path, path: &Path) -> String {
        if self.vaults.len() > 1 {
            if self.duplicate_name(root) {
                return Path::new(&Self::identifier(root))
                    .join(path)
                    .display()
                    .to_string();
            }
            Path::new(root.file_name().unwrap_or_default())
                .join(path)
                .display()
                .to_string()
        } else {
            path.display().to_string()
        }
    }

    pub fn notes(&self, root: &Path) -> impl Iterator<Item = PathBuf> {
        self.walk_notes(root).filter_map(Result::ok)
    }

    pub(crate) fn walk_notes(&self, root: &Path) -> impl Iterator<Item = io::Result<PathBuf>> {
        let excluded = self.excluded_directories.clone();
        WalkBuilder::new(root)
            .parents(false)
            .git_global(false)
            .git_exclude(false)
            .ignore(false)
            .require_git(false)
            .add_custom_ignore_filename(".memokignore")
            .sort_by_file_name(std::ffi::OsStr::cmp)
            .filter_entry(move |entry| {
                if entry.depth() == 1 && entry.file_name() == crate::memory::DIRECTORY {
                    return false;
                }
                entry.depth() == 0
                    || !entry.file_type().is_some_and(|ty| ty.is_dir())
                    || !excluded
                        .iter()
                        .any(|dir| entry.file_name() == std::ffi::OsStr::new(dir))
            })
            .build()
            .filter_map(move |entry| match entry {
                Err(error) => Some(Err(io::Error::other(error))),
                Ok(entry)
                    if entry.file_type().is_some_and(|t| t.is_file())
                        && markdown_path(entry.path()) =>
                {
                    Some(
                        entry
                            .path()
                            .strip_prefix(root)
                            .map(Path::to_path_buf)
                            .map_err(io::Error::other),
                    )
                }
                Ok(_) => None,
            })
    }

    pub(crate) fn import_new(&self, input: &str, text: &str, dry: bool) -> io::Result<bool> {
        let (root, path) = self.resolve_write(input)?;
        let directory = Dir::open_ambient_dir(root, ambient_authority())?;
        match directory.symlink_metadata(&path) {
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        if dry {
            return Ok(true);
        }
        if let Some(parent) = path.parent() {
            directory.create_dir_all(parent)?;
        }
        let (parent, name) = parent_and_name(&directory, &path)?;
        match publish(parent, name, None, None, |file| {
            file.write_all(text.as_bytes())
        }) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn call(&self, name: &str, args: &Value) -> io::Result<String> {
        self.call_checked(name, args, args)
    }

    pub(crate) fn call_checked(
        &self,
        name: &str,
        args: &Value,
        guard: &Value,
    ) -> io::Result<String> {
        let filepath = || string(args, "filepath");
        match name {
            "list_files" => {
                let (root, path) = self.resolve(args["dirpath"].as_str().unwrap_or_default())?;
                let directory = Dir::open_ambient_dir(root, ambient_authority())?;
                let target = if path.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    &path
                };
                let mut entries = Vec::new();
                let children = match directory.read_dir(target) {
                    Ok(children) => children,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        return Ok(format!(
                            "Not a directory: {}",
                            args["dirpath"].as_str().unwrap_or_default()
                        ));
                    }
                    Err(error) => return Err(error),
                };
                for entry in children {
                    let entry = entry?;
                    if !entry.file_name().to_string_lossy().starts_with('.') {
                        let icon = if entry.file_type()?.is_dir() {
                            "📁"
                        } else {
                            "📄"
                        };
                        entries.push((self.label(root, &path.join(entry.file_name())), icon));
                    }
                }
                entries.sort();
                Ok(if entries.is_empty() {
                    "Empty directory".into()
                } else {
                    entries
                        .into_iter()
                        .map(|(path, icon)| format!("{icon} {path}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            "infer_schema" => {
                let paths = args["filepaths"]
                    .as_array()
                    .filter(|v| !v.is_empty() && v.len() <= 100)
                    .ok_or_else(|| io::Error::other("Provide 1–100 sample files"))?;
                let notes = paths.iter().map(|p| {
                    self.read(
                        p.as_str()
                            .ok_or_else(|| io::Error::other("Invalid sample path"))?,
                    )
                });
                Ok(crate::knowledge::infer(notes)?.to_string())
            }
            "get_files_batch" => {
                let paths = args["filepaths"]
                    .as_array()
                    .ok_or_else(|| io::Error::other("Expected filepaths array"))?;
                if paths.is_empty() || paths.len() > 100 {
                    return Err(io::Error::other("Provide 1–100 files"));
                }
                let mut remaining = match args.get("max_chars") {
                    Some(n) => n
                        .as_u64()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| io::Error::other("Expected positive max_chars"))?
                        as usize,
                    None => usize::MAX,
                };
                let mut out = String::new();
                const MAX: usize = 8 * 1024 * 1024;
                for path in paths {
                    if remaining == 0 {
                        break;
                    }
                    let path = path
                        .as_str()
                        .ok_or_else(|| io::Error::other("Expected string filepath"))?;
                    let header = format!(
                        "{}--- {path} ---\n",
                        if out.is_empty() { "" } else { "\n\n" }
                    );
                    let (root, rel) = self.resolve(path)?;
                    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
                    let content = match dir.metadata(&rel) {
                        Ok(m) if m.is_file() && m.len() > MAX as u64 => {
                            return Err(io::Error::other("File exceeds 8 MiB. Use get_file."));
                        }
                        Ok(m) if m.is_file() => decode_note(dir.read(&rel)?),
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => "[File not found]".into(),
                    };
                    for part in [&header, &content] {
                        let end = if remaining >= part.len() {
                            part.len()
                        } else {
                            part.char_indices()
                                .nth(remaining)
                                .map_or(part.len(), |(i, _)| i)
                        };
                        if out.len() + end > MAX {
                            return Err(io::Error::other(
                                "Batch exceeds 8 MiB. Request fewer files.",
                            ));
                        }
                        out.push_str(&part[..end]);
                        if remaining != usize::MAX {
                            remaining -= part[..end].chars().count();
                        }
                    }
                }
                Ok(out)
            }
            "validate_note" => crate::knowledge::validate(&self.read(filepath()?)?, args),
            "edit_note" | "move_note" => {
                let source = filepath()?;
                let (root, path) = self.resolve_write(source)?;
                let directory = Dir::open_ambient_dir(root, ambient_authority())?;
                if !directory.symlink_metadata(&path)?.is_file() || !markdown_path(&path) {
                    return Err(io::Error::other("Expected a regular Markdown file"));
                }
                if name == "move_note" {
                    verify_revision(&directory, &path, guard)?;
                    let destination = string(args, "destination")?;
                    let (other, target) = self.resolve_write(destination)?;
                    if root != other || !markdown_path(&target) {
                        return Err(io::Error::other("Move within one vault to a Markdown path"));
                    }
                    // Resolve both parents through the vault capability. Only single path
                    // components may reach the no-replace system call.
                    let (from, old) = parent_and_name(&directory, &path)?;
                    let (to, new) = parent_and_name(&directory, &target)?;
                    rustix::fs::renameat_with(
                        &from,
                        old,
                        &to,
                        new,
                        rustix::fs::RenameFlags::NOREPLACE,
                    )?;
                    return Ok(format!("Moved {source} to {destination}"));
                }
                let original = directory.read_to_string(&path)?;
                check_bytes(original.as_bytes(), guard)?;
                let edited = crate::knowledge::edit(&original, args)?;
                replace_checked(&directory, &path, guard, |file| {
                    file.write_all(edited.as_bytes())
                })?;
                Ok(format!("Edited {source}"))
            }
            "write_file" | "append_content" => {
                let filepath = filepath()?;
                let (root, path) = self.resolve_write(filepath)?;
                let directory = Dir::open_ambient_dir(root, ambient_authority())?;
                let content = string(args, "content")?;
                let append = name == "append_content";
                let content = if append {
                    content.into()
                } else {
                    frontmatter(content)?
                };
                if let Some(parent) = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    directory.create_dir_all(parent)?;
                }
                replace_checked(&directory, &path, guard, |file| {
                    if append {
                        match directory.open(&path) {
                            Ok(mut src) => {
                                io::copy(&mut src, file)?;
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                    }
                    file.write_all(content.as_bytes())
                })?;
                Ok(if append {
                    format!("Appended to {filepath}")
                } else {
                    format!("Wrote {filepath} ({} chars)", content.chars().count())
                })
            }
            "simple_search" => self.search(args),
            "recent_changes" => self.recent(args),
            _ => Err(io::Error::other(format!("Unknown tool: {name}"))),
        }
    }

    pub(crate) fn get_file(
        &self,
        args: &Value,
        config: Option<&crate::index::Config>,
    ) -> io::Result<String> {
        let input = string(args, "filepath")?;
        let link = input.strip_prefix("memory://");
        let resolved;
        let path = if let Some(link) = link {
            let config = config.ok_or_else(|| io::Error::other("Permalinks require an index"))?;
            resolved = crate::index::resolve_link(config, self, link)?;
            &resolved
        } else {
            input
        };
        match self.bytes(path) {
            Ok(bytes) => {
                let revision = (args["include_checksum"] == true).then(|| checksum(&bytes));
                let note = decode_note(bytes);
                if let Some(expected) = link
                    && crate::knowledge::Knowledge::from(note.as_str())
                        .fields
                        .get("permalink")
                        .and_then(Value::as_str)
                        != Some(expected)
                {
                    return Err(io::Error::other("Stale permalink. Refresh the index."));
                }
                let content = crate::knowledge::read_slice(&note, args)?;
                let level = crate::summary::Level::parse(args)?;
                let content = if level != crate::summary::Level::Full {
                    level.extract(content, "")
                } else if content.len() == note.len() {
                    note
                } else {
                    content.to_owned()
                };
                let content = crate::summary::bound(content, args)?;
                if let Some(hash) = revision {
                    Ok(json!({"content":content,"checksum":hash}).to_string())
                } else {
                    Ok(content)
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(format!("File not found: {path}"))
            }
            Err(error) => Err(error),
        }
    }
    pub(crate) fn read(&self, input: &str) -> io::Result<String> {
        Ok(decode_note(self.bytes(input)?))
    }
    fn bytes(&self, input: &str) -> io::Result<Vec<u8>> {
        let (root, path) = self.resolve(input)?;
        let directory = Dir::open_ambient_dir(root, ambient_authority())?;
        if !directory.metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Expected a regular file",
            ));
        }
        directory.read(&path)
    }

    fn search(&self, args: &Value) -> io::Result<String> {
        let query = string(args, "query")?.trim();
        if query.is_empty() {
            return Ok("Please provide a search query.".into());
        }
        let needle = fold(query);
        let limit = bounded(args, "limit", 10, 50);
        let context = bounded(args, "context_length", 100, 100_000);
        let mut results = Vec::new();
        for root in self.vaults.iter().take(1) {
            let directory = Dir::open_ambient_dir(root, ambient_authority())?;
            for path in self.notes(root) {
                let Ok(bytes) = directory.read(&path) else {
                    continue;
                };
                let text = decode_note(bytes);
                let excerpts: Vec<_> = literal_matches(&text, &needle, 3)
                    .into_iter()
                    .map(|(start, stop)| {
                        let first = start.saturating_sub(context);
                        let end = stop.saturating_add(context);
                        let excerpt: String = text.chars().skip(first).take(end - first).collect();
                        format!("  ...{}...", excerpt.trim())
                    })
                    .collect();
                if !excerpts.is_empty() {
                    results.push(format!(
                        "**{}**\n{}",
                        self.label(root, &path),
                        excerpts.join("\n")
                    ));
                    if results.len() == limit {
                        return Ok(results.join("\n\n"));
                    }
                }
            }
        }
        Ok(if results.is_empty() {
            format!("No matches for: {query}")
        } else {
            results.join("\n\n")
        })
    }

    fn recent(&self, args: &Value) -> io::Result<String> {
        let days = bounded(args, "days", 30, 36_500);
        let limit = bounded(args, "limit", 10, 100);
        let cutoff = SystemTime::now() - Duration::from_secs(days as u64 * 86_400);
        use std::{cmp::Reverse, collections::BinaryHeap};
        let mut files = BinaryHeap::with_capacity(limit + 1);
        for root in self.vaults.iter().take(1) {
            let directory = Dir::open_ambient_dir(root, ambient_authority())?;
            for path in self.notes(root) {
                if let Ok(time) = directory
                    .metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    && time.into_std() >= cutoff
                {
                    files.push((Reverse(time.into_std()), self.label(root, &path)));
                    if files.len() > limit {
                        files.pop();
                    }
                }
            }
        }
        if files.is_empty() {
            return Ok(format!("No files modified in the last {days} days."));
        }
        let mut lines = vec![format!(
            "**{} recently modified files** (last {days} days)\n",
            files.len()
        )];
        for (Reverse(modified), path) in files.into_sorted_vec() {
            let stamp = Timestamp::try_from(modified).map_err(io::Error::other)?;
            lines.push(format!("- {path}  _{}_", stamp.strftime("%Y-%m-%d %H:%M")));
        }
        Ok(lines.join("\n"))
    }
}

#[test]
fn folded_matches_keep_original_character_positions() {
    assert_eq!(literal_matches("界İx İX", "i̇x", 3), [(1, 3), (4, 6)]);
    assert_eq!(literal_matches("абАбаб", "аб", 2), [(0, 2), (2, 4)]);
}

fn validate_destination(root: &Path, path: &Path) -> io::Result<()> {
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let mut resolved = PathBuf::new();
    for part in path.components() {
        resolved.push(part);
        if part
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(crate::memory::DIRECTORY)
        {
            return Err(io::Error::other("Reserved memory directory. Use remember."));
        }
        match dir.symlink_metadata(&resolved) {
            Ok(m) if m.is_symlink() => {
                return Err(io::Error::other("Cannot write through a symlink"));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn parent_and_name<'a>(directory: &Dir, path: &'a Path) -> io::Result<(Dir, &'a std::ffi::OsStr)> {
    let parent = directory.open_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Expected a file name"))?;
    Ok((parent, name))
}

#[cfg(test)]
fn replace_file(
    directory: &Dir,
    path: &Path,
    write: impl FnOnce(&mut cap_std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    replace_checked(directory, path, &Value::Null, write)
}

pub(crate) fn replace_checked(
    directory: &Dir,
    path: &Path,
    args: &Value,
    write: impl FnOnce(&mut cap_std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let (parent, name) = parent_and_name(directory, path)?;
    let mut revision = None;
    let metadata = match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.is_file() => {
            let original = parent.read_to_string(name)?;
            revision = Some(check_bytes(original.as_bytes(), args)?);
            if crate::privacy::sensitive(&original) {
                return Err(io::Error::other(
                    "This note has hidden content. Edit it in your local editor.",
                ));
            }
            parent.open_with(name, OpenOptions::new().write(true))?;
            Some(metadata)
        }
        Ok(_) => return Err(io::Error::other("Expected a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if metadata.is_none() && args.get("expected_checksum").is_some() {
        return Err(io::Error::other("Note removed during edit"));
    }
    if metadata.is_some() && args["create_only"] == true {
        return Err(io::Error::other("File already exists"));
    }
    publish(parent, name, metadata, revision, write)
}

fn publish(
    parent: Dir,
    name: &std::ffi::OsStr,
    metadata: Option<cap_std::fs::Metadata>,
    revision: Option<String>,
    write: impl FnOnce(&mut cap_std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let create_only = revision.is_none();
    let temporary = format!(".memok-{}.tmp", uuid::Uuid::new_v4());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = parent.open_with(&temporary, &options)?;
    let result = (|| {
        write(&mut file)?;
        if let Some(metadata) = metadata {
            file.set_permissions(metadata.permissions())?;
        }
        file.sync_all()?;
        if create_only {
            rustix::fs::renameat_with(
                &parent,
                temporary.as_str(),
                &parent,
                name,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
            Ok(())
        } else {
            if !parent.symlink_metadata(name)?.is_file()
                || revision.as_deref() != Some(checksum(&parent.read(name)?).as_str())
            {
                return Err(io::Error::other(
                    "Revision conflict. Note changed during save.",
                ));
            }
            parent.rename(&temporary, &parent, name)
        }
    })();
    if result.is_err() {
        let _ = parent.remove_file(&temporary);
    }
    result
}

pub(crate) fn checksum(bytes: &[u8]) -> String {
    crate::hex_digest(&Sha256::digest(bytes))
}
fn check_bytes(bytes: &[u8], args: &Value) -> io::Result<String> {
    let hash = checksum(bytes);
    if let Some(expected) = args.get("expected_checksum")
        && expected != &hash
    {
        return Err(io::Error::other(
            "Revision conflict. Read the current note before editing.",
        ));
    }
    Ok(hash)
}
fn verify_revision(dir: &Dir, path: &Path, args: &Value) -> io::Result<()> {
    if args.get("expected_checksum").is_some() {
        if !dir.symlink_metadata(path)?.is_file() {
            return Err(io::Error::other("Expected a regular file"));
        }
        check_bytes(&dir.read(path)?, args)?;
    }
    Ok(())
}

fn markdown_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

pub(crate) fn decode_note(bytes: Vec<u8>) -> String {
    let text = String::from_utf8(bytes).unwrap_or_else(|error| {
        error
            .as_bytes()
            .utf8_chunks()
            .map(|chunk| chunk.valid())
            .collect()
    });
    let text = crate::privacy::public_text(text);
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

fn string<'a>(args: &'a Value, key: &str) -> io::Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("Expected string argument: {key}")))
}

fn bounded(args: &Value, key: &str, default: i64, max: i64) -> usize {
    args[key].as_i64().unwrap_or(default).clamp(1, max) as usize
}

fn frontmatter(content: &str) -> io::Result<String> {
    let mut fields = Mapping::new();
    let mut body = content;
    let normalized = content.replace("\r\n", "\n");
    if let Some(rest) = normalized.strip_prefix("---\n") {
        let mut offset = 0;
        for line in rest.split_inclusive('\n') {
            if crate::knowledge::yaml_end(line) {
                fields = serde_yaml_ng::from_str::<Option<Mapping>>(&rest[..offset])
                    .map_err(io::Error::other)?
                    .unwrap_or_default();
                body = rest[offset + line.len()..].trim_start_matches('\n');
                break;
            }
            offset += line.len();
        }
    }
    let today = Yaml::String(ZonedDateTime::now().date().to_string());
    let created = Yaml::String("created".into());
    let needs_created = !fields.contains_key(&created);
    fields.entry(created).or_insert_with(|| today.clone());
    fields.insert(Yaml::String("updated".into()), today.clone());
    for (key, value) in [
        ("aliases", Yaml::Sequence(vec![])),
        ("tags", Yaml::Sequence(vec![])),
        ("category", Yaml::String(String::new())),
        ("session", Yaml::String(String::new())),
        ("nas-path", Yaml::String(String::new())),
        ("related", Yaml::Sequence(vec![])),
    ] {
        fields.entry(Yaml::String(key.into())).or_insert(value);
    }
    let mut yaml = serde_yaml_ng::to_string(&fields).map_err(io::Error::other)?;
    if needs_created {
        // The reference serializer emits a shared YAML date for the two generated fields.
        let date = today.as_str().expect("date string");
        let created_line = format!("created: {date}\n");
        let updated_line = format!("updated: {date}\n");
        let mut emitted_anchor = false;
        yaml = yaml
            .split_inclusive('\n')
            .map(|line| {
                if line != created_line && line != updated_line {
                    return line.to_owned();
                }
                let key = if line == created_line {
                    "created"
                } else {
                    "updated"
                };
                if std::mem::replace(&mut emitted_anchor, true) {
                    format!("{key}: *id001\n")
                } else {
                    format!("{key}: &id001 {date}\n")
                }
            })
            .collect();
    }
    Ok(format!("---\n{yaml}---\n\n{body}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_replacement_preserves_original_and_removes_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let directory = Dir::open_ambient_dir(root.path(), ambient_authority()).unwrap();
        let path = Path::new("note.md");
        directory.write(path, b"original").unwrap();
        let error = replace_file(&directory, path, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("write failed"))
        });
        assert!(error.is_err());
        assert_eq!(directory.read(path).unwrap(), b"original");
        assert_eq!(directory.entries().unwrap().count(), 1);
        replace_file(&directory, path, |file| file.write_all(b"replacement")).unwrap();
        assert_eq!(directory.read(path).unwrap(), b"replacement");
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn paths_cannot_escape(name in "[a-z]{1,18}") {
            let vaults = Vaults { vaults: vec![PathBuf::from("/notes")], excluded_directories: vec![] };
            for path in [format!("/{name}"), format!("{name}/../other"), format!("../{name}")] {
                prop_assert!(vaults.resolve(&path).is_err());
            }
            prop_assert!(vaults.resolve(&name).is_ok());
        }

        #[test]
        fn unicode_match_offsets_are_original_chars(text in ".{1,80}") {
            let needle = fold(&text);
            prop_assert_eq!(literal_matches(&text,&needle,1), vec![(0,text.chars().count())]);
        }

        #[test]
        fn splitting_preserves_text(seed in "[a-z Σ界😀\\n]{1,60}", count in 1..120usize) {
            let input = seed.repeat(count);
            let chunks = crate::text::passages(&input);
            let mut restored = chunks[0].to_owned();
            for part in &chunks[1..] {
                prop_assert!(part.chars().count() <= 1200);
                let overlap:String = part.chars().take(200).collect();
                prop_assert!(restored.ends_with(&overlap));
                restored.extend(part.chars().skip(200));
            }
            prop_assert_eq!(restored,input);
        }
    }
}

#[test]
fn review_external_save_wins_during_replacement() {
    let root = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(root.path(), ambient_authority()).unwrap();
    let path = Path::new("sample.md");
    dir.write(path, "original").unwrap();
    let result = replace_file(&dir, path, |file| {
        file.write_all(b"candidate")?;
        dir.write(path, "external")
    });
    assert!(result.is_err());
    assert_eq!(dir.read(path).unwrap(), b"external");
}
