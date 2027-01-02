import { useEffect, useMemo, useRef, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import { Card, Empty, Select, Flex, Layout, Typography } from 'antd';
import Ansi from 'ansi-to-react';
import { PageHeader } from '../components/PageHeader';
import { api } from '../api';
import { filterLogs, useLogStore, type LogLevelFilter } from '../stores';
import { useInstances } from '../hooks/useResources';
import { message } from '../antdStatic';

const { Content } = Layout;

type LogLevel = Exclude<LogLevelFilter, 'all'>;

const levelOptions: { label: string; value: LogLevel }[] = [
  { label: 'Debug', value: 'debug' },
  { label: 'Info', value: 'info' },
  { label: 'Warn', value: 'warn' },
  { label: 'Error', value: 'error' },
];

export default function Logs() {
  const [searchParams] = useSearchParams();
  const { data: instances = [] } = useInstances();
  const mergeLogs = useLogStore((s) => s.mergeLogs);

  const [source, setSource] = useState<string>(() => {
    return searchParams.get('source') ?? 'system';
  });
  const [level, setLevel] = useState<LogLevel>('info');
  const containerRef = useRef<HTMLElement>(null);
  const shouldAutoScroll = useRef(true);

  const sourceOptions = useMemo(() => {
    const opts = instances.map((i) => ({ value: i.id, label: i.name }));
    return [{ value: 'system', label: '系统' }, ...opts];
  }, [instances]);

  const effectiveSource = sourceOptions.some((o) => o.value === source) ? source : 'system';
  const entries = useLogStore((s) => s.logsBySource[effectiveSource]);
  const logs = useMemo(() => filterLogs(entries, level), [entries, level]);

  const handleScroll = () => {
    const el = containerRef.current;
    if (!el) return;
    shouldAutoScroll.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  };

  useEffect(() => {
    const el = containerRef.current;
    if (!el || !shouldAutoScroll.current) return;
    el.scrollTop = el.scrollHeight;
  }, [logs]);

  useEffect(() => {
    shouldAutoScroll.current = true;
  }, [source, level]);

  useEffect(() => {
    if (effectiveSource === 'system') return;
    let cancelled = false;
    api
      .getInstanceLogs(effectiveSource, 500)
      .then((lines) => {
        if (cancelled || lines.length === 0) return;
        mergeLogs(effectiveSource, lines);
      })
      .catch((error: unknown) => {
        // A missing log file on a never-started instance is normal; anything
        // else (permissions, corrupt reads) must be visible.
        const text = String(error);
        if (
          !text.includes('No such file') &&
          !text.includes('not found') &&
          !text.includes('系统找不到')
        ) {
          message.warning('读取历史日志失败，仅显示实时日志');
        }
      });
    return () => {
      cancelled = true;
    };
  }, [effectiveSource, mergeLogs]);

  return (
    <Flex vertical style={{ height: '100%' }}>
      <PageHeader title="日志" />

      <Flex align="center" gap={8} style={{ marginBottom: 12 }}>
        <Typography.Text type="secondary">来源</Typography.Text>
        <Select
          style={{ width: 200 }}
          value={effectiveSource}
          options={sourceOptions}
          onChange={setSource}
        />
        <Typography.Text type="secondary">级别</Typography.Text>
        <Select style={{ width: 120 }} value={level} options={levelOptions} onChange={setLevel} />
      </Flex>

      <Card
        size="small"
        styles={{
          body: {
            padding: 0,
            height: '100%',
            display: 'flex',
            flexDirection: 'column',
            minHeight: 0,
          },
        }}
        style={{ flex: 1, display: 'flex', flexDirection: 'column', minHeight: 0 }}
      >
        {logs.length === 0 ? (
          <Flex flex={1} align="center" justify="center">
            <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description="暂无日志" />
          </Flex>
        ) : (
          <Content
            ref={containerRef}
            onScroll={handleScroll}
            style={{
              flex: 1,
              overflowY: 'auto',
              padding: '8px 12px',
              background: '#1a1a2e',
              color: '#d4d4d4',
              borderRadius: 'inherit',
              fontFamily:
                'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace',
              fontSize: 12,
              lineHeight: 1.6,
              whiteSpace: 'pre-wrap',
              wordBreak: 'break-word',
            }}
          >
            <Flex vertical gap={0}>
              {logs.map((entry) => (
                <div key={entry.seq}>
                  <Ansi>{entry.message}</Ansi>
                </div>
              ))}
            </Flex>
          </Content>
        )}
      </Card>
    </Flex>
  );
}
