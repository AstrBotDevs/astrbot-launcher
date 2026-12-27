// ========================================
// App Error Types
// ========================================

export interface AppError {
  code: number;
  payload: Record<string, string>;
}

// ========================================
// App Configuration Types
// ========================================

export type ThemePreference = 'system' | 'light' | 'dark';
export type ResolvedTheme = 'light' | 'dark';

export interface AppConfig {
  mainland_acceleration: boolean;
  github_proxy: string;
  proxy_url: string;
  proxy_port: string;
  proxy_username: string;
  proxy_password: string;
  pypi_mirror: string;
  nodejs_mirror: string;
  npm_registry: string;
  close_to_tray: boolean;
  autostart_minimize_to_tray: boolean;
  /** Background `astr` daemon starts silently at OS login and restores running instances. */
  daemon_autostart: boolean;
  check_instance_update: boolean;
  persist_instance_state: boolean;
  ignore_external_path: boolean;
  use_short_instance_id: boolean;
  lock_check_extension_whitelist: boolean;
  theme_preference: ThemePreference;
  // Backend-only tuning knobs (daemon startup/shutdown timeouts, log
  // rotation) that the GUI never reads or writes; narrowed out of the
  // payload mirror.
}

// ========================================
// Component Types
// ========================================

export interface ComponentStatus {
  id: string;
  installed: boolean;
  display_name: string;
  description: string;
}

export interface ComponentsSnapshot {
  components: ComponentStatus[];
}

// ========================================
// Instance Types
// ========================================

export interface DataDirChangeResult {
  old_dir: string;
  new_dir: string;
}

export interface WebuiSession {
  port: number;
  /** True when the instance was launched with ASTRBOT_DESKTOP_MANAGED=1. */
  desktop_managed: boolean;
  /** Daemon supervisor run identifier; changes whenever the instance restarts. */
  run_id: number | null;
  /** Present only when desktop session exchange succeeded. */
  token?: string;
  username?: string;
}

export type InstanceState = 'stopped' | 'starting' | 'running' | 'stopping' | 'unknown';

export interface UpdateFlowResult {
  plan: 'none' | 'metadata_only' | 'version_change';
  applies_on_next_start: boolean;
}

export interface InstanceStatus {
  id: string;
  name: string;
  state: InstanceState;
  pid?: number;
  port: number;
  version: string;
  dashboard_enabled: boolean;
  configured_host: string;
  configured_port: number;
  check_update_enabled: boolean;
  /**
   * An unresolved auto-backup from an interrupted upgrade awaits the user:
   * restore or delete it (Backup page) before upgrading again. The upgrade
   * pipeline itself refuses to re-run while this is true, so the hint and the
   * guard can never disagree. False while the instance resource is held —
   * then the upgrade is simply still running.
   */
  pending_auto_backup: boolean;
  /**
   * Whether the instance's exclusive resource is currently held by some
   * operation — this GUI, the CLI, a foreground `astr run`, or the daemon's
   * restore pass. Derived from the per-instance file lock at query time; it
   * carries no operation type or holder identity and is independent of
   * `state` (`busy` says the resource is held, not that a process runs).
   */
  busy: boolean;
  run_id?: number;
}

/** One daemon probe yields both the daemon health and every merged instance row. */
export interface InstanceListSnapshot {
  daemon: DaemonHealthInfo;
  instances: InstanceStatus[];
}

// ========================================
// Daemon Health Types
// ========================================

/**
 * Daemon health is a separate GLOBAL resource — one daemon serves every
 * instance, so it is never duplicated onto per-instance rows.
 *
 * - `offline`: no daemon running; a legal, expected state (no warning).
 * - `healthy`: daemon answered the ping within its timeout.
 * - `unhealthy`: a daemon exists but cannot serve; `healthReason` keeps the
 *   concrete cause for diagnostics.
 */
export type DaemonHealth = 'offline' | 'healthy' | 'unhealthy';

export interface DaemonHealthInfo {
  health: DaemonHealth;
  health_reason?: string;
  /** Daemon stop/restart in flight while the daemon cannot be reached yet. */
  transition?: 'stopping' | 'restarting';
}

// ========================================
// GitHub Types
// ========================================

export interface GitHubRelease {
  tag_name: string;
  name: string;
  published_at: string;
  prerelease: boolean;
  html_url: string;
  body: string | null;
}

// ========================================
// Backup Types
// ========================================

export interface BackupMetadata {
  created_at: string;
  instance_name: string;
  instance_id: string;
  version: string;
  auto_generated: boolean;
}

export interface BackupInfo {
  filename: string;
  path: string;
  metadata: BackupMetadata;
  corrupted: boolean;
  parse_error?: string;
}

export type WebuiRestoreStatus = { status: 'available' } | { status: 'failed'; message: string };

export interface RestoreBackupResult {
  instance_id: string;
  webui: WebuiRestoreStatus;
}

// ========================================
// Operation Types
// ========================================

/** Non-fatal cleanup problem: the operation succeeded but left residue. */
export interface CleanupWarning {
  message: string;
}

// ========================================
// Deploy Types
// ========================================

export type DownloadStep = 'downloading' | 'extracting' | 'done' | 'error';

export interface DownloadProgress {
  id: string;
  /** 0-100 while transferring; null for indeterminate steps. */
  progress: number | null;
  step: DownloadStep;
}

export type RepairPreserveScope =
  'data_directory' | 'config_and_data_files' | 'core_config_and_data_files' | 'database_only';

export interface LogEntry {
  /** Monotonic id assigned by the log store; stable React key. */
  seq: number;
  source: string;
  level: 'debug' | 'info' | 'warn' | 'error';
  message: string;
  timestamp: string;
}

export interface DefaultCredentialsDetected {
  source: string;
  display_name: string;
  username: string;
  password: string;
}

export type LauncherImportStatus = 'imported' | 'already_imported' | 'failed';

export interface InstallTarget {
  market_plugin_id: string;
  registry_url: string | null;
}

export interface RebuildInstanceManifestResult {
  instances: number;
  versions: number;
}

export interface LauncherImportReport {
  status: LauncherImportStatus;
  instances_imported: number;
  versions_imported: number;
  backups_found: number;
  corrupted_backups: string[];
  warnings: string[];
}
