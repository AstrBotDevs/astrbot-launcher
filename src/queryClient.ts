import { QueryClient } from '@tanstack/react-query';

/**
 * Single query cache for launcher state.
 *
 * Correctness never depends on event delivery: operations invalidate the
 * keys explicitly, queries refetch on page visit (staleTime 0 for low-
 * frequency resources) or on a bounded interval (instances, gated by the
 * window-activity store), and the manual refresh button force-invalidates
 * everything as the escape hatch.
 */
export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      refetchOnWindowFocus: false,
      retry: 1,
    },
  },
});

/** Polling cadence for the shared instance/daemon snapshot. */
export const INSTANCE_POLL_INTERVAL_MS = 5_000;
/** Faster cadence while a start/stop/restart transition is in flight. */
export const INSTANCE_TRANSITION_POLL_INTERVAL_MS = 1_200;

/** Query keys for launcher-owned state (everything except remote releases). */
export const RESOURCE_KEYS = {
  /**
   * One key backs BOTH the daemon health and the per-instance rows: the
   * backend returns them from a single `list_instances` probe, so every
   * consumer of either view subscribes here and pays one IPC round-trip.
   */
  instances: ['instances'] as const,
  versions: ['versions'] as const,
  backups: ['backups'] as const,
  components: ['components'] as const,
  config: ['config'] as const,
  dataDir: ['dataDir'] as const,
};

/**
 * Remote GitHub releases live outside `RESOURCE_KEYS` on purpose: they are
 * not launcher state, so the bulk invalidation helpers below never touch
 * them, and every page shares ONE cached query instead of fetching per mount.
 */
export const RELEASES_QUERY_KEY = ['releases'] as const;

/** A query-key prefix identifying one launcher-state resource. */
export type ResourceKey = (typeof RESOURCE_KEYS)[keyof typeof RESOURCE_KEYS];

const LAUNCHER_STATE_KEYS: ReadonlyArray<ResourceKey> = Object.values(RESOURCE_KEYS);

/**
 * Invalidate only the given launcher-state resources, leaving every other
 * query (and remote-data queries such as GitHub releases) untouched.
 */
export function invalidateResources(
  keys: ReadonlyArray<ResourceKey>,
  throwOnError = false
): Promise<void> {
  return queryClient.invalidateQueries(
    {
      predicate: (query) =>
        keys.some(
          (key) =>
            query.queryKey.length >= key.length &&
            key.every((part, index) => query.queryKey[index] === part)
        ),
    },
    { throwOnError }
  );
}

/**
 * Invalidate every launcher-state resource (NOT remote-data queries such as
 * GitHub releases). Used by the per-page refresh button — the "force sync
 * everything" escape hatch — and by the window-activity store when the
 * window comes back from hidden/minimized/tray.
 */
export function invalidateLauncherState(): Promise<void> {
  return invalidateResources(LAUNCHER_STATE_KEYS);
}
