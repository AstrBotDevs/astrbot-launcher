import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import { DaemonStatusIndicator } from '../DaemonStatusIndicator';

it('renders nothing while the first snapshot is still loading', () => {
  const html = renderToStaticMarkup(<DaemonStatusIndicator daemon={undefined} />);
  expect(html).toBe('');
});

it('shows a green badge when the daemon is healthy', () => {
  const html = renderToStaticMarkup(<DaemonStatusIndicator daemon={{ health: 'healthy' }} />);
  expect(html).toContain('守护进程在线');
  expect(html).toContain('ant-badge-status-success');
});

it('shows a plain badge when the daemon is offline (a legal state)', () => {
  const html = renderToStaticMarkup(<DaemonStatusIndicator daemon={{ health: 'offline' }} />);
  expect(html).toContain('守护进程未运行');
  expect(html).toContain('ant-badge-status-default');
  expect(html).not.toContain('ant-badge-status-error');
});

it('shows an error badge when the daemon is unhealthy', () => {
  const html = renderToStaticMarkup(
    <DaemonStatusIndicator daemon={{ health: 'unhealthy', health_reason: 'ping timeout' }} />
  );
  expect(html).toContain('守护进程异常');
  expect(html).toContain('ant-badge-status-error');
});

it('outranks unhealthy health with a transition badge while the daemon restarts', () => {
  const html = renderToStaticMarkup(
    <DaemonStatusIndicator daemon={{ health: 'offline', transition: 'restarting' }} />
  );
  expect(html).toContain('守护进程正在重启');
  expect(html).toContain('ant-badge-status-processing');
  expect(html).not.toContain('ant-badge-status-error');
});

it('shows the stopping transition badge', () => {
  const html = renderToStaticMarkup(
    <DaemonStatusIndicator daemon={{ health: 'offline', transition: 'stopping' }} />
  );
  expect(html).toContain('守护进程正在停止');
  expect(html).toContain('ant-badge-status-processing');
});
