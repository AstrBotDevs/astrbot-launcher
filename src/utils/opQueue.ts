type Task<T> = () => Promise<T>;

function createQueue() {
  let tail = Promise.resolve();
  return <T>(task: Task<T>) => {
    const run = tail.then(task);
    tail = run.then(
      () => {},
      () => {}
    );
    return run;
  };
}

const installs = createQueue();
const downloads = new Map<string, Promise<void>>();

export function enqueueInstall(tag: string, task: Task<void>): Promise<void> {
  const existing = downloads.get(tag);
  if (existing) return existing;
  const run = installs(task).finally(() => {
    downloads.delete(tag);
  });
  downloads.set(tag, run);
  return run;
}

// Per-instance ordering tails for upgrade/edit submissions: tasks for the
// same instance execute in request order, even after a rejection. The
// backend per-instance lock is the real authority — these only coalesce the
// frontend's own rapid submissions, without serializing unrelated instances.
// Entries are dropped once idle so removed instances do not accumulate state.
const upgradeTails = new Map<string, Promise<unknown>>();

export function enqueueUpgrade<T>(instanceId: string, task: Task<T>): Promise<T> {
  const tail = upgradeTails.get(instanceId) ?? Promise.resolve();
  const run = tail.then(task);
  const settled = run.then(
    () => {},
    () => {}
  );
  upgradeTails.set(instanceId, settled);
  void settled.then(() => {
    if (upgradeTails.get(instanceId) === settled) upgradeTails.delete(instanceId);
  });
  return run;
}
