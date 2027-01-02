import { useBatchUpgrade } from '../hooks/useBatchUpgrade';
import { withDeployment } from '../stores/useAppStore';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { Alert, Modal, Select, Space, Typography } from 'antd';
import { api } from '../api';
import { useInstances } from '../hooks/useResources';
import { queryClient, RESOURCE_KEYS } from '../queryClient';
import { handleApiError } from '../utils';

type InstallTarget = NonNullable<Awaited<ReturnType<typeof api.takePluginInstallRequest>>>;

const refreshInstances = () => queryClient.invalidateQueries({ queryKey: RESOURCE_KEYS.instances });

export function PluginInstallRequest() {
  const navigate = useNavigate();
  const batchOpen = useBatchUpgrade((s) => s.state !== null);
  const [target, setTarget] = useState<InstallTarget | null>(null);
  // Cache-only observer: the app-level snapshot already polls; this modal
  // only needs fresh rows after its own invalidation.
  const { data: instances = [] } = useInstances(target !== null, { refetchInterval: false });
  const [instanceId, setInstanceId] = useState<string>();
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const deferredRequest = useRef<InstallTarget | null>(null);

  const loadRequest = useCallback(async () => {
    if (busyRef.current) return;
    try {
      const request = deferredRequest.current ?? (await api.takePluginInstallRequest());
      deferredRequest.current = null;
      if (!request) return;
      if (busyRef.current) {
        deferredRequest.current = request;
        return;
      }
      setTarget(request);
      setInstanceId(undefined);
      await refreshInstances();
    } catch (error) {
      handleApiError(error);
    }
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    void listen('plugin-install-request', () => {
      void loadRequest();
    })
      .then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        unlisten = stop;
        void loadRequest();
      })
      .catch(handleApiError);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [loadRequest]);

  const selected = instances.find((instance) => instance.id === instanceId);
  const available = (instance: (typeof instances)[number]) =>
    instance.dashboard_enabled && (instance.state === 'running' || instance.state === 'stopped');

  const openInstance = async () => {
    if (!target || !selected || !available(selected) || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      // `available()` already confirmed the row state from the freshly
      // fetched snapshot; a running instance needs no extra liveness probe
      // before navigation (the WebUI page handles a stale row itself).
      if (selected.state === 'stopped')
        await withDeployment(selected.id, '正在启动', () => api.startInstance(selected.id));
      const query = new window.URLSearchParams({ market_plugin_id: target.market_plugin_id });
      if (target.registry_url) query.set('registry_url', target.registry_url);
      navigate(`/webui/${encodeURIComponent(selected.id)}?${query}`);
      setTarget(null);
    } catch (error) {
      handleApiError(error);
    } finally {
      busyRef.current = false;
      setBusy(false);
      void refreshInstances();
      void loadRequest();
    }
  };

  return (
    <Modal
      title="安装 AstrBot 插件"
      open={target !== null && !busy && !batchOpen}
      onCancel={() => {
        if (!busyRef.current) {
          setTarget(null);
          // Requests are queued backend-side; move on to the next one.
          void loadRequest();
        }
      }}
      onOk={() => {
        void openInstance();
      }}
      okText={selected?.state === 'stopped' ? '启动并继续' : '继续'}
      cancelText="取消"
      maskClosable={!busy}
      okButtonProps={{ disabled: !selected || !available(selected) }}
    >
      <Space orientation="vertical" size="middle" style={{ width: '100%' }}>
        <Typography.Text>选择要安装此插件的实例：</Typography.Text>
        <Typography.Text strong>{target?.market_plugin_id}</Typography.Text>
        {target?.registry_url && (
          <Typography.Text type="secondary" style={{ overflowWrap: 'anywhere' }}>
            {target.registry_url}
          </Typography.Text>
        )}
        <Select
          aria-label="目标实例"
          placeholder="选择实例"
          style={{ width: '100%' }}
          value={instanceId}
          onChange={setInstanceId}
          options={instances.map((instance) => ({
            value: instance.id,
            label: `${instance.name} · ${instance.version} · ${instance.state === 'running' ? '运行中' : instance.state === 'stopped' ? '已停止' : '操作中'}${instance.dashboard_enabled ? '' : ' · WebUI 已禁用'}`,
            disabled: !available(instance),
          }))}
        />
        <Alert
          type="info"
          description="继续后将在所选实例的 WebUI 中确认安装。此功能需要 AstrBot v4.30.0 或以上版本。"
        />
      </Space>
    </Modal>
  );
}
