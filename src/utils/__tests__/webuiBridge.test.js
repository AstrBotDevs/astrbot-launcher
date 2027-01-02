import { afterEach, expect, it, vi } from 'vitest';

const prefix = '__astrbot_launcher__:';
afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

async function loadBridge(payload) {
  const frame = {
    location: { hostname: 'localhost' },
    name: prefix + JSON.stringify(payload),
    parent: { postMessage: vi.fn() },
    addEventListener: vi.fn(),
  };
  vi.stubGlobal('window', frame);
  vi.stubGlobal('localStorage', { setItem: vi.fn(), removeItem: vi.fn() });
  await import('../../../src-tauri/src/webui_bridge.js');
  return frame;
}

it('uses the production bridge to seed credentials and keeps only the managed flag on reload', async () => {
  const frame = await loadBridge({ desktopManaged: true, token: 'test-token', username: 'demo' });
  expect(globalThis.localStorage.setItem).toHaveBeenCalledWith('token', 'test-token');
  expect(globalThis.localStorage.setItem).toHaveBeenCalledWith('user', 'demo');
  expect(JSON.parse(frame.name.slice(prefix.length))).toEqual({ desktopManaged: true });
  const reply = frame.astrbotDesktop.restartBackend();
  const [request] = frame.parent.postMessage.mock.calls[0];
  expect(request.action).toBe('restart');
  const [, receive] = frame.addEventListener.mock.calls[0];
  const data = { type: 'astrbot-launcher:response', id: request.id };
  receive({ source: {}, data: { ...data, result: { ok: false } } });
  receive({ source: frame.parent, data: { ...data, result: { ok: true } } });
  await expect(reply).resolves.toEqual({ ok: true });
});

it('leaves manual login alone when desktop mode is disabled', async () => {
  const frame = await loadBridge({ desktopManaged: false });
  expect(frame.name).toBe('');
  expect(frame.astrbotDesktop).toBeUndefined();
  expect(globalThis.localStorage.setItem).not.toHaveBeenCalled();
});
