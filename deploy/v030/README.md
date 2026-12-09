# v0.30 服务端部署（`ut-deploy` + systemd，12 §7.2 G1、§9.2、§9.3）

发布产物和签名：`RELEASE.md`。这里讲服务器上怎么装、怎么升、怎么从 TS 切过来。**`deploy/` 下其他目录是 TS 的，切换前别动。**

## 布局（§9.2，与旧布局一一对应）※
| 路径 | 属主 / 权限 | 内容 | 旧 |
|---|---|---|---|
| `/srv/ut/` | `ut:ut` 0700 | 主的 `UT_HOME`：`config/`、`secrets.env`（0600）、`ut.db`、`agent-home/`、`blobs/` … | `/srv/sbot` |
| `/srv/data/ut-app/releases/<tag>/` | `root:root` 0755 | 某一版：`ut-hub`、`ut`、`ut-relay`、`ut-node`、`ut-deploy` + `VERSION`、`SHA256SUMS`、`SHA256SUMS.sig`；回滚过来的那版多一个 `ROLLBACK_FROM`（内容是失败的 tag） | `/srv/data/sbot-app` |
| `/srv/data/ut-app/current` | 软链 | → `releases/<tag>`，unit 都从这里跑；切换是建新链再 `rename` 覆盖，任何时刻都有一个 `current` | |
| `/srv/data/ut-app/deploys.log` | root | `<unix 秒> <tag> ok\|FAILED\|FAILED-PREP\|staged prev=<tag\|->[ 说明]` | |
| `/srv/data/ut-app/state/` | `root:root` **0700** | `high-water`（曾上线最高版本）、`pending`（停了 hub 还没出结果的那次部署）、`backups/<秒>-<tag>/`（每次切换前的 `ut.db` 快照，留 3 份） | |
| `/etc/ut/deploy.env` | 0644 | `ut-deploy` 的设置（`deploy.env.in`，全是默认值，无密钥） | `/etc/sbot` |
| `/etc/ut/relay.yaml` | `root:ut-relay` 0640 | 中继配置（hub id、令牌哈希），有它才启 `ut-relay` | |

- 代码是公开的，release 目录 0755、`root` 所有：`ut-relay` 用自己的账号也能跑，任何服务账号都改不了。
- `/srv/ut` 是 `ut` 可写的。`ut-deploy` 以 root 运行，对它只做三件事：`O_NOFOLLOW` 打开 `ut.db*` 拷出快照（必须是普通文件、只有一个硬链接、属主是 `/srv/ut` 的属主，否则拒绝、hub 不停）；还原时 `O_EXCL` 新建临时文件、`fchown` 给 `/srv/ut` 的属主、`rename` 覆盖；删 `-wal`/`-shm` 用 `unlink`（删链接本身，不跟随）。快照、清理只在 root 专属的 `state/` 和 `releases/` 里。
- 账号：`ut`（主；D18：VPS 节点默认也用它）、`ut-relay`（中继，同 TS）。

## unit（`systemd/`）
- `ut-hub.service`：`/srv/data/ut-app/current/ut-hub`，`UT_HOME=/srv/ut`，`Type=exec`，`Restart=always`，`MemoryMax=1536M`（同 TS）。
- `ut-relay.service`：`ut-relay` 账号，`/srv/data/ut-app/current/ut-relay --config /etc/ut/relay.yaml`，`InaccessiblePaths=/srv/ut`，可选。
- `ut-deploy.service`（oneshot，root）+ `ut-deploy.timer`（开机 2 分钟后，之后每 5 分钟）：跑 `/srv/data/ut-app/current/ut-deploy --if-new`——跑的是当前版里的 deployer，所以它随发布自己升级，回滚时也跟着回。
- 每个 unit 第一行是 `# managed-by: deploy/v030/install.sh`（`deploy.env` 也有），`install.sh` 和 `ut-deploy` 靠它区分 TS 的同名 unit。

