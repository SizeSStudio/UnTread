# v0.30 服务端部署（`ut-deploy` + systemd，12 §7.2 G1、§9.2、§9.3）

发布产物和签名：`RELEASE.md`。这里讲服务器上怎么装、怎么升、怎么从 TS 切过来。**`deploy/` 下其他目录是 TS 的，切换前别动。**

## 布局（§9.2 新名）
| 路径 | 属主 / 权限 | 内容 |
|---|---|---|
| `/srv/ut/releases/<tag>/` | `root:ut` 0750 | 某一版：`ut-hub`、`ut`、`ut-relay`、`ut-node`、`ut-deploy` + `VERSION`、`SHA256SUMS`、`SHA256SUMS.sig`；回滚过来的那版多一个 `ROLLBACK_FROM`（内容是失败的 tag） |
| `/srv/ut/current` | 软链 | → `releases/<tag>`，unit 都从这里跑；切换是建新链再 `rename` 覆盖，任何时刻都有一个 `current` |
| `/srv/ut/deploys.log` | root | `<unix 秒> <tag> ok\|FAILED\|staged prev=<tag\|->[ 说明]` |
| `/srv/data/ut-app/` | `ut:ut` 0700 | 主的 `UT_HOME`（`ut.db`、`config/`、`blobs/` …）；`backups/deploy/<秒>-<tag>/` 是每次切换前的 `ut.db` 快照，留 3 份 |
| `/etc/ut/deploy.env` | 0644 | `ut-deploy` 的设置（`deploy.env.in`，全是默认值，无密钥） |
| `/etc/ut/relay.yaml` | 0644 | 中继配置（hub 公钥、令牌哈希），有它才启 `ut-relay` |

账号 `ut`（§9.2，D18：VPS 节点默认也用它）。代码目录 `root:ut` 且不在 `ReadWritePaths` 里：服务能跑自己的代码，改不了。

## unit（`systemd/`）
- `ut-hub.service`：`/srv/ut/current/ut-hub`，`UT_HOME=/srv/data/ut-app`，`Type=exec`，`Restart=always`。
- `ut-relay.service`：`/srv/ut/current/ut-relay --config /etc/ut/relay.yaml`，可选。
- `ut-deploy.service`（oneshot，root）+ `ut-deploy.timer`（开机 2 分钟后，之后每 5 分钟）：跑 `/srv/ut/current/ut-deploy --if-new`——跑的是当前版里的 deployer，所以它随发布自己升级，回滚时也跟着回。
- 每个 unit 第一行是 `# managed-by: deploy/v030/install.sh`，`install.sh` 靠它区分 TS 的同名 unit。

## `ut-deploy` 做什么（`ut-deploy/`）
1. 取 `SHA256SUMS` + `.sig`（`--if-new` 默认取 GitHub `releases/latest`），用**编译期烤入**的公钥严格验签；不过就停，什么都不动。
2. 取 `VERSION`，对签名过的哈希；`--version <tag>` 时 `VERSION` 必须就是这个 tag（防止拿一个旧的合法签名版冒名）。
3. 已经是这版 → 什么都不做；`--if-new` 且这版失败过 → 跳过（不反复重启）。
4. 按 `VERSION` 里的 tag 取本机架构的全部二进制，逐个 64 KiB 流式哈希对签名，全过才放进 `releases/<tag>/`。
5. 停 `ut-hub` → 拷 `ut.db`（及 `-wal`/`-shm`）快照 → 切 `current` → 起 `ut-hub`。
6. 15 秒内**这一次启动**（按 systemd `InvocationID` 认，`Restart=always` 拉起的下一次不算）打印 `hub up` 且仍在跑 → `ok`，再 `try-restart` `ut-relay`，清理旧版（留 `current`、上一版和最近 3 版）。
7. 否则：停 `ut-hub` → 还原快照（新版可能已迁移表结构）→ 写 `releases/<上一版>/ROLLBACK_FROM` → 切回 → 起 → 记 `FAILED … rolled back to …`，退出码 1。崩溃的版本不等满 15 秒。

命令：`ut-deploy [--if-new] [--version <tag>] [--from <dir>] [--no-restart]`、`ut-deploy --status`。`--from` 用本地目录里的一版（首次安装）。同时只跑一个（`/srv/ut/.lock`）。下载走系统 `curl`（`https` only）。

测试：`cargo test -p ut-deploy`——`tests/deploy_rollback.rs` 在 `TempDir` 里用假二进制和假 systemd 跑「下载 → 验签 → 切换 → `hub up` 超时 → 回滚」，外加崩溃回滚、首版失败、篡改、错钥、冒名 tag、`--no-restart`。`bash deploy/v030/test/install.test.sh` 用一次性密钥在 `--prefix` 下跑 `install.sh` 全部模式（CI 的 `check` job 也跑）。

