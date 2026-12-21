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
- `ut-node.service`：`ut` 账号，运行签名 release 中的 Rust `ut-node`，连接参数来自 root-only `/etc/ut/node.env`，`KillMode=control-group`，节点及其 ACP 子进程随升级、回滚一起托管。
- `ut-deploy.service`（oneshot，root）+ `ut-deploy.timer`（开机 2 分钟后，之后每 5 分钟）：跑 `/srv/data/ut-app/current/ut-deploy --if-new`——跑的是当前版里的 deployer，所以它随发布自己升级，回滚时也跟着回。
- 每个 unit 第一行是 `# managed-by: deploy/v030/install.sh`（`deploy.env` 也有），`install.sh` 和 `ut-deploy` 靠它区分 TS 的同名 unit。

## `ut-deploy` 做什么（`ut-deploy/`）
0. 被中途杀掉过（`state/pending` 在）先收尾，见第 11 条。定时器接着看：`current` 那版 hub 没在跑（`inactive`/`failed`）就先拉起来——**不联网**，GitHub 挂了也不耽误；该版最后一次切换后记录是 `FAILED` 的不拉。
1. 选版本：`--version <tag>` 就是它；否则用 GitHub API 列 release，只看 `ut-v` 开头、非 draft、非 prerelease、**版本号不带 `-` 后缀**（`ut-v0.31.0-rc.1` 是测试版，只能 `--version` 装）的，从高到低排（不用 GitHub 的 “latest”，客户端 release 也会抢它）。※
2. 取 `SHA256SUMS` + `.sig`，用**编译期烤入**的公钥（一把，换钥期间两把，任一）严格验签；不过就停，什么都不动。取 `VERSION` 对签名过的哈希，`VERSION` 必须就是第 1 步选的 tag（防止拿一个旧的合法签名版冒名）。自动模式下某一版验不过（签名、冒名、下载坏了）就记 `FAILED-PREP`（退避），**接着试下一个**，直到碰到线上那版或高水位为止——一个坏版本不会挡住后面所有升级。
3. 已经是这版 → 不切换。手动运行时，hub 不在跑、或该版最后一次切换后记录是 `FAILED`，就让它**重新过一遍健康关**（第 9 条）：过了记 `ok`、退出 0；没过记 `FAILED`、hub 保持停止、退出 1（`install.sh` 首版失败后重试靠这个，以前这里报成功但 hub 没起）。
4. 高水位 ※：`--if-new`（定时器）不装不高于「曾上线最高版本」的 tag；手动装更低的版本必须 `--version <tag> --allow-downgrade`。
5. `--if-new` 且这版**最后一次**切换后记录是 `FAILED` → 跳过（失败过、后来又起来过的不算）；准备阶段失败过（下载、磁盘、快照）→ 退避，10 分钟起每次翻倍、最多 6 小时；手动跑不受退避限制。
6. 按 tag 取本机架构的全部二进制，逐个 64 KiB 流式哈希对签名，必须有 `ut-hub` 和 `ut-deploy`；放进 `releases/<tag>/` 后先跑一次新版的 `ut-deploy --status`（跑不起来就不切：之后定时器跑的就是它）。
7. 动 unit 前确认 `ut-hub.service` 是我们装的（带 managed-by 行，或 `ExecStart` 在 `current/` 下），否则拒绝——切换前误跑不会停掉线上 TS 主。查剩余空间（`state/` 放得下快照、`/srv/ut` 放得下还原，各留 64 MiB）。`lstat` 预检 `ut.db*`：要么没有，要么是普通文件、只有一个硬链接、属主是 `/srv/ut` 的属主——不是就拒绝，**hub 不停**（打开时 `O_NOFOLLOW` 再查一遍）。
8. 写 `state/pending` → 停 `ut-hub` → 拷 `ut.db`（及 `-wal`/`-shm`）快照 → **快照路径写进 `pending`** → 切 `current` → 起 `ut-hub`。
9. 15 秒内**这一次启动**（按 systemd `InvocationID` 认，`Restart=always` 拉起的下一次不算）打印以 `hub up (` 开头的一行，且之后 5 秒仍是同一次启动在跑 → `ok`，记高水位（只有真起来过的版本才记；从没上线过的不记），`try-restart` 我们装的 `ut-relay`，清理旧版（留 `current`、上一版和最近 3 版）。
10. 否则：停 `ut-hub` → 还原快照（新版可能已迁移表结构）→ 写 `releases/<上一版>/ROLLBACK_FROM` → 切回 → 起 → 记 `FAILED … rolled back to …`，退出码 1。崩溃的版本不等满 15 秒。切回本身失败时 hub 保持停止（再起就是失败的那版），记录并退出码 1。没有上一版可回（首版失败）：撤掉 `current`，这样修好后重试就是重新装，而不是「已上线」。
11. 被中途杀掉（断电、OOM）：下次运行先看 `state/pending`，替它做完——`current` 已是新版就补做健康检查、不过就回滚（还原 `pending` 里的快照）；没切过、或回滚已经切回去了，就只把原版拉起来，不还原。任何一版被观察到起来过，立刻从 `pending` 里清掉快照：它之后写进 `ut.db` 的东西不会被下次运行用旧快照盖掉。
12. `deploys.log` 写不进去（磁盘满）不改变结果，只在 stderr 打出原本要记的那行（journal 留着）。