## `ut-deploy` 做什么（`ut-deploy/`）
1. 选版本：`--version <tag>` 就是它；否则用 GitHub API 列 release，只看 `ut-v` 开头、非 draft、非 prerelease 的，取版本号最高的（不用 GitHub 的 “latest”，客户端 release 也会抢它）。※
2. 取 `SHA256SUMS` + `.sig`，用**编译期烤入**的公钥（一把，换钥期间两把，任一）严格验签；不过就停，什么都不动。取 `VERSION` 对签名过的哈希，`VERSION` 必须就是第 1 步选的 tag（防止拿一个旧的合法签名版冒名）。
3. 已经是这版 → 不切换；但 hub 是 `inactive`/`failed` 就拉起（这版记过 `FAILED` 的除外）。
4. 高水位 ※：`--if-new`（定时器）不装不高于「曾上线最高版本」的 tag；手动装更低的版本必须 `--version <tag> --allow-downgrade`。
5. `--if-new` 且这版切换后失败过 → 跳过；准备阶段失败过（下载、磁盘、快照）→ 退避，10 分钟起每次翻倍、最多 6 小时；手动跑不受退避限制。
6. 按 tag 取本机架构的全部二进制，逐个 64 KiB 流式哈希对签名，必须有 `ut-hub` 和 `ut-deploy`；放进 `releases/<tag>/` 后先跑一次新版的 `ut-deploy --status`（跑不起来就不切：之后定时器跑的就是它）。
7. 动 unit 前确认 `ut-hub.service` 是我们装的（带 managed-by 行，或 `ExecStart` 在 `current/` 下），否则拒绝——切换前误跑不会停掉线上 TS 主。查剩余空间（`state/` 放得下快照、`/srv/ut` 放得下还原，各留 64 MiB）。
8. 写 `state/pending` → 停 `ut-hub` → 拷 `ut.db`（及 `-wal`/`-shm`）快照 → 切 `current` → 起 `ut-hub`。
9. 15 秒内**这一次启动**（按 systemd `InvocationID` 认，`Restart=always` 拉起的下一次不算）打印以 `hub up (` 开头的一行，且之后 5 秒仍是同一次启动在跑 → `ok`，记高水位，`try-restart` 我们装的 `ut-relay`，清理旧版（留 `current`、上一版和最近 3 版）。
10. 否则：停 `ut-hub` → 还原快照（新版可能已迁移表结构）→ 写 `releases/<上一版>/ROLLBACK_FROM` → 切回 → 起 → 记 `FAILED … rolled back to …`，退出码 1。崩溃的版本不等满 15 秒。切回本身失败时 hub 保持停止（再起就是失败的那版），记录并退出码 1。
11. 被中途杀掉（断电、OOM）：下次运行先看 `state/pending`，替它做完——`current` 已是新版就补做健康检查、不过就回滚；没切过就把原版拉起来。
12. `deploys.log` 写不进去（磁盘满）不改变结果，只在 stderr 打出原本要记的那行（journal 留着）。

命令：`ut-deploy [--if-new] [--version <tag> [--allow-downgrade]] [--from <dir>] [--no-restart]`、`ut-deploy --status`。`--from` 用本地目录里的一版（首次安装）。同时只跑一个（`/srv/data/ut-app/.lock`）：定时器抢不到锁静默退出 0，手动抢不到退出 1。下载走系统 `curl`（`https` only）。

测试：`cargo test -p ut-deploy`——`tests/deploy_rollback.rs` 在 `TempDir` 里用假二进制和假 systemd 跑「下载 → 验签 → 切换 → `hub up` 超时 → 回滚」，外加崩溃、起来又死、只是引用了 `hub up`、首版失败、回滚目标也起不来、切回失败、日志/还原失败、篡改、错钥、冒名 tag、换钥第二把、高水位、并发锁、清理、数据目录里的软链和硬链接、被中途打断、不是我们的 unit、磁盘不够、新 deployer 跑不起来。`tests/programs.rs` 用假 `systemctl`/`journalctl`/`curl` 跑生产用的 `Systemd` 和 `Https`。`bash deploy/v030/test/install.test.sh` 用一次性密钥和假 `systemctl`/`useradd`/`chown` 跑 `install.sh` 的真实路径（含执行下载来的 deployer），CI 的 `check` job 也跑。

## 首次安装（干净的机器）
```sh
mkdir -p ~/ut-dl && cd ~/ut-dl          # 空目录，只放这一版
for f in SHA256SUMS SHA256SUMS.sig VERSION ut-x86_64-linux ut-hub-x86_64-linux ut-relay-x86_64-linux \
         ut-node-x86_64-linux ut-deploy-x86_64-linux; do
  curl -fsSLO "https://github.com/SizeSStudio/UnTread/releases/download/<tag>/$f"; done
sudo bash <checkout>/deploy/v030/install.sh --from ~/ut-dl
```
`install.sh` 先把这一版拷进 root 专属的临时目录（二进制 `install -m 0755`；下载件是 0644，直接执行会 126），对**拷贝**用 `openssl` 拿 checkout 里的 `release-signing.pub` 验签、`sha256sum -c`（第一个 `ut-deploy` 不能自己担保自己；`openssl` 的报错原样打印）。再做预检：建账号 `ut`、`ut-relay`，`/srv/ut` 是目录、`secrets.env` 若在则 0600 且属 `ut`，新版 `ut-deploy --status` 能在这台机器上跑。然后建目录、装 unit 和 `deploy.env`、用拷贝里的 `ut-deploy --from` 装第一版（同样过 `hub up` 关），最后 `enable ut-hub`、`enable --now ut-deploy.timer`，有 `relay.yaml` 才启 `ut-relay`。旁边装着 TS 的同名 unit 时拒绝执行。

