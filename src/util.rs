use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub data: PathBuf,
}

impl Paths {
    pub fn new() -> Self {
        let root = std::env::var("WPK_ROOT")
            .map(PathBuf::from)
            .ok()
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|e| e.parent().map(|p| p.to_path_buf()))
                    .and_then(|bin| bin.parent().map(|p| p.to_path_buf()))
            })
            .unwrap_or_else(|| PathBuf::from("/data/adb/modules/wpctl"));
        let data = std::env::var("WPK_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/data/adb/wpctl"));
        Paths { root, data }
    }

    pub fn config(&self) -> PathBuf {
        self.data.join("config.json")
    }
    pub fn lock(&self) -> PathBuf {
        self.data.join("config.lock")
    }
    pub fn pid(&self) -> PathBuf {
        self.data.join("daemon.pid")
    }
    pub fn daemon_lock(&self) -> PathBuf {
        self.data.join("daemon.lock")
    }
    pub fn stopped(&self) -> PathBuf {
        self.data.join("stopped")
    }
    pub fn log(&self) -> PathBuf {
        self.data.join("wpctl.log")
    }
    /// Последняя ошибка автоматики, которую нужно показать человеку, а не только в журнал.
    pub fn warning(&self) -> PathBuf {
        self.data.join("warning")
    }
    pub fn dex(&self) -> PathBuf {
        self.root.join("bin/icons.dex")
    }
    pub fn webroot(&self) -> PathBuf {
        self.root.join("webroot")
    }
    pub fn icons(&self) -> PathBuf {
        self.webroot().join("cache/icons")
    }
    pub fn labels(&self) -> PathBuf {
        self.webroot().join("cache/labels.tsv")
    }

    pub fn ensure(&self) -> Result<(), String> {
        fs::create_dir_all(&self.data).map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub struct ConfigLock {
    fd: RawFd,
}

impl ConfigLock {
    pub fn take(paths: &Paths) -> Result<Self, String> {
        paths.ensure()?;
        let c = std::ffi::CString::new(paths.lock().to_string_lossy().as_bytes())
            .map_err(|_| "путь замка".to_string())?;
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC, 0o600) };
        if fd < 0 {
            return Err(format!("не открыть замок: {}", std::io::Error::last_os_error()));
        }
        if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
            unsafe { libc::close(fd) };
            return Err(format!("flock: {}", std::io::Error::last_os_error()));
        }
        Ok(ConfigLock { fd })
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.fd, libc::LOCK_UN);
            libc::close(self.fd);
        }
    }
}

pub fn now_boot_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

pub fn now_epoch() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    ts.tv_sec as i64
}

pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn log(paths: &Paths, msg: &str) {
    let file = paths.log();
    if let Ok(meta) = fs::metadata(&file) {
        if meta.len() > 256 * 1024 {
            let _ = fs::rename(&file, file.with_extension("log.1"));
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "[{}] {}", now_epoch(), msg);
    }
    let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
}

pub fn read_log_tail(paths: &Paths, max_bytes: usize) -> String {
    let file = paths.log();
    let data = fs::read(&file).unwrap_or_default();
    let start = data.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&data[start..]).to_string()
}

pub fn daemon_pid(paths: &Paths) -> Option<i32> {
    let raw = fs::read_to_string(paths.pid()).ok()?;
    let pid: i32 = raw.trim().parse().ok()?;
    // Номер мог достаться другому процессу: без проверки команды не сигналим и не считаем демон живым.
    let ours = fs::read(format!("/proc/{}/cmdline", pid))
        .map(|b| String::from_utf8_lossy(&b).contains("wpctl"))
        .unwrap_or(false);
    if pid > 1 && ours && unsafe { libc::kill(pid, 0) } == 0 {
        Some(pid)
    } else {
        None
    }
}

// Один демон на устройство: flock снимается ядром при смерти процесса.
pub fn try_lock_daemon(p: &Paths) -> Result<Option<File>, String> {
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(p.daemon_lock())
        .map_err(|e| format!("{}: {}", p.daemon_lock().display(), e))?;
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(f))
    } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(format!("flock: {}", std::io::Error::last_os_error()))
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn signal_daemon(paths: &Paths, sig: i32) {
    if let Some(pid) = daemon_pid(paths) {
        unsafe { libc::kill(pid, sig) };
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_lock() {
        let dir = std::env::temp_dir().join(format!("wpk-lock-{}", std::process::id()));
        let p = Paths { root: dir.clone(), data: dir.clone() };
        fs::create_dir_all(&dir).unwrap();
        let first = try_lock_daemon(&p).unwrap();
        assert!(first.is_some());
        assert!(try_lock_daemon(&p).unwrap().is_none());
        drop(first);
        assert!(try_lock_daemon(&p).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
