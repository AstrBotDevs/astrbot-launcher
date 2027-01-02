import { Badge } from 'antd';
import type { DaemonHealth, DaemonHealthInfo } from '../types';

interface DaemonStatusIndicatorProps {
  /**
   * Result of the latest daemon probe (carried by the instance snapshot).
   * `undefined` while the first snapshot is still loading — render nothing
   * rather than a state that would flicker on startup.
   */
  daemon?: DaemonHealthInfo;
}

const STATUS_META: Record<Exclude<DaemonHealth, 'unhealthy'>, { badge: 'success' | 'default'; label: string }> = {
  healthy: { badge: 'success', label: '守护进程在线' },
  offline: { badge: 'default', label: '守护进程未运行' },
};

export function DaemonStatusIndicator({ daemon }: DaemonStatusIndicatorProps) {
  if (!daemon) return null;

  // A published stop/restart outranks the raw health tri-state: the daemon is
  // down on purpose and a replacement is either finishing or on its way.
  const meta = daemon.transition
    ? {
        badge: 'processing' as const,
        label: daemon.transition === 'stopping' ? '守护进程正在停止' : '守护进程正在重启',
      }
    : daemon.health === 'unhealthy'
      ? { badge: 'error' as const, label: '守护进程异常' }
      : STATUS_META[daemon.health];

  return (
    <span aria-live="polite">
      <Badge status={meta.badge} text={meta.label} />
    </span>
  );
}
