import { Alert, Button } from 'antd';
import { getErrorMessage } from '../utils';

interface QueryStateAlertProps {
  /** True when the query failed (with or without cached data). */
  isError: boolean;
  /** True during the first load; failures during reload keep showing data. */
  isLoading: boolean;
  hasData: boolean;
  error?: unknown;
  /** Human-readable resource name, e.g. "实例状态". */
  label: string;
  onRetry: () => void;
}

/**
 * Distinguishes a failed query from a genuinely empty resource:
 * - first load fails  -> prominent alert with retry, never an "empty" hint;
 * - background refresh fails while data exists -> stale-data warning that
 *   keeps the cached data visible.
 */
export function QueryStateAlert({
  isError,
  isLoading,
  hasData,
  error,
  label,
  onRetry,
}: QueryStateAlertProps) {
  if (!isError || isLoading) return null;
  return (
    <Alert
      type="warning"
      showIcon
      style={{ marginBottom: 16 }}
      message={`${label}加载失败`}
      description={`${getErrorMessage(error) || '未知错误'}。${
        hasData ? '以下为上次成功加载的数据，可能已过期。' : ''
      }`}
      action={
        <Button size="small" onClick={onRetry}>
          重试
        </Button>
      }
    />
  );
}
