# agent-context

在不同 agent 工具、不同会话之间共享上下文：一份由 agent 写入、由维护员整理的个人知识 wiki，加上一块本机黑板，记录进行中的工作。全部是纯 Markdown，任何支持 MCP 的 agent 工具都能使用。

## 交给 Agent 安装

把 [INSTALL.md](INSTALL.md) 交给正在使用的编程 Agent，告诉它要接入哪个客户端。已有支持 `setup` 的 CLI 时，可以直接运行下面两条命令。

```sh
agent-context setup --client codex --apply --json
agent-context setup --client codex --check --json
```

首次从当前源码安装可运行 `python3 scripts/install.py --source --client codex --apply --json`。也支持 `kiro`、`agy` 和逗号分隔的多个目标。DSH 用户使用[插件入口](integrations/dsh/README.md)。

默认只接入 MCP。`--rules` 可同时配置全局使用规则。只有用户明确授权自动沉淀时才使用 `--auto-capture`。安装器直接合并配置，不要求在对话里传递令牌。省略 `--apply` 可预览。

## 数据流

```
 Claude Code / Codex / Kiro / Cursor …        维护员 agent（可选，宿主任意）
          │  MCP: wiki_capture                    │  agent-context pending / lint / commit
          ▼                                       ▼
      raw/（只追加的记录） ──整理──▶  wiki/（主题页面） ◀── 你直接编辑
```

