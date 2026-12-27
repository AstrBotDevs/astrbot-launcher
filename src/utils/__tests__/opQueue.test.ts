import { expect, it, vi } from 'vitest';
import { enqueueInstall, enqueueUpgrade } from '../opQueue';

it('executes different edits for the same instance in order, even after a rejection', async () => {
  const calls: string[] = [];
  const first = enqueueUpgrade('bot', async () => {
    await Promise.resolve();
    calls.push('first');
    throw new Error('failed');
  });
  const next = enqueueUpgrade('bot', async () => {
    calls.push('second');
    return { plan: 'metadata_only', applies_on_next_start: true };
  });
  await expect(first).rejects.toThrow('failed');
  await expect(next).resolves.toEqual({ plan: 'metadata_only', applies_on_next_start: true });
  expect(calls).toEqual(['first', 'second']);
});

it('does not serialize upgrades of different instances', async () => {
  const order: string[] = [];
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const slow = enqueueUpgrade('a', async () => {
    order.push('a-start');
    await gate;
    order.push('a-end');
  });
  const fast = enqueueUpgrade('b', async () => {
    order.push('b');
  });
  // The unrelated instance's upgrade runs without waiting for 'a'.
  await fast;
  expect(order).toEqual(['a-start', 'b']);
  release();
  await slow;
  expect(order).toEqual(['a-start', 'b', 'a-end']);
});

it('shares only in-flight installs of the same version', async () => {
  const task = vi.fn(async () => {});
  await Promise.all([enqueueInstall('v1', task), enqueueInstall('v1', task)]);
  expect(task).toHaveBeenCalledTimes(1);
  await enqueueInstall('v1', task);
  expect(task).toHaveBeenCalledTimes(2);
});
