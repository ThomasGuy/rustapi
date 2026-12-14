use super::{ApiError, DbError};
use axum::{
    extract::rejection::JsonRejection,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use jsonwebtoken::errors::ErrorKind;
use tracing::{error, info, warn};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Database error: {0}")]
    Db(#[from] DbError), // Wraps your existing enum

    #[error("Validation failed: {0}")]
    Validation(&'static str),

    #[error("Unauthorized: {0}")]
    Auth(String), // For login/Auth

    #[error("Sanity operation failed")]
    Sanity,

    #[error("Forbidden")]
    Forbidden(String), // User is logged in but doesn't own this resource

    #[error("Multipart malformed: {0}")]
    MultipartError(#[from] axum::extract::multipart::MultipartError),

    #[error("Outbound API error: {0}")]
    ReqwestError(#[from] reqwest::Error),

    #[error("JWT error: {0}")]
    JwtError(#[from] jsonwebtoken::errors::Error),

    #[error("Missing token cookie")]
    MissingCookie,

    #[error("Internal error: {0}")]
    Internal(&'static str),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::Db(db_err) => db_err.into_response(),

            other_errors => {
                let (status, message) = match &other_errors {
                    AppError::JwtError(inner_err) => match inner_err.kind() {
                        ErrorKind::ExpiredSignature => {
                            // Warn level indicates an expired session that requires rotation
                            warn!("JWT lifetime expired: User needs token rotation");
                            (StatusCode::UNAUTHORIZED, "Token expired".into())
                        }
                        ErrorKind::InvalidToken | ErrorKind::InvalidSignature => {
                            // High priority warning for potential payload tampering or bad clients
                            warn!(
                                target: "server::security",
                                "Security warning: Tampered or invalid JWT signature detected"
                            );
                            (StatusCode::UNAUTHORIZED, "Malformed Token".into())
                        }
                        _ => {
                            error!("Unexpected JWT framework parsing error");
                            (StatusCode::BAD_REQUEST, "Invalid auth payload.".into())
                        }
                    },

                    AppError::Auth(_) => {
                        info!("Authentication failed");
                        (StatusCode::UNAUTHORIZED, "Authentication failed.".into())
                    }

                    AppError::MissingCookie => {
                        info!("Authentication failed: Missing refresh token cookie");
                        (StatusCode::UNAUTHORIZED, "No session found".into())
                    }

                    AppError::Validation(msg) => {
                        info!("Validation failed");
                        (StatusCode::BAD_REQUEST, format!("Validation failed: {msg}"))
                    }

                    AppError::Forbidden(_) => {
                        info!("User does not have access to this resource");
                        (StatusCode::FORBIDDEN, "Forbidden resource.".into())
                    }

                    AppError::MultipartError(_) => {
                        info!("Multipart error parsing payload");
                        (
                            StatusCode::BAD_REQUEST,
                            "Malformed multipart request.".into(),
                        )
                    }

                    AppError::ReqwestError(err) => {
                        let category = if err.is_timeout() {
                            "timeout"
                        } else if err.is_connect() {
                            "connection"
                        } else if err.is_decode() {
                            "decode"
                        } else {
                            "request"
                        };
                        error!(target: "server::outbound", category, "Outbound request to Sanity CMS failed");
                        (
                            StatusCode::BAD_GATEWAY,
                            "Failed to communicate with the media storage provider".into(),
                        )
                    }

                    AppError::Sanity => {
                        error!("Sanity operation failed");
                        (
                            StatusCode::BAD_GATEWAY,
                            "Media storage operation failed.".into(),
                        )
                    }

                    AppError::Internal(context) => {
                        error!(context, "Internal server error");
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Internal server error".into(),
                        )
                    }

                    _ => {
                        error!("Unhandled application runtime error");
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "An unexpected error occured".into(),
                        )
                    }
                };

                let body = Json(ApiError {
                    error: message,
                    status: status.as_u16(),
                });
                (status, body).into_response()
            }
        }
    }
}

impl From<JsonRejection> for AppError {
    fn from(_rejection: JsonRejection) -> Self {
        Self::Validation("Invalid JSON request.")
    }
}
