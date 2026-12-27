import { useState, useCallback } from 'react';
import { Button, Card, Space, Tag, Typography, List, Drawer, Tooltip, Progress } from 'antd';
import {
  DownloadOutlined,
  DeleteOutlined,
  ReloadOutlined,
  InfoCircleOutlined,
} from '@ant-design/icons';
import type { GitHubRelease } from '../types';
import { api } from '../api';
import { message } from '../antdStatic';
import { SKIP_OPERATION, useOperationRunner } from '../hooks/useOperationRunner';
import { useAppStore } from '../stores';
import { useComponents, useConfig, useInstances, useReleases, useVersions } from '../hooks/useResources';
import { invalidateLauncherState, queryClient, RELEASES_QUERY_KEY, RESOURCE_KEYS } from '../queryClient';
import { handleApiError } from '../utils';
import { enqueueInstall } from '../utils/opQueue';
import { ConfirmModal } from '../components/ConfirmModal';
import { MarkdownContent } from '../components/MarkdownContent';
import { PageHeader } from '../components/PageHeader';
import { QueryStateAlert } from '../components/QueryStateAlert';
import { OPERATION_KEYS } from '../constants';

const { Text } = Typography;

/** Why a component cannot be uninstalled right now, or null when it can.
 * Mirrors how the launcher actually uses each component at runtime. */
function componentInUseReason(componentId: string, instanceCount: number): string | null {
  switch (componentId) {
    case 'python':
    case 'python_compat':
      return instanceCount > 0 ? '已有实例正在使用 Python 运行时' : null;
    case 'nodejs':
      return instanceCount > 0 ? '已有实例正在使用 Node.js 环境' : null;
    case 'uv':
      return instanceCount > 0 ? '依赖同步正在使用 uv' : null;
    default:
      return null;
  }
}

