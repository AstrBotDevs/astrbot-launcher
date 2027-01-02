import { withDeployment } from '../stores/useAppStore';
import { useState, useEffect } from 'react';
import { enable, disable, isEnabled } from '@tauri-apps/plugin-autostart';
import { api } from '../api';
import { message } from '../antdStatic';
import { useAppStore } from '../stores';
import { SKIP_OPERATION, useOperationRunner } from '../hooks/useOperationRunner';
import { useComponents, useConfig, useDataDir, useInstances } from '../hooks/useResources';
import { invalidateLauncherState, queryClient, RESOURCE_KEYS } from '../queryClient';
import { findLatestOrSkip } from '../hooks/operationGuards';
import { useLockCheckModal } from '../hooks/useLockCheckModal';
import { ConfirmModal } from '../components/ConfirmModal';
import { DataDirMigrationModal } from '../components/DataDirMigrationModal';
import { GeneralSettingsCard } from '../components/advanced/GeneralSettingsCard';
import { DataDirSettingsCard } from '../components/advanced/DataDirSettingsCard';
import { LockCheckConfirmModal } from '../components/LockCheckConfirmModal';
import { ProxySettingsCard } from '../components/advanced/ProxySettingsCard';
import { RepairInstanceModal } from '../components/advanced/RepairInstanceModal';
import { SourceSettingsCard } from '../components/advanced/SourceSettingsCard';
import { TroubleshootingCard } from '../components/advanced/TroubleshootingCard';
import { PageHeader } from '../components/PageHeader';
import { QueryStateAlert } from '../components/QueryStateAlert';
import { handleApiError } from '../utils';
import { OPERATION_KEYS } from '../constants';
import type { DataDirChangeResult, RepairPreserveScope, ThemePreference } from '../types';
import {
  normalizeInputValue,
  validateGithubProxy,
  validateNodejsMirror,
  validateNpmRegistry,
  validateProxySettings,
  validatePypiMirror,
} from './advancedSettings.validation';

type ConfirmModalType =
  'clearData' | 'clearVenv' | 'clearPycache' | 'clearUvCache' | 'rebuildManifest' | null;
type SaveSettingOptions = {
  key?: string;
  save: () => Promise<void>;
  successMessage: string;
};
type SourceSettingType = 'githubProxy' | 'pypiMirror' | 'nodejsMirror' | 'npmRegistry';
type ClearInstanceOptions = {
  selectedId: string | null;
  operationKey: (id: string) => string;
  clearSelection: () => void;
  checkAction?: (id: string) => Promise<void>;
  clearAction: (id: string) => Promise<void>;
  successMessage: string;
  requireStoppedMessage?: string;
};
type SourceSettingConfig = {
  key: string;
  normalizedValue: string;
  validationError: string | null;
  isDirty: boolean;
  save: (value: string) => Promise<void>;
  successMessage: string;
};
type ClearActionType = 'clearData' | 'clearVenv' | 'clearPycache';
type LockCheckRetryPayload = {
  retry: () => Promise<void>;
  operationKey: string;
};

