use std::fs;
use std::path::{Path, PathBuf};

use crate::error::Result;

/// Portable layout next to the executable: `bgmm-data/{config,logs,downloads,staging,tools,review-queue,catalog}`.
#[derive(Debug, Clone)]
pub struct PortablePaths {
    pub root: PathBuf,
    pub data_dir: PathBuf,
}

impl PortablePaths {
    /// Resolve portable root as the directory containing the current executable.
    /// In tests / CLI override, pass `Some(root)`.
    pub fn resolve(override_root: Option<PathBuf>) -> Result<Self> {
        let root = match override_root {
            Some(p) => p,
            None => {
                let exe = std::env::current_exe()?;
                exe.parent()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| crate::error::BgmmError::msg("executable has no parent directory"))?
            }
        };
        let data_dir = root.join("bgmm-data");
        Ok(Self { root, data_dir })
    }

    pub fn ensure_layout(&self) -> Result<()> {
        for sub in [
            "config",
            "logs",
            "downloads",
            "staging",
            "tools/weidu",
            "tools/7zip",
            "review-queue",
            "catalog",
            "profiles",
        ] {
            fs::create_dir_all(self.data_dir.join(sub))?;
        }
        Ok(())
    }

    pub fn config_file(&self) -> PathBuf {
        self.data_dir.join("config").join("config.json")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn review_queue_file(&self) -> PathBuf {
        self.data_dir.join("review-queue").join("submissions.json")
    }

    pub fn catalog_cache_file(&self) -> PathBuf {
        self.data_dir.join("catalog").join("catalog.v1.json")
    }

    /// Local overlays for GitHub source pins (curated catalog JSON stays untouched).
    pub fn local_source_pins_file(&self) -> PathBuf {
        self.data_dir.join("catalog").join("local-source-pins.json")
    }

    pub fn weidu_dir(&self) -> PathBuf {
        self.data_dir.join("tools").join("weidu")
    }

    pub fn sevenzip_dir(&self) -> PathBuf {
        self.data_dir.join("tools").join("7zip")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.data_dir.join("profiles")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.data_dir.join("staging")
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn creates_portable_layout() {
        let root = temp_dir().join(format!("bgmm-paths-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();
        assert!(paths.data_dir.join("logs").is_dir());
        assert!(paths.data_dir.join("tools/weidu").is_dir());
        let _ = fs::remove_dir_all(root);
    }
}
