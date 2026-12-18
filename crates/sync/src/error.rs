use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("Transport error: {0}")]
    Transport(String),

    #[error("Authentication failed for peer {0}")]
    AuthFailed(String),

    #[error("Invalid pairing ticket: {0}")]
    InvalidTicket(String),

    #[error("Protocol error: {0}")]
    Protocol(String),

    #[error("Serialization error: {0}")]
    Bincode(#[from] bincode::Error),

    #[error("Core storage error: {0}")]
    Core(#[from] shardnote_core::CoreError),

    #[error("Discovery error: {0}")]
    Discovery(String),
}

pub type Result<T> = std::result::Result<T, SyncError>;
