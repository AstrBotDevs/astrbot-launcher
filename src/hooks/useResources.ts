import { useEffect, useMemo, useState } from 'react';
import { useQuery, type Query } from '@tanstack/react-query';
import { api } from '../api';
import { INSTANCE_POLL_INTERVAL_MS, RELEASES_QUERY_KEY, RESOURCE_KEYS } from '../queryClient';
import { useWindowActive } from '../stores/useWindowActive';
import type { GitHubRelease, InstanceListSnapshot, InstanceStatus } from '../types';

/**
 * Per-resource query hooks. Components subscribe to exactly the resources
 * they render; operations invalidate the keys, react-query dedupes and
 * refetches.
 *
 * `list_instances` returns `{ daemon, instances }` from ONE authenticated
 * daemon probe per cycle, so the health banner and the per-instance rows
 * never double-probe the socket.
 *
 * Refresh cadence (section 四 of the refactor spec):
 * - instances: 5 s while visible; ~1.2 s while any instance is starting or
 *   stopping (start/stop/restart settle much faster than 5 s);
 * - every other resource: page-enter only (operations invalidate
 *   explicitly);
 * - all polling pauses when the window is hidden, minimized, or in the tray.
 */
type RefetchIntervalOption =
  number | false | ((query: Query<InstanceListSnapshot, Error>) => number | false | undefined);

export function useInstanceSnapshot(options?: {
  enabled?: boolean;
  refetchInterval?: RefetchIntervalOption;
}) {
  const active = useWindowActive((s) => s.active);
  return useQuery({
    queryKey: RESOURCE_KEYS.instances,
    queryFn: api.listInstances,
    enabled: options?.enabled,
    // The snapshot IS the freshest truth we have; refetching on every mount
    // would double-probe when several components mount together.
    staleTime: INSTANCE_POLL_INTERVAL_MS,
    refetchInterval: active ? (options?.refetchInterval ?? INSTANCE_POLL_INTERVAL_MS) : false,
    refetchIntervalInBackground: false,
  });
}

export function useInstances(
  enabled = true,
  options?: { refetchInterval?: RefetchIntervalOption }
) {
  const snapshot = useInstanceSnapshot({ enabled, refetchInterval: options?.refetchInterval });
  const data = snapshot.data?.instances;
  return {
    ...snapshot,
    data,
  };
}

export function useVersions() {
  return useQuery({ queryKey: RESOURCE_KEYS.versions, queryFn: api.listVersions });
}

export function useBackups() {
  return useQuery({ queryKey: RESOURCE_KEYS.backups, queryFn: api.listBackups });
}

export function useComponents() {
  return useQuery({ queryKey: RESOURCE_KEYS.components, queryFn: api.getComponents });
}

export function useConfig() {
  return useQuery({ queryKey: RESOURCE_KEYS.config, queryFn: api.getConfig });
}

export function useDataDir() {
  return useQuery({ queryKey: RESOURCE_KEYS.dataDir, queryFn: api.getDataDir });
}

/**
 * Remote GitHub releases, shared by every page (Dashboard modals and update
 * hints, Versions list). One query backs them all — react-query dedupes
 * simultaneous mounts and caches across page switches, so no page ever
 * double-fetches what another page already loaded.
 */
export function useReleases() {
  return useQuery({
    queryKey: RELEASES_QUERY_KEY,
    queryFn: () => api.fetchReleases(),
    // Remote data: tolerate staleness briefly so rapid page switches do not
    // hammer the GitHub API; explicit refetch still goes through the backend
    // cache-bypass path.
    staleTime: 60_000,
  });
}

/**
 * Tag of the newest stable (non-prerelease) release, or null while the
 * releases are unknown, absent, or the caller disables update checks.
 */
export function useLatestStableVersion(releases: GitHubRelease[] | undefined): string | null {
  return useMemo(() => releases?.find((r) => !r.prerelease)?.tag_name ?? null, [releases]);
}

/**
 * Per-instance "a newer stable release exists" hint map.
 *
 * The comparison inputs are `latestVersion` plus `(id, check_update_enabled,
 * version)` per row, so a JSON content signature gates the effect: the 5 s
 * snapshot poll hands us a new `instances` array identity every cycle, but
 * rows whose comparison inputs are unchanged keep the same signature and
 * never retrigger the async backend semver comparisons; a `latestVersion`
 * change alters the signature immediately, so the previous map stops being
 * returned the moment it no longer applies. Version comparison stays
 * backend-owned (the single semver authority); this hook only derives the map.
 */
export function useInstanceUpdateMap(
  instances: InstanceStatus[],
  latestVersion: string | null,
  enabled: boolean
): Record<string, boolean> {
  // The resolved map records which signature produced it; a map is returned
  // only while it belongs to the current signature, so a signature change
  // never flashes comparison results for inputs that no longer apply.
  const [resolved, setResolved] = useState<{
    signature: string;
    map: Record<string, boolean>;
  } | null>(null);
  const signature = useMemo(
    () =>
      enabled && latestVersion
        ? JSON.stringify([
            latestVersion,
            instances.map((i) => [i.id, i.check_update_enabled, i.version]),
          ])
        : '',
    [enabled, latestVersion, instances]
  );

  useEffect(() => {
    if (!signature || !latestVersion) return;
    let cancelled = false;
    const [, rows] = JSON.parse(signature) as [string, [string, boolean, string][]];
    void Promise.all(
      rows.map(async ([id, checkUpdateEnabled, version]) => {
        if (!checkUpdateEnabled) return [id, false] as const;
        const cmp = await api.compareVersions(latestVersion, version);
        return [id, cmp > 0] as const;
      })
    )
      .then((entries) => {
        if (!cancelled) setResolved({ signature, map: Object.fromEntries(entries) });
      })
      .catch(() => {
        // Hints only: a failed comparison keeps the previous map.
      });
    return () => {
      cancelled = true;
    };
  }, [signature, latestVersion]);

  return resolved && resolved.signature === signature ? resolved.map : {};
}
