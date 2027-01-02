import { create } from 'zustand';
import { check, type Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { api } from '../api';

type CheckResult = 'found' | 'latest' | 'error';

interface UpdateState {
  releaseNotes: string;
  releaseNotesReady: boolean;
  checking: boolean;
  /** Update package downloaded and verified; safe to enter the install phase. */
  downloaded: boolean;
  installing: boolean;
  pendingUpdate: Update | null;
  checkForUpdate: () => Promise<CheckResult>;
  /** Download (or reuse) the package without touching running services. */
  downloadUpdate: () => Promise<boolean>;
  installUpdate: () => Promise<boolean>;
}

// Async results belong to the exact candidate, even when versions match.
export const useUpdateStore = create<UpdateState>((set, get) => ({
  releaseNotes: '',
  releaseNotesReady: false,
  checking: false,
  downloaded: false,
  installing: false,
  pendingUpdate: null,

  checkForUpdate: async () => {
    if (get().checking) return get().pendingUpdate ? 'found' : 'latest';
    set({ checking: true });
    try {
      const update = await check();
      if (update) {
        const candidateVersion = update.version;
        set({
          releaseNotes: update.body ?? '',
          releaseNotesReady: false,
          downloaded: false,
          pendingUpdate: update,
        });
        // Fetch full release notes via backend (respects proxy/mainland
        // acceleration). Apply only when this version is still the candidate:
        // a newer check() may have landed while we were in flight.
        api
          .fetchLauncherReleaseNotes(candidateVersion)
          .then((body) => {
            if (body && get().pendingUpdate === update) {
              set({ releaseNotes: body });
            }
          })
          .catch((err: unknown) => {
            console.error('Failed to fetch full release notes:', err);
          })
          .finally(() => {
            if (get().pendingUpdate === update) {
              set({ releaseNotesReady: true });
            }
          });
        return 'found';
      } else {
        set({
          releaseNotes: '',
          releaseNotesReady: false,
          downloaded: false,
          pendingUpdate: null,
        });
        return 'latest';
      }
    } catch (e) {
      set({ releaseNotes: '', releaseNotesReady: false, downloaded: false, pendingUpdate: null });
      console.error('Update check failed:', e);
      return 'error';
    } finally {
      set({ checking: false });
    }
  },

  downloadUpdate: async () => {
    const { pendingUpdate, downloaded } = get();
    if (!pendingUpdate) return false;
    // `downloaded` is only meaningful for the CURRENT pendingUpdate object.
    if (downloaded) return true;
    try {
      // Plain download failure must never stop running instances: nothing
      // daemon-related has happened yet at this point.
      await pendingUpdate.download();
      if (get().pendingUpdate !== pendingUpdate) {
        // A newer check() replaced the candidate mid-download; the flag we
        // are about to set would wrongly mark the NEW version as fetched.
        return false;
      }
      set({ downloaded: true });
      return true;
    } catch (e) {
      console.error('Update download failed:', e);
      return false;
    }
  },

  installUpdate: async () => {
    if (get().installing) return false;
    const { pendingUpdate, downloaded } = get();
    if (!pendingUpdate) return false;
    let prepared = false;
    set({ installing: true });
    try {
      // The package is already downloaded and verified by now. Only entering
      // this phase stops the background daemon (and briefly interrupts
      // managed instances); a download error therefore never reaches here.
      if (!downloaded) {
        await pendingUpdate.download();
        if (get().pendingUpdate !== pendingUpdate) {
          return false;
        }
        set({ downloaded: true });
      }
      await api.prepareForUpdate();
      prepared = true;
      await pendingUpdate.install();
      await relaunch();
      return true;
    } catch (e) {
      console.error('Update install failed:', e);
      if (!prepared) return false;
      // The daemon was stopped in preparation for the install. Bring it back
      // (and let it restore instances per the user's preference) so the app
      // is not left with background services silently down.
      try {
        await api.recoverDaemonAfterUpdate();
      } catch (recoverError) {
        console.error('Failed to recover daemon after update failure:', recoverError);
      }
      return false;
    } finally {
      set({ installing: false });
    }
  },
}));
