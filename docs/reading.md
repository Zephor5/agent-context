# 黑板与知识读取

新旧客户端都能使用原有八个 MCP 工具。只传 `path` 的 `wiki_read` 和只传 `key` 的 `board_read` 仍可读取全文。修改或删除已有黑板条目的脚本要带上校验值。升级后需重新连接 MCP，让客户端加载新的参数定义。

## 查找和阅读知识

1. 一次向 `wiki_search` 传入项目名、报错、模块名和同义词。默认只搜主题页和未整理 raw。每项按完整子串匹配，不区分大小写，优先命中更多不同的词。
2. 默认 `detail="compact"`。前三条有完整预览，后续条目保留 `path`、`matched`，以及可用的时间、范围、冲突摘要和为真的 `normalized`、`compiled`、`has_conflict`。所有路径和顺序与 `detail="full"` 相同。依赖每条都带预览的旧调用方请指定 `detail="full"`，CLI 用 `wiki search <词> --detail full`。
3. 在预览中查看 `snippet`、`matched_sections`、`updated`、`scope` 和 `has_conflict`。没有相应元数据的字段可能省略。`chars` 是原文字符数。冲突摘要取自首个明确的 Markdown 警告块，包括列表中的嵌套警告。带有警告的页面自动阅读时返回全文。不能据此推断没有标记的内容一定正确。
4. 调用 `wiki_read` 时沿用搜索词。需要完整证据、遇到未决冲突或核对历史时，直接指定 `mode=full`。

| 用途 | 调用示例 |
|---|---|
| 检索 | `wiki_search(terms=["eventCount","重连"], limit=5)` |
| 展开全部搜索预览 | `wiki_search(terms=["eventCount"], detail="full")` |
| 自动选段 | `wiki_read(path="wiki/service.md", terms=["eventCount","重连"])` |
| 看目录 | `wiki_read(path="wiki/service.md", mode="outline")` |
| 读指定章节及子章节 | `wiki_read(path="wiki/service.md", section="重连处理")` |
| 查看完整 Markdown | `wiki_read(path="wiki/service.md", mode="full")` |
| 查原始依据，含已整理记录 | `wiki_search(terms=["eventCount"], include_compiled=true)` |

普通查询将 `wiki/index.md` 放到主题页之后。明确搜索 `索引`、`index` 或索引路径时优先显示。没有匹配主题或记录时，再尝试忽略 ASCII 标识符内部的 `-`、`_`、`.` 和 `/`，例如 `event_count` 可匹配 `eventCount`。这种结果带 `normalized=true`。已整理 raw 在历史查询中带 `compiled=true`。

**自动选段的边界**　只对超过 4,000 字符的主题页尝试节选。保留开头、显式适用范围和最多两个相关章节，短来源列表随附，长列表可按 `Sources` 单独读取。原始记录、索引、含警告的页面、找不到合适章节或节选漏掉原文命中词时均返回全文。节选会明确标记。按标题指定章节时精确匹配唯一标题，重复或不存在的标题会报错。代码块和引用中的标题不参与你的章节选择。

已缓存同一页面的同一视图时，可用 `if_revision` 查询变化。未改变时只返回 `unchanged=true` 和标识。首次打开搜索结果、换章节或改为阅读全文时省略这个参数。

```sh
agent-context wiki search eventCount 重连 --limit 5
agent-context wiki read wiki/service.md --mode outline
agent-context wiki read wiki/service.md --term eventCount --term 重连
agent-context wiki read wiki/service.md --section 重连处理
```

## 黑板协作

`board_list()` 仍返回摘要数组，每条都有 `version` 与 `revision`。先核实条目内容和实际资源状态。首次新建可传 `expect_version=0`，漏传校验值时也只允许创建新条目。

假设已有条目 `task:build`，正文如下。

```md
构建任务由小组 A 负责

## 状态
正在跑测试

## 下一步
核对制品
```

```sh
agent-context board read task:build --json
agent-context board read task:build --section 状态 --json
agent-context board edit task:build --section 状态 --new '测试通过' --expect-revision '<刚读到的条目 revision>'
agent-context board read task:build --if-revision '<写入成功返回的新 revision>'
```

- `board_edit(key, section, new_text, expect_revision)` 只改该标题下的直接正文，到下一标题为止。子章节、标题和其他条目均保留。缺少标题、同名标题、替换会改变标题结构时拒绝写入。
- `board_edit(key, old_text, new_text)` 仍可按唯一精确旧文本替换。旧文本本身承担局部校验，额外提供修订标识可拒绝其他位置的并发更改。`old_text` 与 `section` 二选一。
- 整条覆盖、按章节更新和删除已有条目必须传 `expect_revision` 或 `expect_version`，同时传入时两项都要匹配。`revision` 同时区分手工修改和新版工具删除后同名重建。旧数字版本可能重用，建议优先使用 `revision`。冲突后重新读取并核对，工作台会保留当前草稿。
- 确认任务结束且释放资源后，用 `agent-context board delete task:build --expect-revision '<核实过的 revision>'` 删除。仍在使用的旧版二进制不受新版校验约束。

**减少重复传输**　先用 `board_list(query="build", snapshot=true)` 获取 `entries` 和列表的 `revision`，下一次传入同一个 `query` 和 `if_revision`。列表未变时省略 `entries`，删除最后一条会返回空数组。列表修订值仅用于列表轮询。`board_read` 的 `if_revision` 使用该条目的修订值，未变化时省略 `value`。只在自己已有对应正文时使用条件读取。

工作台自动刷新会分别检查黑板、主题页和原始记录，只返回变化的集合。页面不可见时暂停轮询，手动刷新会重新拉取全部内容。保存和删除仍根据实际内容检查冲突。
