use std::fs;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{BgmmError, Result};
use crate::paths::PortablePaths;

/// Submit-for-review form. Never an install path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSubmission {
    pub id: String,
    pub official_download_url: String,
    pub homepage_url: Option<String>,
    pub forum_url: Option<String>,
    pub publisher: String,
    pub game: String,
    pub notes: Option<String>,
    pub status: String,
    pub submitted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReviewQueueFile {
    schema_version: u32,
    /// Hard invariant: queue records are never installable.
    installable: bool,
    submissions: Vec<ReviewSubmission>,
}

impl Default for ReviewQueueFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            installable: false,
            submissions: Vec::new(),
        }
    }
}

pub fn load_queue(paths: &PortablePaths) -> Result<Vec<ReviewSubmission>> {
    paths.ensure_layout()?;
    let file = paths.review_queue_file();
    if !file.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(file)?;
    let parsed: ReviewQueueFile = serde_json::from_str(&text)?;
    if parsed.installable {
        return Err(BgmmError::msg(
            "corrupt review queue: installable must be false",
        ));
    }
    Ok(parsed.submissions)
}

pub fn submit(
    paths: &PortablePaths,
    official_download_url: String,
    homepage_url: Option<String>,
    forum_url: Option<String>,
    publisher: String,
    game: String,
    notes: Option<String>,
) -> Result<ReviewSubmission> {
    if official_download_url.trim().is_empty() {
        return Err(BgmmError::msg("official_download_url is required"));
    }
    if publisher.trim().is_empty() {
        return Err(BgmmError::msg("publisher is required"));
    }
    match game.as_str() {
        "BGEE" | "BG2EE" | "EET" => {}
        _ => {
            return Err(BgmmError::msg(
                "game must be BGEE, BG2EE, or EET",
            ))
        }
    }

    let mut submissions = load_queue(paths)?;
    let entry = ReviewSubmission {
        id: format!("sub-{}", Uuid::new_v4()),
        official_download_url,
        homepage_url,
        forum_url,
        publisher,
        game,
        notes,
        status: "pending".into(),
        submitted_at: Utc::now().to_rfc3339(),
    };
    submissions.push(entry.clone());

    let file = ReviewQueueFile {
        schema_version: 1,
        installable: false,
        submissions,
    };
    fs::write(
        paths.review_queue_file(),
        serde_json::to_string_pretty(&file)?,
    )?;
    Ok(entry)
}
