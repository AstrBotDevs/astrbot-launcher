import { useState, useCallback, useMemo } from 'react';
import { useNavigate } from 'react-router-dom';
import {
  Button,
  Space,
  Table,
  Modal,
  Form,
  Input,
  InputNumber,
  Select,
  Tag,
  Alert,
  Typography,
} from 'antd';
import { PlusOutlined, UpOutlined } from '@ant-design/icons';
import { api } from '../api';
import { message } from '../antdStatic';
import type { InstanceStatus } from '../types';
import { SKIP_OPERATION, useOperationRunner } from '../hooks/useOperationRunner';
import { findLatestOrSkip } from '../hooks/operationGuards';
import { useLockCheckModal } from '../hooks/useLockCheckModal';
import { useAppStore } from '../stores';
import {
  useConfig,
  useInstanceSnapshot,
  useLatestStableVersion,
  useInstanceUpdateMap,
  useReleases,
  useVersions,
} from '../hooks/useResources';
import {
  INSTANCE_POLL_INTERVAL_MS,
  INSTANCE_TRANSITION_POLL_INTERVAL_MS,
  invalidateLauncherState,
  RESOURCE_KEYS,
} from '../queryClient';
import { enqueueInstall, enqueueUpgrade } from '../utils/opQueue';
import { withDeployment } from '../stores/useAppStore';
import { ConfirmModal } from '../components/ConfirmModal';
import { EditInstanceModal } from '../components/EditInstanceModal';
import { LockCheckConfirmModal } from '../components/LockCheckConfirmModal';
import { PageHeader } from '../components/PageHeader';
import { DaemonStatusIndicator } from '../components/DaemonStatusIndicator';
import { handleApiError, getErrorMessage } from '../utils';
import { BUILTIN_INSTANCE_ID } from '../utils/instanceStatus';
import { STATUS_MESSAGES, OPERATION_KEYS } from '../constants';
import { buildDashboardColumns } from './dashboardColumns';
import { useBatchUpgrade } from '../hooks/useBatchUpgrade';

type InstanceActionOptions<T> = {
  id: string;
  action: (id: string) => Promise<T>;
  successMessage: (result: T) => string;
  precheck?: (instance: InstanceStatus) => boolean;
};

type PendingUpgradeEdit = {
  instanceId: string;
  name?: string;
  version: string;
  host?: string;
  port?: number;
  checkUpdateEnabled?: boolean;
};

