# 共享服务与旧版迁移

同一系统用户的 CLI、DSH profile、独立工作台和 HTTP MCP 客户端共用一个服务。默认地址是 `http://127.0.0.1:7420`。每个客户端可同时建立多个连接。已有的 Markdown、Git 历史、黑板、整理状态都留在原目录。

## 让 Agent 接入

新装和指定客户端升级优先使用 [setup](../INSTALL.md)。`setup --client codex --apply` 会启动共享服务，并在用户级文件中合并 MCP 条目。配置写入后校验文件、服务身份和工具。`setup --client codex --check` 只检查，`doctor --json` 列出可用知识库、现有客户端和服务健康状态。

`setup-backup.json` 和 `setup-pending.json` 位于服务私有配置目录中，含接入前的原始文件，不能提交或发到聊天。`setup --client codex --rollback` 只恢复选定客户端。轮换凭据或切换端口后，使用最初管理该条目的命令刷新配置。由 setup 写入的条目重新执行 `setup --client codex --apply`，由 migrate 写入的条目执行 `migrate --apply`。手动维护的条目不会被接管。

## 从 0.1.x 升级

先保留旧 CLI 的文件或安装包。可以把新版放到独立位置试用，下文的 `agent-context` 指新版可执行文件。先运行以下只读检查。

```sh
agent-context migrate --dry-run
agent-context doctor
```

检查输出中的知识库路径、要迁移的客户端以及需手动处理的条目。旧版独立 Web 如果占着 7420，请先关闭该 Web，或首次启动时显式指定另一个固定端口。已有客户端不需要全部同时退出。

```sh
agent-context start --root /absolute/path/to/existing-vault
agent-context migrate --apply
agent-context status
```

重新连接改过配置的客户端，在新会话里用 `wiki_search` 和 `board_list` 检查数据。HTTP 客户端依赖服务先启动。希望登录后自动可用时，再执行 `agent-context service install`。

### 迁移范围

| 入口 | 处理方式 |
|---|---|
| Codex | 更新 `$CODEX_HOME/config.toml`，默认 `~/.codex/config.toml`。保留 TOML 注释、审批设置和其他服务。 |
| Kiro | 检查 `~/.kiro/settings/mcp.json` 与 `~/.kiro/crew/mcp.json` 的 `mcpServers`。保留工具授权和禁用设置。 |
| Kiro Crew 角色 | `~/.kiro/agents/*.json` 只检查。更新来源后让 Crew 重新生成配置。若角色独立管理服务器，使用 `client-config kiro` 的输出在管理入口配置。 |
| Antigravity 和 agy | 更新 `~/.gemini/config/mcp_config.json` 的 `serverUrl` 和 `headers`。 |
| DSH | 由新版插件接管注册。检查现有 profile 的显式 `vaultRoot`，不重写 profile。其他插件和 npm 安装不变。 |

只自动转换已识别的 `agent-context` 或 `agent-wiki` 直接启动条目。保留原服务名。自定义包装脚本、项目级配置、符号链接、其他用户自行配置的 HTTP 服务需手动处理。JSON 文件使用标准 JSON 格式，写入时会重新排版。工具不会扩大审批权限。

迁移会验证服务身份、MCP 握手、工具列表和两次只读查询，备份原始文件，逐个原子替换后复测。失败时尝试恢复，若检测到并发修改会保留备份并停止。`migrate` 无参数等同预览。`--apply` 重复执行不叠加注册。它不会自动安装开机任务或关闭旧进程。

### 旧配置和新旧混用

| 组合 | 行为 |
|---|---|
| 旧 CLI 与新版 DSH | 自动发现的旧 CLI 不支持共享协议时，插件使用内置 CLI。显式指定的不兼容 `binaryPath` 需要升级或清空。 |
| 新 CLI 与旧插件 | 保留 `serve` 和 `web --stdio`。旧插件可能继续启动自己的工作台进程。 |
| 旧客户端尚未迁移 | 已配置共享服务时，新 CLI 的 stdio 入口负责转发。未配置共享服务时仍可单独提供原有 stdio 接口。 |
| 新客户端与新版插件 | HTTP 直连，不需要常驻转发进程。禁用插件只撤销该宿主的注册。 |

**黑板写入兼容性。** 工具名不变。新版覆盖和删除已有条目必须带 `expect_revision` 或 `expect_version`。按章节更新也需要校验。旧的无条件覆盖或删除脚本需要按[操作指南](reading.md)更新。重新连接客户端以加载参数定义，并适时更新客户端指令与维护员命令。

旧版进程在客户端重连前仍可直接读写相同文件。只有所有常驻入口都改为 HTTP 并重连后，才只剩一个服务进程。维护员的 `pending`、`commit`、`lint` 及一次性黑板 CLI 命令继续在调用时执行。

## 默认库与显式多库

