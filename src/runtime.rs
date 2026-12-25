use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const IO_TIMEOUT: Duration = Duration::from_secs(1);

fn owner() -> u32 {
    // SAFETY: geteuid has no arguments or memory requirements.
    unsafe { libc::geteuid() }
}

fn directory(config: &Path) -> io::Result<PathBuf> {
    let config = config.canonicalize()?;
    use std::os::unix::ffi::OsStrExt;
    let hash = Sha256::digest(config.as_os_str().as_bytes());
    let id = u64::from_be_bytes(hash[..8].try_into().expect("digest prefix"));
    // sockaddr_un is shorter than many macOS temporary and home directory paths.
    let path = PathBuf::from(format!("/tmp/memok-{}-{id:016x}", owner()));
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || metadata.uid() != owner() || metadata.mode() & 0o777 != 0o700 {
        return Err(io::Error::other("Unsafe MemOk runtime directory"));
    }
    Ok(path)
}

fn private_file(path: &Path, write: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(write)
        .create(write)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != owner()
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(io::Error::other("Unsafe MemOk runtime file"));
    }
    Ok(file)
}

fn log_path(config: &Path, dashboard: bool) -> PathBuf {
    config.with_file_name(if dashboard {
        "dashboard.log"
    } else {
        "memok.log"
    })
}

fn rotating_file(path: &Path) -> io::Result<File> {
    let guard = private_file(&path.with_extension("log.lock"), true)?;
    guard.lock()?;
    let file = private_file(path, true)?;
    if file.metadata()?.len() < 8 * 1024 * 1024 {
        return Ok(file);
    }
    fs::rename(path, path.with_extension("log.1"))?;
    private_file(path, true)
}

// Visit at most one extra block before the requested tail.
fn tail(file: &mut File, lines: usize) -> io::Result<()> {
    let end = file.seek(SeekFrom::End(0))?;
    let mut pos = end;
    let mut remaining = lines;
    let mut buf = [0; 8192];
    while pos > 0 {
        let n = pos.min(buf.len() as u64) as usize;
        pos -= n as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..n])?;
        for i in (0..n).rev() {
            if buf[i] == b'\n' && pos + i as u64 + 1 < end {
                remaining -= 1;
                if remaining == 0 {
                    file.seek(SeekFrom::Start(pos + i as u64 + 1))?;
                    return Ok(());
                }
            }
        }
    }
    file.rewind()
}

pub fn log(config: &Path, dashboard: bool, message: &str) {
    if let Ok(mut file) = rotating_file(&log_path(config, dashboard)) {
        let timestamp = jiff::Timestamp::now();
        let _ = file.write_all(format!("{timestamp} {message}\n").as_bytes());
    }
}

pub fn logs(config: &Path, args: &[String]) -> io::Result<()> {
    let mut lines = 100;
    let mut follow = false;
    let mut dashboard = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--follow" | "-f" => follow = true,
            "--dashboard" => dashboard = true,
            "--lines" | "-n" => {
                lines = args
                    .next()
                    .and_then(|arg| arg.parse::<usize>().ok())
                    .filter(|lines| (1..=1000).contains(lines))
                    .ok_or_else(|| {
                        io::Error::other("Use --lines with a number from 1 through 1000")
                    })?
            }
            _ => return Err(io::Error::other(format!("Unknown logs option: {arg}"))),
        }
    }
    let path = log_path(config, dashboard);
    let file = match private_file(&path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            println!("No MemOk log yet");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut file = file;
    tail(&mut file, lines)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    io::copy(&mut reader, &mut io::stdout())?;
    io::stdout().flush()?;
    if !follow {
        return Ok(());
    }
    loop {
        if reader.read_until(b'\n', &mut line)? == 0 {
            thread::sleep(Duration::from_millis(300));
            let old = reader.get_ref().metadata()?;
            if let Ok(current) = fs::symlink_metadata(&path)
                && (current.ino(), current.dev()) != (old.ino(), old.dev())
            {
                reader = BufReader::new(private_file(&path, false)?);
            } else if old.len() < reader.stream_position()? {
                reader.rewind()?
            }
        } else {
            print!("{}", String::from_utf8_lossy(&line));
            io::stdout().flush()?;
            line.clear();
        }
    }
}

pub struct Control {
    listener: UnixListener,
    path: PathBuf,
    _lock: Option<File>,
}

impl Control {
    pub fn dashboard(config: &Path) -> io::Result<Self> {
        let root = directory(config)?;
        let lock = private_file(&root.join("dashboard.lock"), true)?;
        lock.try_lock().map_err(io::Error::other)?;
        let path = root.join("dashboard.sock");
        remove_stale(&path)?;
        Self::bind(path, Some(lock))
    }

    pub fn mcp(config: &Path) -> io::Result<Self> {
        let root = directory(config)?;
        Self::bind(
            root.join(format!("m-{}.sock", Uuid::new_v4().simple())),
            None,
        )
    }

    fn bind(path: PathBuf, lock: Option<File>) -> io::Result<Self> {
        let listener = UnixListener::bind(&path)?;
        let control = Self {
            listener,
            path,
            _lock: lock,
        };
        fs::set_permissions(&control.path, fs::Permissions::from_mode(0o600))?;
        Ok(control)
    }

