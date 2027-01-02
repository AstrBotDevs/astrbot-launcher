//! Windows native API helpers for process supervision and inspection.

mod job;
mod process;
mod restart_manager;
mod spawn;
mod tcp;

pub use job::JobGuard;
pub use process::{
    get_process_executable_path, get_process_executable_path_from_handle, is_process_alive,
    is_process_handle_alive, open_process_for_terminate, open_process_query, terminate_process,
    terminate_process_handle,
};
pub use restart_manager::{
    LockingProcessInfo, RestartManagerQueryError, get_processes_locking_files,
};
pub use spawn::spawn_detached_with_log;
pub use tcp::get_pids_on_port;
