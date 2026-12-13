use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::Utc;

use crate::error::Result;
use crate::paths::PortablePaths;

pub struct Logger {
    path: PathBuf,
    file: Mutex<File>,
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
        })
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn info(&self, msg: &str) {
        self.write("INFO", msg);
    }

    pub fn warn(&self, msg: &str) {
        self.write("WARN", msg);
    }

    pub fn error(&self, msg: &str) {
        self.write("ERROR", msg);
    }

    fn write(&self, level: &str, msg: &str) {
        let line = format!(
            "{} [{level}] {msg}\n",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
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