- **raw/**：用户要求记录，或 agent 按全局规则自动沉淀的小条目。每条带结论、依据和适用范围，写入后不再修改。
- **wiki/**：维护员从 raw 整理出的主题页面：合并重复、补上链接、标出矛盾、列明出处。
- **board/**：本机黑板，存放短期的工作状态，各 agent 工具按 key 覆盖写入，比如跨工具的交接、某个端口被谁用来做什么、某个环境挂了。不进 git，不会自动过期。
- **你**有三种介入方式：让 agent 写入记录、跟维护员对话、直接编辑页面。每次整理都是一个单独的 git 提交，任何改动都可以审阅或撤回。

## 环境要求

- 编译需要 Rust **1.89 或更新版本**（`rustup update stable`），PATH 中要有 `git`。
- 一个支持 MCP（推荐 Streamable HTTP，也兼容 stdio）的 agent 工具，用于写入和检索。
- 可选：一个能编辑文件、能执行 shell 命令的 agent，用来担任维护员。
- 已在 macOS 上测试。Linux 预计可用，但未测试；Windows 未测试。

## 共享服务与升级

从 CLI `0.2.0` 和 DSH 插件 `0.3.0` 起，独立 Web、DSH 工作台和 HTTP MCP 可共用一个本机服务。保留原有八个工具和知识库格式。

已有用户请先读[升级与回退指南](docs/service.md)，用 `agent-context migrate --dry-run` 检查原有路径。已有知识库无需再次执行 `init`。

## 手动安装

独立 CLI 预编译包可在 [GitHub Releases](https://github.com/Zephor5/agent-context/releases) 按 `cli-v<版本>` 查找。也可以从源码安装。

```sh
git clone https://github.com/Zephor5/agent-context.git
cd agent-context
cargo install --locked --path .        # 安装到 ~/.cargo/bin/agent-context
agent-context init "$HOME/my-context"  # 仅限首次建库
agent-context start --root "$HOME/my-context"
agent-context status
```

服务启动后记住默认知识库。CLI 操作优先使用 `--root`、`AGENT_CONTEXT_ROOT` 或当前 vault，最后使用共享默认库。配置文件里请写绝对路径。希望登录时自动启动，可以运行 `agent-context service install`。

## 配置

1. **接入 Agent**　使用 [setup](INSTALL.md) 或参考[手工接入说明](docs/clients.md)。
2. **运行维护员（可选）**：定时整理，和/或跟一个加载了内置提示词的 agent 对话。见 [docs/maintainer.md](docs/maintainer.md)。没有维护员时，记录会一直留在 `raw/`，`wiki_search` 仍然能搜到，但不会被整理成页面。

这两份说明都可以直接交给 agent 工具，让它替你完成配置，末尾各附了一段可直接粘贴的提示词。

## MCP 工具

| 工具 | 作用 |
|---|---|
| `wiki_capture(title, conclusion, evidence, scope, type, tags?, repo?, ref?)` | 向 `raw/` 追加一条记录（`type` 取值：decision、finding、howto、pitfall、reference）。多个写入方同时写也安全。 |
| `wiki_search` | 搜索主题页和待整理记录。默认展示前三条预览，其余保留路径、命中词、可用的范围、时间与冲突提示。`detail="full"` 展开全部预览。`include_compiled=true` 可追查已整理的原始记录。 |
| `wiki_read` | 只传 `path` 仍返回原始全文。传入 `terms` 可自动选段，也可用 `mode=outline` 或 `section` 浏览目录或章节。 |
| `board_list` | 列出摘要、版本和修订标识。反复检查时先取 `snapshot=true` 的快照，再传 `if_revision`。 |
| `board_read` | 读取全文或指定章节，支持 `if_revision` 省略未变化的正文。 |
| `board_put` | 新建可传 `expect_version=0`。覆盖已有条目必须校验。 |
| `board_edit` | 精确替换唯一的 `old_text`，或按 `section` 替换一个标题下的直接正文。章节替换必须校验。 |
| `board_delete` | 删除已核实结束的条目，必须校验。 |

**升级提醒**　覆盖、章节替换、删除已有条目时，传入上次读到的 `expect_revision`，也兼容旧的 `expect_version`。未带校验的旧脚本会收到冲突提示。修改前请阅读[黑板与知识读取指南](docs/reading.md)。MCP 保留原有八个工具，页面编辑仍在工作台或维护员中进行。资源是否可用要结合实际状态核实。

## 命令行

| 命令 | 作用 |
|---|---|
| `agent-context setup --client codex` | 默认预览，支持 `--apply`、`--check`、`--rollback`，按目标接入与恢复。 |
| `agent-context init <dir>` | 用模板创建 vault 并初始化 git 仓库 |
| `agent-context start / status / stop / restart` | 管理共享服务，默认仅监听 `127.0.0.1:7420` |
| `agent-context doctor` | 查看服务状态和旧客户端接入情况 |
| `agent-context migrate --dry-run` | 预览迁移。`--apply` 执行，`--rollback` 恢复配置 |
| `agent-context client-config codex` | 输出含私有令牌的配置片段，也支持 `kiro` 和 `antigravity` |
| `agent-context serve` | 旧 stdio 入口，配置共享服务后转发请求 |
| `agent-context web` | 本机 Web 界面（见下文） |
| `agent-context prompt maintainer` | 输出内置的维护员流程 |
| `agent-context maintainer begin --json` | 同一系统用户一次只允许一个维护任务。记录返回的 `owner.id`，遇到占用就跳过 |
| `agent-context pending --peek --json` | 只查看未整理的记录 |
| `agent-context pending --json --maintainer <id>` | 固定本次要整理的记录，新记录留到下次 |
| `agent-context commit --compile --maintainer <id> -m "…"` | 成功提交后更新整理标记和日志 |
| `agent-context maintainer end --maintainer <id>` | 收尾后释放名额。中断恢复和旧脚本兼容见[维护员说明](docs/maintainer.md) |
| `agent-context commit -m "…"` | 只提交修改，不标记整理（raw 记录仍待整理） |
| `agent-context lint [--json]` | 检查失效的 `[[链接]]`、孤立页面、索引缺漏、格式不对的记录（有问题时退出码为 1） |
| `agent-context wiki search <词>...` | 按照 MCP 的搜索规则返回 JSON 结果 |
| `agent-context wiki read <路径>` | 支持 `--mode outline`、`--section <标题>`、`--term <词>` 及 `--if-revision` |
| `agent-context board list\|read\|put\|edit\|delete` | 在 shell 里操作黑板 |

## 本机 Web 界面

```sh
agent-context web --root "$HOME/my-context"   # 首次启动，会记住这个 vault
agent-context web                             # 之后在任意目录启动
```

命令会启动或复用本机服务，打开带一次性凭据的地址后退出。`--no-open` 只打印链接，请勿分享。首次启动用 `--port 0` 可以选取并记住一个空闲端口。浏览器关闭后服务继续运行，执行 `agent-context stop` 才会停止。

- **黑板**：按 key 前缀分组的卡片，支持全文搜索、新建、编辑、删除。更新和删除时会校验你读到的版本。
- **Wiki**：按主题和标签浏览，可跳转到出处，可编辑完整的 Markdown（包括头部字段），可预览和保存。raw 记录只读。
- **实时刷新**：可见时每三秒分别检查黑板、主题页和原始记录，仅传回发生变化的集合。阅读视图会自动刷新；拖选文字或保留文本选区时暂停自动刷新，取消选区后恢复，未变化的列表不会重建。编辑视图会保留你的草稿，并提供与最新内容对比、合并的选项；有未保存的修改时离开页面会先确认。保存时校验内容哈希。工作台保存与维护员提交共用文件锁。外部编辑器和维护员直接编辑页面时仍需避免同时保存同一个文件。
- **Git**：保存只写文件。提交按钮会先预览，然后只提交当前这一页，不会带上其他已暂存的文件或待整理的 raw 记录，也不会往 `log.md` 追加内容。

首次启动时会识别旧版 `web.json` 记录。后续默认打开共享服务的主库。

## vault 目录结构

```
AGENTS.md                     你给维护员的规则（优先于内置提示词）
raw/YYYY/MM/*.md              写入的记录（只追加）
wiki/index.md, wiki/*.md      整理后的页面
board/<a>/<b>.md              key 为 a:b 的黑板条目（git 忽略）
log.md                        每次提交一行
.agent-context/compiled.txt   已整理过的记录（纳入版本管理）
.agent-context/pending.json   当前整理批次（git 忽略）
```

## 开发

```sh
cargo test
node --test tests/web-selection.test.cjs
cargo clippy --all-targets -- -D warnings
```

维护员提示词（`prompts/maintainer.md`）、vault 模板（`templates/vault/`）和 MCP 提示文本（`src/mcp.rs`）是编译进程序的，改了之后要重新安装，执行 `agent-context restart` 切换运行程序，再重新连接 MCP 服务。客户端指令模板（`templates/agent-context.md`）需要同步到各工具的全局指令文件。

## DeepSeek Harness 插件

[DSH 插件](integrations/dsh/README.md) 将本机 agent-context 接入 DSH，会话可以使用同一份 wiki 和黑板。插件自带预编译 CLI，可以直接在 DSH 中启用。已有 CLI 和知识库会优先复用。启用后点击 DSH 左侧的 **Agent Context** 可以直接打开与独立 Web 相同的工作台。安装和配置方法见插件文档。

## 许可证

[自定义许可证，含 Anthropic 排除条款](LICENSE)
