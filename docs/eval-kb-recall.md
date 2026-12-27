# UnTread KB 召回评测

`scripts/eval-kb-recall.py` 用同一组 JSONL 用例调用只读 `ut` 查询命令，比较召回结果是否包含预期对象、是否召回禁止对象，以及是否超过允许的噪声量。

真实问题集可能包含私人信息，只能保存在仓库外。仓库内只放工具、格式说明和虚构的 `.example.jsonl` 样例。工具不会写入知识库，也不会调用写入类 `ut` 子命令。

## 使用

```bash
PYTHONDONTWRITEBYTECODE=1 python3 scripts/eval-kb-recall.py \
  --cases /path/outside/repo/real-kb-recall.jsonl
```

`--ut-bin` 默认使用 `PATH` 中的 `ut`，可用来指定待评测的二进制文件。每个用例的超时默认是 30 秒，可用 `--timeout 10` 调整。`--cases` 位于当前仓库内时，文件名必须以 `.example.jsonl` 结尾，否则工具拒绝运行。

## 用例格式

每行是一个 JSON 对象，空行会跳过。字段如下。

| 字段 | 类型 | 语义 |
| --- | --- | --- |
| `id` | 字符串 | 用例唯一标识，只在报告中默认打印这个标识 |
| `command` | `context-pack`、`decision-recall`、`pending` | 要调用的只读查询类型 |
| `query` | 字符串 | `context-pack` 传给 `--topic`，`decision-recall` 传给 `--query`。`pending` 的 CLI 没有文本查询参数，因此该字段只用于记录问题原文 |
| `scope` | `owner`、`owner_full`、`non_sensitive`、`work_only` | 原样传给 `ut` |
| `expect` | 对象 | 期望规则，见下表 |

`command` 也可写成 `context_pack`、`decision_recall` 或 `pending_replies`。工具只从固定的查询参数构造命令，不接受用例提供任意子命令或参数。

`expect` 支持以下字段。

| 字段 | 类型 | 语义 |
| --- | --- | --- |
| `must_include` | 字符串、对象或数组 | 数组中的每个匹配器都必须在 JSON 结果中命中。对象键可用 `decision_key`、`artifact_id`、`entity_id`、`text`。前三者要求字段值完全相等，`text` 要求字符串值包含给定子串 |
| `must_exclude` | 字符串、对象或数组 | 任一匹配器命中返回结果项就算误召回并导致用例失败。字符串等价于 `{"text": "..."}` |
| `expect_empty_decisions` | 布尔值 | 为 `true` 时，`decision-recall` 的返回数组或 `context-pack.related_decisions` 必须为空。`pending` 不把 `items` 当作 decision |
| `max_noise` | 非负整数 | 允许的额外结果项数量。结果项指 `decision-recall` 的数组元素、`context-pack.related_decisions` 元素或 `pending.items` 元素。没有命中任何 `must_include` 匹配器的项计为噪声 |

对 `context-pack`，`must_include` 和 `must_exclude` 检查所有返回内容（实体、claims、决策、近期事实、时间线、排期），但不检查回显的 `topic`；`max_noise` 只统计决策。期望为空、字段名拼错，或在 `pending` 上使用 `expect_empty_decisions`，都会作为用例文件错误拒绝运行。

`must_include` 和 `must_exclude` 也可以放在用例对象顶层，工具会兼容这种写法。推荐使用 `expect` 包裹，便于阅读。

## 虚构样例

下面的内容只用于说明格式，不代表真实知识库数据。

```jsonl
{"id":"beta-context","command":"context-pack","query":"Beta 发布窗口","scope":"work_only","expect":{"must_include":[{"decision_key":"dec:demo:beta-window"},{"artifact_id":"art:demo:beta-plan"},{"entity_id":"ent:demo:beta"},{"text":"Beta"}],"must_exclude":[{"decision_key":"dec:demo:private-note"}],"max_noise":1}}
{"id":"gamma-empty","command":"decision-recall","query":"Gamma 已取消的试验","scope":"owner","expect":{"expect_empty_decisions":true}}
{"id":"pending-demo","command":"pending","query":"等待回复的演示线程","scope":"owner","expect":{"must_include":[{"artifact_id":"art:demo:pending-thread"}],"max_noise":0}}
```

## 输出和退出码

默认输出每个用例的 `PASS`、`FAIL` 或 `ERROR`、用例 `id` 和不含查询原文及命中内容的原因。汇总包括命中率、误召回数和错误数。`--verbose` 才会在文本输出中显示查询和匹配到的值。

`--json` 输出对象，包含 `summary` 和 `cases`。默认 JSON 结果同样不包含查询原文和命中内容。与 `--verbose` 一起使用时才增加这些字段。

命中率是通过用例数除以已评分用例数，错误用例不进入分母。误召回数是所有用例中命中 `must_exclude` 的返回结果项总数。`ut` 非零退出、超时、非法 JSON 或结果结构不符合对应命令时记为 `ERROR`，与期望不符的合法结果记为 `FAIL`。

| 退出码 | 含义 |
| --- | --- |
| `0` | 全部用例通过 |
| `1` | 至少一个合法结果失败，且没有错误 |
| `2` | 存在错误，或参数/用例文件不合法 |

## 基线比较

先保存一次机器结果，再把它传给后续评测。

```bash
python3 scripts/eval-kb-recall.py \
  --cases /path/outside/repo/real-kb-recall.jsonl \
  --json > /tmp/recall-before.json

python3 scripts/eval-kb-recall.py \
  --cases /path/outside/repo/real-kb-recall.jsonl \
  --baseline /tmp/recall-before.json
```

`--baseline` 按相同 `id` 比较状态。当前从 `FAIL` 或 `ERROR` 变成 `PASS` 的用例列在 `improved`，当前从 `PASS` 变成其他状态的用例列在 `degraded`。基线文件只使用之前本工具的 JSON 报告即可。

## 实际命令映射

工具根据仓库中的 `ut` CLI 参数构造以下命令，并始终追加 `--json`。

```text
context-pack    -> ut kb context-pack --topic <query> --scope <scope> --json
decision-recall -> ut kb decision recall --query <query> --scope <scope> --json
pending         -> ut kb pending --scope <scope> --json
```

`context-pack` 评测全部返回内容，其中噪声只统计 `related_decisions`；`decision recall` 评测顶层数组，`pending` 评测 `items`。只允许这三种查询类型，评测器不会执行 `record`、`sync`、`rebuild`、`drop` 或其他写入类命令。