## 首次安装（干净的机器）
```sh
mkdir -p ~/ut-dl && cd ~/ut-dl          # 空目录，只放这一版
for f in SHA256SUMS SHA256SUMS.sig VERSION ut-x86_64-linux ut-hub-x86_64-linux ut-relay-x86_64-linux \
         ut-node-x86_64-linux ut-deploy-x86_64-linux; do
  curl -fsSLO "https://github.com/SizeSStudio/UnTread/releases/download/<tag>/$f"; done
sudo bash <checkout>/deploy/v030/install.sh --from ~/ut-dl
```
`install.sh` 先用 `openssl` 拿 checkout 里的 `release-signing.pub` 验签、`sha256sum -c`（第一个 `ut-deploy` 不能自己担保自己），再建账号和目录、装 unit 和 `deploy.env`、用下载的 `ut-deploy --from` 装第一版（同样过 15 秒 `hub up` 关），最后 `enable ut-hub`、`enable --now ut-deploy.timer`，有 `relay.yaml` 才启 `ut-relay`。旁边装着 TS 的同名 unit 时拒绝执行。

## §9.3 切换时怎么替换 TS 的同名 unit
线上 green VPS 现在跑的是 TS 的 `ut-hub.service`、`ut-deploy.service` + `ut-deploy.timer`（`deploy/hub/`，可能还有 `deploy/relay/` 的 `ut-relay.service`），名字和这里一模一样，**两套不能同时装**。TS 的代码和数据在 `/srv/data/ut-hub-app`、`/srv/data/ut-hub`，和新路径不重叠；冲突的只有 unit 名、`/etc/ut/deploy.env`（键名不同，但同一个文件）和 `/usr/local/bin/ut`（+ `sbot` 链接）。

按 12 §9.3 的顺序：
1. 演练两遍（§9.3.1）：在另一台机器或同机 `--prefix` 下跑 `install.sh --replace-ts`；`bash deploy/v030/test/install.test.sh` 就是这个演练的自动版。hub 只走 `shadow`，不连飞书长连接。
2. 按上面「首次安装」下载并放好一版到空目录。
3. `sudo bash deploy/v030/install.sh --from ~/ut-dl --replace-ts`，它依次：
   - 先验签（不过就什么都不动）；
   - `disable --now ut-deploy.timer`、停 `ut-deploy.service`（免得 TS 的 deployer 中途把 TS 主拉起来）；
   - 对每个**没有** managed-by 行的同名 unit：`disable --now`，挪进 `/etc/ut/ts-backup-<时间>/units/`——这一步就是 §9.3.2「停 TS 主」；
   - `/etc/ut/deploy.env`、`/usr/local/bin/ut`、`/usr/local/bin/sbot` 挪进同一个备份目录；
   - 照首次安装装新 unit、起新主；打印回滚命令。
   - TS 的 `/srv/data/ut-hub*` 一个字节不动（旧库只读存档，§9.3.2）。
4. §9.3.3 的数据搬迁（`agent-home`、`self.yaml`、配置、`secrets.env` 进 `/srv/data/ut-app`，属主 `ut`，0600/0700）不在 `install.sh` 里：放哪、什么格式由 `ut-hub` 定，切换时照它的说明手动拷，再 `systemctl restart ut-hub`。
5. 回滚（§9.3.7）：`sudo bash deploy/v030/install.sh --rollback-to-ts /etc/ut/ts-backup-<时间>`——停用并删除新 unit，把备份的 TS unit、`deploy.env`、`ut`/`sbot` 放回去，`enable --now` TS 的 `ut-hub`（和备份里有的 `ut-relay`、`ut-deploy.timer`）。`/srv/ut` 和 `/srv/data/ut-app` 留着查。
6. 切换成功、观察一段时间后，TS 的 `/usr/local/lib/ut/ut-deploy`、`/srv/data/ut-hub-app` 等由 owner 决定何时清理；`deploy/hub/` 等 TS 目录在 W7 删。

## 待真机
- 真 systemd 下的 `InvocationID` / `journalctl _SYSTEMD_INVOCATION_ID=` 判活、`Type=exec` 起不来时的立即回滚，测试里是假 systemd。
- 第一次真发版（`RELEASE.md`）和第一次 `install.sh --replace-ts`，都要 owner 在场。
- `ut-node` 的 unit 不在这里（节点那包定），`ut-deploy` 只发它的二进制。
