use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::game::SourcePaths;
use crate::paths::PortablePaths;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub sources: SourcePaths,
    /// Target profile mode: standalone BGEE, BG2EE, or EET (needs both originals).
    pub target_game: String,
    pub selected_mod_ids: Vec<String>,
    /// Which clone destination is active for uninstall/add plans: BGEE or BG2EE.
    pub active_clone_game: Option<String>,
}

impl AppConfig {
    pub fn load(paths: &PortablePaths) -> Result<Self> {
        let file = paths.config_file();
        if !file.is_file() {
            return Ok(Self {
                schema_version: 1,
                sources: SourcePaths::default(),
                target_game: "EET".into(),
                selected_mod_ids: default_smoke_selection(),
                active_clone_game: Some("BG2EE".into()),
            });
        }
        let text = fs::read_to_string(&file)?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, paths: &PortablePaths) -> Result<()> {
        paths.ensure_layout()?;
        let file = paths.config_file();
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        fs::write(file, text)?;
        Ok(())
    }

    pub fn active_clone_dir(&self) -> Option<PathBuf> {
        match self.active_clone_game.as_deref().unwrap_or("BG2EE") {
            "BGEE" | "SOD" => self.sources.bgee_clone.clone(),
            _ => self
                .sources
                .bg2ee_clone
                .clone()
                .or_else(|| self.sources.bgee_clone.clone()),
        }
    }
}

/// Small smoke set for Milestone 1 local testing (catalog-reviewed only).
pub fn default_smoke_selection() -> Vec<String> {
    vec![
        "dlcmerger".into(),
        "eefixpack".into(),
        "eet".into(),
    ]
}
