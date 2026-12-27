import { beforeEach, describe, expect, it } from 'vitest';
import { filterLogs, useLogStore } from '../useLogStore';

const entry = (overrides: Partial<Omit<import('../../types').LogEntry, 'seq'>> = {}) => ({
  source: 'inst-1',
  timestamp: '2026-01-01T00:00:00Z',
  level: 'info' as const,
  message: 'hello',
  ...overrides,
});

describe('useLogStore', () => {
  beforeEach(() => {
    useLogStore.setState({ logsBySource: {} });
  });

  it('assigns strictly increasing unique seq values for React keys', () => {
    const { addLogEntry } = useLogStore.getState();
    addLogEntry(entry({ message: 'a' }));
    addLogEntry(entry({ message: 'b' }));

    const logs = useLogStore.getState().logsBySource['inst-1'];
    expect(logs).toHaveLength(2);
    expect(logs[1].seq).toBeGreaterThan(logs[0].seq);

    // Another source keeps receiving fresh seqs — no cross-source collision.
    addLogEntry(entry({ source: 'inst-2', message: 'c' }));
    const other = useLogStore.getState().logsBySource['inst-2'];
    expect(other[0].seq).toBeGreaterThan(logs[1].seq);
  });

  it('merges disk history without duplicating lines replayed live', () => {
    const { addLogEntry, mergeLogs } = useLogStore.getState();
    // Live replay already delivered L2 (and a newer L3 that is not on disk).
    addLogEntry(entry({ message: 'L2', timestamp: 't2' }));
    addLogEntry(entry({ message: 'L3', timestamp: 't3' }));

    // Disk snapshot contains L1 + L2 (overlap).
    mergeLogs('inst-1', [
      entry({ message: 'L1', timestamp: 't1' }),
      entry({ message: 'L2', timestamp: 't2' }),
    ]);

    const logs = useLogStore.getState().logsBySource['inst-1'];
    expect(logs.map((l) => l.message)).toEqual(['L1', 'L2', 'L3']);
  });

  it('keeps the newest 2000 rows in order when disk overlaps a full cache', () => {
    const { mergeLogs } = useLogStore.getState();
    const rows = Array.from({ length: 2001 }, (_, i) => entry({ message: String(i + 1) }));
    mergeLogs('inst-1', rows.slice(0, 2000));
    const cached = useLogStore.getState().logsBySource['inst-1'];
    mergeLogs('inst-1', rows.slice(-500));
    const result = useLogStore.getState().logsBySource['inst-1'];
    expect(result.map((l) => l.message)).toEqual(rows.slice(1).map((l) => l.message));
    expect(result[1998].seq).toBe(cached[1999].seq);
  });

  it('places a disjoint disk window between older and newer live rows', () => {
    const { addLogEntry, mergeLogs } = useLogStore.getState();
    const row = (n: number) =>
      entry({ message: String(n), timestamp: new Date(n * 1000).toISOString() });
    addLogEntry(row(1));
    addLogEntry(row(4));
    mergeLogs('inst-1', [row(2), row(3)]);
    expect(useLogStore.getState().logsBySource['inst-1'].map((l) => l.message)).toEqual([
      '1',
      '2',
      '3',
      '4',
    ]);
  });

  it('mergeLogs keeps duplicate occurrences when multiplicities differ', () => {
    const { addLogEntry, mergeLogs } = useLogStore.getState();
    // The same line legitimately appears twice live ("retrying..." etc.).
    addLogEntry(entry({ message: 'same', timestamp: 't1' }));
    addLogEntry(entry({ message: 'same', timestamp: 't1' }));

    mergeLogs('inst-1', [entry({ message: 'same', timestamp: 't1' })]);

    const logs = useLogStore.getState().logsBySource['inst-1'];
    // Disk copy + the one live copy not accounted for by the disk snapshot.
    expect(logs.filter((l) => l.message === 'same')).toHaveLength(2);
  });

  it('filterLogs applies the severity threshold', () => {
    const { addLogEntry } = useLogStore.getState();
    addLogEntry(entry({ level: 'debug', message: 'd' }));
    addLogEntry(entry({ level: 'info', message: 'i' }));
    addLogEntry(entry({ level: 'error', message: 'e' }));

    const all = filterLogs(useLogStore.getState().logsBySource['inst-1'], 'all');
    expect(all.map((l) => l.message)).toEqual(['d', 'i', 'e']);

    const errorsOnly = filterLogs(useLogStore.getState().logsBySource['inst-1'], 'error');
    expect(errorsOnly.map((l) => l.message)).toEqual(['e']);
  });
});