命令：`ut-deploy [--if-new] [--version <tag> [--allow-downgrade]] [--from <dir>] [--no-restart]`、`ut-deploy --status`。`--from` 用本地目录里的一版（首次安装）。同时只跑一个（`/srv/data/ut-app/.lock`）：定时器抢不到锁静默退出 0，手动抢不到退出 1。下载走系统 `curl`（`https` only）。

`ut-deploy` 自己判断是不是 root：是就做全部 root 专属检查（release `root:root`、`state/` 0700、`/srv/ut` 里文件的属主）；不是（`install.sh --prefix` 演练）就跳过这些，反正它也动不了 root 的东西。

测试：`cargo test -p ut-deploy`——`tests/deploy_rollback.rs` 在 `TempDir` 里用假二进制和假 systemd 跑「下载 → 验签 → 切换 → `hub up` 超时 → 回滚」，外加崩溃、起来又死、只是引用了 `hub up`、首版失败、回滚目标也起不来、切回失败、日志/还原失败、篡改、错钥、冒名 tag、换钥第二把、高水位、并发锁、清理、数据目录里的软链和硬链接、被中途打断、不是我们的 unit、磁盘不够、新 deployer 跑不起来。`tests/programs.rs` 用假 `systemctl`/`journalctl`/`curl` 跑生产用的 `Systemd` 和 `Https`。端到端（`deploy/v030/test/`，CI 的 `rust` job 跑）：`build-test-deployer.sh <dir>` 编一个**真** `ut-deploy`，编译期用 `UT_DEPLOY_TEST_KEYS` 烤入一次性公钥（只在编译期、且只在 debug 构建起作用；release 构建无论环境怎么设都烤 `release-signing.pub`，运行时也改不了）。`install.test.sh` 用它和假 `systemctl`/`journalctl`/`useradd`/`chown` 跑 `install.sh` 的真实路径（首版失败→修好→重试、已上线但起不来→重试、`--sync-cmd` 及其失败、钩子后数据不齐、等 TS deployer 超时、回滚某一步失败、篡改/错钥/两把钥）；`root.test.sh` 在 CI 里 `sudo` 跑，root 身份 + 真 deployer + 假 `systemctl`/`journalctl`/`curl`（生产用的 `Https`），全在临时目录：release 属主、root 专属目录校验、数据属主预检、`recover` 带快照还原（属主不变）、`stop`/`start` 失败、deployer 自己的锁、`install.sh` 等 TS deployer 的 `flock`（及超时）、`enable` 失败后回到 TS。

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

