import { Button, Modal, Space, Typography, Tag, Progress, Spin } from 'antd';
import { WarningOutlined } from '@ant-design/icons';
import { batchRunning, useBatchUpgrade } from '../hooks/useBatchUpgrade';
import { useAppStore } from '../stores/useAppStore';

export function BatchUpgradeModal() {
  const { state, start: onStart, close: onClose } = useBatchUpgrade();
  const deployments = useAppStore((s) => s.deployments);
  if (!state) return null;
  const { instances, latestVersion, lockCheckItems, phase, outcomes } = state;
  const running = batchRunning(phase);
  const current = instances[outcomes.length];
  const failed = outcomes.filter((o) => o.error !== null).length;
  return (
    <Modal
      title="批量更新实例"
      open
      footer={null}
      onCancel={onClose}
      zIndex={2000}
      closable={!running}
      keyboard={!running}
      mask={{ closable: false }}
    >
      {phase === 'confirm' && lockCheckItems.length === 0 && (
        <Space orientation="vertical" style={{ width: '100%' }}>
          <Typography.Text>
            确定要批量更新以下 {instances.length} 个实例到版本 {latestVersion} 吗？
          </Typography.Text>
          <ul style={{ margin: 0, paddingLeft: 20, maxHeight: 200, overflow: 'auto' }}>
            {instances.map((inst) => (
              <li key={inst.id}>
                {inst.name}（当前: {inst.version}）
              </li>
            ))}
          </ul>
          <Space style={{ marginTop: 16 }}>
            <Button onClick={onClose}>取消</Button>
            <Button type="primary" onClick={onStart}>
              开始更新
            </Button>
          </Space>
        </Space>
      )}

      {phase === 'confirm' && lockCheckItems.length > 0 && (
        <Space orientation="vertical" style={{ width: '100%' }}>
          <Typography.Text type="warning">
            <WarningOutlined style={{ marginRight: 8 }} />
            检测到以下实例存在可能被占用的文件，继续更新可能导致数据损坏：
          </Typography.Text>
          <ul style={{ margin: 0, paddingLeft: 20, maxHeight: 200, overflow: 'auto' }}>
            {lockCheckItems.map((item) => (
              <li key={item.instance.id}>
                <Typography.Text strong>{item.instance.name}</Typography.Text>
                <div>
                  <Typography.Text type="secondary">{item.detail}</Typography.Text>
                </div>
              </li>
            ))}
          </ul>
          <Typography.Text>仍要继续更新吗？</Typography.Text>
          <Space style={{ marginTop: 16 }}>
            <Button onClick={onClose}>取消</Button>
            <Button type="primary" danger onClick={onStart}>
              仍要更新
            </Button>
          </Space>
        </Space>
      )}
      {running && (
        <Space orientation="vertical" style={{ width: '100%' }} aria-live="polite">
          <Space>
            <Spin size="small" />
            <Typography.Text strong>
              {phase === 'lockCheck'
                ? '正在检查文件锁'
                : phase === 'downloading'
                  ? '正在下载版本 ' + latestVersion
                  : '正在更新 ' + current.name}
            </Typography.Text>
          </Space>
          {phase === 'upgrading' && (
            <>
              <Progress
                percent={Math.floor((outcomes.length * 100) / instances.length)}
                status="active"
                showInfo={false}
              />
              <Typography.Text type="secondary">
                已完成 {outcomes.length} / {instances.length} ·{' '}
                {deployments.get(current.id) ?? '正在升级'}
              </Typography.Text>
            </>
          )}
        </Space>
      )}
      {(phase === 'done' || phase === 'error') && (
        <Space orientation="vertical" style={{ width: '100%' }}>
          {phase === 'error' ? (
            <Typography.Text type="danger">{state.error}</Typography.Text>
          ) : (
            <Typography.Text strong>
              批量更新完成，{outcomes.length - failed} 个成功，{failed} 个失败
            </Typography.Text>
          )}
          <div style={{ maxHeight: 260, overflow: 'auto' }}>
            {outcomes.map(({ instance, error }) => (
              <div key={instance.id} style={{ marginBlock: 6 }}>
                <Tag color={error ? 'error' : 'success'}>{error ? '失败' : '成功'}</Tag>
                {instance.name}
                {error && (
                  <div>
                    <Typography.Text type="danger">{error}</Typography.Text>
                  </div>
                )}
              </div>
            ))}
          </div>
          <Button type="primary" onClick={onClose}>
            关闭
          </Button>
        </Space>
      )}
    </Modal>
  );
}