    pub fn listen(&self, greeting: &str) -> io::Result<()> {
        listen(&self.listener, greeting)
    }

    pub fn handle_mcp_stop(&self, config: PathBuf) -> io::Result<()> {
        let listener = self.listener.try_clone()?;
        let path = self.path.clone();
        thread::Builder::new()
            .name("memok-stop".into())
            .spawn(move || {
                if listen(&listener, "MCP").is_ok() {
                    log(&config, false, "MCP stop requested");
                    let _ = fs::remove_file(path);
                    std::process::exit(0);
                }
            })?;
        Ok(())
    }
}

fn listen(listener: &UnixListener, greeting: &str) -> io::Result<()> {
    for stream in listener.incoming() {
        let mut stream = stream?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut command = [0];
        if stream.read_exact(&mut command).is_err() {
            continue;
        }
        match command[0] {
            b'P' => {
                let _ = writeln!(stream, "{greeting}");
            }
            b'S' if writeln!(stream, "OK").is_ok() => return Ok(()),
            _ => {}
        }
    }
    Ok(())
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn verified_socket(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_socket()
                && metadata.uid() == owner()
                && metadata.mode() & 0o777 == 0o600 =>
        {
            Ok(true)
        }
        Ok(_) => Err(io::Error::other("Unsafe MemOk control socket")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn request(path: &Path, command: u8) -> io::Result<Option<String>> {
    if !verified_socket(path)? {
        return Ok(None);
    }
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&[command])?;
    let mut reply = String::new();
    BufReader::new(stream.take(80)).read_line(&mut reply)?;
    Ok(Some(reply.trim_end().into()))
}

fn remove_stale(path: &Path) -> io::Result<()> {
    if request(path, b'P')?.is_some() {
        return Err(io::Error::other("MemOk control socket already responds"));
    }
    if verified_socket(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn dashboard_port(config: &Path) -> io::Result<Option<u16>> {
    request(&directory(config)?.join("dashboard.sock"), b'P')?
        .map(|reply| {
            reply
                .strip_prefix("DASHBOARD ")
                .and_then(|port| port.parse::<u16>().ok())
                .ok_or_else(|| io::Error::other("Unexpected dashboard control response"))
        })
        .transpose()
}

pub fn dashboard_stop(config: &Path) -> io::Result<bool> {
    let path = directory(config)?.join("dashboard.sock");
    match request(&path, b'S')? {
        None => Ok(false),
        Some(reply) if reply == "OK" => {
            let until = Instant::now() + Duration::from_secs(5);
            while request(&path, b'P')
                .unwrap_or_else(|_| Some(String::new()))
                .is_some()
            {
                if Instant::now() >= until {
                    return Err(io::Error::other("Dashboard did not stop"));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(true)
        }
        Some(_) => Err(io::Error::other("Dashboard did not acknowledge stop")),
    }
}

pub fn dashboard_start(config: &Path, open: bool, restart: bool) -> io::Result<()> {
    let root = directory(config)?;
    let lock = private_file(&root.join("dashboard-start.lock"), true)?;
    lock.try_lock().map_err(io::Error::other)?;
    if restart {
        dashboard_stop(config)?;
    }
    let port = if let Some(port) = dashboard_port(config)? {
        port
    } else {
        let path = log_path(config, true);
        let log = rotating_file(&path)?;
        let mut child = Command::new(std::env::current_exe()?)
            .args(["dashboard", "serve"])
            .process_group(0)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?;
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if child.try_wait()?.is_some() {
                return Err(io::Error::other(format!(
                    "Dashboard failed to start. See {}",
                    path.display()
                )));
            }
            if let Some(port) = dashboard_port(config)? {
                break port;
            }
            if Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::other(format!(
                    "Dashboard startup timed out. See {}",
                    path.display()
                )));
            }
            thread::sleep(Duration::from_millis(40));
        }
    };
    let url = format!("http://127.0.0.1:{port}");
    println!("Dashboard running at {url}");
    if open {
        open_uri(&url)?;
    }
    Ok(())
}

pub fn open_uri(uri: &str) -> io::Result<()> {
    let application = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = Command::new(application).arg(uri).status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "{application} could not open the URL"
        )));
    }
    Ok(())
}

pub fn stop_mcp(config: &Path) -> io::Result<usize> {
    mcp_sessions(config, true)
}

pub fn mcp_running(config: &Path) -> io::Result<bool> {
    Ok(mcp_sessions(config, false)? > 0)
}

fn mcp_sessions(config: &Path, stop: bool) -> io::Result<usize> {
    let mut stopped = 0;
    for entry in fs::read_dir(directory(config)?)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("m-") || !name.ends_with(".sock") {
            continue;
        }
        let path = entry.path();
        match request(&path, b'P')? {
            Some(reply) if reply == "MCP" => {
                if !stop {
                    return Ok(1);
                }
                if request(&path, b'S')?.as_deref() == Some("OK") {
                    stopped += 1;
                }
            }
            Some(_) => {}
            None if stop => remove_stale(&path)?,
            None => {}
        }
    }
    Ok(stopped)
}
