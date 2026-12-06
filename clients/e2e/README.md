# clients/e2e：桌面端到端测试

Chromium 打开构建好的 `web/dist`，测试进程往页面里注入一个假的 `window.ut`，后端用 `scripts/clients-e2e-hub.ts` 起的真 relay、真 hub 和假节点。不改生产代码，不碰钥匙串，不连本机正在用的实例。

## 跑

在 `clients/` 下：

```bash
npm run e2e:browser   # 第一次：下载 Playwright 的 Chromium（进 ~/Library/Caches/ms-playwright，不进仓库）
npm run e2e           # 构建 web/dist，再跑全部场景
npm run e2e:test      # 已经构建过：只跑场景
npm run e2e:test -- tests/e0-smoke.spec.ts   # 只跑一个文件
npm run e2e:test -- --headed                 # 看着它跑
```

失败时 trace 和截图在 `e2e/test-results/`，`npx playwright show-trace <trace.zip>` 打开。hub 的最后几十行日志作为附件 `hub-harness.log` 挂在失败的用例上。

## 结构

| 文件 | 做什么 |
|---|---|
| `playwright.config.ts` | 只有 Chromium；视口 1280×800；每个用例一个新 context |
| `harness/fixtures.ts` | `test`、`expect`，以及夹具 `hub`、`main`、`app`、`paired` 和 `pairThroughUi(page, hub)` |
| `harness/hub.ts` | `Hub`：每个用例起一个 `scripts/clients-e2e-hub.ts` 子进程（一次性 home、系统分配的回环端口）。`hub.ctl(cmd, args)` 发测试台命令，`hub.invite()` 拿配对链接，`hub.state()` 看设备和线程 |
| `harness/bridge.ts` | `FakeMain`：假 `window.ut`，背后按 `desktop/main.ts` 的规则处理配对，签名用 `desktop/keys.ts` 本身（存储换成临时目录里的直通实现）。`main.opened` 记录页面要求打开的外链（不会真打开），`main.deliverLink(page, link)` 模拟系统转来的配对链接 |
| `harness/serve.ts` | 在回环随机端口上提供 `web/dist` |
| `harness/seed.ts` | 虚构数据 `FICTION` 和造数据 helper（下面） |
| `tests/*.spec.ts` | 场景，按验收编号命名 |

## 夹具

- `hub`：这个用例自己的 hub。用例之间数据不共享，计数类断言（「等你 3」）不会被别的用例干扰。
- `app`：已注入假 bridge、尚未配对的页面（欢迎页）。
- `paired`：同一个页面，已经通过欢迎页配对，连接状态为 `live`。多数场景直接用它。
- `main`：假主进程，想看配对结果或外链时用。

## 造数据（`harness/seed.ts`）

全部是虚构数据：群「演示项目群」、联系人「林演示」、主人「小测」、仓库 `/home/demo/repo`（`FICTION`）。

| helper | 造出什么 | 返回 |
|---|---|---|
| `seedSendCard(hub, { draft?, chat_name?, sender_name?, trigger_text?, as_identity?, lane? })` | 一张待批的外发卡（以我的身份回演示项目群的林演示） | 审批 id |
| `seedSendCards(hub, n, opts?)` | n 张草稿各不相同的外发卡 | 审批 id 数组 |
| `seedAskTask(hub, { goal?, title?, questions? })` | 假节点上一个运行中的任务，发来一张「问我」卡等回答 | `{ task, approval }` |
| `seedTask(hub, goal?)` | 假节点上一个运行中的任务（不提问） | 任务 id |
| `seedChat(hub, { lane?, user?, tools?, plan?, reply?, open? })` | 一轮对话：我的一句、带计划步骤和工具调用的回复。默认在主对话 | `{ run, lane }` |
| `setFeishuChannel(hub, mode, delayMs?)` | 批准后的外发卡遇到什么：`ok` 假飞书通道（`delayMs` 后发出）、`awaiting_auth` 留置等授权、`off` 没有通道（默认，落成 unrouted）。不往外发任何东西 | — |
| `setFeishuUser(hub, ready, { cli? })` | 以我名义发送的个人身份授权了没有（`GET /api/v1/connectors/feishu/status` 读到的；测试台里是替身 lark-cli，默认已授权）；`cli: false` 是主上没装 lark-cli | — |
| `setFeishuFlaky(hub, fail)` | 假飞书通道：正文匹配 `fail`（正则）的已批卡发送失败且不再自动重试，其余发出 | — |
| `deliveryOf(hub, approvalId)` | 这张卡背后 outbox 行的 `{ status, error }`，没批准时为 null | 投递状态 |
| `mainThreadId(hub)` | 主对话线程的 id（侧栏行是 `thread-row-<id>`） | 线程 id |

还缺的场景可以直接用 `hub.ctl`（命令见 `scripts/clients-e2e-hub.ts` 的 `control`：`say`、`feishu_channel`、`run`、`delta`、`message`、`tool_start`、`tool_end`、`plan`、`end_run`、`send_card`、`task_start`、`node_hello`、`node_events`、`node_permission`、`drop`、`offline`，S6 的 `main_agent`（脚本扮演的主 agent 接管主对话：派活句调真 `task_start`，任务回告时回一句）和 `tasks`，S3 的 `feishu_user`、`feishu_flaky`、`delivery` 在文件末尾的 `s3Control`）。需要新命令就加到那个文件里，只用虚构数据。

## 加一个场景

```ts
// e2e/tests/e1-waiting.spec.ts
import { test, expect } from '../harness/fixtures.ts'
import { seedAskTask, seedSendCards } from '../harness/seed.ts'

test('E1-1 两张外发卡和一个等回答的任务：顶部显示等你 3', async ({ paired, hub }) => {
  await seedSendCards(hub, 2)
  await seedAskTask(hub)
  await expect(paired.getByTestId('waiting-count')).toHaveText('3')
})
```

规则：

1. **只按 `data-testid` 找元素**（`page.getByTestId(...)`）。不按文案、CSS 类或层级找；界面改得快，文案和结构会变。要断言的元素没有 test id，就在组件里加一个，与场景同一个 PR。
2. 断言状态优先用属性（如连接状态 `conn-status-pill` 的 `data-conn="live"`），其次才是 test id 元素里的文字。
3. 等待用 `expect(...).toBe...` 自带的重试，不写固定 `waitForTimeout`。
4. 只用虚构数据；提交前跑 `bash scripts/leak-guard.sh`。
5. 截图比对字体在 CI 和 macOS 上不同，只在本机跑（`test.skip(!!process.env.CI, ...)`），CI 只做结构和字号断言。
6. 文件名带验收编号（`e1-...spec.ts`、`e2-...spec.ts`），每个 `test` 标题以编号开头。
