use crate::index;
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use toml_edit::{DocumentMut, value};

#[derive(Default)]
struct Options<'a> {
    model: Option<&'a str>,
    backend: Option<&'a str>,
    dry_run: bool,
    yes: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> io::Result<Self> {
        let mut options = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--embedding-model" if options.model.is_none() => {
                    options.model = Some(
                        args.next()
                            .map(String::as_str)
                            .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
                            .ok_or_else(|| {
                                io::Error::other("Pass a model name after --embedding-model")
                            })?,
                    );
                }
                "--backend" if options.backend.is_none() => {
                    options.backend = Some(match args.next().map(String::as_str) {
                        Some(backend @ ("qdrant" | "postgres" | "sqlite")) => backend,
                        _ => {
                            return Err(io::Error::other(
                                "Use --backend qdrant, postgres or sqlite",
                            ));
                        }
                    });
                }
                "--dry-run" => options.dry_run = true,
                "--yes" => options.yes = true,
                _ => {
                    return Err(io::Error::other(format!(
                        "Unknown or duplicate option: {arg}"
                    )));
                }
            }
        }
        if options.model.is_none() && options.backend.is_none() {
            return Err(io::Error::other(
                "Pass --embedding-model MODEL or --backend qdrant|postgres|sqlite",
            ));
        }
        Ok(options)
    }
}

pub fn run(path: &Path, args: &[String]) -> io::Result<()> {
    apply(path, Options::parse(args)?, None)
}

pub fn rebuild(path: &Path, lock: &fs::File) -> io::Result<()> {
    apply(
        path,
        Options {
            yes: true,
            ..Options::default()
        },
        Some(lock),
    )
}

