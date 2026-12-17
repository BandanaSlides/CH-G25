use std::path::PathBuf;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum AirDeckError {
    #[error("libmpv error ({code}): {message}")]
    Mpv { code: i32, message: String },

    #[error("playback backend is not initialized")]
    BackendNotReady,

    #[error("segment not found: {0}")]
    SegmentNotFound(Uuid),

    #[error("media file missing on disk: {0}")]
    MissingFile(PathBuf),

    #[error("invalid media URL: {0}")]
    InvalidUrl(String),

    #[error("no playable commercial or interlude clips available for break pod")]
    NoCommercialClips,

    #[error("cast error: {0}")]
    Cast(String),

    #[error("persistence I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("schedule serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, AirDeckError>;
