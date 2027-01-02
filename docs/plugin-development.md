# 用 Astr CLI 开发 Python SDK 插件

这组命令面向使用 [AstrBot Plugin SDK](https://github.com/AstrBotDevs/astrbot-plugin-sdk) 的 Python 插件。开发时，CLI 在本机启动独立的 WebSocket Runner，AstrBot Core 连接 Runner 后向插件分发事件。启动 Runner 无需预先安装或启动 Core。

## 从空目录到第一个回复

如果从 Launcher 源码构建，在仓库根目录运行以下命令。将生成的 `src-tauri/target/release/astr` 放到 PATH 中即可使用，Windows 文件名为 `astr.exe`。

```sh
cargo build --manifest-path src-tauri/Cargo.toml -p astr-cli --release --locked
```

`init` 使用编译进 CLI 的本地模板，可以离线运行。其余命令需要 uv 和 Python 3.12 及以上版本。CLI 优先使用 Launcher 管理的组件，也会查找 PATH 中的 uv。缺少组件时可用 `astr component install uv` 和 `astr component install python`。首次检查或准备运行环境可能要下载依赖。

```sh
astr dev plugin init nailong --author soulter --preset command --yes
cd astrbot-plugin-nailong
astr dev plugin check
astr dev plugin run
```

看到 `Runner listening at ws://127.0.0.1:6196` 后，保持终端运行。在本机支持远程插件的 AstrBot 中打开「安装插件 → 远程插件」，在「正向连接」填入该地址，连接并确认权限。Core 启用插件后，在 WebChat 发送 `/nailong`，应能看到带发送者昵称的问候。按 Ctrl+C 停止 Runner，修改代码后重跑即可。

```sh
astr dev plugin pack --dry-run
astr dev plugin pack
```

默认产物为 `dist/astrbot-plugin-nailong-0.1.0.zip`。可以在另一个干净的实例中上传 ZIP 验证安装。避免在同一实例既安装插件又为同一插件登记外部 Runner。

## 选择预设

```text
astr dev plugin init [目录] [--author 作者] [--desc 描述]
                     [--preset command|tool|hook|minimal] [--yes]
```

交互模式只补问缺少的字段。确认前可预览目录、名称、入口和所需权限。非交互模式通过参数指定目录与作者，省略预设时生成 `command`。已有非空目录会被拒绝。

| 预设 | 示例 | 必需的额外能力 |
| --- | --- | --- |
| `command` | 发送 `/nailong` 获得问候 | 无 |
| `tool` | 调用 `roll_dice(count=2, sides=6)` 掷两枚六面骰，返回每枚点数和总和 | `llm.tool.register` |
| `hook` | 在 LLM 请求时记录模型信息 | `llm.observe` |
| `minimal` | 一个可加载的 `Star` 子类 | 无 |

`nailong` 和 `astrbot-plugin-nailong` 均生成 `astrbot-plugin-nailong/`。显式相对或绝对路径保留原目录名，`.` 可用于名称合法的当前空目录。项目包含 `metadata.yaml`、`main.py`、`pyproject.toml`、`README.md` 和 `.gitignore`。示例入口为 `main:NailongPlugin`，插件身份为 `soulter/astrbot_plugin_nailong`。作者或名称变化会影响身份匹配。

模板位于 [astr-cli/templates/plugin](../src-tauri/crates/astr-cli/templates/plugin/)，随 CLI 版本更新。生成后的项目由开发者自行维护。

## 在 VS Code 中开发（实验性）

安装支持 `astr dev plugin lsp` 的 CLI 和 [AstrBot Plugin 扩展](../extensions/vscode/README.md)。在 VS Code 的扩展面板选择「从 VSIX 安装」，然后打开包含 `metadata.yaml` 或 `metadata.yml` 的 SDK 插件根目录。也可把多个插件根目录分别添加到工作区。扩展只在受信任的工作区启动。

如果 VS Code 找不到正确的 `astr`，在用户设置中把 `astrbot.plugin.astrPath` 设为可执行文件的绝对路径。更换 CLI 后，可在命令面板执行 `AstrBot: Restart Plugin Language Server`。

- 在插件类的空行输入 `@on.`、`@hooks.` 或 `@lifecycle.`，选择补全项即可生成异步方法、带类型的参数和缺少的导入。按 Tab 切换可编辑位置。在已有方法上方补全时会保留原方法。悬停在装饰器名称上可查看 SDK 用法和所需能力。
- 入口文件中的 SDK 调用也会检查能力声明。例如，写下 `ctx = self.context` 后调用 `ctx.models.chat(...)`，若清单的 `capabilities.required` 和 `capabilities.optional` 均未声明 `models.chat`，调用处会显示提示。检查器可识别直接引用、简单别名以及标注了 `PluginContext` 的参数。动态调用可能无法识别。编辑器不会自动修改权限。
- 在清单的 `runtime.entrypoint` 上按 F12 跳到 Python 入口类。在能力列表的 `- id: ` 后触发补全，查看检查器已知的能力 ID。
- 「问题」面板会显示来源为 `astr` 的诊断。清单、Python 入口、配置表单和依赖文件使用未保存的编辑内容。View 和 Skill 使用磁盘文件。插件代码不会被导入，也不会安装插件依赖。

其他 LSP 客户端可以为每个插件启动一个进程。默认使用标准输入输出，省略 `--project` 时从当前目录向上查找项目。该命令等待编辑器发送 LSP 消息，不能与 `--json` 或 `--json-stream` 一起使用。

```sh
astr dev plugin lsp --stdio --project ./astrbot-plugin-nailong
```

## 连接真实 Core

```text
astr dev plugin run [--project 目录] [--port 端口] [--instance 实例ID]
```

只运行自己信任的项目。启动过程会安装依赖，Core 初始化插件时会执行插件代码。建议使用独立的开发实例。

### 在本机启动

直接运行 `astr dev plugin run`，Runner 会监听 `ws://127.0.0.1:6196`，等待同一台机器上的 Core 连接。CLI 会打印实际监听地址。端口被占用或需要同时调试多个插件时，给每个 Runner 分配独立端口。

```sh
astr dev plugin run --port 6200
```

- 只监听本机回环地址。默认不要求令牌，本机其他进程也可以连接。共用电脑上建议先在环境中设置 `ASTRBOT_RUNNER_TOKEN`，再在 Core 中填写相同令牌。不要把令牌放进插件文件、命令行参数或版本库。
- 使用支持[连接远程 Runner 的 Core](https://github.com/AstrBotDevs/AstrBot/pull/12311)。Core 可以先读取插件信息和申请的权限，确认后再初始化插件。同一时间只允许一个 Core 会话。断开后 Runner 继续监听，可重新连接。
- 默认启动不会选择实例或写入 Core 配置。旧命令中的 `--ws` 已移除，`ASTR_PLUGIN_WS_URL` 不再生效。

### 使用 Launcher 实例

```sh
astr instance list
astr dev plugin run --instance default
```

将 `default` 换成自己的开发实例 ID。该实例需要已经部署带 SDK Bridge 的 Core。

- CLI 根据插件的 `plugin_id` 查找实例 Core 目录下 `data/config/sdk_bridge_external.json` 中的登记。新 Core 首次登记时使用本机 Runner 地址和自动生成的令牌。可在首次登记时用 `--port` 指定端口。
- 已登记的插件沿用原地址和令牌。CLI 会拒绝与登记不一致的端口。旧 Core 或没有 Runner URL 的已有登记会自动沿用 Core 的共享监听地址，无需额外参数。受管实例的地址限本机回环。
- 第一次登记或增加常规必需能力时，CLI 展示变更并单独征求同意。旧配置备份在 `data/config/sdk_bridge_backups/`，配置表单副本保存在 `data/config/sdk_bridge_schemas/`。可选权限不会自动添加。需要特殊策略的能力由管理员配置。
- 启动或重启实例需另行确认。对于主动连接 Runner 的 Core，CLI 会先等 Runner 开始监听，再执行已确认的启动或重启。拒绝时保留已保存的登记，需手动让 Core 重新加载。JSON、CI、无终端、`--quiet` 或 `--yes` 模式只复用已运行且登记完整的实例。
- Ctrl+C 只停止本次 Runner，保留实例和登记。若运行中的 Core 在 Runner 启动前已尝试连接并失败，请在 Runner 开始监听后到 Core 重载该插件。

### 运行环境和故障排查

`run` 先做静态检查，通过后在 Launcher 数据目录的 `dev/venvs/` 下准备独立环境。依赖优先取非空的 `project.dependencies`，否则使用 `requirements.txt`。依赖声明或本地 wheel 内容变化后会准备新的环境。

PyPI 的 `0.0.1a1` 尚未包含 [SDK #52](https://github.com/AstrBotDevs/astrbot-plugin-sdk/pull/52) 的监听入口。默认监听环境使用固定的 [SDK 提交 f8a9497](https://github.com/AstrBotDevs/astrbot-plugin-sdk/commit/f8a94977bbe2765206d8f6a755359901529185e1)，首次运行可能需要从 GitHub 下载源码并校验 SHA-256。CLI 不修改项目依赖和安装包。项目指定了 SDK 来源或排除了该版本时，CLI 尊重原声明，启动前会检查 SDK 是否支持监听。

- 终端显示监听地址表示 Runner 已启动。在 WebChat 测试消息或查看 Core 的插件状态，确认插件已就绪。
- 遇到 401 时，检查两端令牌。遇到 409 时，检查是否已有另一个 Core 会话。遇到端口冲突时，停止占用端口的旧 Runner 或选择其他空闲端口。
- 插件声明发生变化或出现 `circuit_open` 时，查看 Core 日志并重新加载插件。

## 静态检查和打包

```sh
astr dev plugin check --strict
astr dev plugin check --project ./astrbot-plugin-nailong --json
astr dev plugin pack --dry-run
astr dev plugin pack --strict --out-dir ./artifacts
astr dev plugin pack --force
```

`run`、`check` 和 `pack` 默认查找最近的 `metadata.yaml` 或 `metadata.yml`。显式指定 `--project` 时使用该目录。全局 `--data-dir` 与 `ASTR_DATA_DIR` 只选择 Launcher 的数据目录。

`check` 在隔离环境中用固定 SDK 规则和 Python AST 检查清单、配置字段、入口、装饰器、工具参数、能力、View、Skill 和依赖声明。它不会导入插件或安装插件依赖。终端用 ✓、✗、!、? 和 – 分别表示静态通过、错误、警告、待运行验证和跳过。动态注册、条件分支和真实权限以 Core 运行结果为准。错误阻止出包，`--strict` 还会让警告导致失败。

`pack` 先检查再打包，输出目录相对于插件根目录解析。预览会列出入包文件、排除原因和未压缩大小。默认保留插件代码、依赖文件、引用的本地 wheel、配置、文档、View 构建产物、Skill 和国际化资源。排除开发环境、缓存、测试目录、构建输出、常见凭据文件和已有归档。排除规则按路径和文件名工作，发布前请检查预览，尤其要避免在源码或其他普通文件中写入密钥。

ZIP 使用固定顺序、时间戳、文件权限和 Deflate 压缩。生成后重新读取、检查 CRC 并复验成品。新包验证成功后才发布，覆盖同名文件需显式指定 `--force`。输出包含路径、大小、文件数及 SHA-256。

## 自动化

`--json` 向标准输出写一份最终结果。`--json-stream` 按行写入事件，以唯一的 `result` 或 `error` 结束。检查诊断包含 `severity`、`code`、`path`、`line`、`message`、`hint` 和 `verification`。成功的检查数据在 `data`，检查失败的诊断在 `error.data.diagnostics`。

| 退出码 | 含义 |
| --- | --- |
| 0 | 操作成功或 Runner 正常结束 |
| 2 | 命令行参数错误 |
| 3、5、6 | 实例不存在、未运行或正忙 |
| 8、9 | 配置或文件错误 |
| 10、11、12 | 网络、Python 环境或进程错误 |
| 14 | 监听端口冲突或地址无效 |
| 20 | 检查未通过，含严格模式下的警告 |
| 130 | Runner 收到中断并完成清理 |
