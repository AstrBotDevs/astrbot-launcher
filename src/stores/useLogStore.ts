import { create } from 'zustand';
import type { LogEntry } from '../types';

const MAX_LOGS_PER_SOURCE = 2000;

export type LogLevelFilter = 'all' | LogEntry['level'];

const LOG_LEVEL_WEIGHT: Record<LogEntry['level'], number> = {
  debug: 10,
  info: 20,
  warn: 30,
  error: 40,
};

interface LogState {
  logsBySource: Record<string, LogEntry[]>;
  addLogEntry: (entry: Omit<LogEntry, 'seq'>) => void;
  mergeLogs: (source: string, entries: Omit<LogEntry, 'seq'>[]) => void;
}

// Monotonic per-session sequence: stable React keys that survive trimming and
// merging, so rendering never reuses the wrong DOM node when the head of the
// buffer is dropped or disk history is prepended.
let nextSeq = 1;

export const useLogStore = create<LogState>((set) => ({
  logsBySource: {},

  addLogEntry: (entry) => {
    set((state) => {
      const current = state.logsBySource[entry.source] ?? [];
      const next = [...current, { ...entry, seq: nextSeq++ }];
      const trimmed =
        next.length > MAX_LOGS_PER_SOURCE ? next.slice(next.length - MAX_LOGS_PER_SOURCE) : next;

      return {
        logsBySource: {
          ...state.logsBySource,
          [entry.source]: trimmed,
        },
      };
    });
  },

  mergeLogs: (source, entries) => {
    if (entries.length === 0) return;
    set((state) => {
      const current = state.logsBySource[source] ?? [];
      // Disk and live delivery are ordered, overlapping windows. Match occurrences
      // in order so a cached prefix stays before the snapshot, even within one second.
      const merged: LogEntry[] = [];
      const keyOf = (line: Omit<LogEntry, 'seq'>) =>
        JSON.stringify([line.timestamp, line.level, line.message]);
      const positions = new Map<string, number[]>();
      for (let i = current.length - 1; i >= 0; i--) {
        const key = keyOf(current[i]);
        const indices = positions.get(key);
        if (indices) indices.push(i);
        else positions.set(key, [i]);
      }
      let cursor = 0;
      for (const line of entries) {
        const indices = positions.get(keyOf(line));
        let match = indices?.pop();
        while (match !== undefined && match < cursor) match = indices?.pop();
        if (match !== undefined) {
          merged.push(...current.slice(cursor, match + 1));
          cursor = match + 1;
        } else {
          // Disjoint windows (e.g. after reconnect), or a gap in live delivery.
          const time = Date.parse(line.timestamp);
          while (cursor < current.length && Date.parse(current[cursor].timestamp) < time) {
            merged.push(current[cursor++]);
          }
          merged.push({ ...line, seq: nextSeq++ });
        }
      }
      merged.push(...current.slice(cursor));
      return {
        logsBySource: {
          ...state.logsBySource,
          [source]: merged.slice(-MAX_LOGS_PER_SOURCE),
        },
      };
    });
  },
}));

export function filterLogs(logs: LogEntry[] = [], level: LogLevelFilter) {
  if (level === 'all') return logs;
  const threshold = LOG_LEVEL_WEIGHT[level];
  return logs.filter((entry) => LOG_LEVEL_WEIGHT[entry.level] >= threshold);
}
