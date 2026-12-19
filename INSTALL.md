# 让 Agent 安装和启用 Agent Context

给安装 Agent 的目标是接入用户指定的客户端，复用同一个本机知识库，并提供可验证、可撤销的结果。可以把以下一句话连同本页交给 Agent。

> 请按 INSTALL.md 给当前客户端安装并启用 Agent Context，沿用已有知识库。保留其他配置和审批策略，使用只读工具验证。告诉我是否需要重载，不要输出令牌。

## 选择入口

把示例中的 `codex` 换成用户指定的 `kiro` 或 `agy`。安装多个客户端时用逗号连接，如 `codex,kiro,agy`。只为明确指定的目标执行安装。DSH 使用下文的插件入口。

**已有 CLI**　执行 `agent-context capabilities --json`。返回 `setup.schema = 1` 时直接使用下列命令，不需要重复安装。

```sh
agent-context setup --client codex --dry-run --json
agent-context setup --client codex --apply --json
agent-context setup --client codex --check --json
```

**安装独立 CLI**　可单独使用仓库的 `scripts/install.py`，不需要 Rust。运行 `python3 scripts/install.py --client codex --apply --json`。脚本优先复用已安装的兼容 CLI，否则只从本项目的稳定 `cli-v*` Release 选取本机平台的程序，核对 SHA-256 后再运行。使用 `--version 0.2.0` 可指定本次正式版。插件发行包会被跳过。没有合适版本时按源码入口处理。

**从源码安装**　在可信的仓库根目录执行。需要 Python 3.9+、Rust 1.89+ 和 Cargo。没有 Python 时也可直接运行 `cargo run --locked --release -- setup --client codex --apply --json`。

```sh
python3 scripts/install.py --source --client codex --apply --json
python3 scripts/install.py --client codex --check --json
```

安装器输出 `cli_path`，后续命令可直接使用这个绝对路径，无需更改 PATH。Windows 可使用 `py -3` 代替 `python3`。首次用脚本预览时如果还没有 CLI，仅返回安装来源和目录，不下载、不构建、不启用。已有 CLI 的 `setup --dry-run` 能列出逐文件计划。

## 处理预览和启用结果

- `setup` 默认预览。`--apply` 会复用或启动服务、写入选中客户端的 MCP 配置、复核文件和 MCP 调用。已禁用的目标条目会被启用。重复执行相同命令不会重复注册。无需运行 `client-config`，也不要向聊天输出配置文件、鉴权请求头或备份。
- 当前工作目录本身是知识库时会加入候选。自定义库也可指定 `--root /absolute/path/to/vault`。只在未发现已有库时初始化默认托管库。遇到多个库时，先运行 `doctor --json` 查看 `vaults`，根据用户指定的库重试。不能确定时保留原状。
- 未指定时不写全局指令。用户需要主动检索和黑板协作时加 `--rules`，默认仅在用户要求时记录知识。只有用户明确授权自动沉淀时才使用 `--auto-capture`。已有手写规则保留，`rules_review_required=true` 时需核对。不要为接入而放宽审批。
- 登录自启动是独立选择。需要时先用 `agent-context service install --dry-run --json` 查看，再执行 `agent-context service install --json`。撤销用 `agent-context service uninstall --json`。没有登录任务时，重启系统后可执行 `agent-context start --json`。
- 维护员定时任务单独配置，见[维护员说明](docs/maintainer.md)。

## 验收与故障处理

安装与检查输出一条 JSON。先核对 `vault_info` 中的 `root`、`wiki_pages`（不含索引）、`raw_records` 和 `board_entries`。预览中新建库的统计为 `null`，`doctor --json` 返回各库的统计列表。`ok=true` 表示该步骤成功，`verified=true` 表示通过了该步骤的只读核验。`setup --check` 检查本地接入配置和共享服务，`doctor --json` 只验证服务并列出发现的配置。`client_reload_required=true` 时需让目标客户端重载 MCP 或开新会话。确认客户端实际生效时，从目标客户端调用一次 `wiki_search` 和 `board_list`。未完成这一步请明确说明。不要用真实库试写。

| 返回结果 | Agent 下一步 |
|---|---|
| `upgrade_available=true` 或 `next=restart_to_activate` | 先执行顶层 `next` 提示的 `apply`、`reload_clients` 或 `review_rules`。兼容的旧服务仍可通过验证。对照 `runtime_version` 和 `cli_version`，在合适的时机用新版 CLI 执行 `restart`，再复查服务和客户端。 |
| `changed=false` 且 `verified=true` | 已满足目标，保留当前配置。 |
| `service_stopped` 或 `configuration_required` | 确认目标正确后运行同一组参数的 `--apply`。 |
| `multiple_vaults`、`vault_mismatch`、`invalid_vault` | 核对已有根目录。不要移动、重建或合并旧库。 |
| `port_occupied` | 确认是否有旧版 Web 占用端口。首次安装可指定其他固定端口，不要结束其他应用。 |
| `registration_conflict`、`config_modified`、`symlink` | 检查返回的 `path`。保留其他程序、手工配置和符号链接。 |
| `incomplete_transaction`、`rollback_conflict` | 检查私有备份及用户后续编辑，避免直接覆盖。未完成的 setup 事务用原始目标集合回退。 |

退出码 `0` 为成功，`2` 表示需要处理。失败时检查 `code` 和 `next`。服务验收覆盖 MCP 握手、原有八个工具和两次只读查询，不会产生测试笔记或黑板条目。

## 回退

```sh
agent-context setup --client codex --rollback --json
```

也可用 `python3 scripts/install.py --client codex --rollback --json`。仅恢复选中客户端由 setup 管理的配置和指令。新建的文件仅在内容仍与写入时相同时移除。其他 MCP 条目、外部设置和指令块之外的编辑会保留。若受管条目或指令块被编辑，停止回退。旧备份只有整文件指纹，文件变化时需人工核对。保留其他客户端、共享服务、运行程序和全部知识数据。用旧版 `migrate --apply` 改过的文件单独使用 `migrate --rollback`。

## DSH 与 Kiro Crew

- DSH 通过组合包接入，无需额外手工注册 MCP。已有 DSH CLI 时，在用户指定的 profile 中执行 `dsh plugin --profile <profile> add @zephor/dsh-agent-context@0.3.0` 或安装受信任的本地 tgz。核对组合包启用状态与 MCP 连接。插件 `0.3.0` 起使用共享 HTTP 服务。升级 `0.2.x` 时请保留原知识库路径。详见[插件说明](integrations/dsh/README.md)。
- Kiro Crew 使用 `--client kiro` 更新 Kiro 全局配置和已有的 Crew 同名来源条目，随后由 Crew 重新生成角色配置。不要改写生成的角色文件。Antigravity 和 agy 使用同一份用户配置，`agy` 是 `antigravity` 的别名。

更多选项见[共享服务与升级](docs/service.md)和[客户端接入](docs/clients.md)。
