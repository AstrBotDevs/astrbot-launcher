import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import { Table } from 'antd';
import type { InstanceStatus } from '../../types';
import { buildDashboardColumns } from '../dashboardColumns';

const row: InstanceStatus = {
  id: 'bot',
  name: 'Demo',
  version: 'v1',
  state: 'stopped',
  busy: false,
  pending_auto_backup: false,
  port: 6185,
  configured_port: 6185,
  configured_host: 'localhost',
  dashboard_enabled: true,
  check_update_enabled: false,
};

function renderRow(deployments: Map<string, string>, dataRow: InstanceStatus = row) {
  const columns = buildDashboardColumns({
    deployments,
    instanceUpdateMap: {},
    latestVersion: null,
    operations: {},
    dataReady: true,
    deleteOpen: false,
    onStart: vi.fn(),
    onStop: vi.fn(),
    onRestart: vi.fn(),
    onOpen: vi.fn(),
    onOpenCoreFolder: vi.fn(),
    onEdit: vi.fn(),
    onDelete: vi.fn(),
    onViewLogs: vi.fn(),
    onUpgrade: vi.fn(),
  });
  return renderToStaticMarkup(
    <Table rowKey="id" columns={columns} dataSource={[dataRow]} pagination={false} />
  );
}

it('renders only the current stage tag and keeps logs available while deploying', () => {
  const html = renderRow(new Map([['bot', '安装依赖']]));
  expect(html).toMatch(/<span[^>]*ant-tag[^>]*>安装依赖<\/span>/);
  expect(html).not.toMatch(/ant-progress|progressbar|ant-modal|已停止/);
  const buttons = html.match(/<button[^>]*>/g) ?? [];
  expect(buttons.find((b) => b.includes('aria-label="启动"'))).toContain('disabled');
  expect(buttons.find((b) => b.includes('aria-label="查看日志"'))).not.toContain('disabled');
});

it('leaves a different instance available with its actual runtime tag', () => {
  const html = renderRow(new Map([['another', '安装依赖']]));
  expect(html).toContain('已停止');
  expect(html).not.toContain('安装依赖');
  expect(html.match(/<button[^>]*aria-label="启动"[^>]*>/)?.[0]).not.toContain('disabled');
});

it('promotes busy to a first-class status tag instead of a side badge', () => {
  const html = renderRow(new Map(), { ...row, busy: true });
  expect(html).toContain('使用中');
  expect(html).not.toContain('已停止');
  expect(html).not.toMatch(/ant-badge-status-processing/);
});

it('lets a pending auto-backup from an interrupted upgrade take over the tag', () => {
  const html = renderRow(new Map(), { ...row, pending_auto_backup: true });
  expect(html).toContain('升级中断');
  expect(html).not.toContain('已停止');
  const htmlBusy = renderRow(new Map(), { ...row, busy: true, pending_auto_backup: true });
  expect(htmlBusy).toContain('升级中断');
});