export default function Versions() {
  const {
    data: versions = [],
    isFetching: versionsFetching,
    isLoading: versionsLoading,
    isError: versionsError,
    error: versionsQueryError,
    refetch: refetchVersions,
  } = useVersions();
  const { data: instances = [] } = useInstances();
  const { data: componentsSnapshot } = useComponents();
  const components = componentsSnapshot?.components ?? [];
  const { data: config } = useConfig();
  const operations = useAppStore((s) => s.operations);
  const downloadProgress = useAppStore((s) => s.downloadProgress);
  const clearDownloadProgress = useAppStore((s) => s.clearDownloadProgress);
  const { runOperation } = useOperationRunner();

  const [detailRelease, setDetailRelease] = useState<GitHubRelease | null>(null);
  const [detailOpen, setDetailOpen] = useState(false);
  const [uninstallOpen, setUninstallOpen] = useState(false);
  const [versionToUninstall, setVersionToUninstall] = useState<string | null>(null);
  const [componentUninstallOpen, setComponentUninstallOpen] = useState(false);
  const [componentToUninstall, setComponentToUninstall] = useState<{
    id: string;
    display_name: string;
  } | null>(null);
  // Remote releases come from the single shared query (see useReleases); the
  // Versions page adds only a cache-bypassing force refresh on top.
  const {
    data: releasesData,
    isFetching: releasesFetching,
    isLoading: releasesInitialLoading,
    isError: releasesError,
    error: releasesQueryError,
  } = useReleases();
  const releases = releasesData ?? [];
  const releasesLoading = releasesInitialLoading;

  const forceRefreshReleases = useCallback(async () => {
    const fresh = await api.fetchReleases(true);
    queryClient.setQueryData(RELEASES_QUERY_KEY, fresh);
  }, []);

  const refreshAll = useCallback(
    async (forceRefresh = false) => {
      await Promise.all([
        invalidateLauncherState(),
        forceRefresh ? forceRefreshReleases() : queryClient.invalidateQueries({ queryKey: RELEASES_QUERY_KEY }),
      ]);
    },
    [forceRefreshReleases]
  );

  const handleInstall = useCallback(
    async (release: GitHubRelease) => {
      const key = OPERATION_KEYS.installVersion(release.tag_name);
      await runOperation({
        key,
        invalidate: [RESOURCE_KEYS.versions],
        task: async () => {
          const currentVersions = await api.listVersions();
          if (currentVersions.includes(release.tag_name)) {
            message.info(`版本 ${release.tag_name} 已下载`);
            return SKIP_OPERATION;
          }
          await enqueueInstall(release.tag_name, () => api.installVersion(release.tag_name));
        },
        onSuccess: () => {
          message.success(`版本 ${release.tag_name} 下载成功`);
        },
        onError: (error) => {
          clearDownloadProgress(release.tag_name);
          handleApiError(error);
        },
      });
    },
    [runOperation, clearDownloadProgress]
  );

  const doUninstall = useCallback(
    async (version: string) => {
      const key = OPERATION_KEYS.uninstallVersion(version);
      await runOperation({
        key,
        invalidate: [RESOURCE_KEYS.versions],
        task: async () => {
          const currentVersions = await api.listVersions();
          if (!currentVersions.includes(version)) {
            message.info(`版本 ${version} 已删除`);
            return SKIP_OPERATION;
          }

          const warnings = await api.uninstallVersion(version);
          for (const warning of warnings) {
            message.warning(warning.message);
          }
        },
        onSuccess: () => {
          message.success('已删除');
        },
      });
    },
    [runOperation]
  );

  const handleUninstall = async () => {
    if (!versionToUninstall) return;
    await doUninstall(versionToUninstall);
    setUninstallOpen(false);
    setVersionToUninstall(null);
  };

  const runComponentInstallAction = useCallback(
    async (componentId: string, mode: 'install' | 'reinstall') => {
      const key =
        mode === 'install'
          ? OPERATION_KEYS.installComponent(componentId)
          : OPERATION_KEYS.reinstallComponent(componentId);

      const task =
        mode === 'install'
          ? () => api.installComponent(componentId)
          : () => api.reinstallComponent(componentId);

      await runOperation({
        key,
        invalidate: [RESOURCE_KEYS.components],
        task,
        onSuccess: (result) => {
          message.success(result);
        },
        onError: (error) => {
          clearDownloadProgress(componentId);
          handleApiError(error);
        },
      });
    },
    [runOperation, clearDownloadProgress]
  );

  const handleComponentUninstall = useCallback(async () => {
    if (!componentToUninstall) return;
    const key = OPERATION_KEYS.uninstallComponent(componentToUninstall.id);
    await runOperation({
      key,
      invalidate: [RESOURCE_KEYS.components],
      task: () => api.uninstallComponent(componentToUninstall.id),
      onSuccess: (result) => {
        message.success(result);
      },
      onError: (error) => {
        handleApiError(error);
      },
    });
    setComponentUninstallOpen(false);
    setComponentToUninstall(null);
  }, [componentToUninstall, runOperation]);

  const isInstalled = (tagName: string) => versions.includes(tagName);
  const availableReleases = releases.filter((r) => !isInstalled(r.tag_name));
  const getInstalledRelease = (version: string) => releases.find((r) => r.tag_name === version);

  const getProgressPercent = (id: string): number | undefined => {
    const p = downloadProgress[id];
    if (!p) return undefined;
    if (typeof p.progress === 'number') return p.progress;
    if (p.step === 'done') return 100;
    return undefined;
  };

  const isDownloading = (id: string): boolean => {
    const p = downloadProgress[id];
    return !!p && (p.step === 'downloading' || p.step === 'extracting');
  };

  return (
    <>
      <PageHeader
        title="版本管理"
        onRefresh={() => refreshAll(true)}
        refreshLoading={versionsFetching || releasesFetching}
      />

      <QueryStateAlert
        isError={versionsError}
        isLoading={versionsLoading}
        hasData={versions.length > 0}
        error={versionsQueryError}
        label="版本列表"
        onRetry={() => refetchVersions()}
      />
      <QueryStateAlert
        isError={releasesError}
        isLoading={releasesInitialLoading}
        hasData={releases.length > 0}
        error={releasesQueryError}
        label="远程版本列表"
        onRetry={() => refreshAll(true)}
      />

      {/* Component Management */}
      {config && (
        <Card title="组件管理" size="small" style={{ marginBottom: 16 }}>
          <List
            dataSource={components}
            renderItem={(comp) => {
              const installKey = OPERATION_KEYS.installComponent(comp.id);
              const reinstallKey = OPERATION_KEYS.reinstallComponent(comp.id);
              const uninstallKey = OPERATION_KEYS.uninstallComponent(comp.id);
              const isInstalling = Boolean(operations[installKey]);
              const isReinstalling = Boolean(operations[reinstallKey]);
              const isUninstalling = Boolean(operations[uninstallKey]);
              const isComponentOperating = isInstalling || isReinstalling || isUninstalling;
              const inUseReason = componentInUseReason(comp.id, instances.length);
              // During reinstall, backend may transiently report installed=false while files are replaced.
              // Keep UI in "installed/reinstall" branch to avoid button type flipping on route switches.
              const showAsInstalled = comp.installed || isReinstalling;
              const percent = getProgressPercent(comp.id);
              const downloading = isDownloading(comp.id);

              return (
                <List.Item
                  actions={
                    showAsInstalled
                      ? [
                          downloading && (
                            <Progress
                              key="progress"
                              type="line"
                              size={[60, 4]}
                              percent={percent}
                              showInfo={false}
                              style={{ marginRight: -8 }}
                            />
                          ),
                          <Tooltip title="重新下载" key="reinstall">
                            <Button
                              type="text"
                              icon={<ReloadOutlined />}
                              loading={isComponentOperating}
                              disabled={isComponentOperating}
                              onClick={() => runComponentInstallAction(comp.id, 'reinstall')}
                            />
                          </Tooltip>,
                          <Tooltip title={inUseReason ?? '卸载'} key="uninstall">
                            <Button
                              type="text"
                              danger
                              icon={<DeleteOutlined />}
                              disabled={isComponentOperating || inUseReason !== null}
                              onClick={() => {
                                setComponentToUninstall({
                                  id: comp.id,
                                  display_name: comp.display_name,
                                });
                                setComponentUninstallOpen(true);
                              }}
                            />
                          </Tooltip>,
                        ].filter(Boolean)
                      : [
                          downloading && (
                            <Progress
                              key="progress"
                              type="line"
                              size={[60, 4]}
                              percent={percent}
                              showInfo={false}
                              style={{ marginRight: -8 }}
                            />
                          ),
                          <Button
                            type="primary"
                            size="small"
                            icon={<DownloadOutlined />}
                            loading={isComponentOperating}
                            disabled={isComponentOperating}
                            onClick={() => runComponentInstallAction(comp.id, 'install')}
                            key="install"
                          >
                            下载
                          </Button>,
                        ].filter(Boolean)
                  }
                >
                  <List.Item.Meta
                    title={
                      <Space>
                        {comp.display_name}
                        <Tag color={showAsInstalled ? 'green' : undefined}>
                          {showAsInstalled ? '已下载' : '未下载'}
                        </Tag>
                      </Space>
                    }
                    description={comp.description}
                  />
                </List.Item>
              );
            }}
          />
        </Card>
      )}

      {/* Installed Versions */}
      <Card title="已下载的版本" size="small" style={{ marginBottom: 16 }}>
        <List
          dataSource={versions}
          locale={{
            emptyText: versionsError ? '版本列表加载失败，请重试' : '暂无已下载的版本',
          }}
          renderItem={(item) => {
            const release = getInstalledRelease(item);
            return (
              <List.Item
                actions={[
                  release && (
                    <Tooltip title="详情" key="detail">
                      <Button
                        type="text"
                        icon={<InfoCircleOutlined />}
                        onClick={() => {
                          setDetailRelease(release);
                          setDetailOpen(true);
                        }}
                      />
                    </Tooltip>
                  ),
                  <Tooltip title="删除" key="uninstall">
                    <Button
                      type="text"
                      danger
                      icon={<DeleteOutlined />}
                      disabled={uninstallOpen && versionToUninstall === item}
                      onClick={() => {
                        setVersionToUninstall(item);
                        setUninstallOpen(true);
                      }}
                    />
                  </Tooltip>,
                ].filter(Boolean)}
              >
                <List.Item.Meta
                  title={
                    <Space>
                      {release?.name || item}
                      {release?.prerelease && <Tag color="orange">预发行</Tag>}
                    </Space>
                  }
                  description={release ? new Date(release.published_at).toLocaleDateString() : null}
                />
              </List.Item>
            );
          }}
        />
      </Card>

      {/* Available Versions */}
      <Card title="可下载的版本" size="small">
        <List
          dataSource={availableReleases}
          loading={releasesLoading && releases.length === 0}
          locale={{
            emptyText: releases.length === 0 ? '加载中...' : '所有版本均已下载',
          }}
          renderItem={(release) => {
            const key = release.tag_name;
            const opKey = OPERATION_KEYS.installVersion(key);
            const percent = getProgressPercent(key);
            const downloading = isDownloading(key);
            const installing = Boolean(operations[opKey]);

            return (
              <List.Item
                actions={[
                  downloading && (
                    <Progress
                      key="progress"
                      type="line"
                      size={[60, 4]}
                      percent={percent}
                      showInfo={false}
                      style={{ marginRight: -8 }}
                    />
                  ),
                  <Tooltip title="详情" key="detail">
                    <Button
                      type="text"
                      icon={<InfoCircleOutlined />}
                      onClick={() => {
                        setDetailRelease(release);
                        setDetailOpen(true);
                      }}
                    />
                  </Tooltip>,
                  <Tooltip title="下载" key="install">
                    <Button
                      type="text"
                      icon={<DownloadOutlined />}
                      loading={installing}
                      onClick={() => handleInstall(release)}
                    />
                  </Tooltip>,
                ].filter(Boolean)}
              >
                <List.Item.Meta
                  title={
                    <Space>
                      {release.name || release.tag_name}
                      {release.prerelease && <Tag color="orange">预发行</Tag>}
                    </Space>
                  }
                  description={new Date(release.published_at).toLocaleDateString()}
                />
              </List.Item>
            );
          }}
        />
      </Card>

      {/* Release Detail Drawer */}
      <Drawer
        title={detailRelease?.name || detailRelease?.tag_name || '版本详情'}
        open={detailOpen}
        onClose={() => setDetailOpen(false)}
        size={500}
      >
        {detailRelease && (
          <Space orientation="vertical" style={{ width: '100%' }}>
            <div>
              <Text strong>版本: </Text>
              <Text>{detailRelease.tag_name}</Text>
            </div>
            <div>
              <Text strong>发布时间: </Text>
              <Text>{new Date(detailRelease.published_at).toLocaleString()}</Text>
            </div>
            {detailRelease.prerelease && <Tag color="orange">预发行版本</Tag>}
            <div style={{ marginTop: 16 }}>
              <Text strong>发布说明:</Text>
              <MarkdownContent
                containerStyle={{
                  marginTop: 8,
                  padding: '4px 12px',
                  maxHeight: 400,
                  overflow: 'auto',
                }}
                fallback={<Text type="secondary">无发布说明</Text>}
              >
                {detailRelease.body}
              </MarkdownContent>
            </div>
            <div style={{ marginTop: 16 }}>
              <Button
                type="link"
                href={detailRelease.html_url}
                target="_blank"
                style={{ padding: 0 }}
              >
                在 GitHub 上查看
              </Button>
            </div>
          </Space>
        )}
      </Drawer>

      {/* Uninstall Modal */}
      <ConfirmModal
        open={uninstallOpen}
        title="确认删除"
        danger
        content={
          <>
            <p>确定删除此版本？</p>
            {versionToUninstall && <Text type="secondary">版本: {versionToUninstall}</Text>}
            <p>
              <Text type="secondary">使用该版本部署的实例不受影响，仍正常运行。</Text>
            </p>
          </>
        }
        loading={
          versionToUninstall
            ? Boolean(operations[OPERATION_KEYS.uninstallVersion(versionToUninstall)])
            : false
        }
        onConfirm={handleUninstall}
        onCancel={() => {
          setUninstallOpen(false);
          setVersionToUninstall(null);
        }}
      />

      {/* Component Uninstall Modal */}
      <ConfirmModal
        open={componentUninstallOpen}
        title="确认卸载组件"
        danger
        content={
          <>
            <p>确定卸载此组件？卸载后需重新下载才能使用。</p>
            {componentToUninstall && (
              <Text type="secondary">组件: {componentToUninstall.display_name}</Text>
            )}
          </>
        }
        loading={
          componentToUninstall
            ? Boolean(operations[OPERATION_KEYS.uninstallComponent(componentToUninstall.id)])
            : false
        }
        onConfirm={handleComponentUninstall}
        onCancel={() => {
          setComponentUninstallOpen(false);
          setComponentToUninstall(null);
        }}
      />
    </>
  );
}
