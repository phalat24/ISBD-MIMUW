use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::metastore::MetastoreError;
pub use crate::query::Problem;

#[derive(Debug)]
pub enum ApiError {
    NotFound(String),
    BadRequest(Vec<Problem>),
    NotAvailable(String),
    Internal(String),
}

#[derive(Serialize)]
struct ErrorBody {
    message: String,
}

#[derive(Serialize)]
pub struct ProblemsBody {
    pub problems: Vec<Problem>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::NotFound(message) => {
                (StatusCode::NOT_FOUND, Json(ErrorBody { message })).into_response()
            }
            ApiError::BadRequest(problems) => {
                (StatusCode::BAD_REQUEST, Json(ProblemsBody { problems })).into_response()
            }
            ApiError::NotAvailable(message) => {
                (StatusCode::BAD_REQUEST, Json(ErrorBody { message })).into_response()
            }
            ApiError::Internal(message) => {
                (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorBody { message })).into_response()
            }
        }
    }
}

impl From<MetastoreError> for ApiError {
    fn from(e: MetastoreError) -> Self {
        match e {
            MetastoreError::TableNotFound(_) => ApiError::NotFound(e.to_string()),
            MetastoreError::InvalidTable(problems) => {
                ApiError::BadRequest(problems.into_iter().map(Problem::new).collect())
            }
            other => ApiError::Internal(other.to_string()),
        }
    }
}

pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            Err(rejection) => Err(ApiError::BadRequest(vec![Problem {
                error: "invalid request body".to_owned(),
                context: Some(rejection.body_text()),
            }])),
        }
    }
}