- 首次启动优先采用 `--root` 或 `AGENT_CONTEXT_ROOT`。未指定时，`setup` 和 `start` 统一检查当前目录本身是否为 vault，同时检查旧 `web.json`、常用目录、客户端和 DSH 记录。不同路径解析到同一目录时视为同一个库。
- 找到多个库时指定 `--root` 选择默认库。无法访问旧目录时先修正配置。程序不会移动、合并或重建旧库。
- `setup --apply` 与 `start --init-if-missing` 仅在没有发现任何旧库时自动建库。新版 DSH 首次启用会走这个流程。使用自定义目录且从未在客户端或 Web 中记录过的用户，请先执行 `start --root <路径>`。
- 后续启动复用已登记的默认库。如果工作目录是另一个库，显式指定 `--root`。需要额外旧库时执行 `agent-context start --root <另一个目录> --add-vault`，再用 `--root` 选择该库。`--root` 可放在 `start` 前后。用 `web` 打开次库不会改写旧工具依赖的默认 `web.json`。已有 DSH 显式多库配置会分别登记。每个库有独立的访问凭据。HTTP 请求不能传入任意本机路径换库。

## 运行与回退

| 操作 | 命令及行为 |
|---|---|
| 查看运行情况 | `status --json` 显示 PID、服务版本、API、端口、连接数、请求数、运行程序和已登记目录。`doctor` 还检查工具与剩余 stdio 配置。 |
| 启停 | `start` 可重复执行。`stop` 等待在途请求完成。`restart` 切换到调用它的 CLI 构建，启动失败时恢复原运行程序。 |
| 升级后仍需旧构建 | `restart --rollback` 切回上一个已登记的共享服务构建，不会降级客户端配置。 |
| 恢复旧客户端 | `migrate --rollback` 按备份恢复原始文件。保留其他服务器及无关设置。受管节点被修改时拒绝覆盖，只有整文件指纹的旧备份仍按整文件校验。中断恢复先处理未完成的事务。 |
| 更换端口或轮换凭据 | `restart --port 17420` 或 `restart --rotate-credentials` 后运行 `migrate --apply` 刷新工具管理过且未被修改的配置。手动配置需重新生成，DSH 需重新加载插件。 |
| 自启动 | `service install --dry-run` 预览。`service install` 启动服务并登记登录任务。macOS 用 LaunchAgent，Linux 用 systemd 用户服务，Windows 用当前用户的登录计划任务。`service uninstall` 取消登记，保留数据。 |

`status --json`、`doctor --json` 和 `setup` 会报告 `cli_version`、`runtime_version` 和 API 兼容性。`upgrade_available=true` 表示本地 CLI 版本更新。此时 `doctor` 和没有其他待办的 `setup` 会提示 `next=restart_to_activate`。有待执行的配置、客户端重载或规则核对时，`setup` 保留这些操作作为顶层 `next`，重启提示仍在 `service.next`。兼容的旧服务可以继续工作，执行新版 CLI 的 `restart` 后再确认版本。维护员升级请参阅[单实例和中断恢复](maintainer.md)。

如需完全退回 0.1.x，先恢复客户端配置和旧程序，再撤销登录任务并停止共享服务，最后重连旧客户端。旧版本没有共享服务 API，须保留原程序。切换构建和客户端回退都不会撤销升级期间的知识写入。

## 本机状态与访问边界

配置目录默认是 `~/.config/agent-context`。首次启用时优先复用此处已有的配置，否则遵循 `XDG_CONFIG_HOME`。所选位置记录在 `~/.config/agent-context/location.json`，之后从不同 XDG 环境启动 CLI、插件或工作台都会复用此位置。未配置时，`stop` 和没有可恢复状态的回退命令不会创建锁文件或选定配置目录。`config.json` 保存端口、运行程序、库路径和独立的管理、MCP、工作台凭据。`migration-backup.json` 与迁移期间的 `migration-pending.json` 含客户端原始配置。不要把这些文件提交到 Git 或发送给他人。Unix 上新建的凭据和备份文件权限为 `0600`。

运行程序复制到用户数据目录的 `agent-context/runtime/<版本和构建标识>/`。macOS/Linux 数据目录默认是 `~/.local/share`，Windows 使用 `%LOCALAPPDATA%`，可用 `XDG_DATA_HOME` 指定。`AGENT_CONTEXT_HOME` 可同时隔离服务配置、锁和运行程序。做测试时还要隔离 HOME、USERPROFILE、CODEX_HOME 和 XDG 目录，并指定临时知识库和 `--port 0`。

启动锁串行化配置变更，生命周期锁由监听进程持有。服务只绑定 IPv4 回环地址，校验 Host 和 Origin。MCP 令牌只授权原来的八个工具。浏览器通过 `web` 命令提供的两分钟一次性链接换取标签页会话，会话最长 12 小时，服务重启后重新打开。DSH 由 Host 转发工作台请求，页面不接收长期凭据。`client-config` 与 `start --json --credentials` 会输出敏感信息，只供受信任的本机配置流程使用。
