use thiserror::Error;

pub type Result<T> = std::result::Result<T, BgmmError>;

#[derive(Debug, Error)]
pub enum BgmmError {
    #[error("{0}")]
    Message(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("path is not a valid {game} install: {reason}")]
    InvalidGame { game: String, reason: String },

    #[error("refusing to write into original game folder: {0}")]
    WouldMutateOriginal(String),

    #[error("mod `{0}` is not catalog-reviewed; submit for review instead")]
    NotCatalogReviewed(String),

    #[error("WeiDU binary not found at {0}; place pinned WeiDU under bgmm-data/tools/weidu/")]
    WeiduMissing(String),

    /// Stable `AV_BLOCK:` prefix so the UI can open the antivirus recovery dialog.
    /// Does not assert that the flagged file is safe — only that removal looks like AV quarantine.
    #[error("AV_BLOCK: {0}")]
    AntivirusLikelyBlocked(String),

    /// Mid-install Abort stopped work early (downloads/prepare); not a recoverable failure dialog.
    #[error("CANCELLED: {0}")]
    Cancelled(String),
}

impl BgmmError {
    pub fn msg(s: impl Into<String>) -> Self {
        Self::Message(s.into())
    }

    pub fn cancelled(summary: impl Into<String>) -> Self {
        Self::Cancelled(summary.into())
    }

    pub fn antivirus_likely_blocked(summary: impl Into<String>) -> Self {
        Self::AntivirusLikelyBlocked(summary.into())
    }

    pub fn is_antivirus_likely_blocked(&self) -> bool {
        matches!(self, Self::AntivirusLikelyBlocked(_))
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled(_))
    }
}
