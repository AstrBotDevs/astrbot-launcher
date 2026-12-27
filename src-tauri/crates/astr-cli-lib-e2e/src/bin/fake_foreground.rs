//! Test-only binary driving the real foreground run path.
//!
//! E2e tests spawn this binary, wait for the mock Core (and its opt-in
//! grandchild) to come up, then force-kill *this process only* and verify
//! the operating system cascades termination to the whole child tree and
//! that the instance lock becomes re-acquirable. The binary itself registers
//! nothing globally — same contract as `astr run`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use astr_cli_lib::context::AppContext;
use astr_cli_lib::daemon::launcher::DaemonLauncher;
use astr_cli_lib::progress::NullSink;

fn main() -> ExitCode {
    let mut data_dir: Option<PathBuf> = None;
    let mut instance = "default".to_string();
    let mut skip_preflight = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                data_dir = args.next().map(PathBuf::from);
            }
            "--instance" => {
                if let Some(value) = args.next() {
                    instance = value;
                }
            }
            "--skip-preflight" => skip_preflight = true,
            other => {
                eprintln!("fake_foreground: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(data_dir) = data_dir else {
        eprintln!("fake_foreground: --data-dir <path> is required");
        return ExitCode::from(2);
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("fake_foreground: failed to build tokio runtime: {e}");
            return ExitCode::from(1);
        }
    };

    let code = runtime.block_on(async move {
        let launcher = match DaemonLauncher::new(std::env::current_exe().unwrap_or_default()) {
            Ok(launcher) => launcher,
            Err(e) => {
                eprintln!("fake_foreground: failed to build daemon launcher: {e}");
                return 1;
            }
        };
        let ctx = match AppContext::with_launcher_and_data_dir(
            Some(&data_dir),
            Arc::new(NullSink),
            launcher,
        ) {
            Ok(ctx) => ctx,
            Err(e) => {
                eprintln!("fake_foreground: failed to build app context: {e}");
                return 1;
            }
        };
        match astr_cli_lib::runtime::foreground::run_foreground(&ctx, &instance, skip_preflight)
            .await
        {
            Ok(code) => code,
            Err(e) => {
                eprintln!("fake_foreground: run failed: {e}");
                1
            }
        }
    });

    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
