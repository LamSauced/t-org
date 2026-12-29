//! Tools: per-user preferences, MCP servers, custom tools, approving paused
//! tool calls, and the admin network policy.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use torg_core::mcp::{McpServer, McpServerInput};
use torg_core::netpolicy::{NetworkPolicy, NetworkSettings};
use torg_core::tools::custom::{CustomTool, CustomToolInput};
use torg_core::tools::{ToolInfo, ToolPref};
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Admin, Auth, IdPath, Json};

pub async fn list(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<ToolInfo>>> {
    Ok(axum::Json(s.core.list_tools(&ctx).await?))
}

pub async fn set_pref(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Path(name): Path<String>,
    Json(pref): Json<ToolPref>,
) -> ApiResult<axum::Json<ToolInfo>> {
    Ok(axum::Json(s.core.set_tool_pref(&ctx, &name, pref).await?))
}

// ---- MCP servers

pub async fn list_mcp(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<McpServer>>> {
    Ok(axum::Json(s.core.list_mcp_servers(&ctx).await?))
}

pub async fn create_mcp(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(input): Json<McpServerInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_mcp_server(&ctx, input).await?),
    ))
}

pub async fn update_mcp(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(input): Json<McpServerInput>,
) -> ApiResult<axum::Json<McpServer>> {
    Ok(axum::Json(s.core.update_mcp_server(&ctx, id, input).await?))
}

pub async fn delete_mcp(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_mcp_server(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn refresh_mcp(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<McpServer>> {
    Ok(axum::Json(s.core.refresh_mcp_server(&ctx, id).await?))
}

// ---- custom tools

pub async fn list_custom(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<CustomTool>>> {
    Ok(axum::Json(s.core.list_custom_tools(&ctx).await?))
}

pub async fn create_custom(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(input): Json<CustomToolInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_custom_tool(&ctx, input).await?),
    ))
}

pub async fn update_custom(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(input): Json<CustomToolInput>,
) -> ApiResult<axum::Json<CustomTool>> {
    Ok(axum::Json(
        s.core.update_custom_tool(&ctx, id, input).await?,
    ))
}

pub async fn delete_custom(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_custom_tool(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct TestRequest {
    #[serde(default)]
    arguments: Value,
}

#[derive(Serialize)]
pub struct TestResult {
    ok: bool,
    output: String,
}

pub async fn test_custom(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<TestRequest>,
) -> ApiResult<axum::Json<TestResult>> {
    let args = if req.arguments.is_null() {
        Value::Object(Default::default())
    } else {
        req.arguments
    };
    let (ok, output) = s.core.test_custom_tool(&ctx, id, args).await?;
    Ok(axum::Json(TestResult { ok, output }))
}

// ---- approvals

#[derive(Deserialize)]
pub struct Decision {
    approve: bool,
    /// With an approval: stop asking for this tool.
    #[serde(default)]
    remember: bool,
}

pub async fn decide(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Path((id, call_id)): Path<(String, String)>,
    Json(d): Json<Decision>,
) -> ApiResult<StatusCode> {
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::NotFound)?;
    s.core
        .decide_tool_call(&ctx, id, &call_id, d.approve, d.remember)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- admin

pub async fn get_network(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<NetworkSettings>> {
    Ok(axum::Json(s.core.network_settings(&a).await?))
}

pub async fn put_network(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(p): Json<NetworkPolicy>,
) -> ApiResult<axum::Json<NetworkSettings>> {
    Ok(axum::Json(s.core.set_network_policy(&a, p).await?))
}
