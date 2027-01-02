import { useState, useCallback, useMemo } from 'react';
import { Button, Space, Table, Modal, Form, Select, Typography, Empty, Tag } from 'antd';
import { SaveOutlined, DeleteOutlined, ImportOutlined } from '@ant-design/icons';
import { api } from '../api';
import type { BackupInfo } from '../types';
import { message } from '../antdStatic';
import { useAppStore } from '../stores';
import { useBackups, useInstances } from '../hooks/useResources';
import { invalidateLauncherState, RESOURCE_KEYS } from '../queryClient';
import { SKIP_OPERATION, useOperationRunner } from '../hooks/useOperationRunner';
import { findLatestOrSkip } from '../hooks/operationGuards';
import { useLockCheckModal } from '../hooks/useLockCheckModal';
import { ConfirmModal } from '../components/ConfirmModal';
import { LockCheckConfirmModal } from '../components/LockCheckConfirmModal';
import { PageHeader } from '../components/PageHeader';
import { QueryStateAlert } from '../components/QueryStateAlert';
import { OPERATION_KEYS } from '../constants';
import { backupBlockedMessage, instanceStateLabel } from '../utils/instanceStatus';
import { handleApiError } from '../utils';

const { Text } = Typography;

type BackupLockCheckPayload =
  | {
      action: 'create';
      instanceId: string;
    }
  | {
      action: 'restore';
      backupPath: string;
    };

