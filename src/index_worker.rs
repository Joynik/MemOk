use crate::{index, vault::Vaults};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const DEBOUNCE: Duration = Duration::from_millis(500);
const RESCAN: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(5);

pub struct Worker {
    wake: Arc<SyncSender<()>>,
    requested: Arc<Mutex<Option<File>>>,
    path: PathBuf,
}

impl Worker {
    fn watch(
        config: &index::Config,
        vaults: Arc<Vaults>,
        wake: std::sync::Weak<SyncSender<()>>,
    ) -> (Option<notify::RecommendedWatcher>, Duration) {
        let mut rescan = RESCAN;
        let polled = |root: &Path| {
            config.watch_mode == index::WatchMode::Poll
                || (config.watch_mode == index::WatchMode::Auto && network_mount(root))
        };
        let (polled_roots, native_roots): (Vec<_>, Vec<_>) =
            vaults.roots().iter().partition(|root| polled(root));
        if !polled_roots.is_empty() {
            rescan = Duration::from_secs(config.poll_interval_seconds.max(1));
        }
        let watcher = if !native_roots.is_empty() {
            let events = wake;
            let watch_vaults = Arc::clone(&vaults);
            let watcher =
                notify::recommended_watcher(move |event: notify::Result<Event>| match event {
                    Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
                    Ok(event)
                        if event
                            .paths
                            .iter()
                            .all(|path| !watch_vaults.should_rescan(path))
                            && !event.need_rescan() => {}
                    _ => {
                        if let Some(events) = events.upgrade() {
                            let _ = events.try_send(());
                        }
                    }
                });
            match watcher {
                Ok(mut watcher) => {
                    for root in native_roots {
                        if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
                            eprintln!(
                                "memok: watching {} failed: {error}; using periodic scans",
                                root.display()
                            );
                            rescan = rescan.min(POLL);
                        }
                    }
                    Some(watcher)
                }
                Err(error) => {
                    eprintln!(
                        "memok: file notifications unavailable: {error}; using periodic scans"
                    );
                    rescan = rescan.min(POLL);
                    None
                }
            }
        } else {
            None
        };
        (watcher, rescan)
    }

    pub fn start(path: PathBuf) -> io::Result<Self> {
        let (wake, pending) = mpsc::sync_channel(1);
        let wake = Arc::new(wake);
        let events = Arc::downgrade(&wake);
        let requested = Arc::new(Mutex::new(None));
        let requests = Arc::clone(&requested);
        let worker_path = path.clone();
        thread::Builder::new()
            .name("memok-index".into())
            .spawn(move || {
                let path = worker_path;
                let forwarded = path.with_file_name("reindex.request");
                let mut retry = Duration::from_secs(2);
                let mut rescan = RESCAN;
                let mut wait = Duration::ZERO;
                let mut automatic = false;
                let mut previous = None;
                let mut watcher = None;
                let mut leader = None;
                let mut enabled = false;
                #[cfg(target_os = "macos")]
                let mut notice = Some(None);
                loop {
                    // Re-read after every wake, including atomic config replacements.
                    let started = Instant::now();
                    let signalled = match pending.recv_timeout(wait.min(Duration::from_secs(1))) {
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => false,
                        Ok(()) => true,
                    };
                    wait = wait.saturating_sub(started.elapsed());
                    let text = fs::read_to_string(&path).ok();
                    // Standby clients keep serving tools and take over after the owner exits.
                    if text != previous || (enabled && leader.is_none()) {
                        previous = text;
                        watcher.take();
                        automatic = false;
                        enabled = false;
                        if let Some((roots, Some(config))) = previous
                            .as_deref()
                            .and_then(|s| crate::config::parse(s).ok())
                            && config.auto_index
                            && !roots.roots().is_empty()
                        {
                            enabled = true;
                            if leader.is_none() {
                                leader = match index::worker_lock(&path) {
                                    Ok(lock) => Some(lock),
                                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
                                    Err(e) => {
                                        eprintln!("memok: cannot acquire watcher lock: {e}");
                                        enabled = false;
                                        None
                                    }
                                };
                            }
                            if leader.is_some() {
                                automatic = true;
                                (watcher, rescan) =
                                    Self::watch(&config, Arc::new(roots), events.clone());
                                wait = Duration::ZERO;
                            }
                        } else {
                            leader = None;
                        }
                    }
                    if !automatic {
                        wait = RESCAN;
                    }
                    let manual = automatic && forwarded.is_file();
                    if !manual && !signalled && !wait.is_zero() {
                        continue;
                    }
                    if signalled && automatic {
                        let deadline = Instant::now() + DEBOUNCE;
                        while requests.lock().expect("index request mutex").is_none() {
                            match pending
                                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            {
                                Ok(()) if Instant::now() < deadline => continue,
                                Err(RecvTimeoutError::Disconnected) => return,
                                _ => break,
                            }
                        }
                    }
                    let reservation = requests.lock().expect("index request mutex").take();
                    if !automatic && reservation.is_none() {
                        continue;
                    }
                    let background = !manual && reservation.is_none();
                    let lock = reservation.map_or_else(|| index::lock(&path), Ok);
                    let result = lock.and_then(|_lock| {
                        if manual {
                            fs::remove_file(&forwarded)?;
                        }

                        index::sync_locked(&path, false, background, |settings| {
                            #[cfg(target_os = "macos")]
                            if background
                                && crate::ollama::uses_ollama(&settings.model)
                                && let Some(cancel) = &mut notice
                                && cancel.is_none()
                            {
                                *cancel =
                                    delayed_notice(Duration::from_secs(120), notify_ollama).ok();
                            }
                            let result = crate::ollama::Ollama::new(settings).dimension();
                            #[cfg(target_os = "macos")]
                            if result.is_ok() {
                                notice = None;
                            }
                            result
                        })
                    });
                    match result {
                        Ok(count) => {
                            if count != 0 {
                                crate::runtime::log(
                                    &path,
                                    false,
                                    &format!("Indexed {count} notes"),
                                );
                                eprintln!("memok: indexed {count} notes");
                            }
                            wait = rescan;
                            retry = Duration::from_secs(2);
                        }
                        Err(error) => {
                            if error.kind() != io::ErrorKind::WouldBlock {
                                crate::runtime::log(
                                    &path,
                                    false,
                                    &format!("Indexing failed: {error}"),
                                );
                                eprintln!("memok: indexing failed: {error}");
                            }
                            wait = retry;
                            retry = (retry * 2).min(RESCAN);
                        }
                    }
                }
            })?;
        Ok(Self {
            wake,
            requested,
            path,
        })
    }

    pub fn reindex(&self, vaults: &Vaults) -> io::Result<String> {
        let lock = match index::lock(&self.path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return Ok("Re-index already in progress (held by another process). Use list_indexed_notes to check its progress.".into());
            }
            Err(error) => return Err(error),
        };
        // Coalesce explicit requests at the elected owner. The index lock
        // prevents a request from being lost while the owner claims it.
        if index::worker_lock(&self.path).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
            && index::load(&self.path)?.0.auto_index
        {
            let marker = self.path.with_file_name("reindex.request");
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&marker)
            {
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && marker.symlink_metadata()?.is_file() => {}
                Err(e) => return Err(e),
            }
            drop(lock);
            let _ = self.wake.try_send(());
            return Ok(
                "Re-indexing started in background. Use list_indexed_notes to check progress."
                    .into(),
            );
        }
        let mut requested = self.requested.lock().expect("index request mutex");
        *requested = Some(lock);
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => {
                let roots = vaults
                    .roots()
                    .iter()
                    .map(|root| root.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(format!(
                    "Re-indexing started in background for: {roots}\nUse list_indexed_notes to check progress."
                ))
            }
            Err(TrySendError::Disconnected(())) => {
                *requested = None;
                Err(io::Error::other("Index worker stopped"))
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn delayed_notice(
    delay: Duration,
    notify: impl FnOnce() + Send + 'static,
) -> io::Result<mpsc::Sender<()>> {
    let (cancel, pending) = mpsc::channel();
    thread::Builder::new()
        .name("memok-ollama-notice".into())
        .spawn(move || {
            if pending.recv_timeout(delay) == Err(RecvTimeoutError::Timeout) {
                notify();
            }
        })?;
    Ok(cancel)
}

#[cfg(target_os = "macos")]
fn notify_ollama() {
    use std::process::{Command, Stdio};
    let result = Command::new("/usr/bin/osascript")
        .args(["-e", "display notification \"Ollama has not responded for two minutes. MemOk will resume automatically.\" with title \"MemOk\""])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !result.is_ok_and(|status| status.success()) {
        eprintln!("memok: could not show the Ollama startup notification");
    }
}

#[cfg(target_os = "macos")]
fn network_mount(root: &Path) -> bool {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let Ok(path) = CString::new(root.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // statfs initializes the structure on success and does not retain either pointer.
    unsafe {
        libc::statfs(path.as_ptr(), info.as_mut_ptr()) == 0
            && info.assume_init().f_flags & libc::MNT_LOCAL as u32 == 0
    }
}

#[cfg(target_os = "linux")]
fn network_mount(root: &Path) -> bool {
    root.canonicalize()
        .ok()
        .zip(fs::read_to_string("/proc/self/mountinfo").ok())
        .is_some_and(|(root, mounts)| network_mount_from_table(&root, &mounts))
}

#[cfg(any(target_os = "linux", test))]
fn network_mount_from_table(root: &Path, mounts: &str) -> bool {
    mounts
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mount = before
                .split_ascii_whitespace()
                .nth(4)?
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\");
            let mount = Path::new(&mount);
            root.starts_with(mount).then_some((
                mount.components().count(),
                after.split_ascii_whitespace().next()?,
            ))
        })
        .max_by_key(|(depth, _)| *depth)
        .is_some_and(|(_, filesystem)| {
            matches!(
                filesystem,
                "nfs" | "nfs4" | "cifs" | "smb" | "smb3" | "smbfs" | "9p" | "fuse.sshfs" | "ceph"
            )
        })
}

#[derive(Serialize, Deserialize)]
pub struct State {
    status: String,
    updated_at: String,
    detail: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failures: BTreeMap<String, String>,
}

impl State {
    pub fn operation_error(&self) -> Option<&str> {
        if self.status == "failed" && self.failures.is_empty() {
            self.detail.as_deref()
        } else {
            None
        }
    }

    pub fn save(config: &Path, status: &str, detail: Option<String>) -> io::Result<()> {
        Self::save_with_failures(config, status, detail, &BTreeMap::new())
    }

    pub fn save_with_failures(
        config: &Path,
        status: &str,
        detail: Option<String>,
        failures: &BTreeMap<String, String>,
    ) -> io::Result<()> {
        let state = Self {
            status: status.into(),
            updated_at: jiff::Timestamp::now().to_string(),
            detail,
            failures: failures.clone(),
        };
        let temporary = config.with_file_name("index-state.tmp");
        let _ = fs::remove_file(&temporary);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        serde_json::to_writer(&mut file, &state)?;
        file.flush()?;
        fs::rename(temporary, config.with_file_name("index-state.json"))
    }

    pub fn load(config: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(config.with_file_name("index-state.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let mut state: Self = serde_json::from_slice(&bytes)?;
        if state.status == "indexing" {
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .open(config.with_file_name("index.lock"))?;
            if lock.try_lock().is_ok() {
                state.status = "interrupted".into();
            }
        }
        Ok(Some(state))
    }

    pub fn report(config: &Path) -> io::Result<String> {
        Ok(Self::load(config)?.map_or_else(
            || "Index status: not started".into(),
            |state| state.description(),
        ))
    }

    pub fn description(&self) -> String {
        let detail = self
            .detail
            .as_deref()
            .map(|detail| format!(" ({detail})"))
            .unwrap_or_default();
        let mut report = format!(
            "Index status: {}{detail}\nLast update: {}",
            self.status, self.updated_at
        );
        for (vault, error) in &self.failures {
            use std::fmt::Write as _;
            let _ = write!(report, "\n- {vault}: {error}");
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_notice_fires_once_after_timeout_and_can_be_cancelled() {
        let (notified, events) = mpsc::channel();
        let _cancel = delayed_notice(Duration::ZERO, move || notified.send(()).unwrap()).unwrap();
        assert_eq!(events.recv_timeout(Duration::from_secs(2)), Ok(()));
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );

        let (notified, events) = mpsc::channel();
        let cancel =
            delayed_notice(Duration::from_secs(30), move || notified.send(()).unwrap()).unwrap();
        drop(cancel);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn mount_detection_uses_the_most_specific_component_prefix() {
        let mounts = "1 0 0:1 / / rw - apfs local rw\n2 1 0:2 / /mnt/Vault\\040Share rw - nfs4 remote rw\n3 2 0:3 / /mnt/Vault\\040Share/local rw - ext4 local rw";
        assert!(network_mount_from_table(
            Path::new("/mnt/Vault Share/notes"),
            mounts
        ));
        assert!(!network_mount_from_table(
            Path::new("/mnt/Vault Share/local/notes"),
            mounts
        ));
        assert!(!network_mount_from_table(
            Path::new("/mnt/Vault Shared/notes"),
            mounts
        ));
    }
}
