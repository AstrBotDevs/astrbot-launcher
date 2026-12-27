import { Card, Form, Select, Switch } from 'antd';
import type { AppConfig, ThemePreference } from '../../types';

interface GeneralSettingsCardProps {
  config: AppConfig | null;
  autostart: boolean;
  daemonAutostartSaving: boolean;
  mainlandAccelerationSaving: boolean;
  lockCheckExtensionWhitelistSaving: boolean;
  themePreferenceSaving: boolean;
  autostartMinimizeToTraySaving: boolean;
  onCloseToTrayChange: (value: string) => void;
  onCheckInstanceUpdateChange: (checked: boolean) => void;
  onPersistInstanceStateChange: (checked: boolean) => void;
  onAutostartChange: (checked: boolean) => void;
  onAutostartMinimizeToTrayChange: (checked: boolean) => void;
  onDaemonAutostartChange: (checked: boolean) => void;
  onMainlandAccelerationChange: (checked: boolean) => void;
  onLockCheckExtensionWhitelistChange: (checked: boolean) => void;
  onThemePreferenceChange: (value: ThemePreference) => void;
}

export function GeneralSettingsCard({
  config,
  autostart,
  daemonAutostartSaving,
  mainlandAccelerationSaving,
  lockCheckExtensionWhitelistSaving,
  themePreferenceSaving,
  autostartMinimizeToTraySaving,
  onCloseToTrayChange,
  onCheckInstanceUpdateChange,
  onPersistInstanceStateChange,
  onAutostartChange,
  onAutostartMinimizeToTrayChange,
  onDaemonAutostartChange,
  onMainlandAccelerationChange,
  onLockCheckExtensionWhitelistChange,
  onThemePreferenceChange,
}: GeneralSettingsCardProps) {
  return (
    <Card title="通用" size="small" style={{ marginBottom: 16 }}>
      <Form layout="vertical">
        <Form.Item label="外观主题" extra="选择界面使用浅色、深色，或跟随系统设置">
          <Select<ThemePreference>
            value={config?.theme_preference ?? 'system'}
            onChange={onThemePreferenceChange}
            loading={themePreferenceSaving}
            disabled={themePreferenceSaving}
            options={[
              { label: '跟随系统', value: 'system' },
              { label: '浅色', value: 'light' },
              { label: '深色', value: 'dark' },
            ]}
            style={{ width: 200 }}
          />
        </Form.Item>
        <Form.Item
          label="关闭窗口时"
          extra="关闭窗口不会停止实例：最小化到托盘可随时唤回窗口；直接退出后实例由后台守护进程继续运行"
        >
          <Select
            value={config?.close_to_tray ? 'tray' : 'exit'}
            onChange={onCloseToTrayChange}
            options={[
              { label: '最小化到系统托盘', value: 'tray' },
              { label: '退出启动器（实例继续在后台运行）', value: 'exit' },
            ]}
            style={{ width: 280 }}
          />
        </Form.Item>
        <Form.Item label="实例版本更新检查" extra="启用后在面板中提示可用的版本更新">
          <Switch
            checked={config?.check_instance_update ?? true}
            onChange={onCheckInstanceUpdateChange}
          />
        </Form.Item>
        <Form.Item
          label="守护进程启动时自动恢复实例"
          extra="开启后，守护进程下次启动时会恢复上次退出前运行的托管实例。单独退出启动器不会停止这些实例。"
        >
          <Switch
            checked={config?.persist_instance_state ?? true}
            onChange={onPersistInstanceStateChange}
          />
        </Form.Item>
        <Form.Item label="启动器开机启动" extra="开启后系统启动时自动运行 AstrBot Launcher">
          <Switch checked={autostart} onChange={onAutostartChange} />
        </Form.Item>
        <Form.Item
          label="自启动后最小化到托盘"
          extra="开启后通过开机自启动启动时不显示主窗口，直接在系统托盘后台运行"
        >
          <Switch
            checked={config?.autostart_minimize_to_tray ?? false}
            onChange={onAutostartMinimizeToTrayChange}
            disabled={!autostart}
            loading={autostartMinimizeToTraySaving}
          />
        </Form.Item>
        <Form.Item
          label="守护进程开机启动"
          extra="登录系统后在后台启动守护进程，不打开窗口。是否恢复实例由上方的自动恢复设置决定。"
        >
          <Switch
            checked={config?.daemon_autostart ?? false}
            onChange={onDaemonAutostartChange}
            loading={daemonAutostartSaving}
          />
        </Form.Item>
        <Form.Item
          label="中国大陆一键加速"
          extra="适用于中国大陆网络环境。开启后使用内置加速配置，并禁用下方代理和源设置。"
        >
          <Switch
            checked={config?.mainland_acceleration ?? false}
            onChange={onMainlandAccelerationChange}
            loading={mainlandAccelerationSaving}
          />
        </Form.Item>
        <Form.Item
          label="文件锁检测白名单模式"
          extra="启用后仅检测关键文件的占用状态，提升检测速度"
        >
          <Switch
            checked={config?.lock_check_extension_whitelist ?? false}
            onChange={onLockCheckExtensionWhitelistChange}
            loading={lockCheckExtensionWhitelistSaving}
          />
        </Form.Item>
      </Form>
    </Card>
  );
}
