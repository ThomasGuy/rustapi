use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

/// Generic error response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub status: u16,
}

// Custom error type for database operations
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("Database query error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection manager error: {0}")]
    Connection(#[from] diesel::r2d2::Error),

    #[error("Pool timeout or initialization error: {0}")]
    Pool(#[from] diesel::r2d2::PoolError),

    #[error("Internal task error: {0}")]
    Join(#[from] tokio::task::JoinError),

    #[error("file upload failed: {0}")]
    Upload(#[from] std::io::Error),
}

impl DbError {
    pub fn category(&self) -> &'static str {
        use diesel::result::Error;
        match self {
            DbError::Database(err) => match err {
                Error::NotFound => "not_found",
                Error::DatabaseError(kind, _) => match kind {
                    diesel::result::DatabaseErrorKind::UniqueViolation => "unique_violation",
                    diesel::result::DatabaseErrorKind::ForeignKeyViolation => {
                        "foreign_key_violation"
                    }
                    diesel::result::DatabaseErrorKind::NotNullViolation => "not_null_violation",
                    diesel::result::DatabaseErrorKind::CheckViolation => "check_violation",
                    diesel::result::DatabaseErrorKind::SerializationFailure => {
                        "serialization_failure"
                    }
                    diesel::result::DatabaseErrorKind::ClosedConnection => "closed_connection",
                    _ => "database_error",
                },
                Error::QueryBuilderError(_) => "query_builder",
                Error::SerializationError(_) => "serialization",
                Error::DeserializationError(_) => "deserialization",
                _ => "query_error",
            },
            DbError::Connection(_) => "connection",
            DbError::Pool(_) => "connection_pool",
            DbError::Join(err) if err.is_panic() => "task_panic",
            DbError::Join(_) => "task_cancelled",
            DbError::Upload(_) => "upload_io",
        }
    }
}

impl IntoResponse for DbError {
    fn into_response(self) -> Response {
        let category = self.category();
        let (status, message) = match self {
            DbError::Database(err) => match err {
                diesel::result::Error::NotFound => {
                    (StatusCode::NOT_FOUND, "Resource not found.".into())
                }
                diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _,
                ) => (StatusCode::CONFLICT, "Resource already exists".into()),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error.".into(),
                ),
            },
            DbError::Connection(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Service temporarily unavailable.".into(),
            ),
            DbError::Pool(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Service temporarily unavailable.".into(),
            ),
            DbError::Join(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error.".into(),
            ),
            DbError::Upload(_) => (StatusCode::BAD_REQUEST, "File upload failed.".into()),
        };

        if status.is_server_error() {
            tracing::error!(target: "server::database", category, status = status.as_u16(), "Database operation failed");
        } else {
            tracing::info!(target: "server::database", category, status = status.as_u16(), "Database operation rejected");
        }

        let body = Json(ApiError {
            error: message,
            status: status.as_u16(),
        });

        (status, body).into_response()
    }
}
