use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::game::SourcePaths;
use crate::paths::PortablePaths;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub sources: SourcePaths,
    /// Target profile mode: standalone BGEE, BG2EE, or EET (needs both originals).
    pub target_game: String,
    pub selected_mod_ids: Vec<String>,
    /// Selected ids ticked only because `log_ticked_path`'s WeiDU.log lists them. They
    /// are unticked again when another game folder is chosen.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub log_ticked_mod_ids: Vec<String>,
    /// Game folder whose WeiDU.log last ticked mods. `None` in older configs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_ticked_path: Option<String>,
    /// "Save my selection": open with `selected_mod_ids` ticked again. When off, the app
    /// opens with only the installed mods ticked.
    pub save_selection: bool,
    /// Which clone destination is active for uninstall/add plans: BGEE or BG2EE.
    pub active_clone_game: Option<String>,
    /// Preferred WeiDU install language code (catalog `languages[].code`), e.g. `en`.
    /// Per mod: use this if listed, else English, else index 0.
    pub preferred_install_language: String,
    /// When true, WeiDU uses `--force-install-list` with each mod's catalog force-defaults
    /// (INSTALL_BY_DEFAULT, one option per exclusive group, remaining independent
    /// components; deprecated skipped). When false, WeiDU runs interactively (answers via Logs UI).
    #[serde(default = "default_force_default_selections")]
    pub force_default_selections: bool,
    /// "Exclude mods that require user input": the Catalog hides and unselects mods whose
    /// install pauses on a question. Off by default. It limits what can be selected, not
    /// how a selected mod installs.
    #[serde(default)]
    pub exclude_prompting_mods: bool,
    /// When true, a mod-level install failure auto-chooses Skip mod and continues.
    /// Installer-level stops (missing WeiDU, lost Active copy, disk, Abort) still pause.
    #[serde(default = "default_skip_errored_mods")]
    pub skip_errored_mods: bool,
    /// Max unpinned manual snapshots to keep. Successful installs rewrite one success snapshot.
    #[serde(default = "default_snapshot_retention")]
    pub snapshot_retention: u32,
    /// UI night mode (dark theme). Default on.
    #[serde(default = "default_night_mode")]
    pub night_mode: bool,
    /// Minutes of WeiDU silence before the install asks you to answer or abort.
    /// `0` turns the stall watchdog off.
    #[serde(default = "default_weidu_stall_minutes")]
    pub weidu_stall_minutes: u32,
    /// Free commit/virtual memory required before each WeiDU process, in GB.
    /// `0` turns the memory gate off. Isolated-component mods use a higher floor.
    #[serde(default = "default_weidu_memory_threshold_gb")]
    pub weidu_memory_threshold_gb: f64,
    /// Minutes to wait below the memory threshold before asking keep waiting /
    /// continue anyway / abort. `0` asks as soon as memory is short.
    #[serde(default = "default_weidu_memory_wait_timeout_minutes")]
    pub weidu_memory_wait_timeout_minutes: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            sources: SourcePaths::default(),
            target_game: "EET".into(),
            selected_mod_ids: Vec::new(),
            log_ticked_mod_ids: Vec::new(),
            log_ticked_path: None,
            save_selection: false,
            active_clone_game: Some("BG2EE".into()),
            preferred_install_language: default_preferred_install_language(),
            force_default_selections: default_force_default_selections(),
            exclude_prompting_mods: false,
            skip_errored_mods: default_skip_errored_mods(),
            snapshot_retention: default_snapshot_retention(),
            night_mode: default_night_mode(),
            weidu_stall_minutes: default_weidu_stall_minutes(),
            weidu_memory_threshold_gb: default_weidu_memory_threshold_gb(),
            weidu_memory_wait_timeout_minutes: default_weidu_memory_wait_timeout_minutes(),
        }
    }
}

impl AppConfig {
    /// Component selection mode of an install whose questions the user can answer.
    ///
    /// Questions are kept even with `exclude_prompting_mods`: only a mod that was already
    /// installed can still ask then, and reinstalling it without them would lose it.
    pub fn force_defaults(&self) -> crate::force_defaults::ForceDefaults {
        crate::force_defaults::ForceDefaults::from_settings(
            self.force_default_selections,
            true,
        )
    }

    pub fn load(paths: &PortablePaths) -> Result<Self> {
        let file = paths.config_file();
        if !file.is_file() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&file)?;
        let mut cfg: Self = serde_json::from_str(&text)?;
        if cfg.preferred_install_language.trim().is_empty() {
            cfg.preferred_install_language = default_preferred_install_language();
        }
        Ok(cfg)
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

    /// Stall-watchdog timeout, or `None` when disabled (`0` minutes).
    pub fn weidu_stall_timeout(&self) -> Option<std::time::Duration> {
        (self.weidu_stall_minutes > 0)
            .then(|| std::time::Duration::from_secs(u64::from(self.weidu_stall_minutes) * 60))
    }

    /// Memory-gate settings for the next WeiDU process.
    pub fn memory_gate_settings(
        &self,
        isolate_components: bool,
    ) -> crate::memory::MemoryGateSettings {
        crate::memory::MemoryGateSettings {
            need_bytes: crate::memory::threshold_bytes(
                self.weidu_memory_threshold_gb,
                isolate_components,
            ),
            timeout: std::time::Duration::from_secs(
                u64::from(self.weidu_memory_wait_timeout_minutes) * 60,
            ),
            recheck: crate::memory::MEMORY_RECHECK,
        }
    }

