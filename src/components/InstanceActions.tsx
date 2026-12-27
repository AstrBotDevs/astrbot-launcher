import { Button, Space, Tooltip } from 'antd';
import {
  PlayCircleOutlined,
  PauseCircleOutlined,
  ReloadOutlined,
  DeleteOutlined,
  FolderOpenOutlined,
  GlobalOutlined,
  SettingOutlined,
  FileTextOutlined,
} from '@ant-design/icons';
import type { InstanceStatus } from '../types';
import { BUILTIN_INSTANCE_ID } from '../utils/instanceStatus';

interface InstanceActionsProps {
  instance: InstanceStatus;
  /** True while ANY mutating operation is in flight (local or lock-derived). */
  loading: boolean;
  dataReady: boolean;
  isDeleting: boolean;
  onStart: (id: string) => void;
  onStop: (id: string) => void;
  onRestart: (id: string) => void;
  onOpen: (instance: InstanceStatus) => void;
  onOpenCoreFolder: (instance: InstanceStatus) => void;
  onEdit: (instance: InstanceStatus) => void;
  onDelete: (instance: InstanceStatus) => void;
  onViewLogs: (instance: InstanceStatus) => void;
}

export function InstanceActions({
  instance,
  loading,
  dataReady,
  isDeleting,
  onStart,
  onStop,
  onRestart,
  onOpen,
  onOpenCoreFolder,
  onEdit,
  onDelete,
  onViewLogs,
}: InstanceActionsProps) {
  const isActive = instance.state !== 'stopped';
  // Unknown state (daemon exists but cannot be queried): never offer
  // stop/restart — the instance may still be running under the hung daemon.
  const unknownReason = '守护进程暂时无法确认实例状态，已禁用操作；恢复后自动解锁';
  const isUnknown = instance.state === 'unknown';
  const isBuiltin = instance.id === BUILTIN_INSTANCE_ID;
  const busyReason = instance.busy ? '实例正在使用中，请等待其完成' : '操作进行中，请稍后';
  const canStop = isActive && !isUnknown && !loading;
  const canRestart = isActive && !isUnknown && !loading;
  const stopTitle = isUnknown ? unknownReason : !canStop ? busyReason : '停止';
  const restartTitle = isUnknown ? unknownReason : !canRestart ? busyReason : '重启';
  const canOpenWebUI =
    dataReady && instance.state === 'running' && instance.dashboard_enabled && !loading;

  const openWebUITitle = !dataReady
    ? '数据加载中'
    : !instance.dashboard_enabled
      ? 'Dashboard 已禁用'
      : instance.state !== 'running'
        ? '实例未启动完成'
        : loading
          ? busyReason
          : '打开 WebUI';

  return (
    <Space size="small">
      {isActive ? (
        <>
          <Tooltip title={stopTitle}>
            <Button
              type="text"
              icon={<PauseCircleOutlined />}
              disabled={!canStop}
              onClick={() => onStop(instance.id)}
            />
          </Tooltip>
          <Tooltip title={restartTitle}>
            <Button
              type="text"
              icon={<ReloadOutlined />}
              disabled={!canRestart}
              onClick={() => onRestart(instance.id)}
            />
          </Tooltip>
          <Tooltip title={openWebUITitle}>
            <Button
              type="text"
              icon={<GlobalOutlined />}
              disabled={!canOpenWebUI}
              onClick={() => onOpen(instance)}
            />
          </Tooltip>
        </>
      ) : (
        <Tooltip title={loading ? busyReason : '启动'}>
          <Button
            type="text"
            aria-label="启动"
            icon={<PlayCircleOutlined style={{ color: loading ? undefined : '#52c41a' }} />}
            disabled={loading}
            onClick={() => onStart(instance.id)}
          />
        </Tooltip>
      )}
      <Tooltip title="打开 core 文件夹">
        <Button
          type="text"
          icon={<FolderOpenOutlined />}
          disabled={isDeleting}
          onClick={() => onOpenCoreFolder(instance)}
        />
      </Tooltip>
      <Tooltip title="查看日志">
        <Button
          type="text"
          aria-label="查看日志"
          icon={<FileTextOutlined />}
          disabled={isDeleting}
          onClick={() => onViewLogs(instance)}
        />
      </Tooltip>
      <Tooltip title={loading || isDeleting ? busyReason : '设置'}>
        <Button
          type="text"
          icon={<SettingOutlined />}
          disabled={loading || isDeleting}
          onClick={() => onEdit(instance)}
        />
      </Tooltip>
      <Tooltip
        title={
          isBuiltin
            ? '内置 default 实例不可删除'
            : isActive
              ? '实例运行中，无法删除'
              : loading
                ? '操作进行中，无法删除'
                : '删除'
        }
      >
        <Button
          type="text"
          danger
          icon={<DeleteOutlined />}
          disabled={isActive || isBuiltin || isDeleting || loading}
          onClick={() => onDelete(instance)}
        />
      </Tooltip>
    </Space>
  );
}
