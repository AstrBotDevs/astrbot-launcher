import type { InstanceState, InstanceStatus } from '../types';

/** The built-in instance always exists and can never be created or removed. */
export const BUILTIN_INSTANCE_ID = 'default';

const labels: Record<InstanceState, string> = {
  running: '运行中',
  starting: '启动中',
  stopping: '正在停止',
  stopped: '已停止',
  unknown: '状态未知',
};

export function instanceStateLabel(instance: InstanceStatus) {
  return labels[instance.state];
}

export function backupBlockedMessage(instance: InstanceStatus) {
  if (instance.state === 'unknown') return '无法确认实例状态，请等待守护进程恢复后再试';
  if (instance.busy) return '实例正在使用中（前台运行或其他操作），请等待其结束后再试';
  if (instance.state === 'stopping') return '请等待实例停止后再试';
  return '请先停止实例再进行备份操作';
}
