import { create } from 'zustand';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { invalidateLauncherState } from '../queryClient';

/**
 * Window-activity gate for polling.
 *
 * Browser `visibilitychange` alone cannot cover a desktop shell: the Tauri
 * window can be minimized to the taskbar or hidden to the tray while the
 * webview itself stays "visible". Both signals must agree before polls run.
 *
 * The store starts `true` and is reconciled on every focus/blur, minimize/
 * restore, show/hide, and DOM visibility change. Restoring focus force-
 * invalidates launcher state so the first paint after any suspension is
 * authoritative, not stale-then-catch-up.
 */
interface WindowActivityState {
  active: boolean;
  setActive: (active: boolean) => void;
}

export const useWindowActive = create<WindowActivityState>((set, get) => ({
  active: true,
  setActive: (active) => {
    const was = get().active;
    if (was === active) return;
    set({ active });
    if (active) {
      // Back from hidden/minimized/tray: drop every cached resource so the
      // next render re-queries the backend once instead of painting stale
      // data and then refetching.
      void invalidateLauncherState();
    }
  },
}));

let listenersStarted = false;

/** Wire DOM + Tauri window signals into the store. Idempotent. */
export function initWindowActivityListeners() {
  if (listenersStarted) return;
  listenersStarted = true;

  const reconcile = () => {
    const domVisible = document.visibilityState === 'visible';
    void getCurrentWindow()
      .isVisible()
      .then((winVisible) => {
        useWindowActive.getState().setActive(domVisible && winVisible);
      })
      .catch(() => {
        // Window API unavailable (e.g. unit tests) — fall back to DOM only.
        useWindowActive.getState().setActive(domVisible);
      });
  };

  document.addEventListener('visibilitychange', reconcile);
  window.addEventListener('focus', reconcile);
  window.addEventListener('blur', reconcile);

  const win = getCurrentWindow();
  void win.onFocusChanged(({ payload: focused }) => {
    useWindowActive.getState().setActive(focused && document.visibilityState === 'visible');
  });
  void win.onResized(() => {
    // Restore from minimize does not always fire focus on Windows; a resize
    // back to a non-minimized size is the reliable signal there.
    void win.isMinimized().then((minimized) => {
      if (!minimized) reconcile();
    });
  });
}
