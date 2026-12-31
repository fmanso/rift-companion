use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("no se encontró el cliente de League (lockfile no localizado)")]
    LockfileNotFound,
    #[error("lockfile no válido: {0}")]
    InvalidLockfile(String),
    #[error("error de red: {0}")]
    Network(#[from] reqwest::Error),
    #[error("error de E/S: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON no válido: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{context}: HTTP {status} {body}")]
    Http {
        context: String,
        status: u16,
        body: String,
    },
    #[error("{0}")]
    Message(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

impl CoreError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }
}
