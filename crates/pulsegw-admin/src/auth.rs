use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use pulsegw_core::AppState;

pub async fn require_bearer(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    // CORS preflight and local ops scrapers skip bearer auth.
    let path = req.uri().path();
    if req.method() == axum::http::Method::OPTIONS
        || path == "/admin/health"
        || path == "/admin/metrics"
    {
        return next.run(req).await;
    }

    let auth = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let expected = format!("Bearer {}", state.admin_token);
    if auth != expected {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({"error":"unauthorized"})),
        )
            .into_response();
    }

    next.run(req).await
}