fn apply(path: &Path, options: Options<'_>, reservation: Option<&fs::File>) -> io::Result<()> {
    let original = fs::read_to_string(path)?;
    let (current, vaults) = crate::config::indexed(&original)?;
    if vaults.roots().is_empty() {
        return Err(io::Error::other("Set vaults in config.toml"));
    }

    let model = options.model.unwrap_or(&current.ollama.model);
    let backend = options.backend.unwrap_or(&current.index.backend);
    if reservation.is_none() && model == current.ollama.model && backend == current.index.backend {
        return Err(io::Error::other(
            "The selected index backend and embedding model are already active",
        ));
    }

    let mut draft: DocumentMut = original.parse().map_err(io::Error::other)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let target = format!("memok_{stamp}_{}", std::process::id());
    draft["ollama"]["model"] = value(model);
    draft["index"]["backend"] = value(backend);
    match backend {
        "sqlite" => draft["index"]["sqlite_name"] = value(&target),
        "qdrant" => draft["index"]["qdrant_collection"] = value(&target),
        "postgres" => draft["index"]["postgres_schema"] = value(&target),
        _ => return Err(io::Error::other("Unknown index backend")),
    }
    let proposed = draft.to_string();
    let config: index::Config = toml::from_str(&proposed).map_err(io::Error::other)?;

    config.validate_model()?;
    if options.dry_run {
        ensure_available(&config)?;
        let dimension = config.dimension()?;
        let mut total = 0;
        for root in vaults.roots() {
            for note in vaults.index_notes(root)? {
                note?;
                total += 1;
            }
        }
        println!("Would rebuild {total} notes in {backend} using {model} ({dimension} dimensions)");
        return Ok(());
    }
    if !options.yes {
        if !io::stdin().is_terminal() {
            return Err(io::Error::other("Pass --yes to run without a terminal"));
        }
        eprint!("Rebuild index in {backend} using {model} and activate it? [y/N] ");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Migration cancelled");
            return Ok(());
        }
    }

    let _lock = if reservation.is_none() {
        Some(index::lock(path)?)
    } else {
        None
    };
    if fs::read_to_string(path)? != original {
        return Err(io::Error::other(
            "Configuration changed. Run migration again.",
        ));
    }
    use crate::index_worker::State;
    if let Err(error) = State::save(path, "indexing", None) {
        eprintln!("memok: could not save index state: {error}");
    }
    let mut owns_target = false;
    let result: io::Result<usize> = (|| {
        ensure_available(&config)?;
        let dimension = config.dimension()?;
        if backend == "sqlite" {
            index::sqlite::create_private(&index::sqlite::path(&config.index)?)?;
        }
        owns_target = true;
        let mut journal = index::Journal::Pending(Vec::new());
        let (written, verified) = match backend {
            "qdrant" => {
                let store = index::Qdrant::connect(&config.index)?;
                let count = store
                    .sync(&vaults, &config.ollama, true, dimension, &mut journal)?
                    .complete()?;
                (count, store.note_count()?)
            }
            "sqlite" => {
                let mut store = index::sqlite::Store::connect(&config.index)?;
                let count = store
                    .sync(&vaults, &config.ollama, true, dimension, &mut journal)?
                    .complete()?;
                (count, store.note_count()?)
            }
            "postgres" => {
                let mut store = index::postgres::Store::connect(&config.index)?;
                let count = store
                    .sync(&vaults, &config.ollama, true, dimension, &mut journal)?
                    .complete()?;
                (count, store.note_count()?)
            }
            _ => unreachable!("validated backend"),
        };
        if written != verified {
            return Err(io::Error::other("Migration index verification failed"));
        }
        let paths = index::current_paths(&vaults)?;
        if paths.values().any(|paths| paths.is_empty()) {
            let previous = index::inventory(&current, &vaults)?;
            if let Some(note) = previous
                .iter()
                .find(|note| paths.get(&note.vault).is_some_and(|paths| paths.is_empty()))
            {
                return Err(io::Error::other(format!(
                    "Previously indexed vault {} appears empty. Check its mount before rebuilding.",
                    note.vault
                )));
            }
        }
        if fs::read_to_string(path)? != original {
            return Err(io::Error::other(
                "Configuration changed while indexing. Run migration again.",
            ));
        }
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("Configuration path has no parent"))?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(proposed.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(io::Error::other)?;
        // The index is active. A journal error must not remove the live index.
        if let Err(error) = journal.publish() {
            eprintln!("memok: journal update failed, retry on next scan: {error}");
        }
        Ok(verified)
    })();
    let result = result.map_err(|error| {
        if owns_target {
            let cleanup = match backend {
                "qdrant" => {
                    index::Qdrant::connect(&config.index).and_then(|store| store.drop_collection())
                }
                "sqlite" => index::sqlite::path(&config.index).and_then(fs::remove_file),
                "postgres" => index::postgres::Store::connect(&config.index)
                    .and_then(|mut store| store.drop_schema()),
                _ => unreachable!("validated backend"),
            };
            if let Err(cleanup) = cleanup {
                return io::Error::other(format!(
                    "{error}; could not remove temporary index {target}: {cleanup}"
                ));
            }
        }
        error
    });
    let status = match &result {
        Ok(count) => State::save(path, "ready", Some(format!("{count} notes activated"))),
        Err(error) => State::save(path, "failed", Some(error.to_string())),
    };
    if let Err(error) = status {
        eprintln!("memok: could not save index state: {error}");
    }
    let verified = result?;
    println!("Activated {backend} index for {verified} notes using {model}. Restart MCP clients.");
    Ok(())
}

fn ensure_available(config: &index::Config) -> io::Result<()> {
    let exists = match config.index.backend.as_str() {
        "qdrant" => index::Qdrant::connect(&config.index)?.exists()?,
        "sqlite" => index::sqlite::path(&config.index)?.try_exists()?,
        "postgres" => index::postgres::Store::connect(&config.index)?.exists()?,
        _ => return Err(io::Error::other("Unknown index backend")),
    };
    if exists {
        return Err(io::Error::other("Migration target already exists"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Options;

    #[test]
    fn migration_requires_a_target_and_checks_flag_values() {
        fn parse(args: &[&str]) -> bool {
            Options::parse(&args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>()).is_ok()
        }

        assert!(parse(&["--backend", "qdrant", "--dry-run"]));
        assert!(parse(&[
            "--embedding-model",
            "qwen3-embedding:0.6b",
            "--yes"
        ]));
        assert!(!parse(&["--dry-run"]));
        assert!(parse(&["--backend", "sqlite"]));
        assert!(!parse(&["--backend", "unknown"]));
        assert!(!parse(&["--backend", "postgres", "--backend", "qdrant"]));
        assert!(!parse(&["--embedding-model", "--yes"]));
    }
}
