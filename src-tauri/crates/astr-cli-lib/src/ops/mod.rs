//! Composite orchestration flows coordinating locks, daemon RPC, and file pipelines.

mod backup;
mod lifecycle;
mod maintenance;
mod status;
mod update;

pub use backup::{
    RestoreBackupFlowResult, create_backup_flow, restore_backup_data, restore_backup_flow,
};
pub use lifecycle::{
    create_instance, ensure_daemon_started, restart_instance, start_instance, stop_instance,
};
pub use maintenance::rebuild_instance_manifest_flow;
pub use status::{
    active_instance_ids, busy_instance_ids, collect_daemon_slots, collect_status,
    collect_status_snapshot, daemon_health, ensure_instance_stopped,
};
pub use update::{
    InstanceUpdatePlan, UpdateFlowResult, delete_instance_flow, plan_instance_update,
    repair_instance_flow, update_instance_flow,
};
