use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::Utc;

use crate::error::{BgmmError, Result};
use crate::paths::PortablePaths;

/// Open the on-disk logs directory in the system file manager.
///
/// Used so the Logs tab can stay empty of prior history while still letting
/// the user browse previous `bgmm-*.log` / WeiDU stdio files on disk.
pub fn open_logs_dir(paths: &PortablePaths) -> Result<()> {
    paths.ensure_layout()?;
    let dir = paths.logs_dir();
    open::that(&dir).map_err(|e| {
        BgmmError::msg(format!(
            "failed to open logs folder {}: {e}",
            dir.display()
        ))
    })
}

/// Flush the app log at least this often during high-volume INFO writes (WeiDU).
const LOG_FLUSH_EVERY_LINES: usize = 64;

pub struct Logger {
    path: PathBuf,
    file: Mutex<File>,
    /// INFO lines since last flush; WARN/ERROR always flush.
    pending_info: Mutex<usize>,
}

impl Logger {
    pub fn open(paths: &PortablePaths) -> Result<Self> {
        paths.ensure_layout()?;
        let path = paths
            .logs_dir()
            .join(format!("bgmm-{}.log", Utc::now().format("%Y%m%d")));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            file: Mutex::new(file),
            pending_info: Mutex::new(0),
        })
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn info(&self, msg: &str) {
        self.write("INFO", msg, false);
    }

    pub fn warn(&self, msg: &str) {
        self.write("WARN", msg, true);
    }

    pub fn error(&self, msg: &str) {
        self.write("ERROR", msg, true);
    }

    /// Force pending INFO bytes to disk (install boundaries, shutdown).
    pub fn flush(&self) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
        if let Ok(mut n) = self.pending_info.lock() {
            *n = 0;
        }
    }

    fn write(&self, level: &str, msg: &str, force_flush: bool) {
        let line = format!(
            "{} [{level}] {msg}\n",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
            let should_flush = if force_flush {
                if let Ok(mut n) = self.pending_info.lock() {
                    *n = 0;
                }
                true
            } else if let Ok(mut n) = self.pending_info.lock() {
                *n = n.saturating_add(1);
                if *n >= LOG_FLUSH_EVERY_LINES {
                    *n = 0;
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if should_flush {
                let _ = f.flush();
            }
        }
    }

    pub fn tail(paths: &PortablePaths, max_lines: usize) -> Result<String> {
        paths.ensure_layout()?;
        let mut logs: Vec<_> = fs::read_dir(paths.logs_dir())?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .map(|e| e == "log")
                    .unwrap_or(false)
            })
            .collect();
        logs.sort();
        let Some(latest) = logs.last() else {
            return Ok(String::new());
        };
        let text = fs::read_to_string(latest)?;
        let lines: Vec<_> = text.lines().collect();
        let start = lines.len().saturating_sub(max_lines);
        Ok(lines[start..].join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PortablePaths;
    use std::env::temp_dir;

    #[test]
    fn info_batches_flush_warn_forces() {
        let root = temp_dir().join(format!("bgmm-log-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        for i in 0..LOG_FLUSH_EVERY_LINES - 1 {
            logger.info(&format!("line-{i}"));
        }
        assert_eq!(*logger.pending_info.lock().unwrap(), LOG_FLUSH_EVERY_LINES - 1);
        logger.warn("force");
        assert_eq!(*logger.pending_info.lock().unwrap(), 0);
        logger.info("after");
        logger.flush();
        assert_eq!(*logger.pending_info.lock().unwrap(), 0);
        let _ = fs::remove_dir_all(root);
    }
}
