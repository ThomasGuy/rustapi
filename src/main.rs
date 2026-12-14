pub(crate) mod auth;
pub(crate) mod database;
pub(crate) mod dto;
pub(crate) mod handlers;
pub(crate) mod models;
pub(crate) mod routes;
pub(crate) mod schema;
pub(crate) mod utils;

use axum::{
    body::Body,
    extract::MatchedPath,
    http::{HeaderValue, Request, Response},
    middleware::{self, Next},
};
use jsonwebtoken::{DecodingKey, EncodingKey};
use std::{sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tower_cookies::CookieManagerLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use auth::claims::TokenKeys;
use database::{init_pool, AppState, DbPool};
use routes::{create_routes, generate_cors_layer};
use utils::workers::clean_expired_tokens;

#[derive(Clone)]
struct RequestId(Uuid);

async fn assign_request_id(mut request: Request<Body>, next: Next) -> Response<Body> {
    let request_id = Uuid::new_v4();
    request.extensions_mut().insert(RequestId(request_id));
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&request_id.to_string()).expect("UUID is a valid header value"),
    );
    response
}

fn request_span(request: &Request<Body>) -> tracing::Span {
    tracing::info_span!(
        "http-request",
        method = %request.method(),
        path = request.extensions().get::<MatchedPath>().map(MatchedPath::as_str).unwrap_or("<unmatched>"),
        request_id = %request.extensions().get::<RequestId>().expect("request ID middleware is required").0,
    )
}

