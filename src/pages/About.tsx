import { useEffect, useState } from 'react';
import { Button, Modal, Space, Typography } from 'antd';
import { getVersion } from '@tauri-apps/api/app';
import { PageHeader, MarkdownContent } from '../components';
import { useConfig, useInstances } from '../hooks/useResources';
import { useUpdateStore } from '../stores';
import { message } from '../antdStatic';

const { Text, Title } = Typography;

export default function About() {
  const [version, setVersion] = useState('');
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const {
    pendingUpdate,
    releaseNotes,
    releaseNotesReady,
    checking,
    installing,
    downloaded,
    checkForUpdate,
    downloadUpdate,
    installUpdate,
  } = useUpdateStore();
  const hasUpdate = pendingUpdate !== null;
  const newVersion = pendingUpdate?.version;
  const { data: instances = [] } = useInstances();
  const { data: config } = useConfig();
  // Only daemon-managed rows count: a foreground `astr run` session is not
  // this app's process, so the updater must never kill it.
  const runningInstances = instances.filter((i) => i.state === 'running' || i.state === 'starting');
  const hasUnknown = instances.some((i) => i.state === 'unknown');

  useEffect(() => {
    void getVersion().then(setVersion);
  }, []);

  const handleCheckUpdate = async () => {
    const result = await checkForUpdate();
    if (result === 'error') {
      message.error('检查更新失败');
    } else if (result === 'latest') {
      message.success('已是最新版本');
    }
  };

  const handleInstallClick = async () => {
    // Download and verify the package first; a plain download failure leaves
    // every instance untouched.
    setDownloading(true);
    const ok = await downloadUpdate();
    setDownloading(false);
    if (!ok) {
      message.error('更新包下载失败，后台实例未受影响，请稍后重试');
      return;
    }
    setConfirmOpen(true);
  };

  const handleConfirmInstall = async () => {
    setConfirmOpen(false);
    const success = await installUpdate();
    if (!success) {
      message.error('更新安装失败，后台服务已尝试恢复，请稍后重试');
    }
  };

  const busy = checking || installing || downloading;

  return (
    <>
      <PageHeader title="关于" />
      <div style={{ display: 'flex', justifyContent: 'center', paddingTop: 48 }}>
        <Space orientation="vertical" align="center" size="large">
          <img src="/logo.png" alt="AstrBot Launcher" width={96} height={96} />
          <Title level={4} style={{ margin: 0 }}>
            AstrBot Launcher
          </Title>
          <Text type="secondary">v{version}</Text>

          <Button
            type={hasUpdate ? 'primary' : 'default'}
            loading={busy}
            disabled={busy}
            onClick={hasUpdate ? handleInstallClick : handleCheckUpdate}
          >
            {hasUpdate ? (downloading ? '正在下载更新包…' : `更新到 v${newVersion}`) : '检查更新'}
          </Button>

          {hasUpdate && releaseNotesReady && releaseNotes && (
            <MarkdownContent
              containerStyle={{
                maxWidth: 560,
                maxHeight: 320,
                overflowY: 'auto',
                padding: '12px 16px',
                textAlign: 'left',
                opacity: 1,
                transform: 'translateY(0)',
                transition: 'opacity 0.4s ease, transform 0.4s ease',
                animation: 'fadeSlideIn 0.4s ease',
              }}
            >
              {releaseNotes}
            </MarkdownContent>
          )}
        </Space>
      </div>

      <Modal
        title="确认安装更新"
        open={confirmOpen}
        onOk={handleConfirmInstall}
        onCancel={() => setConfirmOpen(false)}
        okText="安装并重启"
        okButtonProps={{ disabled: hasUnknown }}
        cancelText="取消"
        confirmLoading={installing}
      >
        <Typography.Paragraph>
          更新包已下载完成。安装时将停止后台守护进程并重启启动器。
        </Typography.Paragraph>
        {hasUnknown && (
          <Typography.Paragraph type="warning">
            暂时无法确认托管实例状态，请等待守护进程恢复后再安装。
          </Typography.Paragraph>
        )}
        <Typography.Paragraph type="secondary">
          在终端以前台模式（astr run）运行的实例不受守护进程管理，不会被停止。
        </Typography.Paragraph>
        {runningInstances.length > 0 && (
          <Typography.Paragraph>
            <Text strong>将停止的托管实例：</Text>
            <br />
            {runningInstances.map((i) => (
              <Text key={i.id} type="secondary">
                {i.name}（{i.id}）
                <br />
              </Text>
            ))}
          </Typography.Paragraph>
        )}
        {runningInstances.length > 0 && (
          <Typography.Paragraph>
            {config?.persist_instance_state === false
              ? '自动恢复已关闭。更新后需要手动启动这些实例。'
              : '守护进程下次启动时将按恢复设置处理这些实例。'}
          </Typography.Paragraph>
        )}
        {!downloaded && <Text type="warning">更新包尚未完成下载。</Text>}
      </Modal>
    </>
  );
}
