//! The lock of a directory between processes (lock_unix.go, lock_other.go).

use std::io;
use std::path::Path;

/// An exclusive lock on a directory, held until it is dropped.
#[derive(Debug)]
pub struct DirLock {
    file: std::fs::File,
}

/// `LockDir`: takes an exclusive advisory lock on the directory (the file `.lock` in it), so that two runs do not
/// rewrite the index of a store at once. It blocks until the lock is free.
#[cfg(unix)]
pub fn lock_dir(dir: &Path) -> io::Result<DirLock> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(".lock"))?;
    lock_file(file)
}

/// The lock of [`lock_dir`] on a `.lock` file that the caller opened, such as one opened from a directory handle
/// without following a link. It blocks until the lock is free.
#[cfg(unix)]
pub fn lock_file(file: std::fs::File) -> io::Result<DirLock> {
    use std::os::fd::AsRawFd;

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

/// `LockDir`: the lock of the OS on the file `.lock` (`LockFileEx` on Windows). v2 takes no lock on an OS other than
/// Unix, and two processes that use the same store there can rewrite its index at once and hand out the same upload.
#[cfg(not(unix))]
pub fn lock_dir(dir: &Path) -> io::Result<DirLock> {
    let file =
        std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(".lock"))?;
    file.lock()?;
    Ok(DirLock { file })
}

impl Drop for DirLock {
    fn drop(&mut self) {
        // closing the file releases the lock too
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: flock on a descriptor that the file owns
            unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
        #[cfg(not(unix))]
        let _ = self.file.unlock();
    }
}
