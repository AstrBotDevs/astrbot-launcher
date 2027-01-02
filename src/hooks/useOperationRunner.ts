import { useCallback } from 'react';
import { handleApiError } from '../utils';
import { message } from '../antdStatic';
import { useAppStore } from '../stores';
import { invalidateResources, type ResourceKey } from '../queryClient';

export const SKIP_OPERATION = Symbol('skip-operation');

type SkipOperation = typeof SKIP_OPERATION;

interface RunOperationOptions<T> {
  key?: string;
  task: () => Promise<T | SkipOperation>;
  /**
   * Resources to invalidate after the operation succeeds. Required so every
   * mutation states its blast radius explicitly — the old "refresh
   * everything" default made unrelated pages pay for one page's mutation.
   * Pass [] to skip refreshing.
   */
  invalidate: ReadonlyArray<ResourceKey>;
  onSuccess?: (result: T) => void | Promise<void>;
  onError?: (error: unknown) => void | Promise<void>;
}

/**
 * Shared operation pipeline:
 * start loading state -> task -> success callback -> invalidate queries ->
 * finish loading state.
 *
 * The operation result and the view refresh are reported separately: once
 * the task succeeds the operation IS successful — a subsequent refresh
 * failure only means the view is stale, and is surfaced as a warning
 * instead of masquerading as an operation failure.
 */
export function useOperationRunner() {
  const startOperation = useAppStore((s) => s.startOperation);
  const finishOperation = useAppStore((s) => s.finishOperation);

  const runOperation = useCallback(
    async <T>({
      key,
      task,
      invalidate,
      onSuccess,
      onError,
    }: RunOperationOptions<T>): Promise<boolean> => {
      if (key) startOperation(key);
      try {
        const result = await task();
        if (result === SKIP_OPERATION) {
          return false;
        }

        if (onSuccess) {
          await onSuccess(result);
        }

        if (invalidate.length) {
          try {
            await invalidateResources(invalidate, true);
          } catch {
            message.warning('操作已完成，但状态刷新失败，请手动刷新');
          }
        }
        return true;
      } catch (error) {
        if (onError) {
          await onError(error);
        } else {
          handleApiError(error);
        }
        return false;
      } finally {
        if (key) finishOperation(key);
      }
    },
    [startOperation, finishOperation]
  );

  return { runOperation };
}
