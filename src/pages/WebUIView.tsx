import { withDeployment } from '../stores/useAppStore';
import { useState, useEffect, useRef, useCallback, useEffectEvent, type ComponentRef } from 'react';
import { useParams, useNavigate, useSearchParams } from 'react-router-dom';
import { Button, Spin, Typography, theme } from 'antd';
import { ArrowLeftOutlined } from '@ant-design/icons';
import { api } from '../api';
import { useInstances } from '../hooks/useResources';
import { handleApiError, getErrorMessage } from '../utils';
import type { WebuiSession } from '../types';

// Must stay in sync with src-tauri/src/webui_bridge.js
const FRAME_NAME_PREFIX = '__astrbot_launcher__:';
const REQUEST_TYPE = 'astrbot-launcher:request';
const RESPONSE_TYPE = 'astrbot-launcher:response';

interface BridgeRequest {
  type: typeof REQUEST_TYPE;
  id: string;
  action: string;
}

// Subset of the DOM MessageEvent that we rely on.
interface BridgeMessageEvent {
  source: unknown;
  origin: string;
  data: unknown;
}

function isBridgeRequest(data: unknown): data is BridgeRequest {
  return (
    typeof data === 'object' &&
    data !== null &&
    (data as { type?: unknown }).type === REQUEST_TYPE &&
    typeof (data as { id?: unknown }).id === 'string'
  );
}

function buildFrameName(session: WebuiSession): string {
  return (
    FRAME_NAME_PREFIX +
    JSON.stringify({
      desktopManaged: session.desktop_managed,
      token: session.token ?? undefined,
      username: session.username ?? undefined,
    })
  );
}

export default function WebUIView() {
  const { instanceId } = useParams<{ instanceId: string }>();
  return <InstanceWebUIView key={instanceId} instanceId={instanceId} />;
}

