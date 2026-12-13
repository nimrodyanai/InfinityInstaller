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
}

impl BgmmError {
    pub fn msg(s: impl Into<String>) -> Self {
        Self::Message(s.into())
    }
}