export default function Advanced() {
  const {
    data: instances = [],
    isError: instancesError,
    isLoading: instancesLoading,
    refetch: refetchInstances,
  } = useInstances();
  const {
    data: config,
    isFetching: configFetching,
    isError: configError,
    isLoading: configLoading,
    refetch: refetchConfig,
  } = useConfig();
  const { data: componentsSnapshot } = useComponents();
  const components = componentsSnapshot?.components ?? [];
  const { data: dataDir } = useDataDir();
  const operations = useAppStore((s) => s.operations);
  const { runOperation } = useOperationRunner();

  // Source settings
  const [proxyUrl, setProxyUrl] = useState('');
  const [proxyPort, setProxyPort] = useState('');
  const [proxyUsername, setProxyUsername] = useState('');
  const [proxyPassword, setProxyPassword] = useState('');
  const [githubProxy, setGithubProxy] = useState('');
  const [pypiMirror, setPypiMirror] = useState('');
  const [nodejsMirror, setNodejsMirror] = useState('');
  const [npmRegistry, setNpmRegistry] = useState('');
  const proxySaving = Boolean(operations[OPERATION_KEYS.advancedSaveProxy]);
  const githubSaving = Boolean(operations[OPERATION_KEYS.advancedSaveGithubProxy]);
  const pypiSaving = Boolean(operations[OPERATION_KEYS.advancedSavePypiMirror]);
  const nodejsMirrorSaving = Boolean(operations[OPERATION_KEYS.advancedSaveNodejsMirror]);
  const npmRegistrySaving = Boolean(operations[OPERATION_KEYS.advancedSaveNpmRegistry]);
  const [initialized, setInitialized] = useState(false);

  // Selected values
  const [selectedDataInstance, setSelectedDataInstance] = useState<string | null>(null);
  const [selectedVenvInstance, setSelectedVenvInstance] = useState<string | null>(null);
  const [selectedPycacheInstance, setSelectedPycacheInstance] = useState<string | null>(null);
  const [selectedRepairInstance, setSelectedRepairInstance] = useState<string | null>(null);
  const [repairPreserveScope, setRepairPreserveScope] =
    useState<RepairPreserveScope>('data_directory');

  // Modal state
  const [confirmModal, setConfirmModal] = useState<ConfirmModalType>(null);
  const [repairModalOpen, setRepairModalOpen] = useState(false);
  const [pendingDataDirChange, setPendingDataDirChange] = useState<DataDirChangeResult | null>(
    null
  );
  const { lockCheckModal, closeLockCheckModal, handleLockCheckError } =
    useLockCheckModal<LockCheckRetryPayload>();

  // Autostart state
  const [autostart, setAutostart] = useState(false);

  useEffect(() => {
    isEnabled()
      .then(setAutostart)
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (config && !initialized) {
      // eslint-disable-next-line react-hooks/set-state-in-effect
      setProxyUrl(config.proxy_url);
      setProxyPort(config.proxy_port);
      setProxyUsername(config.proxy_username);
      setProxyPassword(config.proxy_password);
      setGithubProxy(config.github_proxy);
      setPypiMirror(config.pypi_mirror);
      setNodejsMirror(config.nodejs_mirror);
      setNpmRegistry(config.npm_registry);
      setInitialized(true);
    }
  }, [config, initialized]);

  const proxyValidation = validateProxySettings(proxyUrl, proxyPort, proxyUsername, proxyPassword);
  const proxyNormalized = proxyValidation.normalized;
  const proxyError = proxyValidation.error;
  const proxyDirty =
    proxyNormalized.url !== normalizeInputValue(config?.proxy_url ?? '') ||
    proxyNormalized.port !== normalizeInputValue(config?.proxy_port ?? '') ||
    proxyNormalized.username !== normalizeInputValue(config?.proxy_username ?? '') ||
    proxyNormalized.password !== normalizeInputValue(config?.proxy_password ?? '');
  const proxyCanSave = proxyDirty && !proxyError && !proxySaving;

  const githubProxyNormalized = normalizeInputValue(githubProxy);
  const pypiMirrorNormalized = normalizeInputValue(pypiMirror);
  const nodejsMirrorNormalized = normalizeInputValue(nodejsMirror);
  const npmRegistryNormalized = normalizeInputValue(npmRegistry);

  const githubProxyError = validateGithubProxy(githubProxyNormalized);
  const pypiMirrorError = validatePypiMirror(pypiMirrorNormalized);
  const nodejsMirrorError = validateNodejsMirror(nodejsMirrorNormalized);
  const npmRegistryError = validateNpmRegistry(npmRegistryNormalized);

  const githubProxyDirty =
    githubProxyNormalized !== normalizeInputValue(config?.github_proxy ?? '');
  const pypiMirrorDirty = pypiMirrorNormalized !== normalizeInputValue(config?.pypi_mirror ?? '');
  const nodejsMirrorDirty =
    nodejsMirrorNormalized !== normalizeInputValue(config?.nodejs_mirror ?? '');
  const npmRegistryDirty =
    npmRegistryNormalized !== normalizeInputValue(config?.npm_registry ?? '');

  const githubProxyCanSave = githubProxyDirty && !githubProxyError && !githubSaving;
  const pypiMirrorCanSave = pypiMirrorDirty && !pypiMirrorError && !pypiSaving;
  const nodejsMirrorCanSave = nodejsMirrorDirty && !nodejsMirrorError && !nodejsMirrorSaving;
  const npmRegistryCanSave = npmRegistryDirty && !npmRegistryError && !npmRegistrySaving;

  const handleCloseToTrayChange = async (value: string) => {
    await handleSaveSetting({
      save: () => api.saveCloseToTray(value === 'tray'),
      successMessage: '设置已保存',
    });
  };

  const handleCheckInstanceUpdateChange = async (checked: boolean) => {
    await handleSaveSetting({
      save: () => api.saveCheckInstanceUpdate(checked),
      successMessage: '设置已保存',
    });
  };

  const handlePersistInstanceStateChange = async (checked: boolean) => {
    await handleSaveSetting({
      save: () => api.savePersistInstanceState(checked),
      successMessage: '设置已保存',
    });
  };

  const handleUseShortInstanceIdChange = async (checked: boolean) => {
    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveUseShortInstanceId,
      save: () => api.saveUseShortInstanceId(checked),
      successMessage: '设置已保存',
    });
  };

  const handleIgnoreExternalPathChange = async (checked: boolean) => {
    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveIgnoreExternalPath,
      save: () => api.saveIgnoreExternalPath(checked),
      successMessage: '设置已保存',
    });
  };

  const handleAutostartChange = async (checked: boolean) => {
    await runOperation({
      invalidate: [],
      task: async () => {
        if (checked) {
          await enable();
        } else {
          await disable();
        }
      },
      onSuccess: () => {
        setAutostart(checked);
        message.success('设置已保存');
      },
    });
  };

  const handleAutostartMinimizeToTrayChange = async (checked: boolean) => {
    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveAutostartMinimizeToTray,
      save: async () => {
        await api.saveAutostartMinimizeToTray(checked);
        if (checked && autostart) {
          await enable(); // re-register to ensure --autostart arg is present
        }
      },
      successMessage: '设置已保存',
    });
  };

  const handleSaveSetting = async ({ key, save, successMessage }: SaveSettingOptions) => {
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.config],
      task: save,
      onSuccess: () => {
        message.success(successMessage);
      },
    });
  };

  const sourceSettingConfigs: Record<SourceSettingType, SourceSettingConfig> = {
    githubProxy: {
      key: OPERATION_KEYS.advancedSaveGithubProxy,
      normalizedValue: githubProxyNormalized,
      validationError: githubProxyError,
      isDirty: githubProxyDirty,
      save: api.saveGithubProxy,
      successMessage: 'GitHub 代理已保存',
    },
    pypiMirror: {
      key: OPERATION_KEYS.advancedSavePypiMirror,
      normalizedValue: pypiMirrorNormalized,
      validationError: pypiMirrorError,
      isDirty: pypiMirrorDirty,
      save: api.savePypiMirror,
      successMessage: 'PyPI 镜像源已保存',
    },
    nodejsMirror: {
      key: OPERATION_KEYS.advancedSaveNodejsMirror,
      normalizedValue: nodejsMirrorNormalized,
      validationError: nodejsMirrorError,
      isDirty: nodejsMirrorDirty,
      save: api.saveNodejsMirror,
      successMessage: 'Node.js 镜像源已保存',
    },
    npmRegistry: {
      key: OPERATION_KEYS.advancedSaveNpmRegistry,
      normalizedValue: npmRegistryNormalized,
      validationError: npmRegistryError,
      isDirty: npmRegistryDirty,
      save: api.saveNpmRegistry,
      successMessage: 'npm 镜像源已保存',
    },
  };

  const handleSaveSourceSetting = async (type: SourceSettingType) => {
    const setting = sourceSettingConfigs[type];
    if (!setting.isDirty) return;
    if (setting.validationError) {
      message.warning(setting.validationError);
      return;
    }

    await handleSaveSetting({
      key: setting.key,
      save: () => setting.save(setting.normalizedValue),
      successMessage: setting.successMessage,
    });
  };

  const handleSaveProxy = async () => {
    if (!proxyDirty) return;
    if (proxyError) {
      message.warning(proxyError);
      return;
    }

    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveProxy,
      save: () =>
        api.saveProxy({
          proxyUrl: proxyNormalized.url,
          proxyPort: proxyNormalized.port,
          proxyUsername: proxyNormalized.username,
          proxyPassword: proxyNormalized.password,
        }),
      successMessage: '代理已保存',
    });
  };

  const handleDaemonAutostartChange = async (checked: boolean) => {
    await runOperation({
      key: OPERATION_KEYS.advancedSaveDaemonAutostart,
      invalidate: [RESOURCE_KEYS.config],
      task: () => api.setDaemonAutostart(checked),
      onSuccess: () => {
        message.success('设置已保存');
      },
      onError: async (error) => {
        handleApiError(error);
        await queryClient.invalidateQueries({ queryKey: RESOURCE_KEYS.config });
      },
    });
  };

  const handleMainlandAccelerationChange = async (checked: boolean) => {
    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveMainlandAcceleration,
      save: () => api.saveMainlandAcceleration(checked),
      successMessage: '设置已保存',
    });
  };

  const handleLockCheckExtensionWhitelistChange = async (checked: boolean) => {
    await handleSaveSetting({
      key: OPERATION_KEYS.advancedSaveLockCheckExtensionWhitelist,
      save: () => api.saveLockCheckExtensionWhitelist(checked),
      successMessage: '设置已保存',
    });
  };

  const handleThemePreferenceChange = async (value: ThemePreference) => {
    await runOperation({
      key: OPERATION_KEYS.advancedSaveThemePreference,
      invalidate: [RESOURCE_KEYS.config],
      task: () => api.saveThemePreference(value),
      onSuccess: () => {
        message.success('设置已保存');
      },
    });
  };

  const handleSetDataDir = async (newDir: string) => {
    await runOperation({
      key: OPERATION_KEYS.advancedSetDataDir,
      invalidate: [],
      task: () => api.setDataDir(newDir),
      onSuccess: (result) => {
        setPendingDataDirChange(result);
      },
    });
  };

  const handleClearInstance = async ({
    selectedId,
    operationKey,
    clearSelection,
    checkAction,
    clearAction,
    successMessage,
    requireStoppedMessage,
    skipLockCheck = false,
  }: ClearInstanceOptions & {
    skipLockCheck?: boolean;
  }) => {
    if (!selectedId) return;

    const key = operationKey(selectedId);
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.instances],
      task: async () => {
        const latestInstances = await api.listInstanceRows();
        const latestInstance = findLatestOrSkip(
          latestInstances,
          (i) => i.id === selectedId,
          '实例不存在或已被删除'
        );
        if (latestInstance === SKIP_OPERATION) {
          clearSelection();
          setConfirmModal(null);
          return SKIP_OPERATION;
        }

        if (requireStoppedMessage && latestInstance.state !== 'stopped') {
          message.warning(requireStoppedMessage);
          return SKIP_OPERATION;
        }

        if (!skipLockCheck && checkAction) {
          await checkAction(selectedId);
        }

        await clearAction(selectedId);
      },
      onSuccess: () => {
        message.success(successMessage);
        clearSelection();
        setConfirmModal(null);
        closeLockCheckModal();
      },
      onError: (error) => {
        const handled = handleLockCheckError(error, {
          checkFailedPayload: {
            operationKey: key,
            retry: async () => {
              await handleClearInstance({
                selectedId,
                operationKey,
                clearSelection,
                checkAction,
                clearAction,
                successMessage,
                requireStoppedMessage,
                skipLockCheck: true,
              });
            },
          },
          onLockCheckError: () => {
            setConfirmModal(null);
          },
        });

        if (!handled) {
          handleApiError(error);
        }
      },
    });
  };

  const clearActionConfigs: Record<ClearActionType, ClearInstanceOptions> = {
    clearData: {
      selectedId: selectedDataInstance,
      operationKey: OPERATION_KEYS.advancedClearData,
      clearSelection: () => setSelectedDataInstance(null),
      checkAction: (id) => api.checkLock({ target: 'instance_data', instanceId: id }),
      clearAction: (id) => api.clearInstanceData(id),
      successMessage: '数据已清空',
      requireStoppedMessage: '请先停止实例再清空数据',
    },
    clearVenv: {
      selectedId: selectedVenvInstance,
      operationKey: OPERATION_KEYS.advancedClearVenv,
      clearSelection: () => setSelectedVenvInstance(null),
      clearAction: (id) => api.clearInstanceVenv(id),
      successMessage: '虚拟环境已清空',
      requireStoppedMessage: '请先停止实例再清空虚拟环境',
    },
    clearPycache: {
      selectedId: selectedPycacheInstance,
      operationKey: OPERATION_KEYS.advancedClearPycache,
      clearSelection: () => setSelectedPycacheInstance(null),
      clearAction: (id) => api.clearPycache(id),
      successMessage: 'Python 缓存已清空',
    },
  };

  const handleClearByType = async (type: ClearActionType) => {
    await handleClearInstance(clearActionConfigs[type]);
  };

  const handleContinueAfterLockCheckFailure = async (payload: LockCheckRetryPayload) => {
    await payload.retry();
  };

  const handleClearUvCache = async () => {
    await runOperation({
      key: OPERATION_KEYS.advancedClearUvCache,
      invalidate: [],
      task: api.clearUvCache,
      onSuccess: () => {
        message.success('uv 缓存已清空');
        setConfirmModal(null);
      },
    });
  };

  const handleRebuildInstanceManifest = async () => {
    await runOperation({
      key: OPERATION_KEYS.advancedRebuildInstanceManifest,
      invalidate: [RESOURCE_KEYS.instances, RESOURCE_KEYS.versions],
      task: async () => {
        const latestInstances = await api.listInstanceRows();
        if (latestInstances.some((i) => i.state !== 'stopped')) {
          message.warning('请先停止所有实例再重建实例清单');
          return SKIP_OPERATION;
        }

        return await api.rebuildInstanceManifest();
      },
      onSuccess: (result) => {
        message.success(`实例清单已重建：${result.instances} 个实例，${result.versions} 个版本`);
        setConfirmModal(null);
      },
    });
  };

  const handleRepairInstance = async () => {
    if (!selectedRepairInstance) return;

    const instanceId = selectedRepairInstance;
    await runOperation({
      key: OPERATION_KEYS.advancedRepairInstance(instanceId),
      invalidate: [RESOURCE_KEYS.instances],
      task: async () => {
        const latestInstances = await api.listInstanceRows();
        const latestInstance = findLatestOrSkip(
          latestInstances,
          (i) => i.id === instanceId,
          '实例不存在或已被删除'
        );
        if (latestInstance === SKIP_OPERATION) {
          setSelectedRepairInstance(null);
          setRepairModalOpen(false);
          return SKIP_OPERATION;
        }

        if (latestInstance.state !== 'stopped') {
          message.warning('请先停止实例再修复');
          return SKIP_OPERATION;
        }

        setRepairModalOpen(false);
        setSelectedRepairInstance(null);
        setRepairPreserveScope('data_directory');
        await withDeployment(instanceId, '修复实例', () =>
          api.repairInstance(instanceId, repairPreserveScope)
        );
      },
      onSuccess: () => {
        message.success('实例修复完成');
      },
    });
  };

  const instanceOptions = instances.map((i) => ({
    label: i.name,
    value: i.id,
  }));
  const stoppedInstanceOptions = instances
    .filter((i) => i.state === 'stopped')
    .map((i) => ({ label: i.name, value: i.id }));
  const runningInstances = instances.filter((i) => i.state !== 'stopped');
  const uvInstalled = components.some((c) => c.id === 'uv' && c.installed);
  const clearUvCacheLoading = Boolean(operations[OPERATION_KEYS.advancedClearUvCache]);
  const daemonAutostartSaving = Boolean(operations[OPERATION_KEYS.advancedSaveDaemonAutostart]);
  const mainlandAccelerationSaving = Boolean(
    operations[OPERATION_KEYS.advancedSaveMainlandAcceleration]
  );
  const mainlandAccelerationEnabled = config?.mainland_acceleration ?? false;
  const clearDataLoading = selectedDataInstance
    ? Boolean(operations[OPERATION_KEYS.advancedClearData(selectedDataInstance)])
    : false;
  const clearVenvLoading = selectedVenvInstance
    ? Boolean(operations[OPERATION_KEYS.advancedClearVenv(selectedVenvInstance)])
    : false;
  const clearPycacheLoading = selectedPycacheInstance
    ? Boolean(operations[OPERATION_KEYS.advancedClearPycache(selectedPycacheInstance)])
    : false;
  const repairInstanceLoading = selectedRepairInstance
    ? Boolean(operations[OPERATION_KEYS.advancedRepairInstance(selectedRepairInstance)])
    : false;
  const ignoreExternalPathSaving = Boolean(
    operations[OPERATION_KEYS.advancedSaveIgnoreExternalPath]
  );
  const rebuildManifestLoading = Boolean(
    operations[OPERATION_KEYS.advancedRebuildInstanceManifest]
  );
  const lockCheckExtensionWhitelistSaving = Boolean(
    operations[OPERATION_KEYS.advancedSaveLockCheckExtensionWhitelist]
  );
  const themePreferenceSaving = Boolean(operations[OPERATION_KEYS.advancedSaveThemePreference]);
  const dataDirSaving = Boolean(operations[OPERATION_KEYS.advancedSetDataDir]);
  const autostartMinimizeToTraySaving = Boolean(
    operations[OPERATION_KEYS.advancedSaveAutostartMinimizeToTray]
  );
  const lockCheckModalLoading =
    lockCheckModal?.mode === 'checkFailed'
      ? Boolean(operations[lockCheckModal.payload.operationKey])
      : false;

  const getConfirmLoading = () => {
    switch (confirmModal) {
      case 'clearData':
        return clearDataLoading;
      case 'clearVenv':
        return clearVenvLoading;
      case 'clearPycache':
        return clearPycacheLoading;
      case 'clearUvCache':
        return clearUvCacheLoading;
      case 'rebuildManifest':
        return rebuildManifestLoading;
      default:
        return false;
    }
  };

  const getModalConfig = () => {
    switch (confirmModal) {
      case 'clearData':
        return {
          title: '警告',
          content: '确定清空该实例的数据？此操作不可恢复！',
          onOk: () => void handleClearByType('clearData'),
          isDanger: true,
        };
      case 'clearVenv':
        return {
          title: '确认操作',
          content: '确定清空该实例的虚拟环境？下次启动时将重新创建。',
          onOk: () => void handleClearByType('clearVenv'),
          isDanger: true,
        };
      case 'clearPycache':
        return {
          title: '确认操作',
          content: '确定清空该实例的 Python 缓存？',
          onOk: () => void handleClearByType('clearPycache'),
          isDanger: false,
        };
      case 'clearUvCache':
        return {
          title: '确认操作',
          content:
            '确定清空所有实例共享的 uv 缓存？后续安装依赖时将重新下载，已安装的依赖不受影响。',
          onOk: () => void handleClearUvCache(),
          isDanger: false,
        };
      case 'rebuildManifest':
        return {
          title: '警告',
          content: '确定扫描当前文件并重建实例清单？这会强制使用磁盘上数据生成实例清单。',
          onOk: () => void handleRebuildInstanceManifest(),
          isDanger: true,
        };
      default:
        return null;
    }
  };

  const modalConfig = getModalConfig();

  return (
    <>
      <PageHeader
        title="高级设置"
        onRefresh={() => invalidateLauncherState()}
        refreshLoading={configFetching}
      />

      <QueryStateAlert
        isError={configError}
        isLoading={configLoading}
        hasData={config != null}
        label="配置"
        onRetry={() => refetchConfig()}
      />
      <QueryStateAlert
        isError={instancesError}
        isLoading={instancesLoading}
        hasData={instances.length > 0}
        label="实例状态"
        onRetry={() => refetchInstances()}
      />

      <GeneralSettingsCard
        config={config ?? null}
        autostart={autostart}
        daemonAutostartSaving={daemonAutostartSaving}
        mainlandAccelerationSaving={mainlandAccelerationSaving}
        lockCheckExtensionWhitelistSaving={lockCheckExtensionWhitelistSaving}
        themePreferenceSaving={themePreferenceSaving}
        autostartMinimizeToTraySaving={autostartMinimizeToTraySaving}
        onCloseToTrayChange={handleCloseToTrayChange}
        onCheckInstanceUpdateChange={handleCheckInstanceUpdateChange}
        onPersistInstanceStateChange={handlePersistInstanceStateChange}
        onAutostartChange={handleAutostartChange}
        onAutostartMinimizeToTrayChange={handleAutostartMinimizeToTrayChange}
        onDaemonAutostartChange={handleDaemonAutostartChange}
        onMainlandAccelerationChange={handleMainlandAccelerationChange}
        onLockCheckExtensionWhitelistChange={handleLockCheckExtensionWhitelistChange}
        onThemePreferenceChange={handleThemePreferenceChange}
      />

      <DataDirSettingsCard
        dataDir={dataDir ?? null}
        saving={dataDirSaving}
        onSetDataDir={handleSetDataDir}
      />

      <ProxySettingsCard
        proxyUrl={proxyUrl}
        proxyPort={proxyPort}
        proxyUsername={proxyUsername}
        proxyPassword={proxyPassword}
        proxySaving={proxySaving}
        proxyCanSave={proxyCanSave}
        proxyError={proxyError}
        disabled={mainlandAccelerationEnabled}
        onProxyUrlChange={setProxyUrl}
        onProxyPortChange={setProxyPort}
        onProxyUsernameChange={setProxyUsername}
        onProxyPasswordChange={setProxyPassword}
        onSaveProxy={handleSaveProxy}
      />

      <SourceSettingsCard
        githubProxy={githubProxy}
        pypiMirror={pypiMirror}
        nodejsMirror={nodejsMirror}
        npmRegistry={npmRegistry}
        githubSaving={githubSaving}
        pypiSaving={pypiSaving}
        nodejsMirrorSaving={nodejsMirrorSaving}
        npmRegistrySaving={npmRegistrySaving}
        githubProxyCanSave={githubProxyCanSave}
        pypiMirrorCanSave={pypiMirrorCanSave}
        nodejsMirrorCanSave={nodejsMirrorCanSave}
        npmRegistryCanSave={npmRegistryCanSave}
        githubProxyError={githubProxyError}
        pypiMirrorError={pypiMirrorError}
        nodejsMirrorError={nodejsMirrorError}
        npmRegistryError={npmRegistryError}
        disabled={mainlandAccelerationEnabled}
        onGithubProxyChange={setGithubProxy}
        onPypiMirrorChange={setPypiMirror}
        onNodejsMirrorChange={setNodejsMirror}
        onNpmRegistryChange={setNpmRegistry}
        onSaveGithubProxy={() => handleSaveSourceSetting('githubProxy')}
        onSavePypiMirror={() => handleSaveSourceSetting('pypiMirror')}
        onSaveNodejsMirror={() => handleSaveSourceSetting('nodejsMirror')}
        onSaveNpmRegistry={() => handleSaveSourceSetting('npmRegistry')}
      />

      <TroubleshootingCard
        useShortInstanceId={config?.use_short_instance_id ?? true}
        useShortInstanceIdSaving={Boolean(
          operations[OPERATION_KEYS.advancedSaveUseShortInstanceId]
        )}
        onUseShortInstanceIdChange={handleUseShortInstanceIdChange}
        uvInstalled={uvInstalled}
        clearUvCacheLoading={clearUvCacheLoading}
        onOpenClearUvCache={() => setConfirmModal('clearUvCache')}
        runningInstancesCount={runningInstances.length}
        ignoreExternalPath={config?.ignore_external_path ?? false}
        ignoreExternalPathSaving={ignoreExternalPathSaving}
        instanceOptions={instanceOptions}
        stoppedInstanceOptions={stoppedInstanceOptions}
        selectedDataInstance={selectedDataInstance}
        selectedVenvInstance={selectedVenvInstance}
        selectedPycacheInstance={selectedPycacheInstance}
        selectedRepairInstance={selectedRepairInstance}
        confirmModal={confirmModal}
        clearDataLoading={clearDataLoading}
        clearVenvLoading={clearVenvLoading}
        clearPycacheLoading={clearPycacheLoading}
        repairInstanceLoading={repairInstanceLoading}
        rebuildManifestLoading={rebuildManifestLoading}
        onSelectDataInstance={setSelectedDataInstance}
        onSelectVenvInstance={setSelectedVenvInstance}
        onSelectPycacheInstance={setSelectedPycacheInstance}
        onSelectRepairInstance={setSelectedRepairInstance}
        onOpenClearData={() => setConfirmModal('clearData')}
        onOpenClearVenv={() => setConfirmModal('clearVenv')}
        onOpenClearPycache={() => setConfirmModal('clearPycache')}
        onOpenRepairInstance={() => setRepairModalOpen(true)}
        onOpenRebuildManifest={() => setConfirmModal('rebuildManifest')}
        onIgnoreExternalPathChange={handleIgnoreExternalPathChange}
      />

      <RepairInstanceModal
        open={repairModalOpen}
        loading={repairInstanceLoading}
        preserveScope={repairPreserveScope}
        onScopeChange={setRepairPreserveScope}
        onConfirm={() => void handleRepairInstance()}
        onCancel={() => setRepairModalOpen(false)}
      />

      {/* Confirm Modal */}
      <ConfirmModal
        open={confirmModal !== null}
        title={modalConfig?.title ?? ''}
        danger={modalConfig?.isDanger}
        content={<p>{modalConfig?.content}</p>}
        loading={getConfirmLoading()}
        onConfirm={modalConfig?.onOk ?? (() => {})}
        onCancel={() => setConfirmModal(null)}
      />

      <LockCheckConfirmModal
        state={lockCheckModal}
        loading={lockCheckModalLoading}
        onContinue={handleContinueAfterLockCheckFailure}
        onClose={closeLockCheckModal}
      />

      {pendingDataDirChange && (
        <DataDirMigrationModal
          key={pendingDataDirChange.old_dir + ' | ' + pendingDataDirChange.new_dir}
          change={pendingDataDirChange}
          onExitFailed={() => setPendingDataDirChange(null)}
        />
      )}
    </>
  );
}
