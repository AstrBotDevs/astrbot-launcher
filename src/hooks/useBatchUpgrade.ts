import { create } from 'zustand';
import { setDeployment, useAppStore } from '../stores/useAppStore';
import { invalidateResources, RESOURCE_KEYS } from '../queryClient';
import { api } from '../api';
import { message } from '../antdStatic';
import { getErrorMessage, parseProcessLockingError } from '../utils';
import { enqueueInstall, enqueueUpgrade } from '../utils/opQueue';
import type { InstanceStatus } from '../types';

type Target = Pick<InstanceStatus, 'id' | 'name' | 'version'>;

interface LockCheckItem {
  instance: Target;
  detail: string;
}

export interface BatchUpgradeState {
  instances: Target[];
  latestVersion: string;
  phase: 'confirm' | 'lockCheck' | 'downloading' | 'upgrading' | 'done' | 'error';
  error?: string;
  lockCheckItems: LockCheckItem[];
  outcomes: { instance: Target; error: string | null }[];
}

export function batchRunning(phase: BatchUpgradeState['phase']) {
  return phase === 'lockCheck' || phase === 'downloading' || phase === 'upgrading';
}

interface BatchUpgradeStore {
  state: BatchUpgradeState | null;
  open: (instances: Target[], latestVersion: string) => void;
  start: () => Promise<void>;
  close: () => void;
}

// Keep the blocking dialog mounted across route changes, including browser Back.
export const useBatchUpgrade = create<BatchUpgradeStore>((set, get) => {
  const setState = (state: BatchUpgradeState | null) => set({ state });
  function open(instances: Target[], latestVersion: string) {
    if (get().state) return;
    if (!instances.length || !latestVersion) return;
    setState({
      instances: instances.map(({ id, name, version }) => ({ id, name, version })),
      latestVersion,
      phase: 'confirm',
      lockCheckItems: [],
      outcomes: [],
    });
  }

  async function start() {
    const { state } = get();
    if (!state || state.phase !== 'confirm') return;
    const { instances } = state;
    if (instances.some(({ id }) => useAppStore.getState().deployments.has(id))) {
      message.warning('有实例正在部署，请稍后重试');
      return;
    }
    setState({ ...state, phase: 'lockCheck' });
    const outcomes: BatchUpgradeState['outcomes'] = [];
    for (const { id } of instances) setDeployment(id, '等待更新');
    let result: BatchUpgradeState;
    try {
      result = await runBatch(state, outcomes);
    } catch (error) {
      result = { ...state, phase: 'error', error: getErrorMessage(error) || '更新失败', outcomes };
    } finally {
      for (const { id } of instances.slice(outcomes.length)) setDeployment(id);
      void invalidateResources([
        RESOURCE_KEYS.instances,
        RESOURCE_KEYS.versions,
        RESOURCE_KEYS.backups,
      ]);
    }
    setState(result);
  }

  async function runBatch(
    state: BatchUpgradeState,
    outcomes: BatchUpgradeState['outcomes']
  ): Promise<BatchUpgradeState> {
    const { instances, latestVersion } = state;
    if (!state.lockCheckItems.length) {
      const lockCheckItems: LockCheckItem[] = [];
      for (const instance of instances) {
        try {
          setDeployment(instance.id, '检查文件锁');
          await api.checkLock({ target: 'instance_upgrade', instanceId: instance.id });
          setDeployment(instance.id, '等待更新');
        } catch (error) {
          const lockError = parseProcessLockingError(error);
          if (!lockError) {
            throw error;
          }
          if (!lockError.canContinue) {
            throw new Error(`实例 ${instance.name} 被锁定：${lockError.detail}`);
          }
          // Only reachable when the check itself failed (`canContinue`); a
          // completed check that found lockers throws above, so no process
          // list exists to carry here.
          lockCheckItems.push({ instance, detail: lockError.detail });
        }
      }

      if (lockCheckItems.length > 0) {
        return { ...state, lockCheckItems };
      }
    }

    const batch = { ...state, lockCheckItems: [] };
    setState({ ...batch, phase: 'downloading' });
    const versions = await api.listVersions();
    if (!versions.includes(latestVersion)) {
      for (const { id } of instances) setDeployment(id, '下载版本');
      await enqueueInstall(latestVersion, () => api.installVersion(latestVersion));
    }
    for (const { id } of instances) setDeployment(id, '等待更新');
    for (const instance of instances) {
      setState({ ...batch, phase: 'upgrading', outcomes: [...outcomes] });
      try {
        await enqueueUpgrade(instance.id, () => {
          setDeployment(instance.id, '正在升级');
          return api.updateInstance(instance.id, { version: latestVersion });
        });
        outcomes.push({ instance, error: null });
      } catch (error) {
        outcomes.push({ instance, error: getErrorMessage(error) || '更新失败' });
      } finally {
        setDeployment(instance.id);
      }
    }
    return { ...batch, phase: 'done', outcomes };
  }

  return {
    state: null,
    open,
    start,
    close() {
      const { state } = get();
      if (state && !batchRunning(state.phase)) setState(null);
    },
  };
});
