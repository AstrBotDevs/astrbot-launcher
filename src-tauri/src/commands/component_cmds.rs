use astr_cli_lib::component::{
    ComponentId, ComponentsSnapshot, build_components_snapshot,
    clear_uv_cache as core_clear_uv_cache, install_component as core_install,
    reinstall_component as core_reinstall, uninstall_component as core_uninstall,
};
use tauri::State;

use crate::commands::{AppState, refreshed_ctx};
use crate::error::{AppError, Result};

fn parse_component_id(raw: &str) -> Result<ComponentId> {
    ComponentId::from_str_id(raw)
        .ok_or_else(|| AppError::other(format!("Unknown component: {raw}")))
}

#[tauri::command]
pub async fn get_components(state: State<'_, AppState>) -> Result<ComponentsSnapshot> {
    let paths = state.ctx.read().await.paths.clone();
    let snapshot = tokio::task::spawn_blocking(move || build_components_snapshot(&paths))
        .await
        .map_err(|e| AppError::process(format!("Components snapshot task failed: {e}")))?;
    Ok(snapshot)
}

#[tauri::command]
pub async fn install_component(state: State<'_, AppState>, component_id: String) -> Result<String> {
    let id = parse_component_id(&component_id)?;
    let ctx = refreshed_ctx(&state).await?;
    let result = core_install(&ctx.client, &ctx.paths, &ctx.config, id, Some(ctx.sink())).await?;
    Ok(result)
}

#[tauri::command]
pub async fn reinstall_component(
    state: State<'_, AppState>,
    component_id: String,
) -> Result<String> {
    let id = parse_component_id(&component_id)?;
    let ctx = refreshed_ctx(&state).await?;
    let result = core_reinstall(&ctx.client, &ctx.paths, &ctx.config, id, Some(ctx.sink())).await?;
    Ok(result)
}

#[tauri::command]
pub async fn uninstall_component(
    state: State<'_, AppState>,
    component_id: String,
) -> Result<String> {
    let id = parse_component_id(&component_id)?;
    let paths = state.ctx.read().await.paths.clone();
    let result = tokio::task::spawn_blocking(move || core_uninstall(&paths, id))
        .await
        .map_err(|e| AppError::process(format!("Uninstall task failed: {e}")))??;
    Ok(result)
}

#[tauri::command]
pub async fn clear_uv_cache(state: State<'_, AppState>) -> Result<()> {
    let paths = state.ctx.read().await.paths.clone();
    tokio::task::spawn_blocking(move || core_clear_uv_cache(&paths))
        .await
        .map_err(|e| AppError::process(format!("Clear uv cache task failed: {e}")))?
        .map_err(Into::into)
}