    pub fn preferred_language_code(&self) -> &str {
        let trimmed = self.preferred_install_language.trim();
        if trimmed.is_empty() {
            "en"
        } else {
            trimmed
        }
    }
}

pub fn default_preferred_install_language() -> String {
    "en".into()
}

pub fn default_force_default_selections() -> bool {
    true
}

pub fn default_skip_errored_mods() -> bool {
    false
}

pub fn default_snapshot_retention() -> u32 {
    crate::snapshot::DEFAULT_RETENTION as u32
}

pub fn default_night_mode() -> bool {
    true
}

pub fn default_weidu_stall_minutes() -> u32 {
    3
}

pub fn default_weidu_memory_threshold_gb() -> f64 {
    crate::memory::DEFAULT_MEMORY_THRESHOLD_GB
}

pub fn default_weidu_memory_wait_timeout_minutes() -> u32 {
    crate::memory::DEFAULT_MEMORY_WAIT_TIMEOUT_MINUTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::path::{Path, PathBuf};

    #[test]
    fn config_defaults_night_mode_on() {
        let cfg = AppConfig::default();
        assert!(cfg.night_mode);
        assert!(!cfg.skip_errored_mods);
        assert!(!cfg.exclude_prompting_mods);

        let parsed: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert!(parsed.night_mode);
        assert!(!parsed.skip_errored_mods);
        assert!(!parsed.exclude_prompting_mods);
    }

    #[test]
    fn exclude_prompting_replaces_the_old_include_option() {
        // The old option is ignored whatever it said: unticked now means "included".
        let old: AppConfig = serde_json::from_str(r#"{"include_prompting_mods":false}"#).unwrap();
        assert!(!old.exclude_prompting_mods);

        let mut cfg = AppConfig::default();
        cfg.exclude_prompting_mods = true;
        let again: AppConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(again.exclude_prompting_mods);
        // Reinstalling an installed mod that asks must not skip its components.
        assert!(again.force_defaults().include_prompting());
    }

    #[test]
    fn stall_watchdog_defaults_to_three_minutes_and_zero_disables() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.weidu_stall_minutes, 3);
        assert_eq!(
            cfg.weidu_stall_timeout(),
            Some(std::time::Duration::from_secs(180))
        );
        let parsed: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert_eq!(parsed.weidu_stall_minutes, 3);
        cfg.weidu_stall_minutes = 0;
        assert_eq!(cfg.weidu_stall_timeout(), None);
    }

    #[test]
    fn memory_gate_defaults_and_zero_threshold_disables() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.weidu_memory_threshold_gb, 2.0);
        assert_eq!(cfg.weidu_memory_wait_timeout_minutes, 5);
        let parsed: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert_eq!(parsed.weidu_memory_threshold_gb, 2.0);
        assert_eq!(parsed.weidu_memory_wait_timeout_minutes, 5);
        let mut off = cfg;
        off.weidu_memory_threshold_gb = 0.0;
        assert_eq!(off.memory_gate_settings(false).need_bytes, 0);
        assert_eq!(off.memory_gate_settings(true).need_bytes, 0);
        let on = AppConfig::default();
        assert!(
            on.memory_gate_settings(true).need_bytes > on.memory_gate_settings(false).need_bytes
        );
    }

    #[test]
    fn log_ticks_roundtrip_and_older_configs_have_none() {
        let old: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert!(old.log_ticked_mod_ids.is_empty());
        assert!(old.log_ticked_path.is_none());
        assert!(!old.save_selection);
        assert!(old.selected_mod_ids.is_empty());

        let mut cfg = AppConfig::default();
        cfg.log_ticked_mod_ids = vec!["eet".into()];
        cfg.log_ticked_path = Some("F:\\Game".into());
        cfg.save_selection = true;
        let again: AppConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(again.log_ticked_mod_ids, vec!["eet".to_string()]);
        assert_eq!(again.log_ticked_path.as_deref(), Some("F:\\Game"));
        assert!(again.save_selection);
    }

    #[test]
    fn config_roundtrips_mod_download_library() {
        let root = temp_dir().join(format!("bgmm-cfg-lib-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();

        let mut cfg = AppConfig::default();
        cfg.sources.mod_download_library = Some(PathBuf::from("/shared/mods"));
        cfg.save(&paths).unwrap();

        let loaded = AppConfig::load(&paths).unwrap();
        assert_eq!(
            loaded.sources.mod_download_library.as_deref(),
            Some(Path::new("/shared/mods"))
        );

        // Clearing the optional library persists as omitted/None.
        let mut cleared = loaded;
        cleared.sources.mod_download_library = None;
        cleared.save(&paths).unwrap();
        let text = fs::read_to_string(paths.config_file()).unwrap();
        assert!(!text.contains("mod_download_library"));
        let again = AppConfig::load(&paths).unwrap();
        assert!(again.sources.mod_download_library.is_none());

        let _ = fs::remove_dir_all(root);
    }
}