fn log_error_response(response: &Response<Body>, latency: Duration, _span: &tracing::Span) {
    let status = response.status();
    if status.is_client_error() {
        tracing::warn!(status = status.as_u16(), latency_ms = %latency.as_millis(), "HTTP request failed");
    } else if status.is_server_error() {
        tracing::error!(status = status.as_u16(), latency_ms = %latency.as_millis(), "HTTP request failed");
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // initialize tracing
    tracing_subscriber::fmt()
        .with_target(false)
        .compact()
        .init();

    let trace_layer = TraceLayer::new_for_http()
        .make_span_with(request_span)
        .on_response(log_error_response);

    let config = database::AppConfig::from_env();
    let pool: DbPool = init_pool(&config).map_err(|err| {
        tracing::error!(
            category = err.category(),
            "Failed to initialize database pool"
        );
        anyhow::anyhow!("Failed to initialize database pool")
    })?;

    let keys = TokenKeys {
        encoding_key: EncodingKey::from_secret(config.secret_key.as_bytes()),
        decoding_key: DecodingKey::from_secret(config.secret_key.as_bytes()),
    };

    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config.clone()),
        public_keys: Arc::new(keys),
    };

    let cors_middleware = generate_cors_layer(state.config.app_env);

    let app = create_routes()
        .with_state(state)
        .layer(trace_layer)
        .layer(cors_middleware)
        .layer(CookieManagerLayer::new())
        .layer(middleware::from_fn(assign_request_id));

    tokio::spawn(clean_expired_tokens(pool.clone()));

    // Start server
    let addr = format!("{}:{}", config.host, config.port);
    tracing::info!("Server starting on http://{addr}");
    let listener = TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();

    anyhow::Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, routing::post, Router};
    use std::{
        io::{self, Write},
        sync::Mutex,
    };
    use tower::ServiceExt;
    use tower_http::limit::RequestBodyLimitLayer;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn logs_failed_responses_with_request_context() {
        let logs = LogBuffer::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let app = Router::new()
            .route("/upload", post(|_: String| async { StatusCode::OK }))
            .route("/unauthorized", post(|| async { StatusCode::UNAUTHORIZED }))
            .route("/users/{name}", post(|| async { StatusCode::BAD_REQUEST }))
            .route(
                "/error",
                post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            )
            .layer(RequestBodyLimitLayer::new(3))
            .layer(
                TraceLayer::new_for_http()
                    .make_span_with(request_span)
                    .on_response(log_error_response),
            )
            .layer(middleware::from_fn(assign_request_id));

        for (path, body, expected) in [
            ("/upload", "123", StatusCode::OK),
            (
                "/upload?token=test-secret",
                "1234",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            ("/unauthorized", "", StatusCode::UNAUTHORIZED),
            (
                "/users/private-name?token=other-secret",
                "",
                StatusCode::BAD_REQUEST,
            ),
            ("/error", "", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let request = Request::post(path)
                .header("content-length", body.len())
                .body(Body::from(body))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected);
            let request_id = response.headers()["x-request-id"].to_str().unwrap();
            assert!(Uuid::parse_str(request_id).is_ok());
            if expected != StatusCode::OK {
                let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
                assert!(output.contains(request_id), "{output}");
            }
        }

        let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let failures: Vec<_> = output
            .lines()
            .filter(|line| line.contains("HTTP request failed"))
            .collect();
        assert_eq!(failures.len(), 4, "{output}");
        assert!(!output.contains("test-secret"), "{output}");
        assert!(!output.contains("other-secret"), "{output}");
        assert!(!output.contains("private-name"), "{output}");
        for (status, level, path) in [
            ("413", "WARN", "/upload"),
            ("401", "WARN", "/unauthorized"),
            ("400", "WARN", "/users/{name}"),
            ("500", "ERROR", "/error"),
        ] {
            assert!(
                failures.iter().any(|line| line.contains(level)
                    && line.contains(&format!("status={status}"))
                    && line.contains(path)
                    && line.contains("method=POST")
                    && line.contains("request_id=")
                    && line.contains("latency_ms=")),
                "{output}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn database_and_json_errors_do_not_expose_sensitive_values() {
        use crate::database::{AppError, AppJson, DbError};
        use diesel::result::{DatabaseErrorKind, Error};
        use serde::Deserialize;

        #[derive(Deserialize)]
        struct Payload {
            count: u32,
        }

        let logs = LogBuffer::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let app = Router::new()
            .route(
                "/database",
                post(|| async {
                    AppError::Db(DbError::Database(Error::DatabaseError(
                        DatabaseErrorKind::CheckViolation,
                        Box::new("secret-db-value".to_string()),
                    )))
                }),
            )
            .route(
                "/json",
                post(|AppJson(payload): AppJson<Payload>| async move { payload.count.to_string() }),
            )
            .route("/sanity", post(|| async { AppError::Sanity }))
            .route(
                "/io",
                post(|| async {
                    AppError::Db(DbError::Upload(io::Error::other("secret-file-path")))
                }),
            )
            .route(
                "/conflict",
                post(|| async {
                    AppError::Db(DbError::Database(Error::DatabaseError(
                        DatabaseErrorKind::UniqueViolation,
                        Box::new("secret-conflict".to_string()),
                    )))
                }),
            )
            .layer(
                TraceLayer::new_for_http()
                    .make_span_with(request_span)
                    .on_response(log_error_response),
            )
            .layer(middleware::from_fn(assign_request_id));

        for (path, body, status, message) in [
            (
                "/database",
                "{}",
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error.",
            ),
            (
                "/json",
                r#"{"count":"secret-json-value"}"#,
                StatusCode::BAD_REQUEST,
                "Invalid JSON request.",
            ),
            (
                "/sanity",
                "{}",
                StatusCode::BAD_GATEWAY,
                "Media storage operation failed.",
            ),
            ("/io", "{}", StatusCode::BAD_REQUEST, "File upload failed."),
            (
                "/conflict",
                "{}",
                StatusCode::CONFLICT,
                "Resource already exists",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::post(path)
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(response["error"].as_str().unwrap().contains(message));
            assert!(!String::from_utf8_lossy(&bytes).contains("secret-"));
        }
        let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(output.contains("check_violation"), "{output}");
        assert!(!output.contains("secret-"), "{output}");
    }
}
