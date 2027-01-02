![AstrBot-Logo-Simplified](https://github.com/user-attachments/assets/36fb04e4-cc75-4454-bd8b-049d11aa86f9)

# AstrBot Launcher

AstrBot Launcher是一款用于图形化管理AstrBot的桌面应用程序，提供版本下载、实例管理、数据备份以及Python运行环境自动化配置等完整功能支持。

## 独立使用 astr CLI

无需安装 Launcher。CLI 和桌面应用使用同一版本号，在同一份 [GitHub Release](https://github.com/AstrBotDevs/astrbot-launcher/releases/latest) 中发布。请先确认该版本包含 `install.sh` 或 `install.ps1`。

**macOS / Linux（glibc）**

```sh
curl -fsSL https://github.com/AstrBotDevs/astrbot-launcher/releases/latest/download/install.sh | sh
```

安装到 `~/.local/bin/astr`。如果终端找不到命令，请将 `export PATH="$HOME/.local/bin:$PATH"` 加入 shell 配置并重新打开终端。

**Windows PowerShell**

```powershell
irm https://github.com/AstrBotDevs/astrbot-launcher/releases/latest/download/install.ps1 | iex
```

安装到 `%LOCALAPPDATA%\astr\bin\astr.exe`，并将目录加入用户 PATH。两个安装脚本均支持 x64 和 ARM64，使用脚本内固定的 SHA-256 校验下载包，目标文件已存在时会停止安装。

**运行与更新**

```sh
astr --version
astr run                 # 在前台运行，按 Ctrl+C 停止
astr instance start      # 另一种运行方式，由后台 daemon 托管
astr instance list
astr self-update --check      # 仅检查独立 CLI 的更新
astr self-update              # 验证签名并更新独立 CLI
```

独立 CLI 与 Launcher 默认共用 `~/.astrbot_launcher` 下的数据和同一个后台 daemon。Launcher 内置的 `astr` 由 Launcher 更新。独立版的 `astr self-update` 只替换当前 CLI，运行中的 daemon 和实例保持原状。若新版本的通信协议不兼容，自动升级会停止，请安排停机后从同一份 Release 手动更新 CLI 和正在使用的 Launcher。

可用 `astr self-update --version <版本号>` 切换到提供 `astr.json` 且协议兼容的指定版本。源码构建独立版时请使用 `cargo build --manifest-path src-tauri/Cargo.toml -p astr-cli --features self-update --release --locked`。

## 功能特性

- 零侵入架构设计：运行环境与依赖统一在独立目录管理，避免污染系统
- 多实例可视化管理：创建/启动/停止/升级一站式完成
- 安全备份恢复：实例级备份与恢复，数据更安心
- 运行时隔离：实例独立运行，杜绝环境冲突
- 桌面友好集成：托盘驻留、开机自启即装即用

## 用 Astr CLI 开发插件

使用 `astr dev plugin` 创建 Python SDK 插件，连接 AstrBot 实例，执行静态检查并生成 ZIP 安装包。

```sh
astr dev plugin init nailong --author soulter --preset command --yes
cd astrbot-plugin-nailong
astr dev plugin check
astr dev plugin run
```

在交互终端里可省略 `--yes` 和预设参数，按提示完成初始化。`run` 默认在 `ws://127.0.0.1:6196` 启动插件的 WebSocket 服务器。打开本机 AstrBot 的「安装插件 → 远程插件」，填入终端显示的地址并确认权限。也可以用 `astr dev plugin run --instance <id>` 联动 Launcher 管理的实例。按 Ctrl+C 停止 Runner 后，可执行 `astr dev plugin pack` 生成安装包。

详见 [插件开发指南](docs/plugin-development.md)，包括预设、实例登记、WebSocket 连接和自动化用法。

## 平台支持级别

| 操作系统 | 支持级别 | 说明 |
| :--- | :--- | :--- |
| Windows | 主要支持 | 主力开发与测试平台，功能完整，优先修复问题 |
| Linux | 尽力而为 | 提供可用支持，但不同桌面环境存在兼容性差异 |
| macOS | 理论上可工作 | 代码设计上兼容，但当前缺少充分实机验证 |

## WebUI 监听地址说明

v0.3.4 及后继版本中，实例默认监听 `127.0.0.1`（IPv4 本地回环），即仅本机可访问，以保障安全性。

如需修改 WebUI 监听地址，在实例管理页面点击实例的齿轮图标可打开编辑实例弹窗：

![Edit Instance](https://pic1.imgdb.cn/item/69fd61d4353cb83ac762f37c.png)

| 选项 | 值 | 说明 |
| :--- | :--- | :--- |
| IPv4 本地回环 | `127.0.0.1` | **默认。** 仅本机可访问，安全性最高。 |
| IPv6 本地回环 | `::1` | IPv4 本地回环的 IPv6 等效选项。 |
| 所有 IPv4 地址 | `0.0.0.0` | 监听所有 IPv4 网卡，其他设备可通过本机 IP 访问 WebUI。适用于需要通过手机、平板或其他电脑访问 WebUI 的场景。 |
| 所有 IPv6 地址 | `::` | 所有 IPv4 地址的 IPv6 等效选项。 |
| 自定义地址 | 自定义 | 手动输入指定的 IP 地址或主机名进行绑定。 |

## 关于 Windows ARM 设备的兼容性说明

在Windows ARM设备上，启动器会统一使用x86_64版本的Python运行时（通过系统仿真层运行），以确保与现有AstrBot版本的兼容性。

## FAQ

如果遇到以下问题，可以按照对应步骤进行故障排除。

> [!important]
> 请确保已升级到最新版本。

### 下载太慢/网络错误

请点击软件页面最左边的“高级”并按需配置代理或源。如果对“代理”、“源”等概念感到陌生，打开“中国大陆一键加速”通常能够解决绝大部分问题。

![Mainland Acceleration](https://pic1.imgdb.cn/item/69b276c8cda91d5fbafff6d8.png)

### DLL加载失败（常见于Windows ARM64）

```text
ValueError: the greenlet library is required to use this function.
DLL load failed while importing _greenlet: The specified module could not be found.
```

**解决方案：**

> [!note]
> Windows ARM64也是安装下面的运行库，因为它同时包含了ARM64和X64二进制文件。

请下载安装Microsoft Visual C++ Redistributable：

点此链接下载： [https://aka.ms/vc14/vc_redist.x64.exe](https://aka.ms/vc14/vc_redist.x64.exe)

### 依赖同步失败

```text
uv sync failed
Failed to uninstall package ...
Installation may result in an incomplete environment
missing RECORD file
```

**解决方案：**

1. 点击软件页面最左边的“高级”
2. 向下滚动至故障排除
3. 选择对应实例
4. 点击执行清空虚拟环境

### OS error 5 拒绝访问

```text
OS error 5
拒绝访问
Access is denied
```

**解决方案：**

该问题通常情况下是文件被其他进程占用所致，可尝试以下方法解决：

- 关闭正在占用文件的程序
- 使用解除占用工具
- 直接重启电脑

常见的解除占用工具：

- 360、火绒等安全软件自带工具
- PowerToys 0.64及以上版本内置的Locksmith

鉴于本项目无法对其他第三方解锁工具的安全性作出保证，故不在此处列举更多相关软件。

## 中国大陆一键加速使用的镜像与服务

当用户在“高级设置 -> 通用”中开启“中国大陆一键加速”后，启动器会忽略手动填写的代理和源设置，并改用以下预设地址：

- npm 镜像源：<https://registry.npmmirror.com/>
- Node.js 下载镜像：<https://mirrors.cernet.edu.cn/nodejs-release/>
- PyPI 镜像源：<https://mirrors.cernet.edu.cn/pypi/web/simple>
- `astral-sh/python-build-standalone` 发布镜像：<https://mirrors.ustc.edu.cn/github-release/astral-sh/python-build-standalone/LatestRelease/>
- `astral-sh/python-build-standalone` 历史版本镜像（Python 3.10 最终构建）：<https://mirrors.aliyun.com/github/releases/astral-sh/python-build-standalone/20261009/>
- `astral-sh/uv` 发布镜像：<https://mirrors.ustc.edu.cn/github-release/astral-sh/uv/LatestRelease/>
- AstrBot Release 下载加速代理： <https://gh-proxy.com>

感谢上述镜像与服务的维护者持续向公众提供可用的基础设施与网络服务，为开源软件分发、依赖安装和版本获取带来了切实帮助。

> [!note]
> 如果相关镜像源或服务的维护者认为本项目不应内置上述某个地址，请提出Issue并明确说明诉求，我们会及时进行处理。

## 技术栈

- 前端: React 19, Vite, Ant Design, TypeScript
- 后端: Rust + Tauri 2

## 安全性说明

本项目所有源代码公开。

## 附注

如果本项目对您的生活/工作产生帮助，请给项目一个 Star ❤️
