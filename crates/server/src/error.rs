use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// API error rendered as `{"error": "<code>", "message": "<text>"}`.
#[derive(Debug)]
pub enum ApiError {
    Core(torg_core::Error),
    BadRequest(String),
    Unauthenticated,
    TooManyRequests,
    NotFound,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl From<torg_core::Error> for ApiError {
    fn from(e: torg_core::Error) -> Self {
        Self::Core(e)
    }
}

#[derive(Serialize)]
struct Body<'a> {
    error: &'a str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        use torg_core::Error as E;
        let (status, code, message) = match self {
            ApiError::Core(E::NotFound) | ApiError::NotFound => {
                (StatusCode::NOT_FOUND, "not_found", "not found".to_owned())
            }
            ApiError::Core(E::Unauthorized) => (
                StatusCode::UNAUTHORIZED,
                "invalid_credentials",
                "invalid credentials".to_owned(),
            ),
            ApiError::Unauthenticated => (
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "missing or invalid bearer token".to_owned(),
            ),
            ApiError::Core(E::Forbidden) => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "admin rights required".to_owned(),
            ),
            ApiError::Core(E::Conflict(m)) => (StatusCode::CONFLICT, "conflict", m),
            ApiError::Core(E::Invalid(m)) | ApiError::BadRequest(m) => {
                (StatusCode::BAD_REQUEST, "invalid", m)
            }
            ApiError::Core(E::Upstream(m)) => (StatusCode::BAD_GATEWAY, "upstream", m),
            ApiError::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "too many failed attempts; try again later".to_owned(),
            ),
            ApiError::Core(e @ (E::Db(_) | E::Internal(_))) => {
                tracing::error!(error = %e, "internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal server error".to_owned(),
                )
            }
        };
        let mut res = (
            status,
            axum::Json(Body {
                error: code,
                message,
            }),
        )
            .into_response();
        if status == StatusCode::UNAUTHORIZED {
            res.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        res
    }
}
