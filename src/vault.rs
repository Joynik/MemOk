use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use jiff::{Timestamp, ZonedDateTime};
use serde::Deserialize;
use serde_json::Value;
use serde_yaml_ng::{Mapping, Value as Yaml};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};
use walkdir::WalkDir;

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
        let directory = Dir::open_ambient_dir(root, ambient_authority())?;
        Ok(self.walk_notes(root).map(move |path| {
            let path = path?;
            let bytes = directory.read(&path).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })?;
            Ok((self.label(root, &path), decode_note(&bytes)))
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

    pub fn label(&self, root: &Path, path: &Path) -> String {
        if self.vaults.len() > 1 {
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

    fn walk_notes(&self, root: &Path) -> impl Iterator<Item = io::Result<PathBuf>> {
        WalkDir::new(root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                let name = entry.file_name().to_string_lossy();
                entry.depth() == 0
                    || (!name.starts_with('.')
                        && !(entry.file_type().is_dir()
                            && self.excluded_directories.iter().any(|dir| dir == &name)))
            })
            .filter_map(move |entry| match entry {
                Err(error) => Some(Err(io::Error::other(error))),
                Ok(entry)
                    if entry.file_type().is_file()
                        && entry.path().extension().is_some_and(|ext| ext == "md") =>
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

    pub fn call(&self, name: &str, args: &Value) -> io::Result<String> {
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
            "get_file" => {
                let path = filepath()?;
                match self.read(path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Ok(format!("File not found: {path}"))
                    }
                    result => result,
                }
            }
            "get_files_batch" => {
                let paths = args["filepaths"]
                    .as_array()
                    .ok_or_else(|| io::Error::other("Expected filepaths array"))?;
                let mut parts = Vec::new();
                for path in paths {
                    let path = path
                        .as_str()
                        .ok_or_else(|| io::Error::other("Expected string filepath"))?;
                    let content = match self.read(path) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            "[File not found]".into()
                        }
                        result => result?,
                    };
                    parts.push(format!("--- {path} ---\n{content}"));
                }
                Ok(parts.join("\n\n"))
            }
            "write_file" | "append_content" => {
                let filepath = filepath()?;
                let (root, path) = self.resolve(filepath)?;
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
                if append {
                    directory
                        .open_with(&path, OpenOptions::new().create(true).append(true))?
                        .write_all(content.as_bytes())?;
                } else {
                    replace_file(&directory, &path, |file| file.write_all(content.as_bytes()))?;
                }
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

    fn read(&self, input: &str) -> io::Result<String> {
        let (root, path) = self.resolve(input)?;
        let directory = Dir::open_ambient_dir(root, ambient_authority())?;
        if !directory.metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Expected a regular file",
            ));
        }
        Ok(decode_note(&directory.read(&path)?))
    }

    fn search(&self, args: &Value) -> io::Result<String> {
        let query = string(args, "query")?.trim();
        if query.is_empty() {
            return Ok("Please provide a search query.".into());
        }
        let needle = query.to_lowercase();
        let limit = bounded(args, "limit", 10, 50);
        let context = bounded(args, "context_length", 100, 100_000);
        let mut results = Vec::new();
        for root in self.vaults.iter().take(1) {
            let directory = Dir::open_ambient_dir(root, ambient_authority())?;
            for path in self.notes(root) {
                let Ok(bytes) = directory.read(&path) else {
                    continue;
                };
                let text = decode_note(&bytes);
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
        let mut files = Vec::new();
        for root in self.vaults.iter().take(1) {
            let directory = Dir::open_ambient_dir(root, ambient_authority())?;
            for path in self.notes(root) {
                if let Ok(time) = directory
                    .metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    && time.into_std() >= cutoff
                {
                    files.push((time.into_std(), self.label(root, &path)));
                }
            }
        }
        files.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
        files.truncate(limit);
        if files.is_empty() {
            return Ok(format!("No files modified in the last {days} days."));
        }
        let mut lines = vec![format!(
            "**{} recently modified files** (last {days} days)\n",
            files.len()
        )];
        for (modified, path) in files {
            let stamp = Timestamp::try_from(modified).map_err(io::Error::other)?;
            lines.push(format!("- {path}  _{}_", stamp.strftime("%Y-%m-%d %H:%M")));
        }
        Ok(lines.join("\n"))
    }
}

// Map only the requested matches back to original character positions.
// A single character may expand into several lowercase characters.
pub fn literal_matches(text: &str, needle: &str, limit: usize) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let lower: String = text.chars().flat_map(char::to_lowercase).collect();
    let mut matches = lower.match_indices(needle).take(limit).peekable();
    let mut ranges = Vec::new();
    let mut offset = 0;
    let mut start = 0;
    for (position, letter) in text.chars().enumerate() {
        if matches.peek().is_none() {
            break;
        }
        let end = offset + letter.to_lowercase().map(char::len_utf8).sum::<usize>();
        while let Some(&(index, _)) = matches.peek() {
            if index >= end {
                break;
            }
            if index >= offset {
                start = position;
            }
            if index + needle.len() > end {
                break;
            }
            ranges.push((start, position + 1));
            matches.next();
        }
        offset = end;
    }
    ranges
}

#[test]
fn folded_matches_keep_original_character_positions() {
    assert_eq!(literal_matches("界İx İX", "i̇x", 3), [(1, 3), (4, 6)]);
    assert_eq!(literal_matches("абАбаб", "аб", 2), [(0, 2), (2, 4)]);
}

fn replace_file(
    directory: &Dir,
    path: &Path,
    write: impl FnOnce(&mut cap_std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let path = match directory.canonicalize(path) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.into(),
        Err(error) => return Err(error),
    };
    let parent = directory.open_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Expected a file name"))?;
    let metadata = match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.is_file() => {
            parent.open_with(name, OpenOptions::new().write(true))?;
            Some(metadata)
        }
        Ok(_) => return Err(io::Error::other("Expected a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let temporary = format!(".memok-{}.tmp", uuid::Uuid::new_v4());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(if metadata.is_some() { 0o600 } else { 0o666 });
    }
    let mut file = parent.open_with(&temporary, &options)?;
    let result = (|| {
        write(&mut file)?;
        if let Some(metadata) = metadata {
            file.set_permissions(metadata.permissions())?;
        }
        file.sync_all()?;
        parent.rename(&temporary, &parent, name)
    })();
    if result.is_err() {
        let _ = parent.remove_file(&temporary);
    }
    result
}

fn decode_note(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
    }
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
            if line.trim_end() == "---" {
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