export default function Dashboard() {
  const navigate = useNavigate();

  const {
    data: snapshot,
    isLoading: instancesLoading,
    isFetching: instancesFetching,
    isError: instancesError,
    error: instancesQueryError,
    refetch: refetchInstances,
  } = useInstanceSnapshot({
    // Start/stop/restart transitions settle far faster than the default
    // cadence; tighten polling while ANY row is mid-transition so buttons
    // unlock promptly, then relax back to the normal interval. The previous
    // snapshot drives the interval, which only takes effect on the next
    // cycle — no extra probe fires just because the interval changed.
    refetchInterval: (query) => {
      const data = query.state.data;
      const rows = data?.instances;
      if (rows?.some((i) => i.state === 'starting' || i.state === 'stopping' || i.busy)) {
        return INSTANCE_TRANSITION_POLL_INTERVAL_MS;
      }
      return INSTANCE_POLL_INTERVAL_MS;
    },
  });
  const instances = useMemo(() => snapshot?.instances ?? [], [snapshot]);
  const daemonHealth = snapshot?.daemon;
  const { data: versions = [] } = useVersions();
  const { data: config } = useConfig();

  const operations = useAppStore((s) => s.operations);
  const deployments = useAppStore((s) => s.deployments);
  const { runOperation } = useOperationRunner();

  // Modal states (local — UI only)
  const [createOpen, setCreateOpen] = useState(false);
  const [editOpen, setEditOpen] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [singleUpgradeInstance, setSingleUpgradeInstance] = useState<InstanceStatus | null>(null);
  const [editingInstance, setEditingInstance] = useState<InstanceStatus | null>(null);
  const [instanceToDelete, setInstanceToDelete] = useState<InstanceStatus | null>(null);
  const {
    lockCheckModal: upgradeLockModal,
    closeLockCheckModal: closeUpgradeLockModal,
    handleLockCheckError: handleUpgradeLockCheckError,
  } = useLockCheckModal<PendingUpgradeEdit>();

  // Forms
  const [createForm] = Form.useForm();
  const selectedCreateVersion = Form.useWatch('version', createForm);

  // Version update hints — derived from the shared releases query.
  const {
    data: releasesData,
    isLoading: releasesLoading,
    isError: releasesError,
    error: releasesQueryError,
    refetch: refetchReleases,
  } = useReleases();
  const releases = useMemo(() => releasesData ?? [], [releasesData]);
  const releasesErrorMessage = releasesError
    ? getErrorMessage(releasesQueryError) || '获取版本列表失败'
    : null;
  const checkUpdates = Boolean(config?.check_instance_update);
  const latestVersion = useLatestStableVersion(checkUpdates ? releases : undefined);
  const instanceUpdateMap = useInstanceUpdateMap(instances, latestVersion, checkUpdates);
  const openBatchUpgrade = useBatchUpgrade((s) => s.open);

  // ========================================
  // Instance Actions
  // ========================================

  const handleCreate = useCallback(
    async (values: { name: string; version: string; port?: number }) => {
      await runOperation({
        invalidate: [RESOURCE_KEYS.instances, RESOURCE_KEYS.versions],
        task: async () => {
          const latestVersions = await api.listVersions();
          if (!latestVersions.includes(values.version)) {
            const release = releases.find((r) => r.tag_name === values.version);
            if (!release) {
              message.warning('所选版本不存在，请先刷新后重试');
              return SKIP_OPERATION;
            }
            message.info(`正在下载版本 ${values.version}...`);
            await enqueueInstall(values.version, () => api.installVersion(release.tag_name));
          }

          await api.createInstance(values.name, values.version, values.port ?? 0);
        },
        onSuccess: () => {
          message.success(STATUS_MESSAGES.INSTANCE_CREATED);
          setCreateOpen(false);
          createForm.resetFields();
        },
        onError: (error) => {
          handleApiError(error);
        },
      });
    },
    [createForm, releases, runOperation]
  );

  const runInstanceEdit = useCallback(
    async (payload: PendingUpgradeEdit, options?: { skipLockCheck?: boolean }) => {
      const skipLockCheck = options?.skipLockCheck ?? false;
      if (skipLockCheck) closeUpgradeLockModal();

      await runOperation({
        key: OPERATION_KEYS.instance(payload.instanceId),
        invalidate: [RESOURCE_KEYS.instances, RESOURCE_KEYS.versions],
        task: async () => {
          const [latestInstances, latestVersions] = await Promise.all([
            api.listInstanceRows(),
            api.listVersions(),
          ]);
          const latestInstance = findLatestOrSkip(
            latestInstances,
            (i) => i.id === payload.instanceId,
            '实例不存在或已被删除'
          );
          if (latestInstance === SKIP_OPERATION) {
            setEditOpen(false);
            setEditingInstance(null);
            return SKIP_OPERATION;
          }

          const versionChanged = payload.version !== latestInstance.version;
          const needsDownload = !latestVersions.includes(payload.version);
          if (needsDownload && !releases.some((r) => r.tag_name === payload.version)) {
            message.warning('所选版本不存在，请先刷新后重试');
            return SKIP_OPERATION;
          }
          setEditOpen(false);
          setEditingInstance(null);
          const update = async () => {
            if (needsDownload) {
              await enqueueInstall(payload.version, () => api.installVersion(payload.version));
            }
            if (versionChanged && !skipLockCheck) {
              try {
                await api.checkLock({ target: 'instance_upgrade', instanceId: latestInstance.id });
              } catch (error) {
                if (handleUpgradeLockCheckError(error, { checkFailedPayload: payload }))
                  return SKIP_OPERATION;
                throw error;
              }
            }
            return enqueueUpgrade(latestInstance.id, () =>
              api.updateInstance(latestInstance.id, {
                name: payload.name,
                version: payload.version,
                host: payload.host,
                port: payload.port,
                checkUpdateEnabled: payload.checkUpdateEnabled,
              })
            );
          };
          if (!versionChanged) return update();
          const direction = await api.compareVersions(payload.version, latestInstance.version);
          return withDeployment(
            latestInstance.id,
            needsDownload ? '下载版本' : direction > 0 ? '正在升级' : '正在降级',
            update
          );
        },
        onSuccess: (result) => {
          if (result.applies_on_next_start) {
            message.success('设置已保存，地址/端口修改将在下次启动时生效');
          } else if (result.plan === 'none') {
            message.info('没有需要更改的内容');
          } else {
            message.success(STATUS_MESSAGES.INSTANCE_UPDATED);
          }
        },
      });
    },
    [runOperation, closeUpgradeLockModal, handleUpgradeLockCheckError, releases]
  );

  const handleEdit = useCallback(
    async (values: {
      name: string;
      version: string;
      host: string;
      port?: number;
      checkUpdateEnabled: boolean;
    }) => {
      if (!editingInstance) return;

      await runInstanceEdit({
        instanceId: editingInstance.id,
        name: values.name,
        version: values.version,
        host: values.host,
        port: values.port ?? 0,
        checkUpdateEnabled: values.checkUpdateEnabled,
      });
    },
    [editingInstance, runInstanceEdit]
  );

  const handleContinueUpgradeAfterLockCheckFailure = useCallback(
    async (pending: PendingUpgradeEdit) => {
      await runInstanceEdit(pending, { skipLockCheck: true });
    },
    [runInstanceEdit]
  );

  const executeInstanceAction = useCallback(
    async <T,>({ id, action, successMessage, precheck }: InstanceActionOptions<T>) => {
      await runOperation({
        key: OPERATION_KEYS.instance(id),
        invalidate: [RESOURCE_KEYS.instances],
        task: async () => {
          const latestInstances = await api.listInstanceRows();
          const latestInstance = findLatestOrSkip(
            latestInstances,
            (i) => i.id === id,
            '实例不存在或已被删除'
          );
          if (latestInstance === SKIP_OPERATION) {
            return SKIP_OPERATION;
          }
          if (precheck && !precheck(latestInstance)) {
            return SKIP_OPERATION;
          }

          return action(id);
        },
        onSuccess: (result) => {
          message.success(successMessage(result));
        },
        onError: (error) => {
          handleApiError(error);
        },
      });
    },
    [runOperation]
  );

  const handleStart = useCallback(
    async (id: string) => {
      await executeInstanceAction<number>({
        id,
        action: (id) => withDeployment(id, '正在启动', () => api.startInstance(id)),
        successMessage: (port) => STATUS_MESSAGES.INSTANCE_STARTED(port),
      });
    },
    [executeInstanceAction]
  );

  const handleStop = useCallback(
    async (id: string) => {
      await executeInstanceAction<void>({
        id,
        action: api.stopInstance,
        successMessage: () => STATUS_MESSAGES.INSTANCE_STOPPED,
        precheck: (instance) => {
          if (instance.state === 'stopped') {
            message.info('实例已停止');
            return false;
          }
          if (instance.state === 'stopping') {
            message.info('实例正在停止');
            return false;
          }
          if (instance.busy) {
            message.info('该实例正在使用中（如前台运行 astr run），请等待当前操作结束');
            return false;
          }
          return true;
        },
      });
    },
    [executeInstanceAction]
  );

  const handleRestart = useCallback(
    async (id: string) => {
      await executeInstanceAction<number>({
        id,
        action: (id) => withDeployment(id, '正在重启', () => api.restartInstance(id)),
        successMessage: (port) => STATUS_MESSAGES.INSTANCE_RESTARTED(port),
        precheck: (instance) => {
          if (instance.busy) {
            message.info('该实例正在使用中（如前台运行 astr run），请等待当前操作结束');
            return false;
          }
          return true;
        },
      });
    },
    [executeInstanceAction]
  );

  const handleDelete = useCallback(async () => {
    if (!instanceToDelete) return;
    if (instanceToDelete.id === BUILTIN_INSTANCE_ID) {
      message.warning('内置 default 实例不可删除');
      return;
    }

    await runOperation({
      key: OPERATION_KEYS.deleteInstance,
      invalidate: [RESOURCE_KEYS.instances, RESOURCE_KEYS.backups],
      task: async () => {
        const latestInstances = await api.listInstanceRows();
        if (!latestInstances.some((i) => i.id === instanceToDelete.id)) {
          message.info('实例已删除');
          setDeleteOpen(false);
          setInstanceToDelete(null);
          return SKIP_OPERATION;
        }

        const warnings = await api.deleteInstance(instanceToDelete.id);
        for (const warning of warnings) {
          message.warning(warning.message);
        }
      },
      onSuccess: () => {
        message.success(STATUS_MESSAGES.INSTANCE_DELETED);
        setDeleteOpen(false);
        setInstanceToDelete(null);
      },
    });
  }, [instanceToDelete, runOperation]);

  const handleOpen = useCallback(
    (instance: InstanceStatus) => {
      if (instance.state !== 'running') {
        message.warning('实例未启动完成');
        return;
      }
      if (!instance.dashboard_enabled) {
        message.warning('Dashboard 已禁用');
        return;
      }
      navigate(`/webui/${instance.id}`);
    },
    [navigate]
  );

  const handleOpenCoreFolder = useCallback(async (instance: InstanceStatus) => {
    const latestInstances = await api.listInstanceRows();
    if (!latestInstances.some((i) => i.id === instance.id)) {
      message.info('实例不存在或已被删除');
      return;
    }

    try {
      await api.openInstanceCoreFolder(instance.id);
    } catch (error) {
      handleApiError(error, '打开 core 文件夹失败');
    }
  }, []);

  const openEditModal = useCallback((instance: InstanceStatus) => {
    setEditingInstance(instance);
    setEditOpen(true);
  }, []);

  const openDeleteModal = useCallback((instance: InstanceStatus) => {
    setInstanceToDelete(instance);
    setDeleteOpen(true);
  }, []);

  const handleViewLogs = useCallback(
    (instance: InstanceStatus) => {
      navigate(`/logs?source=${instance.id}`);
    },
    [navigate]
  );

  const installedVersionSet = useMemo(() => new Set(versions), [versions]);

  const versionOptions = useMemo(() => {
    if (releases.length === 0 && versions.length > 0) {
      return versions.map((v) => ({
        label: (
          <Space>
            {v}
            <Tag color="green">已下载</Tag>
          </Space>
        ),
        value: v,
      }));
    }

    return releases.map((release) => ({
      label: (
        <Space>
          {release.name || release.tag_name}
          {installedVersionSet.has(release.tag_name) ? (
            <Tag color="green">已下载</Tag>
          ) : (
            <Tag>未下载</Tag>
          )}
          {release.prerelease && <Tag color="orange">预发行</Tag>}
        </Space>
      ),
      value: release.tag_name,
    }));
  }, [releases, versions, installedVersionSet]);

  const upgradableInstances = useMemo(
    () => (latestVersion ? instances.filter((inst) => instanceUpdateMap[inst.id]) : []),
    [instances, instanceUpdateMap, latestVersion]
  );

  // Batch upgrade rewrites every upgradable instance; it must not start while
  // any per-instance lifecycle operation (start/stop/restart/update) is in flight.
  const anyInstanceOperating = useMemo(
    () => Object.entries(operations).some(([key, active]) => active && key.startsWith('instance:')),
    [operations]
  );

  const openUpgradeModal = useCallback((instance: InstanceStatus) => {
    setSingleUpgradeInstance(instance);
  }, []);

  const handleConfirmSingleUpgrade = useCallback(async () => {
    if (!singleUpgradeInstance || !latestVersion) return;
    const instance = singleUpgradeInstance;
    setSingleUpgradeInstance(null);
    await runInstanceEdit({ instanceId: instance.id, version: latestVersion });
  }, [singleUpgradeInstance, latestVersion, runInstanceEdit]);

  const handleBatchUpgrade = useCallback(() => {
    if (!latestVersion || upgradableInstances.length === 0) return;
    openBatchUpgrade(upgradableInstances, latestVersion);
  }, [openBatchUpgrade, latestVersion, upgradableInstances]);

  const columns = useMemo(
    () =>
      buildDashboardColumns({
        deployments,
        instanceUpdateMap,
        latestVersion,
        operations,
        dataReady: !instancesLoading,
        deleteOpen,
        instanceToDeleteId: instanceToDelete?.id,
        onStart: handleStart,
        onStop: handleStop,
        onRestart: handleRestart,
        onOpen: handleOpen,
        onOpenCoreFolder: handleOpenCoreFolder,
        onEdit: openEditModal,
        onDelete: openDeleteModal,
        onViewLogs: handleViewLogs,
        onUpgrade: openUpgradeModal,
      }),
    [
      deployments,
      instanceUpdateMap,
      latestVersion,
      operations,
      instancesLoading,
      deleteOpen,
      instanceToDelete?.id,
      handleStart,
      handleStop,
      handleRestart,
      handleOpen,
      handleOpenCoreFolder,
      openEditModal,
      openDeleteModal,
      handleViewLogs,
      openUpgradeModal,
    ]
  );

  const upgradeLockModalLoading =
    upgradeLockModal?.mode === 'checkFailed'
      ? Boolean(operations[OPERATION_KEYS.instance(upgradeLockModal.payload.instanceId)])
      : false;

  // ========================================
  // Render
  // ========================================

  return (
    <>
      <PageHeader
        title="实例管理"
        titleExtra={<DaemonStatusIndicator daemon={daemonHealth} />}
        onRefresh={() => invalidateLauncherState()}
        refreshLoading={instancesFetching}
        actions={
          <Space>
            {upgradableInstances.length > 0 && (
              <Button
                icon={<UpOutlined />}
                onClick={handleBatchUpgrade}
                disabled={anyInstanceOperating || deployments.size > 0}
              >
                批量更新 ({upgradableInstances.length})
              </Button>
            )}
            <Button
              type="primary"
              icon={<PlusOutlined />}
              onClick={() => setCreateOpen(true)}
              disabled={versionOptions.length === 0}
              loading={releasesLoading}
            >
              创建实例
            </Button>
          </Space>
        }
      />

      {releasesErrorMessage && (
        <Alert
          message="获取版本列表失败"
          description={releasesErrorMessage}
          type="error"
          showIcon
          action={
            <Button size="small" onClick={() => refetchReleases()}>
              重试
            </Button>
          }
          style={{ marginBottom: 16 }}
        />
      )}

      {/* A failed instances query must never masquerade as an empty fleet. */}
      {instancesError && !instancesLoading && (
        <Alert
          message="实例状态加载失败"
          description={`无法获取实例状态：${getErrorMessage(instancesQueryError) || '未知错误'}。${
            instances.length > 0 ? '以下为上次成功加载的数据，可能已过期。' : ''
          }`}
          type="warning"
          showIcon
          action={
            <Button size="small" onClick={() => refetchInstances()}>
              重试
            </Button>
          }
          style={{ marginBottom: 16 }}
        />
      )}

      {/* A daemon stop/restart is in flight (update, data-dir switch, tray
          action): explain the unreachable daemon instead of alarming the
          user, and keep the poll running — the marker clears itself once the
          replacement daemon is live. */}
      {daemonHealth?.transition && (
        <Alert
          message={
            daemonHealth.transition === 'stopping'
              ? '守护进程正在停止'
              : '守护进程正在重启'
          }
          description={
            daemonHealth.transition === 'stopping'
              ? '后台守护进程正在关闭。此期间需要守护进程的操作（启动/重启实例）会暂时失败，请等待停止完成后再试。'
              : '后台守护进程正在重启（可能由于更新或数据目录切换）。此期间需要守护进程的操作会等待或暂时失败，守护进程恢复后状态将自动更新。'
          }
          type="info"
          showIcon
          style={{ marginBottom: 16 }}
        />
      )}

      {/* Daemon diagnostics: only when a daemon EXISTS but cannot serve.
          A merely-offline daemon is a legal state and stays silent. */}
      {daemonHealth?.health === 'unhealthy' && (
        <Alert
          message="后台守护进程异常"
          description={`检测到守护进程存在但暂时无法正常提供服务（${daemonHealth.health_reason ?? '原因未知'}）。托管实例的真实状态已标记为「状态未知」，相关操作已临时禁用；进程恢复或结束后状态将自动更新。`}
          type="warning"
          showIcon
          style={{ marginBottom: 16 }}
        />
      )}

      <Table
        dataSource={instances}
        columns={columns}
        rowKey="id"
        loading={instancesLoading}
        pagination={false}
        locale={{
          emptyText: instancesError
            ? '实例状态加载失败，请重试'
            : !instancesLoading
              ? '暂无实例'
              : '加载中…',
        }}
      />

      {/* Create Modal */}
      <Modal
        title="创建新实例"
        open={createOpen}
        onCancel={() => setCreateOpen(false)}
        onOk={() => createForm.submit()}
        closable={false}
        destroyOnHidden
      >
        <Form form={createForm} layout="vertical" onFinish={handleCreate}>
          <Form.Item
            name="name"
            label="名称"
            rules={[{ required: true, message: '请输入实例名称' }]}
          >
            <Input placeholder="我的 AstrBot" />
          </Form.Item>
          <Form.Item name="version" label="版本" rules={[{ required: true }]}>
            <Select options={versionOptions} placeholder="选择版本" />
          </Form.Item>
          {selectedCreateVersion && !installedVersionSet.has(selectedCreateVersion) && (
            <Typography.Text type="secondary" style={{ display: 'block', marginBottom: 16 }}>
              此版本不存在于本地缓存，将在创建实例时自动下载
            </Typography.Text>
          )}
          <Form.Item name="port" label="端口">
            <InputNumber
              min={0}
              max={65535}
              placeholder="留空或填0使用随机端口"
              style={{ width: '100%' }}
            />
          </Form.Item>
        </Form>
      </Modal>

      <EditInstanceModal
        open={editOpen}
        instance={editingInstance}
        releases={releases}
        installedVersions={installedVersionSet}
        onSubmit={handleEdit}
        onCancel={() => {
          setEditOpen(false);
          setEditingInstance(null);
        }}
      />

      {/* Delete Modal */}
      <ConfirmModal
        open={deleteOpen}
        title="确认删除"
        danger
        content={
          <>
            <p>确定要删除此实例吗？</p>
            {instanceToDelete && (
              <Typography.Text type="secondary">实例名称: {instanceToDelete.name}</Typography.Text>
            )}
          </>
        }
        loading={Boolean(operations[OPERATION_KEYS.deleteInstance])}
        lockOnLoading
        onConfirm={handleDelete}
        onCancel={() => {
          setDeleteOpen(false);
          setInstanceToDelete(null);
        }}
      />

      <LockCheckConfirmModal
        state={upgradeLockModal}
        loading={upgradeLockModalLoading}
        onContinue={handleContinueUpgradeAfterLockCheckFailure}
        onClose={closeUpgradeLockModal}
      />

      {/* Single Upgrade Modal */}
      <ConfirmModal
        open={singleUpgradeInstance !== null}
        title="确认更新实例"
        content={
          <>
            <p>确定要将此实例升级到最新版本吗？</p>
            {singleUpgradeInstance && (
              <Typography.Text type="secondary">
                实例名称: {singleUpgradeInstance.name}
                <br />
                当前版本: {singleUpgradeInstance.version}
                <br />
                目标版本: {latestVersion}
              </Typography.Text>
            )}
          </>
        }
        loading={
          singleUpgradeInstance
            ? Boolean(operations[OPERATION_KEYS.instance(singleUpgradeInstance.id)])
            : false
        }
        lockOnLoading
        onConfirm={handleConfirmSingleUpgrade}
        onCancel={() => setSingleUpgradeInstance(null)}
      />
    </>
  );
}
