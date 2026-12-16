# 节点（`ut-node`）：agent 的登录环境与探针

给 S1 之后改节点的 agent。规约见 12 §2–§4；这里只记 12 没写死、实测后定下的做法。

## claude-agent-acp 的供应商环境（D22 轻活）

- **为什么**：有的机器上，我的 Claude Code 只靠 `~/.claude/settings.json` 的 `env` 段（`ANTHROPIC_BASE_URL`、`ANTHROPIC_AUTH_TOKEN`、各档默认模型）连上 API。D22 轻活用 `settingSources: []` 起适配器，它不读这一段，就去连默认端点：报 `Authentication required`，或卡到 `session/new` 60 秒超时。12-10 真机上分拣因此一直跑不起来。
- **做法**：节点每次起 claude-agent-acp 进程时读一次供应商环境，只设到这个子进程上：
  - 来源：`--claude-env-file <文件>`（节点本地 `KEY=VALUE`，必须 0600，否则拒读）；不给就读我的 Claude 设置的 `env` 段（`$CLAUDE_CONFIG_DIR/settings.json`，默认 `$HOME/.claude/settings.json`，取节点进程的真 `HOME`，不是 `--home`）；`--no-claude-env` 关掉。
  - 只取供应商和模型键：`ANTHROPIC_*`，加 `CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY}`、`CLAUDE_CODE_SKIP_*_AUTH`、`CLOUD_ML_REGION`、`AWS_REGION`。hooks、权限、插件和其余设置一概不带，`settingSources: []`、`tools: []` 照旧（D22）。
  - 每次起进程都重读，换了 token 不用重启节点；读失败只记一行（文件名和行号，不带值），照常起。
- **这是 agent 自己的登录**（和 agy 的一样），不是 UT 的密钥，但按密钥对待：值不进日志、事件、提示词、发往主的帧（`ProviderEnv` 的 `Debug` 只列键名）；凭据类的值（键名含 `TOKEN`/`KEY`/`SECRET`/`HEADERS`/`PASSWORD`，长度 ≥ 8）登记进节点进程内的脱敏器，适配器回显时打码；只给 claude-agent-acp（`AgentPatch::with_provider_env` 对 agy、pi、通用 agent 是空操作），不进 agy 或别的 agent。

## 探针

- **测什么**：起 agent、`initialize`、开一个不挂 MCP 的会话、问一句「Reply with OK.」。claude-agent-acp 按轻活的样子测（`tools: []`、`strictMcpConfig`、`settingSources: []`、`default` 模式）：轻活才依赖上面那份环境，而且不加载插件和设置，更快更省。失败原因上报前过脱敏器。
- **时限**：起进程 + `initialize` 30 秒；`session/new` 用会话层自己的 60 秒；那一轮 90 秒（旧值 30 秒。agy 冷会话首个 token 可到 12–20 s，见 `log.md` 12-10）。
- **什么时候测**：
  - 连上主（每次重连）：上次没通、或通了但已超过 10 分钟的才测；10 分钟内通过的直接复用。主重启、中继闪断不花模型调用。测完发整份 `NodeFrame::Probes` 和 `Version`。
  - 没通的：节点自己按 30 秒起、翻倍、封顶 5 分钟（README Q6「探针 5 分钟」）重测，直到通；每次测完发整份 `Probes`。不用等重连，也不用主发命令。
  - 通了的不定时重测：真实轮次比探针更准，每次探针都是一次模型调用。
  - `NodeCmd::Probe`：当场测那一个，回执之外也发整份 `Probes`。
  - 同一时刻只跑一批探针。
- **主怎么用**：`NodeHello.agents` 整份替换 `devices.probes_json`；`Probes` 只替换它列出的 agent，其余保留（兼容只发一个 agent 的老节点）。轻活挑节点（`pick_node_for`）和席位的「可接」都读这一列，所以 agent 后来通了，下一次轻活就能派到。
- **代价**：每台节点每个 agent，冷启动一次、之后只在没通时按退避测；一次探针一个极短的轮次（claude 轻活模式 12-10 实测约 3.5k 缓存写入 token、个位数输出 token；agy 一轮在上游是 2 次生成调用：会话标题 + 回答）。
- **agy 一轮没出声就超时**：原因后面补一句提示——agy 有没有列出斜杠命令（没列 = 还卡在加载技能/插件），以及节点用自己的进程打不开（3 秒内不返回）的档案软链（`~/.gemini/config`、`~/.gemini/antigravity-cli/skills`、`~/.agents` 下，`agy_profile.rs`）。打开放在独立线程上：卡在内核里的 open 取消不了，同一个目标只留一个线程，下次重测直接算卡住。
  - 12-10 真因：Mac 上 launchd 起的节点读不了 `~/Documents`（TCC），owner 档案里有技能软链指进 `~/Documents/...`，agy 每轮都卡在 `collectSkills`。这时真实轮次也一样卡，探针失败是对的；从终端起（继承终端的授权）就通。修法在 owner 侧：给节点进程该目录的权限（ad-hoc 签名的 `ut-node` 每次重编译可能都要重新授权），或把技能挪出受保护目录。

## 席位 run 不看探针

探针只管「可接」（拿席位：T1、T2/T3 选节点、T4/T5/T7），不管「守」：持有方的 agy 探针转成不通，既不收席位，也不挡主线 run。收席位只看 E1（心跳）和 E4（真实轮次的健康判定）。理由：探针一轮失败可能只是冷启动慢或网络一抖，真实轮次才是证据；让探针挡住主线，我发的消息就没人接了。见 `seat-state-machine.md` §3 E5。
