import { beforeEach, expect, it, vi } from 'vitest';
import { api } from '../../api';
import { useAppStore } from '../../stores/useAppStore';
import { useBatchUpgrade } from '../useBatchUpgrade';

vi.mock('../../api', () => ({
  api: {
    checkLock: vi.fn(),
    listVersions: vi.fn(async () => []),
    installVersion: vi.fn(),
    updateInstance: vi.fn(),
  },
}));
vi.mock('../../antdStatic', () => ({ message: { warning: vi.fn(), success: vi.fn() } }));
vi.mock('../../utils', () => ({ getErrorMessage: (e: Error) => e.message }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => vi.fn() }));

beforeEach(() => {
  vi.clearAllMocks();
  useBatchUpgrade.setState({ state: null });
});

it('keeps the confirmed targets, changes only the version and continues after a failure', async () => {
  const rows = [
    { id: 'a', name: 'first', version: 'v1', configured_port: 8000 },
    { id: 'b', name: 'second', version: 'v1', configured_port: 8001 },
  ];
  useBatchUpgrade.getState().open(rows, 'v2');
  rows[0].name = 'renamed';
  rows.pop();
  vi.mocked(api.updateInstance).mockRejectedValueOnce(new Error('busy'));
  const batch = useBatchUpgrade.getState().start();
  useBatchUpgrade.getState().close();
  expect(useBatchUpgrade.getState().state?.phase).toBe('lockCheck');
  expect(useAppStore.getState().deployments.get('a')).toBe('检查文件锁');
  expect(useAppStore.getState().deployments.get('b')).toBe('等待更新');
  await batch;
  expect(useAppStore.getState().deployments.size).toBe(0);

  expect(api.installVersion).toHaveBeenCalledWith('v2');
  expect(vi.mocked(api.updateInstance).mock.calls).toEqual([
    ['a', { version: 'v2' }],
    ['b', { version: 'v2' }],
  ]);
  expect(useBatchUpgrade.getState().state).toMatchObject({
    phase: 'done',
    outcomes: [
      { instance: { name: 'first' }, error: 'busy' },
      { instance: { name: 'second' }, error: null },
    ],
  });
  useBatchUpgrade.getState().close();
  expect(useBatchUpgrade.getState().state).toBeNull();
});

it('blocks dismissal and duplicate starts throughout download and upgrade', async () => {
  const batch = useBatchUpgrade.getState();
  batch.open([{ id: 'a', name: 'first', version: 'v1' }], 'v2');
  const phases: string[] = [];
  vi.mocked(api.installVersion).mockImplementationOnce(async () => {
    batch.close();
    phases.push(useBatchUpgrade.getState().state?.phase ?? 'closed');
  });
  vi.mocked(api.updateInstance).mockImplementationOnce(async () => {
    batch.close();
    phases.push(useBatchUpgrade.getState().state?.phase ?? 'closed');
    return { plan: 'version_change', applies_on_next_start: false };
  });
  await Promise.all([batch.start(), batch.start()]);
  expect(phases).toEqual(['downloading', 'upgrading']);
  expect(api.updateInstance).toHaveBeenCalledTimes(1);
  expect(useBatchUpgrade.getState().state?.phase).toBe('done');
  batch.close();
  expect(useBatchUpgrade.getState().state).toBeNull();
});

it('allows dismissal and clears all waiting rows after a failed download', async () => {
  const batch = useBatchUpgrade.getState();
  batch.open([{ id: 'a', name: 'first', version: 'v1' }], 'v2');
  vi.mocked(api.installVersion).mockRejectedValueOnce(new Error('offline'));
  await batch.start();
  expect(api.updateInstance).not.toHaveBeenCalled();
  expect(useAppStore.getState().deployments.size).toBe(0);
  expect(useBatchUpgrade.getState().state).toMatchObject({ phase: 'error', error: 'offline' });
  batch.close();
  expect(useBatchUpgrade.getState().state).toBeNull();
});