按 12 §9.3 的顺序（推荐流程：**首次拷贝 → `--replace-ts --sync-cmd …`**）：
1. 演练两遍（§9.3.1）：`deploy/v030/test/` 的两个测试是演练的自动版（假 `systemctl`）；同机手动演练用 `--prefix <dir>`，不设 `UT_INSTALL_FAKE_BIN` 时系统命令只打印不执行，下载来的 deployer 只跑只读的 `--status`，**碰不到线上 unit**。hub 只走 `shadow`，不连飞书长连接。
2. 按上面「首次安装」下载并放好一版到空目录。
3. **首次拷贝数据（§9.3.2，TS 主还在跑）**：`agent-home`（记忆 git、`self/`）、`self.yaml`、`config/`、`secrets.env` 拷进 `/srv/ut`，属主 `ut`，目录 0700、文件 0600。放哪、什么格式由 `ut-hub` 定，照它的说明。`--replace-ts` 停 TS 之前查不到 `config/` 和 `secrets.env` 就拒绝，什么都不动。
4. 中继：TS 的 `/etc/ut-relay/relay.yaml` 格式不同（`hub_pk`/`token_hash` → `hub_id`/`token_sha256`，见 S1 relay 包的 `crates/ut-relay/src/config.rs`），不能直接挪。新 hub 的 `hub_id` 由新 `hub.key` 派生、设备按新流程重新配对（§9.3.6），所以照新格式写一份 `/etc/ut/relay.yaml`（`root:ut-relay` 0640）。没写之前 `ut-relay` 不启，TS 的 `/etc/ut-relay/` 留着不动。
5. **在 tmux 里**（等 TS 部署最多 25 分钟，ssh 断了不能半路停）跑 ※：
   ```sh
   sudo bash deploy/v030/install.sh --from ~/ut-dl --replace-ts --sync-cmd 'timeout 600 rsync -a <TS 的数据>/ /srv/ut/ && chown -R ut:ut /srv/ut'
   ```
   `--sync-cmd` 是最后一次同步（第 3 步之后 TS 还在写的那部分），可以不给（那就只用第 3 步的拷贝）。它在 `bash -euo pipefail` 下跑：中间任一步或管道里任一段失败都算失败。别用 `rsync --delete`：第二次切换时它会删掉新主自己写的 `ut.db`。建议包一层 `timeout`，钩子挂住时 TS 一直停着。它依次：
   - 拷贝、验签、全部预检（上面「首次安装」那些，外加第 3 步的数据检查）——**到这里线上什么都没动**；
   - 建备份目录 `/etc/ut/ts-backup-<时间>-XXXX`，**立刻打印它和回滚命令**（会话断了也知道去哪找）；记下每个 TS unit 是否 enabled；
   - `disable --now ut-deploy.timer`，然后**等**正在跑的 TS 部署结束（持 `/srv/data/ut-hub-app/.lock`、`ut-deploy.service` 不再是 `activating`，最多 25 分钟），不在半路杀掉它；
   - 对每个**没有** managed-by 行的同名 unit（`ut-hub`、`ut-relay`、`ut-deploy.service`/`.timer`、`ut-node`）：`disable --now`，挪进备份目录的 `units/`——这一步就是 §9.3.3「停 TS 主」；
   - 不是我们的 `/etc/ut/deploy.env`、不是我们的 `/usr/local/bin/ut`、`/usr/local/bin/sbot` 挪进同一个备份目录；
   - TS 已停、不再写数据：跑 `--sync-cmd`，然后**再查一次** `/srv/ut` 里数据齐不齐；
   - 照首次安装装新 unit、用新 deployer 起新主（过 `hub up` 关），再自己查一次 `ut-hub.service` 是 `active`；
   - 从停 TS 起任何一步失败（钩子失败、数据不齐、新主起不来、`enable` 失败），`trap` 自动按备份把 TS 放回去并拉起原先 enabled 的 unit；修好原因后再跑一遍 `--replace-ts` 即可；
   - TS 的 `/srv/data/ut-hub*` 一个字节不动（旧库只读存档，§9.3.3）。
6. 回滚（§9.3.7）：`sudo bash deploy/v030/install.sh --rollback-to-ts /etc/ut/ts-backup-<…>`——停用并删除新 unit，把备份的 TS unit、`deploy.env`、`ut`/`sbot` 放回去，按备份里记的 enabled 状态 `enable --now`。某一步失败也接着做后面的，最后汇总报错、退出码非 0。空备份拒绝。`/srv/ut` 和 `/srv/data/ut-app` 留着查。
7. 切换成功、观察一段时间后，TS 的 `/usr/local/lib/ut/ut-deploy`、`/srv/data/ut-hub-app` 等由 owner 决定何时清理；仓库内旧 TS 部署目录已于 Wave 2B 清理（历史存档见 `archive/ts-final-20261221` tag 与 `docs/ts-freeze` 分支）。

## 待真机
- 真 systemd 下的 `InvocationID` / `journalctl _SYSTEMD_INVOCATION_ID=` 判活、`Type=exec` 起不来时的立即回滚，测试里是假 systemd。
- Ubuntu 22.04 自带 OpenSSL 3.0.2 下 `openssl pkeyutl -rawin` 验 Ed25519（`install.sh` 和 `publish` 都用；本机 OpenSSL 4.1 过）。
- 第一次真发版（`RELEASE.md`）和第一次 `install.sh --replace-ts`，都要 owner 在场。
- `/srv/data` 本身须 root 所有、他人不可写（`ut-deploy` 只查 `/srv/data/ut-app` 及以下；上一级能被别人改名替换就白查了）。装机时确认一次。
- `ut-node` 由本目录随 v0.30 Rust release 安装和托管。首次安装或切换时，先写 root-only `/etc/ut/node.env`，至少提供 `UT_NODE_RELAY`、`UT_NODE_HUB_KEY`、`UT_NODE_DEVICE_ID`、`UT_NODE_IDENTITY`，再执行安装器。`--replace-ts` 会停用并备份 TS 的 `ut-node.service`，成功后启用 Rust unit。回滚会按备份恢复 TS unit。Mac 节点使用 `deploy/v030/macos/com.untread.rs.node.plist.in`，填入同一配对信息后由 launchd 管理。
