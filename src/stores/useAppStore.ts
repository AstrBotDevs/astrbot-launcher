import { create } from 'zustand';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { DownloadProgress, LogEntry } from '../types';
import { DOWNLOAD_CLEAR_DELAY_MS } from '../constants';
import { useLogStore } from './useLogStore';

/**
 * UI-ephemeral state only. Domain data (instances/versions/backups/
 * components/config/dataDir) lives in react-query caches (see
 * hooks/useResources.ts); this store holds in-flight
 * operation flags, and realtime progress payloads that have no persistent
 * form. There are deliberately NO listeners for domain invalidation here:
 * operations invalidate the affected query keys directly (see
 * useOperationRunner), and polling covers external (CLI-side) changes.
 */
interface AppState {
  // Operations loading map
  operations: Record<string, number>;

  // Deploy state
  deployments: ReadonlyMap<string, string>;

  // Download progress
  downloadProgress: Record<string, DownloadProgress>;

  // Actions
  startOperation: (key: string) => void;
  finishOperation: (key: string) => void;
  clearDownloadProgress: (id: string) => void;
}

export const useAppStore = create<AppState>((set) => {
  return {
    operations: {},
    deployments: new Map(),
    downloadProgress: {},

    startOperation: (key) =>
      set(({ operations }) => ({
        operations: { ...operations, [key]: (operations[key] ?? 0) + 1 },
      })),
    finishOperation: (key) =>
      set(({ operations }) => {
        if (!operations[key]) return {};
        const next = { ...operations };
        if (--next[key] === 0) delete next[key];
        return { operations: next };
      }),

    clearDownloadProgress: (id: string) => {
      set((state) => {
        const next = { ...state.downloadProgress };
        delete next[id];
        return { downloadProgress: next };
      });
    },
  };
});

// A command can fail without a terminal event, or emit "done" before restarting.
// The command promise owns the row for its entire lifetime.
export function setDeployment(id: string, label?: string) {
  useAppStore.setState((state) => {
    const { deployments } = state;
    if (deployments.get(id) === label) return state;
    const next = new Map(deployments);
    if (label) next.set(id, label);
    else next.delete(id);
    return { deployments: next };
  });
}

export async function withDeployment<T>(id: string, label: string, task: () => Promise<T>) {
  if (useAppStore.getState().deployments.has(id)) throw new Error('该实例正在部署中');
  setDeployment(id, label);
  try {
    return await task();
  } finally {
    setDeployment(id);
  }
}

// Event listener management (module-level, outside React).
// Only REALTIME payloads cross this bridge: download progress and log
// entries. Domain-state "hint" events were removed — the backend no longer
// emits them, operations invalidate their own keys, and the instance
// snapshot polls. Deploy-step progress is intentionally not forwarded:
// the shell shows a single busy label for the whole operation.
let unlistenFns: UnlistenFn[] = [];
let listenersInitialized = false;
let listenersInitPromise: Promise<void> | null = null;
const downloadClearTimers = new Map<string, ReturnType<typeof setTimeout>>();
function clearDownloadProgressTimer(id: string) {
  const timer = downloadClearTimers.get(id);
  if (timer) {
    clearTimeout(timer);
    downloadClearTimers.delete(id);
  }
}

function scheduleDownloadProgressClear(id: string) {
  clearDownloadProgressTimer(id);
  const timer = setTimeout(() => {
    useAppStore.setState((state) => {
      const current = state.downloadProgress[id];
      if (!current || (current.step !== 'done' && current.step !== 'error')) {
        return state;
      }
      const next = { ...state.downloadProgress };
      delete next[id];
      return { downloadProgress: next };
    });
    downloadClearTimers.delete(id);
  }, DOWNLOAD_CLEAR_DELAY_MS);
  downloadClearTimers.set(id, timer);
}

export async function initEventListeners() {
  if (listenersInitialized) return;
  if (listenersInitPromise) return listenersInitPromise;

  listenersInitPromise = (async () => {
    const localUnlistenFns: UnlistenFn[] = [];

    try {
      const unlistenDownload = await listen<DownloadProgress>('download-progress', (event) => {
        const progress = event.payload;
        useAppStore.setState((state) => ({
          downloadProgress: { ...state.downloadProgress, [progress.id]: progress },
        }));

        if (progress.step === 'done' || progress.step === 'error') {
          scheduleDownloadProgressClear(progress.id);
        } else {
          clearDownloadProgressTimer(progress.id);
        }
      });
      localUnlistenFns.push(unlistenDownload);

      const unlistenLogEntry = await listen<Omit<LogEntry, 'seq'>>('log-entry', (event) => {
        useLogStore.getState().addLogEntry(event.payload);
      });
      localUnlistenFns.push(unlistenLogEntry);

      unlistenFns = localUnlistenFns;
      listenersInitialized = true;
    } catch (error) {
      for (const unlisten of localUnlistenFns) {
        unlisten();
      }
      unlistenFns = [];
      listenersInitialized = false;
      throw error;
    } finally {
      listenersInitPromise = null;
    }
  })();

  return listenersInitPromise;
}

export function cleanupEventListeners() {
  for (const fn of unlistenFns) {
    fn();
  }
  for (const timer of downloadClearTimers.values()) {
    clearTimeout(timer);
  }
  downloadClearTimers.clear();
  unlistenFns = [];
  listenersInitialized = false;
}
