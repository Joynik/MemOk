use super::{Qdrant, load};
use crate::{ollama, vault::Vaults};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub fn lock(path: &std::path::Path) -> io::Result<std::fs::File> {
    named_lock(path, "index.lock")
}
pub(crate) fn worker_lock(path: &std::path::Path) -> io::Result<std::fs::File> {
    named_lock(path, "watcher.lock")
}
fn named_lock(path: &std::path::Path, name: &str) -> io::Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_file_name(name))?;
    lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "Index already running in another process",
        ),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(lock)
}

#[derive(Default)]
pub struct SyncReport {
    changed: usize,
    succeeded: usize,
    failures: BTreeMap<String, String>,
}

impl SyncReport {
    pub fn complete(self) -> io::Result<usize> {
        if self.failures.is_empty() {
            return Ok(self.changed);
        }
        let failures = self
            .failures
            .into_iter()
            .map(|(vault, error)| format!("{vault}: {error}"))
            .collect::<Vec<_>>()
            .join("\n");
        Err(io::Error::other(format!(
            "{} notes updated; vault indexing failed:\n{failures}",
            self.changed
        )))
    }
}

#[cfg(test)]
pub fn sync_notes(
    vaults: &Vaults,
    root: &std::path::Path,
    previously_indexed: bool,
    sync: impl FnMut(&str, String) -> io::Result<()>,
) -> io::Result<()> {
    scan_rows(root, previously_indexed, || vaults.index_notes(root), sync)
}

pub(super) fn scan_rows<T, I: Iterator<Item = io::Result<(String, T)>>>(
    root: &std::path::Path,
    previously_indexed: bool,
    rows: impl FnOnce() -> io::Result<I>,
    mut sync: impl FnMut(&str, T) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let identity = || std::fs::metadata(root).map(|metadata| (metadata.dev(), metadata.ino()));
    let before = identity()?;
    let mut failures = Vec::new();
    let mut saw_note = false;
    for note in rows()? {
        match note {
            Ok((path, body)) => {
                saw_note = true;
                if let Some((label, n)) = SCAN.get() {
                    let n = n + 1;
                    SCAN.set(Some((label, n)));
                    if n == 1 || n.is_multiple_of(32) {
                        eprint!("\r{label}: {n}");
                    }
                }
                if let Err(error) = sync(&path, body) {
                    failures.push(format!("{path}: {error}"));
                }
            }
            Err(error) => failures.push(error.to_string()),
        }
    }
    if identity()? != before {
        return Err(io::Error::other("Vault changed during scanning"));
    }
    if failures.is_empty() && previously_indexed && !saw_note {
        return Err(io::Error::other(
            "Previously indexed vault appears empty. Check its mount before pruning.",
        ));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(failures.join("\n")))
    }
}

pub fn sync_vaults(
    vaults: &Vaults,
    mut sync: impl FnMut(&std::path::Path, &str, &mut usize) -> io::Result<()>,
) -> SyncReport {
    let mut report = SyncReport::default();
    let mut seen = BTreeSet::new();
    for root in vaults.roots() {
        let result = root.canonicalize().and_then(|canonical| {
            if seen.insert(canonical.clone()) {
                sync(root, &canonical.to_string_lossy(), &mut report.changed)?;
                report.succeeded += 1;
            }
            Ok(())
        });
        if let Err(error) = result {
            report
                .failures
                .insert(root.display().to_string(), error.to_string());
        }
    }
    report
}

pub fn sync(path: &std::path::Path, force: bool) -> io::Result<usize> {
    let _lock = lock(path)?;
    sync_locked(path, force, false, |settings| {
        ollama::Ollama::new(settings).dimension()
    })
}

pub(crate) fn sync_locked(
    path: &std::path::Path,
    force: bool,
    automatic: bool,
    probe: impl FnOnce(&ollama::Settings) -> io::Result<usize>,
) -> io::Result<usize> {
    let (config, vaults) = load(path)?;
    if automatic && !config.auto_index {
        return Ok(0);
    }
    if vaults.roots().is_empty() {
        return Err(io::Error::other("Set vaults in config.toml"));
    }
    use crate::index_worker::State;
    if let Err(error) = State::save(path, "indexing", None) {
        eprintln!("memok: could not save index state: {error}");
    }
    let result = (if config.text_only() {
        Ok(0)
    } else if config.ollama.model.starts_with("local:") {
        crate::local_model::dimension(&config.ollama.model)
    } else {
        probe(&config.ollama)
    })
    .and_then(|dimension| {
        run_store(
            &config,
            &vaults,
            force,
            dimension,
            &mut super::Journal::Live,
            false,
        )
        .map(|(report, _)| report)
    });
    let state = match &result {
        Ok(report) => {
            let status = if report.failures.is_empty() {
                "ready"
            } else if report.succeeded > 0 {
                "partial_error"
            } else {
                "failed"
            };
            State::save_with_failures(
                path,
                status,
                Some(format!("{} notes updated", report.changed)),
                &report.failures,
            )
        }
        Err(error) => State::save(path, "failed", Some(error.to_string())),
    };
    if let Err(error) = state {
        eprintln!("memok: could not save index state: {error}");
    }
    result.and_then(SyncReport::complete)
}

pub(crate) fn run_store(
    config: &super::Config,
    vaults: &Vaults,
    force: bool,
    dimension: usize,
    journal: &mut super::Journal,
    verify: bool,
) -> io::Result<(SyncReport, usize)> {
    macro_rules! run {
        ($store:expr) => {{
            let report = $store.sync(vaults, &config.ollama, force, dimension, journal)?;
            let count = if verify { $store.note_count()? } else { 0 };
            Ok((report, count))
        }};
    }
    match config.index.backend.as_str() {
        "sqlite" => {
            let mut store = super::sqlite::Store::connect(&config.index)?;
            run!(store)
        }
        "postgres" => {
            let mut store = super::postgres::Store::connect(&config.index)?;
            run!(store)
        }
        "qdrant" => {
            let store = Qdrant::connect(&config.index)?;
            run!(store)
        }
        _ => Err(io::Error::other("Unknown index backend")),
    }
}

// Only the foreground CLI scan reports progress. Workers keep their own thread state.
thread_local! {
    static SCAN: std::cell::Cell<Option<(&'static str, usize)>> = const { std::cell::Cell::new(None) };
}

pub fn sync_interactive(path: &std::path::Path, russian: bool) -> io::Result<usize> {
    let label = if russian {
        "Просмотрено заметок"
    } else {
        "Notes scanned"
    };
    SCAN.set(Some((label, 0)));
    eprint!("{label}: 0");
    let result = sync(path, true);
    let (_, count) = SCAN.take().unwrap();
    eprintln!("\r{label}: {count}");
    result
}
