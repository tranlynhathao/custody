use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sign in first")]
    Unauthorized,
    #[error("not allowed")]
    Forbidden,
    /// Also the answer to someone who may not know that the thing exists.
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    #[error("another request is writing to this upload")]
    Locked,
    #[error("{0}")]
    Unavailable(&'static str),
    #[error("larger than allowed")]
    TooLarge,
    #[error("the stored file does not match the log: {0}")]
    Integrity(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

macro_rules! internal {
    ($($t:ty),*) => {$(impl From<$t> for Error {
        fn from(e: $t) -> Self { Error::Internal(e.into()) }
    })*};
}
internal!(
    tokio_postgres::Error,
    deadpool_postgres::PoolError,
    object_store::Error,
    serde_json::Error
);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Error::Unauthorized => StatusCode::UNAUTHORIZED,
            Error::Forbidden => StatusCode::FORBIDDEN,
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::BadRequest(_) => StatusCode::BAD_REQUEST,
            Error::Conflict(_) => StatusCode::CONFLICT,
            Error::Locked => StatusCode::LOCKED,
            Error::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Error::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Error::Integrity(_) | Error::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = match &self {
            Error::Internal(e) => {
                tracing::error!("{e:#}");
                "internal error".to_string()
            }
            Error::Integrity(_) => {
                tracing::error!("{self}");
                self.to_string()
            }
            other => other.to_string(),
        };
        (status, axum::Json(serde_json::json!({ "error": message }))).into_response()
    }
}
