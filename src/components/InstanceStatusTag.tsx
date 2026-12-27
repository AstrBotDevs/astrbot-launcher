import { Tag, Tooltip } from 'antd';
import { WarningOutlined } from '@ant-design/icons';
import type { InstanceStatus } from '../types';
import { instanceStateLabel } from '../utils/instanceStatus';

interface InstanceStatusTagProps {
  instance: InstanceStatus;
  deployment?: string;
}

const BUSY_TOOLTIP =
  '实例资源正被其他操作占用（如前台运行 astr run、CLI 维护操作等），请等待其完成';

export function InstanceStatusTag({ instance, deployment }: InstanceStatusTagProps) {
  if (deployment) {
    return (
      <Tag color="processing" aria-live="polite">
        {deployment}
      </Tag>
    );
  }

  // An unresolved auto-backup from an interrupted upgrade takes over the
  // single status tag: it asks for user action regardless of liveness, so it
  // replaces (not accompanies) the plain state label. The backend derives it
  // from the same directory scan that guards re-upgrade, so once the backup
  // is restored or deleted the tag disappears on the next poll.
  if (instance.pending_auto_backup) {
    return (
      <Tooltip title="上次升级中断：自动备份仍待处理，请在备份页恢复或删除后再重试">
        <Tag color="warning">升级中断</Tag>
      </Tooltip>
    );
  }

  // `busy` is a first-class status peer of `stopped`/`running`: it reflects
  // the per-instance resource lock, not process liveness, so it takes over
  // the main tag whenever held.
  const tagText = instance.busy ? '使用中' : instanceStateLabel(instance);
  const tagColor = instance.busy
    ? 'processing'
    : {
        running: 'green',
        starting: 'processing',
        stopping: 'processing',
        unknown: 'purple',
        stopped: 'default',
      }[instance.state];

  const stateTag = <Tag color={tagColor}>{tagText}</Tag>;

  if (instance.state === 'unknown') {
    return (
      <Tooltip title="后台守护进程存在但暂时无法确认该实例的真实状态；删除、恢复等操作已临时禁用，避免误操作">
        <Tag color="purple" icon={<WarningOutlined />}>
          状态未知
        </Tag>
      </Tooltip>
    );
  }
  if (instance.busy) {
    return <Tooltip title={BUSY_TOOLTIP}>{stateTag}</Tooltip>;
  }
  return stateTag;
}
