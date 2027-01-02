import { useEffect, useState } from 'react';
import { Alert, Modal, Space, Typography } from 'antd';
import { api } from '../api';
import type { LauncherImportReport } from '../types';
import { handleApiError } from '../utils';

// Take-once backend slot shared across React StrictMode's dev remount so the
// first effect pass cannot consume and discard the one-time report.
let reportRequest: Promise<LauncherImportReport | null> | null = null;

function fetchImportReport(): Promise<LauncherImportReport | null> {
  reportRequest ??= api.takeLauncherImportReport();
  return reportRequest;
}

export function LauncherImportNotice() {
  const [report, setReport] = useState<LauncherImportReport | null>(null);

  useEffect(() => {
    let cancelled = false;
    fetchImportReport()
      .then((next) => {
        if (!cancelled && next) setReport(next);
      })
      .catch(handleApiError);
    return () => {
      cancelled = true;
    };
  }, []);

  if (!report) return null;

  const failed = report.status === 'failed';

  return (
    <Modal
      title={failed ? '旧版数据读取失败（原文件已保留）' : '旧版数据迁移完成'}
      open
      onOk={() => setReport(null)}
      okText="我知道了"
      cancelButtonProps={{ style: { display: 'none' } }}
      closable={false}
      maskClosable={false}
      width={560}
    >
      <Space orientation="vertical" size="middle" style={{ width: '100%' }}>
        <Typography.Text>
          {failed
            ? '检测到旧版启动器数据，但读取失败，未做任何更改；原始文件保持原样，可尝试更新启动器版本后重试。'
            : `已从旧版启动器导入 ${report.instances_imported} 个实例、${report.versions_imported} 个版本和 ${report.backups_found} 个备份。实例 ID、端口、虚拟环境与原数据目录均已保留。`}
        </Typography.Text>

        <Alert
          type="info"
          showIcon
          title="运行行为与旧版不同"
          description="实例现由独立的后台守护进程管理：关闭或退出本启动器后，运行中的实例会继续在后台运行，托盘菜单中的「停止所有实例并退出」可用于退出前一并停止。前台模式（astr run）启动的实例不受守护进程管理，需在其终端中自行停止。"
        />

        {report.corrupted_backups.length > 0 && (
          <Alert
            type="info"
            showIcon
            title={`${report.corrupted_backups.length} 个损坏的备份文件仍可在备份页查看和删除`}
            description={report.corrupted_backups.join('、')}
          />
        )}

        {report.warnings.length > 0 && (
          <Alert
            type="info"
            showIcon
            title="迁移提示"
            description={
              <ul style={{ margin: 0, paddingLeft: 18 }}>
                {report.warnings.map((warning, index) => (
                  <li key={index}>{warning}</li>
                ))}
              </ul>
            }
          />
        )}
      </Space>
    </Modal>
  );
}