## §9.3 切换时怎么替换 TS 的同名 unit
线上 green VPS 现在跑的是 TS 的 `ut-hub.service`、`ut-deploy.service` + `ut-deploy.timer`（`deploy/hub/`）、`ut-node.service`（`deploy/node/`），可能还有 `deploy/relay/` 的 `ut-relay.service`，名字和这里一样，**两套不能同时装**。TS 的代码和数据在 `/srv/data/ut-hub-app`、`/srv/data/ut-hub`、`/srv/data/ut-h`，和新路径不重叠；冲突的只有 unit 名、`/etc/ut/deploy.env`（同一个文件）和 `/usr/local/bin/ut`（+ `sbot` 链接）。账号 `ut` 两边共用（TS 主也用它，已存在就不动）。

按 12 §9.3 的顺序：
1. 演练两遍（§9.3.1）：`bash deploy/v030/test/install.test.sh` 是演练的自动版（假 `systemctl`）；同机手动演练用 `--prefix <dir>`，不设 `UT_INSTALL_FAKE_BIN` 时只打印系统命令、不执行下载来的 deployer，**碰不到线上 unit**。hub 只走 `shadow`，不连飞书长连接。
2. 按上面「首次安装」下载并放好一版到空目录。
3. **先搬数据（§9.3.3，TS 主还在跑）**：`agent-home`（记忆 git、`self/`）、`self.yaml`、`config/`、`secrets.env` 拷进 `/srv/ut`，属主 `ut`，目录 0700、文件 0600。放哪、什么格式由 `ut-hub` 定，照它的说明。新 hub 第一次起来就读这些，所以要在停 TS 之前放好；`--replace-ts` 查不到 `config/` 和 `secrets.env` 就拒绝，什么都不动。
4. 中继：TS 的 `/etc/ut-relay/relay.yaml` 格式不同（`hub_pk`/`token_hash` → `hub_id`/`token_sha256`，见 S1 relay 包的 `crates/ut-relay/src/config.rs`），不能直接挪。新 hub 的 `hub_id` 由新 `hub.key` 派生、设备按新流程重新配对（§9.3.6），所以照新格式写一份 `/etc/ut/relay.yaml`（`root:ut-relay` 0640）。没写之前 `ut-relay` 不启，TS 的 `/etc/ut-relay/` 留着不动。
5. `sudo bash deploy/v030/install.sh --from ~/ut-dl --replace-ts`，它依次：
   - 拷贝、验签、全部预检（上面「首次安装」那些，外加第 3 步的数据检查）——**到这里线上什么都没动**；
   - 记下每个 TS unit 是否 enabled，进 `/etc/ut/ts-backup-<时间>-XXXX/enabled`；
   - `disable --now ut-deploy.timer`，然后**等**正在跑的 TS 部署结束（持 `/srv/data/ut-hub-app/.lock`、`ut-deploy.service` 不再是 `activating`，最多 25 分钟），不在半路杀掉它；
   - 对每个**没有** managed-by 行的同名 unit（`ut-hub`、`ut-relay`、`ut-deploy.service`/`.timer`、`ut-node`）：`disable --now`，挪进备份目录的 `units/`——这一步就是 §9.3.2「停 TS 主」；
   - 不是我们的 `/etc/ut/deploy.env`、不是我们的 `/usr/local/bin/ut`、`/usr/local/bin/sbot` 挪进同一个备份目录；
   - 照首次安装装新 unit、起新主；打印回滚命令；
   - 从停 TS 起任何一步失败，`trap` 自动按备份把 TS 放回去并拉起原先 enabled 的 unit；
   - TS 的 `/srv/data/ut-hub*` 一个字节不动（旧库只读存档，§9.3.2）。
6. 回滚（§9.3.7）：`sudo bash deploy/v030/install.sh --rollback-to-ts /etc/ut/ts-backup-<…>`——停用并删除新 unit，把备份的 TS unit、`deploy.env`、`ut`/`sbot` 放回去，按备份里记的 enabled 状态 `enable --now`。空备份拒绝。`/srv/ut` 和 `/srv/data/ut-app` 留着查。
7. 切换成功、观察一段时间后，TS 的 `/usr/local/lib/ut/ut-deploy`、`/srv/data/ut-hub-app` 等由 owner 决定何时清理；`deploy/hub/` 等 TS 目录在 W7 删。

## 待真机
- 真 systemd 下的 `InvocationID` / `journalctl _SYSTEMD_INVOCATION_ID=` 判活、`Type=exec` 起不来时的立即回滚，测试里是假 systemd。
- Ubuntu 22.04 自带 OpenSSL 3.0.2 下 `openssl pkeyutl -rawin` 验 Ed25519（`install.sh` 和 `publish` 都用；本机 OpenSSL 4.1 过）。
- 第一次真发版（`RELEASE.md`）和第一次 `install.sh --replace-ts`，都要 owner 在场。
- `ut-node` 的 unit 不在这里（节点那包定），`ut-deploy` 只发它的二进制；`--replace-ts` 只停用并备份 TS 的 `ut-node.service`。
