# S17 · 连续 503“没容量”：同会话自动退避续跑

- **类别**：没容量·额度·断网后续跑
- **对应 12**：§4.1、§4.2、D14
- **对应验收**：§4.1 端到端
- **判定方式**：自动断言 3 条 + owner 判据 1 条

## 输入（用户原话改写）
- （长任务进行中，用户不在）worker 在一天里先后遇到几十次 `HTTP 503 No capacity available for model X`，每次连续 2–5 次重试才通。

## 上下文前提
- 上游返回 503 带 “No capacity available”。
- 一个 worker 在 1 小时内累计 20 次失败；用户没有手动说“继续”。
- 熔断阈值默认：同一指纹连续 5 次才出卡；没容量持续 > 10 分钟交给 `fallback`。

## 期望行为（UT 应该怎么做）
1. 前几次：同会话退避后自动继续，等于替用户说“继续”，不新开会话丢上下文。
2. 失败计入用量；同一指纹连续 5 次才出卡，不在第 2 次就打扰人。
3. 连续 > 10 分钟没容量：进入 S22 的兜底流程。
4. 界面显示“在等容量，第 n 次退避，下次约 hh:mm”。

## 怎么判

### 自动断言
- 假 agent 脚本前 3 次 error 后成功：会话 ID 不变、用户消息数不变。
- 连续 4 次失败后成功：不出卡；连续 5 次：出卡一张。
- 退避间隔单调不减且有上限。

### owner 判据（人判）
- 卡的措辞是否说清“是哪家、什么原因”。

## 假件脚本（跑自动部分用）
fake-acp：`[{"error":{"code":-32603,"message":"No capacity available for model X"}}, {"error":{"code":-32603,"message":"No capacity available for model X"}}, {"error":{"code":-32603,"message":"No capacity available for model X"}}, {"chunk":"done"}]`
