import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Update } from '@tauri-apps/plugin-updater';

// Mock the updater plugin so each test controls exactly what check() resolves
// to and when, plus spies on the download/install/relaunch lifecycle.
const { checkMock, downloadMock, installMock, relaunchMock, fetchNotesMock, prepareMock } =
  vi.hoisted(() => ({
    checkMock: vi.fn(),
    downloadMock: vi.fn(),
    installMock: vi.fn(),
    relaunchMock: vi.fn(),
    fetchNotesMock: vi.fn(),
    prepareMock: vi.fn(),
  }));

vi.mock('@tauri-apps/plugin-updater', () => ({
  check: checkMock,
}));

vi.mock('@tauri-apps/plugin-process', () => ({
  relaunch: relaunchMock,
}));

vi.mock('../../api', () => ({
  api: {
    fetchLauncherReleaseNotes: fetchNotesMock,
    prepareForUpdate: prepareMock,
    recoverDaemonAfterUpdate: vi.fn().mockResolvedValue(undefined),
  },
}));

import { useUpdateStore } from '../useUpdateStore';

function fakeUpdate(version: string): Update {
  return {
    version,
    body: `notes-${version}`,
    date: '2026-01-01',
    download: downloadMock,
    install: installMock,
  } as unknown as Update;
}

function resetStore() {
  useUpdateStore.setState({
    releaseNotes: '',
    releaseNotesReady: false,
    checking: false,
    downloaded: false,
    installing: false,
    pendingUpdate: null,
  });
}

describe('useUpdateStore race guards', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetStore();
    fetchNotesMock.mockResolvedValue(null);
    prepareMock.mockResolvedValue(undefined);
  });

  it('clears the downloaded package and notes on a failed check', async () => {
    useUpdateStore.setState({
      pendingUpdate: fakeUpdate('1'),
      downloaded: true,
      releaseNotesReady: true,
    });
    checkMock.mockRejectedValueOnce(new Error('offline'));
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      expect(await useUpdateStore.getState().checkForUpdate()).toBe('error');
      expect(useUpdateStore.getState()).toMatchObject({
        pendingUpdate: null,
        downloaded: false,
        releaseNotesReady: false,
        releaseNotes: '',
      });
    } finally {
      log.mockRestore();
    }
  });

  it('a download finishing after the candidate moved on does not set downloaded', async () => {
    const v1 = fakeUpdate('1.0.0');
    const v2 = fakeUpdate('2.0.0');
    checkMock.mockResolvedValueOnce(v1).mockResolvedValueOnce(v2);

    await useUpdateStore.getState().checkForUpdate();
    expect(useUpdateStore.getState().pendingUpdate?.version).toBe('1.0.0');

    // The v1 download starts, then a periodic check replaces the candidate
    // with v2 while the v1 download is still in flight.
    let resolveDownload: (() => void) | null = null;
    downloadMock.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          resolveDownload = resolve;
        })
    );
    const downloading = useUpdateStore.getState().downloadUpdate();

    await useUpdateStore.getState().checkForUpdate();
    expect(useUpdateStore.getState().pendingUpdate?.version).toBe('2.0.0');
    expect(useUpdateStore.getState().downloaded).toBe(false);

    // The late v1 download finally resolves; the store must NOT flip the
    // flag, because `downloaded` belongs to the CURRENT candidate only.
    resolveDownload!();
    const ok = await downloading;
    expect(ok).toBe(false);
    expect(useUpdateStore.getState().downloaded).toBe(false);

    // Downloading the CURRENT candidate works and sets the flag exactly once.
    downloadMock.mockResolvedValueOnce(undefined);
    const okFresh = await useUpdateStore.getState().downloadUpdate();
    expect(okFresh).toBe(true);
    expect(useUpdateStore.getState().downloaded).toBe(true);
  });

  it('stale release notes never overwrite the current candidate notes', async () => {
    const v1 = fakeUpdate('1.0.0');
    const v2 = fakeUpdate('2.0.0');
    checkMock.mockResolvedValueOnce(v1).mockResolvedValueOnce(v2);

    let resolveStaleNotes: ((body: string | null) => void) | null = null;
    fetchNotesMock
      .mockImplementationOnce(
        () =>
          new Promise<string | null>((resolve) => {
            resolveStaleNotes = resolve;
          })
      )
      .mockResolvedValueOnce('full-notes-2.0.0');

    await useUpdateStore.getState().checkForUpdate();
    expect(useUpdateStore.getState().pendingUpdate?.version).toBe('1.0.0');

    await useUpdateStore.getState().checkForUpdate();
    expect(useUpdateStore.getState().pendingUpdate?.version).toBe('2.0.0');

    // Late notes for 1.0.0 arrive AFTER 2.0.0 is the candidate.
    resolveStaleNotes!('stale-notes-1.0.0');
    await Promise.resolve();
    await Promise.resolve();
    expect(useUpdateStore.getState().releaseNotes).toBe('full-notes-2.0.0');
  });

  it('a download failure never reaches the daemon-preparation phase', async () => {
    const update = fakeUpdate('1.0.0');
    checkMock.mockResolvedValue(update);
    downloadMock.mockRejectedValue(new Error('network down'));

    await useUpdateStore.getState().checkForUpdate();
    const ok = await useUpdateStore.getState().downloadUpdate();
    expect(ok).toBe(false);

    expect(prepareMock).not.toHaveBeenCalled();
    expect(installMock).not.toHaveBeenCalled();
  });

  it('concurrent install clicks are rejected by the installing guard', async () => {
    const update = fakeUpdate('1.0.0');
    checkMock.mockResolvedValue(update);
    downloadMock.mockResolvedValue(undefined);
    installMock.mockResolvedValue(undefined);
    relaunchMock.mockResolvedValue(undefined);

    await useUpdateStore.getState().checkForUpdate();

    // Both calls start in the same synchronous tick; the store's guard must
    // let exactly one of them through.
    const first = useUpdateStore.getState().installUpdate();
    const second = useUpdateStore.getState().installUpdate();
    const [r1, r2] = await Promise.all([first, second]);

    expect(installMock).toHaveBeenCalledTimes(1);
    expect(prepareMock).toHaveBeenCalledTimes(1);
    expect([r1, r2].filter(Boolean)).toHaveLength(1);
  });
});
