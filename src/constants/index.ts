export const DOWNLOAD_CLEAR_DELAY_MS = 1000;

// ========================================
// Status Messages
// ========================================

export const STATUS_MESSAGES = {
  INSTANCE_CREATED: '实例创建成功',
  INSTANCE_DELETED: '实例已删除',
  INSTANCE_UPDATED: '实例已更新',
  INSTANCE_STARTED: (port: number) => `实例已启动，端口: ${port}`,
  INSTANCE_STOPPED: '实例已停止',
  INSTANCE_RESTARTED: (port: number) => `实例已重启，端口: ${port}`,
} as const;

export { OPERATION_KEYS } from './operationKeys';
