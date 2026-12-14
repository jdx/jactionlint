//! The lock of a directory between processes (lock_unix.go, lock_other.go).

use std::io;
use std::path::Path;

/// An exclusive lock on a directory, held until it is dropped.
#[derive(Debug)]
pub struct DirLock {
    #[cfg(unix)]
    file: std::fs::File,
}

/// `LockDir`: takes an exclusive advisory lock on the directory (the file `.lock` in it), so that two runs do not
/// rewrite the index of a store at once. It blocks until the lock is free. On an OS other than Unix there is nothing
/// to lock.
#[cfg(unix)]
pub fn lock_dir(dir: &Path) -> io::Result<DirLock> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(".lock"))?;
    loop {
        // SAFETY: flock on a descriptor that the file owns
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(DirLock { file });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// `LockDir`: there is nothing to lock on this OS.
#[cfg(not(unix))]
pub fn lock_dir(_dir: &Path) -> io::Result<DirLock> {
    Ok(DirLock {})
}

#[cfg(unix)]
impl Drop for DirLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: flock on a descriptor that the file owns; closing the file releases the lock too
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}