function InstanceWebUIView({ instanceId }: { instanceId: string | undefined }) {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const { token } = theme.useToken();
  const [session, setSession] = useState<WebuiSession | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const [frameKey, setFrameKey] = useState(0);
  const frameRef = useRef<ComponentRef<'iframe'> | null>(null);
  const mountedRef = useRef(true);
  // React state renders the overlay; the ref also blocks a second message before render.
  const restartPending = useRef(false);
  const lastSeenPidRef = useRef<number | null>(null);
  const { data: instances = [], isLoading: instancesLoading, refetch } = useInstances();
  const instanceStatus = instanceId ? instances.find((i) => i.id === instanceId) : undefined;

  const isStopped = instanceStatus?.state === 'stopped';
  const activeSession = isStopped ? null : session;
  const loading =
    Boolean(instanceId) && !activeSession && !loadFailed && (instancesLoading || !isStopped);
  const displayedSession = useEffectEvent(() => activeSession);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Initial load and external restarts share one session exchange. A PID can
  // be reused, and a self-restart may change only the PID within the same run.
  const statusState = instanceStatus?.state ?? null;
  const statusRunId = instanceStatus?.run_id ?? null;
  const statusPid = instanceStatus?.pid ?? null;
  const statusPort = instanceStatus?.port ?? 0;

  useEffect(() => {
    if (!instanceId || statusState === 'stopped') {
      lastSeenPidRef.current = null;
      return;
    }
    if (instancesLoading || statusState === 'starting' || statusState === 'stopping') return;
    if (restartPending.current || restarting) return;
    const displayed = displayedSession();
    if (
      displayed &&
      displayed.port === statusPort &&
      displayed.run_id === statusRunId &&
      lastSeenPidRef.current === statusPid
    ) {
      return;
    }
    let cancelled = false;
    api
      .getInstanceWebuiSession(instanceId)
      .then((next) => {
        if (cancelled || restartPending.current) return;
        setLoadFailed(false);
        const prev = displayedSession();
        lastSeenPidRef.current = statusPid;
        if (
          prev &&
          (prev.port !== next.port || prev.run_id !== next.run_id || prev.token !== next.token)
        ) {
          setFrameKey((k) => k + 1);
        }
        setSession(next);
      })
      .catch((error: unknown) => {
        if (cancelled || restartPending.current || displayedSession()) return;
        handleApiError(error);
        setLoadFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, [instanceId, instancesLoading, statusState, statusRunId, statusPid, statusPort, restarting]);

  const restartInstance = useCallback(async (): Promise<{ ok: boolean; reason: string | null }> => {
    if (!instanceId) return { ok: false, reason: 'missing instance id' };
    if (restartPending.current) return { ok: false, reason: 'restart already in progress' };
    restartPending.current = true;
    setRestarting(true);
    try {
      await withDeployment(instanceId, '正在重启', () => api.restartInstance(instanceId));
      if (!mountedRef.current) return { ok: true, reason: null };
      // Refresh the cached PID alongside the new session so the next poll
      // does not exchange credentials a second time for the same run.
      const [next, snapshot] = await Promise.all([
        api.getInstanceWebuiSession(instanceId),
        refetch(),
      ]);
      if (mountedRef.current) {
        const row = snapshot.data?.instances.find((i) => i.id === instanceId);
        lastSeenPidRef.current = row?.run_id === next.run_id ? (row?.pid ?? null) : null;
        setLoadFailed(false);
        setSession(next);
        setFrameKey((k) => k + 1);
      }
      return { ok: true, reason: null };
    } catch (e) {
      if (mountedRef.current) handleApiError(e);
      return { ok: false, reason: getErrorMessage(e) || 'restart failed' };
    } finally {
      restartPending.current = false;
      if (mountedRef.current) setRestarting(false);
    }
  }, [instanceId, refetch]);

  // The embedded WebUI asks the launcher to restart the instance (see webui_bridge.js).
  useEffect(() => {
    const onMessage = (event: BridgeMessageEvent) => {
      const frameWindow = frameRef.current?.contentWindow;
      if (!frameWindow || !activeSession || event.source !== frameWindow) return;
      if (event.origin !== `http://localhost:${activeSession.port}`) return;
      if (!isBridgeRequest(event.data)) return;

      const { id, action } = event.data;
      const respond = (result: { ok: boolean; reason: string | null }) => {
        try {
          frameWindow.postMessage({ type: RESPONSE_TYPE, id, result }, event.origin);
        } catch {
          // The frame may already have been replaced.
        }
      };

      if (action === 'restart') {
        void restartInstance().then(respond);
      } else {
        respond({ ok: false, reason: `unsupported action: ${action}` });
      }
    };

    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [activeSession, restartInstance]);

  if (loading) {
    return (
      <div
        style={{
          display: 'flex',
          justifyContent: 'center',
          alignItems: 'center',
          height: '100%',
        }}
      >
        <Spin size="large" />
      </div>
    );
  }

  if (!instanceId || !activeSession) {
    return (
      <div style={{ padding: 24 }}>
        <Button icon={<ArrowLeftOutlined />} onClick={() => navigate('/')}>
          返回
        </Button>
        <Typography.Text
          type="secondary"
          style={{ display: 'block', textAlign: 'center', marginTop: 48 }}
        >
          {instanceStatus?.state === 'stopped'
            ? '实例未运行，请先在面板中启动实例'
            : '无法获取实例端口'}
        </Typography.Text>
      </div>
    );
  }

  const origin = `http://localhost:${activeSession.port}`;

  const installParams = new window.URLSearchParams();
  const pluginId = searchParams.get('market_plugin_id');
  if (pluginId) {
    installParams.set('market_plugin_id', pluginId);
    const registry = searchParams.get('registry_url');
    if (registry) installParams.set('registry_url', registry);
  }
  const installHash = pluginId ? `/#/extension/plugins?${installParams}` : '';

  return (
    <div
      style={{
        height: '100%',
        display: 'flex',
        flexDirection: 'column',
        minHeight: 0,
        position: 'relative',
      }}
    >
      <div
        style={{
          height: 40,
          display: 'flex',
          alignItems: 'center',
          padding: '0 12px',
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
          background: token.colorBgContainer,
          gap: 8,
          flexShrink: 0,
        }}
      >
        <Button type="text" size="small" icon={<ArrowLeftOutlined />} onClick={() => navigate('/')}>
          返回
        </Button>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {origin}
        </Typography.Text>
      </div>
      <iframe
        ref={frameRef}
        key={`${instanceId}-${activeSession.port}-${frameKey}`}
        src={`${origin}${installHash}`}
        name={buildFrameName(activeSession)}
        style={{
          flex: 1,
          minHeight: 0,
          border: 'none',
          width: '100%',
        }}
        title="AstrBot WebUI"
        allow="clipboard-write; microphone; autoplay"
      />
      {restarting && (
        <div
          style={{
            position: 'absolute',
            top: 40,
            right: 0,
            bottom: 0,
            left: 0,
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
            justifyContent: 'center',
            alignItems: 'center',
            background: token.colorBgMask,
            zIndex: 10,
          }}
        >
          <Spin size="large" />
          <Typography.Text>正在重启实例...</Typography.Text>
        </div>
      )}
    </div>
  );
}
