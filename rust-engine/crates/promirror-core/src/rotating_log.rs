//! Size-capped log files written by a background thread, so callers never wait for the disk.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread;
use std::time::Duration;

/// Appends to `path`; when it would exceed `max_bytes` the file moves to `<path>.1` and a new
/// one starts, so the pair never holds more than about twice the limit.
struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    len: u64,
}

impl RotatingFile {
    fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self { path, max_bytes, file: None, len: 0 }
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(".1");
        PathBuf::from(name)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.file.is_some() && self.len + bytes.len() as u64 > self.max_bytes {
            self.rotate();
        }
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // A file left oversized by an earlier version is rotated before the first write.
            if std::fs::metadata(&self.path).is_ok_and(|m| m.len() >= self.max_bytes) {
                self.rotate();
            }
            let file = OpenOptions::new().create(true).append(true).open(&self.path)?;
            self.len = file.metadata()?.len();
            self.file = Some(file);
        }
        let result = self.file.as_mut().unwrap().write_all(bytes);
        match result {
            Ok(()) => self.len += bytes.len() as u64,
            // Reopen next time: the folder may have been removed or the disk was full.
            Err(_) => self.file = None,
        }
        result
    }

    fn rotate(&mut self) {
        self.file = None;
        let backup = Self::backup_path(&self.path);
        let _ = std::fs::remove_file(&backup);
        if std::fs::rename(&self.path, &backup).is_err() {
            // Another program holds the file open. Emptying it still keeps the size bounded.
            let _ = OpenOptions::new().write(true).truncate(true).open(&self.path);
        }
    }
}

/// Folder that holds every ProMirror log.
pub fn log_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ProMirror")
}

/// Cheap handle to a background log writer. Drops lines instead of blocking when the disk is
/// slower than the producer.
#[derive(Clone)]
pub struct LogSink {
    tx: SyncSender<Entry>,
}

enum Entry {
    Text(Vec<u8>),
    Flush(SyncSender<()>),
}

impl LogSink {
    pub fn open(path: PathBuf, max_bytes: u64) -> Self {
        let (tx, rx) = sync_channel::<Entry>(1024);
        let _ = thread::Builder::new().name("pm-log".into()).spawn(move || {
            let mut file = RotatingFile::new(path, max_bytes);
            while let Ok(entry) = rx.recv() {
                match entry {
                    Entry::Text(line) => drop(file.write(&line)),
                    Entry::Flush(done) => drop(done.send(())),
                }
            }
        });
        Self { tx }
    }

    pub fn line(&self, text: &str) {
        let mut bytes = Vec::with_capacity(text.len() + 1);
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(b'\n');
        self.send(bytes);
    }

    /// Waits briefly until everything logged so far is in the file, for use just before exiting.
    pub fn flush(&self) {
        let (done, wait) = sync_channel(1);
        if self.tx.try_send(Entry::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_millis(500));
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        let _ = self.tx.try_send(Entry::Text(bytes));
    }
}

/// Lets `tracing_subscriber` write through the sink; each event arrives as one buffer.
impl Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.send(buf.to_vec());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pm-log-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("live.log")
    }

    #[test]
    fn total_size_stays_bounded_and_the_newest_line_survives() {
        let path = temp("bounded");
        let mut f = RotatingFile::new(path.clone(), 10_000);
        for i in 0..5_000 {
            f.write(format!("line {i:06} ................................\n").as_bytes()).unwrap();
        }
        let live = std::fs::read_to_string(&path).unwrap();
        let old = std::fs::metadata(RotatingFile::backup_path(&path)).unwrap().len();
        assert!(live.len() as u64 <= 10_000 && old <= 10_000);
        assert!(live.lines().last().unwrap().starts_with("line 004999"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn flush_waits_for_the_lines_before_it() {
        let path = temp("flush");
        let sink = LogSink::open(path.clone(), 1 << 20);
        for i in 0..100 {
            sink.line(&i.to_string());
        }
        sink.flush();
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 100);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_oversized_file_from_an_older_version_is_rotated_first() {
        let path = temp("legacy");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![b'x'; 50_000]).unwrap();
        let mut f = RotatingFile::new(path.clone(), 10_000);
        f.write(b"new\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
