# 接入 agent 工具

## 1. 安装和启用

首次接入优先使用 [Agent 安装入口](../INSTALL.md)。`setup` 能从空配置开始，能按客户端选择迁移 stdio 条目，也能保留原有的权限设置。命令示例中的 `codex` 可换成 `kiro` 或 `agy`。

```sh
agent-context setup --client codex --dry-run --json
agent-context setup --client codex --apply --json
agent-context setup --client codex --check --json
```

默认只配置 MCP。需要主动检索规则时加 `--rules`，详见第 2 节。DSH 由插件接入，不要重复注册。若只想迁移已有客户端而不创建新条目，见[升级指南](service.md)。

### 手工配置 HTTP

自定义配置管理器可用 `agent-context client-config codex`、`agent-context client-config kiro` 或 `agent-context client-config antigravity` 生成私有片段。命令输出包含长期令牌，只在可信的本机配置流程内传递，不要发到聊天或放进项目。HTTP 客户端重连前需先启动服务。

### 旧客户端的 stdio 兼容方式

只为不支持 HTTP 的客户端保留。每条 stdio 连接需要一个进程。

| 设置项 | 取值 |
|---|---|
| 传输方式 | stdio |
| 命令 | 程序的绝对路径（`command -v agent-context` 的输出，通常是展开后的 `~/.cargo/bin/agent-context`）。agent 工具，尤其是图形界面应用，常常不继承 shell 的 PATH。 |
| 参数 | `serve` |
| 环境变量 | `AGENT_CONTEXT_ROOT=<vault 的绝对路径>`。不会展开 `~`。 |
| 作用范围 | 用户级 / 全局，不要按项目配置。目的就是在任何地方工作时都能写入。 |
| 审批 | 可选。这些工具只读取 vault、向 `raw/` 追加、写 `board/`，设成免审批是合理的。有些工具在非交互运行时会直接拒绝未审批的 MCP 调用。 |

## 2. 按需启用全局使用规则

`setup --client codex --rules --apply` 会安装可识别、可回退的指令段，保留无关内容。仓库的[完整模板](../templates/agent-context.md)包含自动记录授权，只在用户明确授权时使用 `--auto-capture` 安装。

模板包含三类规则：

- **主动检索**：接手项目任务时先搜索，对相关结果沿用原搜索词读取长页节选，核对适用范围与冲突。需要完整证据时读全文。
- **沉淀知识**　按用户的授权范围记录，写入前查重，保留依据和适用范围。
- **黑板协作**：使用共享资源或接手跨工具工作前查看黑板，随状态变化更新，完成且资源释放后清理。

可按个人偏好调整模板。`templates/vault/AGENTS.md` 是维护员在 vault 内使用的规则，不是客户端全局指令。

## 3. 检查

在工具里开一个新会话，让它用 wiki 里的某个词调用一次 `wiki_search`，再调用一次 `board_list`。这两个都是只读的。

不要在真实 vault 上测试 `wiki_capture`、`board_put` 或 `board_edit`：raw 记录只追加不修改，测试记录会永久留下。要试写入，先用 `agent-context init <临时目录>` 建一个临时 vault，测试时把 `AGENT_CONTEXT_ROOT` 指向它。

## 旧版 stdio 参考配置

把 `/abs/agent-context` 换成程序路径，`/abs/vault` 换成 vault 路径。Codex CLI 和 Kiro CLI 已经完整实测过；Claude Code 和 Cursor 的配置是按各自官方文档写的，没有实测。

**Claude Code**：全局指令写在 `~/.claude/CLAUDE.md`

```sh
claude mcp add --transport stdio --scope user \
  --env AGENT_CONTEXT_ROOT=/abs/vault \
  agent-context -- /abs/agent-context serve
```

**Codex CLI**：配置文件 `~/.codex/config.toml`；全局指令写在 `~/.codex/AGENTS.md`

```toml
[mcp_servers.agent-context]
command = "/abs/agent-context"
args = ["serve"]
# 不加这行，每次调用都要人工确认，非交互的 codex exec 会直接拒绝调用。
default_tools_approval_mode = "approve"

[mcp_servers.agent-context.env]
AGENT_CONTEXT_ROOT = "/abs/vault"
```

**Kiro CLI**：全局指令写入 `~/.kiro/steering/agent-context.md`

```sh
kiro-cli mcp add --name agent-context --scope global \
  --command /abs/agent-context --args serve \
  --env AGENT_CONTEXT_ROOT=/abs/vault
```

设置了 `includeMcpJson: false` 的 agent 配置不会加载全局 MCP 配置，要在这个配置的 `mcpServers` 里再加一次。

**Cursor**：配置文件 `~/.cursor/mcp.json`；全局指令在 Cursor Settings → Rules → User Rules

```json
{
  "mcpServers": {
    "agent-context": {
      "command": "/abs/agent-context",
      "args": ["serve"],
      "env": { "AGENT_CONTEXT_ROOT": "/abs/vault" }
    }
  }
}
```

其他工具按第 1 步的设置项，对应到它自己的 MCP 配置即可。

## 交给 Agent 来配

> 按 INSTALL.md 将 Agent Context 接入当前客户端。预览写入范围，保留已有配置和审批，用只读查询验证。不要输出凭据，不自动启用长期写入授权。告诉我是否还需要重载客户端。
