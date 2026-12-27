import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// Capture Tauri event handlers so tests can dispatch fake backend events
// without a running shell.
const handlers = new Map<string, (event: { payload: unknown }) => void>();

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return () => handlers.delete(name);
  }),
}));

import { queryClient } from '../../queryClient';
import {
  cleanupEventListeners,
  initEventListeners,
  useAppStore,
  withDeployment,
} from '../useAppStore';

describe('useAppStore', () => {
  afterEach(() => {
    cleanupEventListeners();
    queryClient.clear();
    vi.useRealTimers();
  });

  beforeEach(async () => {
    vi.useFakeTimers();
    useAppStore.setState({ deployments: new Map(), operations: {}, downloadProgress: {} });
    await initEventListeners();
  });

  it('ignores unknown hint-style events instead of crashing', () => {
    // Backend no longer emits invalidation hints or deploy-step progress;
    // listeners must not exist for them, and unknown events must be inert.
    expect(handlers.has('daemon-health-changed')).toBe(false);
    expect(handlers.has('instance-runtime')).toBe(false);
    expect(handlers.has('manifest-changed')).toBe(false);
    expect(handlers.has('config-changed')).toBe(false);
    expect(handlers.has('backups-changed')).toBe(false);
    expect(handlers.has('components-changed')).toBe(false);
    expect(handlers.has('deploy-progress')).toBe(false);
  });

  it('keeps each instance deployment isolated until its command settles', async () => {
    let finish!: () => void;
    const first = withDeployment(
      'inst-1',
      '正在启动',
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        })
    );
    await withDeployment('inst-2', '正在升级', async () => {
      expect(useAppStore.getState().deployments.get('inst-1')).toBe('正在启动');
      expect(useAppStore.getState().deployments.get('inst-2')).toBe('正在升级');
    });
    expect([...useAppStore.getState().deployments.keys()]).toEqual(['inst-1']);
    finish();
    await first;
    expect(useAppStore.getState().deployments.size).toBe(0);
  });

  it('clears a rejected command without a terminal event and allows retry', async () => {
    await expect(
      withDeployment('inst-1', '正在启动', async () => {
        throw new Error('failed');
      })
    ).rejects.toThrow('failed');
    expect(useAppStore.getState().deployments.size).toBe(0);
    await withDeployment('inst-1', '正在启动', async () => {
      await expect(withDeployment('inst-1', '重复启动', async () => {})).rejects.toThrow();
      expect(useAppStore.getState().deployments.get('inst-1')).toBe('正在启动');
    });
  });

  it('tracks concurrent operations with ref-counting', () => {
    const { startOperation, finishOperation } = useAppStore.getState();
    startOperation('op');
    startOperation('op');
    expect(useAppStore.getState().operations['op']).toBe(2);

    finishOperation('op');
    expect(useAppStore.getState().operations['op']).toBe(1);

    finishOperation('op');
    expect(useAppStore.getState().operations['op']).toBeUndefined();
  });
});