export default function Backup() {
  const { data: instances = [] } = useInstances();
  const {
    data: backups = [],
    isLoading: backupsLoading,
    isFetching: backupsFetching,
    isError: backupsError,
    error: backupsQueryError,
    refetch: refetchBackups,
  } = useBackups();
  const loading = backupsLoading;
  const operations = useAppStore((s) => s.operations);
  const { runOperation } = useOperationRunner();

  const [createOpen, setCreateOpen] = useState(false);
  const [restoreOpen, setRestoreOpen] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [selectedBackup, setSelectedBackup] = useState<BackupInfo | null>(null);
  const [backupToDelete, setBackupToDelete] = useState<BackupInfo | null>(null);
  const [webuiRecovery, setWebuiRecovery] = useState<{
    instanceId: string;
    message: string;
  } | null>(null);
  const { lockCheckModal, closeLockCheckModal, handleLockCheckError } =
    useLockCheckModal<BackupLockCheckPayload>();
  const [createForm] = Form.useForm();

  const runCreateBackup = async (instanceId: string, skipLockCheck: boolean = false) => {
    const key = OPERATION_KEYS.backupCreate;
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.backups],
      task: async () => {
        const latestInstances = await api.listInstanceRows();
        const latestInstance = findLatestOrSkip(
          latestInstances,
          (i) => i.id === instanceId,
          '实例不存在或已被删除'
        );
        if (latestInstance === SKIP_OPERATION) {
          return SKIP_OPERATION;
        }
        if (latestInstance.state !== 'stopped') {
          message.warning(backupBlockedMessage(latestInstance));
          return SKIP_OPERATION;
        }

        if (!skipLockCheck) {
          await api.checkLock({ target: 'backup_create', instanceId });
        }
        await api.createBackup(instanceId);
      },
      onSuccess: () => {
        message.success('备份创建成功');
        setCreateOpen(false);
        closeLockCheckModal();
        createForm.resetFields();
      },
      onError: (error) => {
        const handled = handleLockCheckError(error, {
          checkFailedPayload: {
            action: 'create',
            instanceId,
          },
          onLockCheckError: () => {
            setCreateOpen(false);
          },
        });
        if (!handled) {
          handleApiError(error);
        }
      },
    });
  };

  const handleCreate = async (values: { instanceId: string }) => {
    await runCreateBackup(values.instanceId);
  };

  const runRestoreBackup = async (backupPath: string, skipLockCheck: boolean = false) => {
    const key = OPERATION_KEYS.backupRestore;
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.backups, RESOURCE_KEYS.instances],
      task: async () => {
        const [latestBackups, latestInstances] = await Promise.all([
          api.listBackups(),
          api.listInstanceRows(),
        ]);
        const latestBackup = findLatestOrSkip(
          latestBackups,
          (b) => b.path === backupPath,
          '备份不存在或已被删除'
        );
        if (latestBackup === SKIP_OPERATION) {
          setRestoreOpen(false);
          setSelectedBackup(null);
          return SKIP_OPERATION;
        }

        const targetInstance = findLatestOrSkip(
          latestInstances,
          (i) => i.id === latestBackup.metadata.instance_id,
          '原实例不存在或已被删除'
        );
        if (targetInstance === SKIP_OPERATION) {
          setRestoreOpen(false);
          setSelectedBackup(null);
          return SKIP_OPERATION;
        }
        if (targetInstance.state !== 'stopped') {
          message.warning(backupBlockedMessage(targetInstance));
          return SKIP_OPERATION;
        }

        if (!skipLockCheck) {
          await api.checkLock({ target: 'backup_restore', backupPath: latestBackup.path });
        }
        return await api.restoreBackup(latestBackup.path);
      },
      onSuccess: (result) => {
        setRestoreOpen(false);
        setSelectedBackup(null);
        closeLockCheckModal();
        if (result.webui.status === 'available') {
          message.success('备份恢复成功');
        } else {
          message.warning('数据已恢复，但 WebUI 准备失败');
          setWebuiRecovery({ instanceId: result.instance_id, message: result.webui.message });
        }
      },
      onError: (error) => {
        const handled = handleLockCheckError(error, {
          checkFailedPayload: {
            action: 'restore',
            backupPath,
          },
          onLockCheckError: () => {
            setRestoreOpen(false);
            setSelectedBackup(null);
          },
        });
        if (!handled) {
          handleApiError(error);
        }
      },
    });
  };

  const handleRestore = async () => {
    if (!selectedBackup) return;
    await runRestoreBackup(selectedBackup.path);
  };

  const handlePrepareWebuiRetry = async () => {
    if (!webuiRecovery) return;
    const instanceId = webuiRecovery.instanceId;
    await runOperation({
      key: OPERATION_KEYS.backupPrepareWebui(instanceId),
      invalidate: [RESOURCE_KEYS.instances],
      task: async () => {
        await api.prepareInstanceWebui(instanceId);
      },
      onSuccess: () => {
        message.success('WebUI 已就绪');
        setWebuiRecovery(null);
      },
      onError: (error) => {
        handleApiError(error);
      },
    });
  };

  const handleDelete = async () => {
    if (!backupToDelete) return;
    const key = OPERATION_KEYS.backupDelete;
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.backups],
      task: async () => {
        const latestBackups = await api.listBackups();
        if (!latestBackups.some((b) => b.path === backupToDelete.path)) {
          message.info('备份已删除');
          setDeleteOpen(false);
          setBackupToDelete(null);
          return SKIP_OPERATION;
        }

        await api.deleteBackup(backupToDelete.path);
      },
      onSuccess: () => {
        message.success('备份已删除');
        setDeleteOpen(false);
        setBackupToDelete(null);
      },
    });
  };

  const openRestore = useCallback((backup: BackupInfo) => {
    if (backup.corrupted) {
      message.warning('该备份元数据损坏，无法恢复');
      return;
    }
    setSelectedBackup(backup);
    setRestoreOpen(true);
  }, []);

  const openDelete = useCallback((backup: BackupInfo) => {
    setBackupToDelete(backup);
    setDeleteOpen(true);
  }, []);

  const handleContinueAfterLockCheckFailure = async (payload: BackupLockCheckPayload) => {
    if (payload.action === 'create') {
      await runCreateBackup(payload.instanceId, true);
      return;
    }

    await runRestoreBackup(payload.backupPath, true);
  };

  const stoppedInstances = useMemo(
    () => instances.filter((i) => i.state === 'stopped'),
    [instances]
  );
  const isAutoGeneratedBackup = (backup: BackupInfo) => !!backup.metadata.auto_generated;
  const lockCheckModalLoading =
    lockCheckModal?.mode === 'checkFailed'
      ? Boolean(
          operations[
            lockCheckModal.payload.action === 'create'
              ? OPERATION_KEYS.backupCreate
              : OPERATION_KEYS.backupRestore
          ]
        )
      : false;

  // 所有实例的选项，仅允许已停止的实例
  const instanceOptions = useMemo(
    () =>
      instances.map((i) => ({
        label:
          i.state !== 'stopped'
            ? `${i.name} (${i.version}) - ${instanceStateLabel(i)}`
            : `${i.name} (${i.version})`,
        value: i.id,
        disabled: i.state !== 'stopped',
      })),
    [instances]
  );

  const columns = useMemo(
    () => [
      {
        title: '实例名称',
        dataIndex: ['metadata', 'instance_name'],
        key: 'instance_name',
        render: (v: string, record: BackupInfo) => (
          <Space size={6}>
            <span>{record.corrupted ? '-' : v || '-'}</span>
            {record.corrupted ? <Tag color="error">损坏</Tag> : <Tag color="success">正常</Tag>}
            {isAutoGeneratedBackup(record) ? <Tag color="gold">自动创建</Tag> : null}
          </Space>
        ),
      },
      {
        title: '版本',
        dataIndex: ['metadata', 'version'],
        key: 'version',
        width: 100,
        render: (v: string, record: BackupInfo) => (record.corrupted ? '-' : v || '-'),
      },
      {
        title: '创建时间',
        dataIndex: ['metadata', 'created_at'],
        key: 'created_at',
        width: 180,
        render: (v: string, record: BackupInfo) => {
          if (record.corrupted || !v) return '-';
          const d = new Date(v);
          return Number.isNaN(d.getTime()) ? '-' : d.toLocaleString();
        },
      },
      {
        title: '备注',
        key: 'remark',
        render: (_: unknown, record: BackupInfo) => {
          if (record.corrupted) return record.parse_error || 'backup.toml 解析失败';
          return '-';
        },
      },
      {
        title: '操作',
        key: 'action',
        width: 120,
        render: (_: unknown, record: BackupInfo) => (
          <Space size="small">
            <Button
              type="text"
              icon={<ImportOutlined />}
              disabled={record.corrupted}
              onClick={() => openRestore(record)}
            />
            <Button
              type="text"
              danger
              icon={<DeleteOutlined />}
              disabled={deleteOpen && backupToDelete?.path === record.path}
              onClick={() => openDelete(record)}
            />
          </Space>
        ),
      },
    ],
    [deleteOpen, backupToDelete?.path, openRestore, openDelete]
  );

  return (
    <>
      <PageHeader
        title="备份管理"
        onRefresh={() => invalidateLauncherState()}
        refreshLoading={backupsFetching}
        actions={
          <Button
            type="primary"
            icon={<SaveOutlined />}
            onClick={() => setCreateOpen(true)}
            disabled={stoppedInstances.length === 0 || (backupsError && backups.length === 0)}
          >
            创建备份
          </Button>
        }
      />

      <QueryStateAlert
        isError={backupsError}
        isLoading={backupsLoading}
        hasData={backups.length > 0}
        error={backupsQueryError}
        label="备份列表"
        onRetry={() => refetchBackups()}
      />

      <Table
        dataSource={backups}
        columns={columns}
        rowKey="path"
        loading={loading}
        pagination={false}
        locale={{
          emptyText: (
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={backupsError ? '备份列表加载失败，请重试' : '暂无备份'}
            />
          ),
        }}
      />

      {/* Create Backup Modal */}
      <Modal
        title="创建备份"
        open={createOpen}
        onCancel={() => setCreateOpen(false)}
        onOk={() => createForm.submit()}
        closable={false}
        confirmLoading={Boolean(operations[OPERATION_KEYS.backupCreate])}
        cancelButtonProps={{ disabled: Boolean(operations[OPERATION_KEYS.backupCreate]) }}
        destroyOnHidden
      >
        <Form form={createForm} layout="vertical" onFinish={handleCreate}>
          <Form.Item
            name="instanceId"
            label="选择实例"
            rules={[{ required: true, message: '请选择实例' }]}
          >
            <Select placeholder="选择要备份的实例" options={instanceOptions} />
          </Form.Item>
        </Form>
      </Modal>

      {/* Restore Backup Modal */}
      <ConfirmModal
        open={restoreOpen}
        title="恢复备份"
        content={
          selectedBackup && (
            <>
              <p>
                确定将备份 <strong>{selectedBackup.filename}</strong> 恢复到原实例？
              </p>
              <Text type="secondary">
                原实例: {selectedBackup.metadata.instance_name} | 版本:{' '}
                {selectedBackup.metadata.version}
              </Text>
              <br />
              <Text type="secondary">注意: 恢复将覆盖原实例的数据</Text>
            </>
          )
        }
        loading={Boolean(operations[OPERATION_KEYS.backupRestore])}
        onConfirm={handleRestore}
        onCancel={() => {
          setRestoreOpen(false);
          setSelectedBackup(null);
        }}
      />

      {/* Delete Backup Modal */}
      <ConfirmModal
        open={deleteOpen}
        title="确认删除"
        danger
        content={
          <>
            <p>确定删除此备份？</p>
            {backupToDelete && <Text type="secondary">文件名: {backupToDelete.filename}</Text>}
          </>
        }
        loading={Boolean(operations[OPERATION_KEYS.backupDelete])}
        lockOnLoading
        onConfirm={handleDelete}
        onCancel={() => {
          setDeleteOpen(false);
          setBackupToDelete(null);
        }}
      />

      <LockCheckConfirmModal
        state={lockCheckModal}
        loading={lockCheckModalLoading}
        onContinue={handleContinueAfterLockCheckFailure}
        onClose={closeLockCheckModal}
      />

      {/* WebUI Recovery Modal: data restored, WebUI assets need a retry */}
      <Modal
        title="WebUI 准备失败"
        open={webuiRecovery !== null}
        onOk={handlePrepareWebuiRetry}
        onCancel={() => setWebuiRecovery(null)}
        okText="重试"
        cancelText="稍后处理"
        confirmLoading={
          webuiRecovery
            ? Boolean(operations[OPERATION_KEYS.backupPrepareWebui(webuiRecovery.instanceId)])
            : false
        }
        cancelButtonProps={{
          disabled: webuiRecovery
            ? Boolean(operations[OPERATION_KEYS.backupPrepareWebui(webuiRecovery.instanceId)])
            : false,
        }}
      >
        <p>实例数据已恢复，但 WebUI 资产准备失败，面板暂时不可用。</p>
        {webuiRecovery && <Text type="secondary">{webuiRecovery.message}</Text>}
        <br />
        <Text type="secondary">可以现在重试，或稍后在恢复完成后重新准备 WebUI。</Text>
      </Modal>
    </>
  );
}
