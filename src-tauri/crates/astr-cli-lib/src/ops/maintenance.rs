//! Maintenance flows: manifest rebuild with the busy guard in core, shared
//! by the GUI and the CLI so both enforce the identical precondition.

use crate::context::AppContext;
use crate::error::{AppError, Result};
use crate::instance::rebuild::{
    RebuildInstanceManifestResult, rebuild_instance_manifest_from_disk,
};
use crate::ops::status::busy_instance_ids;

/// Rebuild the manifest from on-disk instance directories.
///
/// Refuses while any instance is busy (a daemon-managed run or a held
/// per-instance lock): adopting directories mid-operation would race that
/// operation's own manifest updates. The per-instance locks and the daemon
/// slot check together cover foreground `astr run`, upgrades, repairs, and
/// daemon-managed processes.
pub async fn rebuild_instance_manifest_flow(
    ctx: &AppContext,
) -> Result<RebuildInstanceManifestResult> {
    let busy = busy_instance_ids(ctx).await?;
    if !busy.is_empty() {
        // `InstanceRunning` is the shared "something is still live" kind both
        // frontends map to their standard "stop the instances first" text.
        return Err(AppError::new(
            crate::error::ErrorKind::InstanceRunning,
            format!(
                "Cannot rebuild the manifest while instances are busy: {}. Stop them first.",
                busy.join(", ")
            ),
        ));
    }
    let paths = ctx.paths.clone();
    tokio::task::spawn_blocking(move || rebuild_instance_manifest_from_disk(&paths))
        .await
        .map_err(|e| AppError::process(format!("Rebuild manifest task failed: {e}")))?
}
