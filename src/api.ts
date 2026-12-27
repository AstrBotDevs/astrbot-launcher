import { invoke } from '@tauri-apps/api/core';
import type { GitHubRelease, ThemePreference } from './types';
import type {
  AppConfig,
  BackupInfo,
  CleanupWarning,
  ComponentsSnapshot,
  DataDirChangeResult,
  InstanceListSnapshot,
  InstallTarget,
  RebuildInstanceManifestResult,
  LogEntry,
  LauncherImportReport,
  RepairPreserveScope,
  RestoreBackupResult,
  UpdateFlowResult,
  WebuiSession,
} from './types';

type LockCheckRequest =
  | {
      target: 'instance_data' | 'backup_create' | 'instance_upgrade';
      instanceId: string;
    }
  | {
      target: 'backup_restore';
      backupPath: string;
    };

export const api = {
  takePluginInstallRequest: () => invoke<InstallTarget | null>('take_plugin_install_request'),
  takeLauncherImportReport: () =>
    invoke<LauncherImportReport | null>('take_launcher_import_report'),
  // ========================================
  // Per-resource queries (event-driven cache)
  // ========================================
  listInstances: () => invoke<InstanceListSnapshot>('list_instances'),
  /** Just the instance rows of the shared snapshot (one daemon probe). */
  listInstanceRows: async () => (await invoke<InstanceListSnapshot>('list_instances')).instances,
  listVersions: () => invoke<string[]>('list_versions'),
  listBackups: () => invoke<BackupInfo[]>('list_backups'),
  getComponents: () => invoke<ComponentsSnapshot>('get_components'),
  getConfig: () => invoke<AppConfig>('get_config'),
  getDataDir: () => invoke<string>('get_data_dir'),

  // ========================================
  // Config
  // ========================================
  saveGithubProxy: (githubProxy: string) => invoke<void>('save_github_proxy', { githubProxy }),
  saveProxy: (settings: {
    proxyUrl: string;
    proxyPort: string;
    proxyUsername: string;
    proxyPassword: string;
  }) => invoke<void>('save_proxy', settings),
  savePypiMirror: (pypiMirror: string) => invoke<void>('save_pypi_mirror', { pypiMirror }),
  saveNodejsMirror: (nodejsMirror: string) => invoke<void>('save_nodejs_mirror', { nodejsMirror }),
  saveNpmRegistry: (npmRegistry: string) => invoke<void>('save_npm_registry', { npmRegistry }),
  setDaemonAutostart: (enabled: boolean) => invoke<AppConfig>('set_daemon_autostart', { enabled }),
  saveCloseToTray: (closeToTray: boolean) => invoke<void>('save_close_to_tray', { closeToTray }),
  saveAutostartMinimizeToTray: (autostartMinimizeToTray: boolean) =>
    invoke<void>('save_autostart_minimize_to_tray', { autostartMinimizeToTray }),
  compareVersions: (a: string, b: string) => invoke<number>('compare_versions', { a, b }),
  saveCheckInstanceUpdate: (checkInstanceUpdate: boolean) =>
    invoke<void>('save_check_instance_update', { checkInstanceUpdate }),
  savePersistInstanceState: (persistInstanceState: boolean) =>
    invoke<void>('save_persist_instance_state', { persistInstanceState }),
  saveUseShortInstanceId: (useShortInstanceId: boolean) =>
    invoke<void>('save_use_short_instance_id', { useShortInstanceId }),
  saveIgnoreExternalPath: (ignoreExternalPath: boolean) =>
    invoke<void>('save_ignore_external_path', { ignoreExternalPath }),
  saveMainlandAcceleration: (mainlandAcceleration: boolean) =>
    invoke<void>('save_mainland_acceleration', { mainlandAcceleration }),
  saveLockCheckExtensionWhitelist: (lockCheckExtensionWhitelist: boolean) =>
    invoke<void>('save_lock_check_extension_whitelist', { lockCheckExtensionWhitelist }),
  saveThemePreference: (themePreference: ThemePreference) =>
    invoke<void>('save_theme_preference', { themePreference }),

  // ========================================
  // Data Directory
  // ========================================
  setDataDir: (newDir: string) => invoke<DataDirChangeResult>('set_data_dir', { newDir }),
  openFolder: (path: string) => invoke<void>('open_folder', { path }),
  requestAppExit: () => invoke<void>('request_app_exit'),
  prepareForUpdate: () => invoke<void>('prepare_for_update'),
  recoverDaemonAfterUpdate: () => invoke<void>('recover_daemon_after_update'),

  // ========================================
  // Components
  // ========================================
  installComponent: (componentId: string) => invoke<string>('install_component', { componentId }),
  reinstallComponent: (componentId: string) =>
    invoke<string>('reinstall_component', { componentId }),
  uninstallComponent: (componentId: string) =>
    invoke<string>('uninstall_component', { componentId }),

  // ========================================
  // GitHub
  // ========================================
  fetchReleases: (forceRefresh: boolean = false) =>
    invoke<GitHubRelease[]>('fetch_releases', { forceRefresh }),
  fetchLauncherReleaseNotes: (version: string) =>
    invoke<string | null>('fetch_launcher_release_notes', { version }),

  // ========================================
  // Version Management
  // ========================================
  installVersion: (version: string) => invoke<void>('install_version', { version }),
  uninstallVersion: (version: string) => invoke<CleanupWarning[]>('uninstall_version', { version }),

  // ========================================
  // Troubleshooting
  // ========================================
  clearInstanceData: (instanceId: string) => invoke<void>('clear_instance_data', { instanceId }),
  checkLock: (request: LockCheckRequest) =>
    invoke<void>('check_lock', {
      target: request.target,
      instanceId: 'instanceId' in request ? request.instanceId : null,
      backupPath: 'backupPath' in request ? request.backupPath : null,
    }),
  clearInstanceVenv: (instanceId: string) => invoke<void>('clear_instance_venv', { instanceId }),
  clearPycache: (instanceId: string) => invoke<void>('clear_pycache', { instanceId }),
  clearUvCache: () => invoke<void>('clear_uv_cache'),
  repairInstance: (instanceId: string, preserveScope: RepairPreserveScope) =>
    invoke<void>('repair_instance', { instanceId, preserveScope }),
  rebuildInstanceManifest: () => invoke<RebuildInstanceManifestResult>('rebuild_instance_manifest'),

  // ========================================
  // Instance Management
  // ========================================
  openInstanceCoreFolder: (instanceId: string) =>
    invoke<void>('open_instance_core_folder', { instanceId }),
  createInstance: (name: string, version: string, port: number = 0) =>
    invoke<string>('create_instance', { name, version, port }),
  deleteInstance: (instanceId: string) =>
    invoke<CleanupWarning[]>('delete_instance', { instanceId }),
  updateInstance: (
    instanceId: string,
    request: {
      name?: string;
      version?: string;
      host?: string;
      port?: number;
      checkUpdateEnabled?: boolean;
    }
  ) => invoke<UpdateFlowResult>('update_instance', { instanceId, request }),
  startInstance: (instanceId: string) => invoke<number>('start_instance', { instanceId }),
  stopInstance: (instanceId: string) => invoke<void>('stop_instance', { instanceId }),
  restartInstance: (instanceId: string) => invoke<number>('restart_instance', { instanceId }),
  getInstanceWebuiSession: (instanceId: string) =>
    invoke<WebuiSession>('get_instance_webui_session', { instanceId }),
  getInstanceLogs: (instanceId: string, tail = 500) =>
    invoke<Omit<LogEntry, 'seq'>[]>('get_instance_logs', { instanceId, tail }),

  // ========================================
  // Backup
  // ========================================
  createBackup: (instanceId: string) => invoke<string>('create_backup', { instanceId }),
  restoreBackup: (backupPath: string) =>
    invoke<RestoreBackupResult>('restore_backup', { backupPath }),
  deleteBackup: (backupPath: string) => invoke<void>('delete_backup', { backupPath }),
  prepareInstanceWebui: (instanceId: string) =>
    invoke<void>('prepare_instance_webui', { instanceId }),
};
