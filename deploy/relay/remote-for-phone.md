# 手机连 Mac 上的主：VPS 上起只转密文的中继，本机打开第二中继开关

主在 Mac 上时，桌面走本机回环中继（`ut up` 起的那个），手机连不到它。做法（`docs/tech/06-relay.md`「开关」、S7-M2）：VPS 上起一个只转密文的中继，Mac 上的主**同时**往它注册；给手机出的配对码带这个中继的地址。中继看不到内容，伪造不了主（信任锚是配对码里的主公钥）。

这是新的公网入口，**全部由用户手动做**：仓库里没有任何东西会自动装它或打开它。下面的 `relay.example.com` 是占位，换成你自己的域名；主机名、IP、令牌一律不进仓库。

## 先知道的限制

- **Mac 合盖、睡眠、没开主时，手机什么都做不了**。中继会明确回「主不在线」（关闭码 4404），手机按退避重连，等主上线；不会误报成网络问题。
- 两个开关、两个令牌互不相干：`relay.enabled` + `RELAY_TOKEN` 管本机回环中继（`ut up` 每次启动会重写 `RELAY_TOKEN`）；`relay.remote.enabled` + `RELAY_REMOTE_TOKEN` 管 VPS 中继。
- 开关在主启动时读，改了要重启主才生效。

## 一、VPS 上（root）

如果 VPS 上**已经跑着**一个中继（比如服务器上的主用的 `sbot-relay`），不用再装：一个中继可以服务多个主，直接跳到第 3 步，在它的 `relay.yaml` 里加一条即可。

1. 装中继（从合并后的 `main` 检出，只绑 `127.0.0.1:7840`，不碰 nginx，不开任何公网端口）：

   ```bash
   sudo bash deploy/relay/install.sh --ut            # 装成 ut-relay；配置在 /etc/ut-relay/relay.yaml
   curl -fsS http://127.0.0.1:7840/healthz
   ```

2. 公网入口（这一步才把它暴露出去）：
   - DNS：`relay.example.com` 一条 A/AAAA 记录指到 VPS，**只解析、不经 CDN 代理**（少一家看元数据，WS 长连接不被掐）。
   - 证书：比如 `certbot certonly --nginx -d relay.example.com`。
   - nginx：拷 `deploy/relay/nginx-relay.conf.example`，把 `__HOST__` 全部换成 `relay.example.com`，放进站点目录，`nginx -t && systemctl reload nginx`。
   - 从外面验：`curl -fsS https://relay.example.com/healthz`。

3. 允许 Mac 上的主注册：先做完下面「二、Mac 上」的第 1 步拿到 `hub_pk` 和 `token_hash`，再编辑 `/etc/ut-relay/relay.yaml`（已有中继就编辑它自己的那份）：

   ```yaml
   hubs:
     - { hub_pk: "<ut status 里 relay.yaml 的 hub_pk>", token_hash: "<RELAY_REMOTE_TOKEN 的 sha256 hex>" }
   ```

   然后 `systemctl reload ut-relay`（SIGHUP，坏文件会留旧表并记一行，`journalctl --namespace=ut-relay -u ut-relay` 看）。

## 二、Mac 上（主所在的机器）

`<UT_HOME>` 是主的 home（`ut up` 默认 `~/.untread`，或 `UT_HOME` 指的目录）。

1. 生成远端令牌，直接写进 `secrets.env`，终端只打印它的 sha256（填进 VPS 的 `token_hash`）；令牌本身不显示、不进日志：

   ```bash
   t=$(openssl rand -base64 32 | tr -d '\n='); printf 'RELAY_REMOTE_TOKEN=%s\n' "$t" >> <UT_HOME>/secrets.env; printf '%s' "$t" | shasum -a 256 | cut -d' ' -f1; unset t
   ut status            # 抄「relay.yaml 的 hub_pk」那一行（公钥，不是秘密）
   ```

   `RELAY_REMOTE_TOKEN` 和 `RELAY_TOKEN` 一样，客户端改不了，只能在这台机器上改。

2. 打开第二中继开关。在桌面端设置里打开 `console.yaml` 的表单（标题「外部入口」），在「中继 › 远端中继（给手机）」里填地址、打开（会按放宽确认一次，管理通知一句），或者直接改 `<UT_HOME>/config/console.yaml`：

   ```yaml
   relay:
     enabled: true                                  # 本机回环中继，照旧
     url: ws://127.0.0.1:7840/v1/hub                # ut up 写的，不动
     remote:
       enabled: true                                # 默认 false；false 时主不往远端地址发起任何连接
       url: wss://relay.example.com/v1/hub
   ```

3. 重启主（退出再打开桌面端，或重跑 `ut up`）。`ut status` 应多一行 `远端中继  开，已连上`。没连上：多半是 `relay.yaml` 的 `hub_pk` / `token_hash` 没对上（中继回 401，主的日志里有 `relay refused registration`，带 `relay: remote`）。

## 三、手机重新配对

手机上的配对信息里只存一个中继地址。以前用回环地址的码配过的，那份配对连不上，要重配：

1. 在桌面端设备页或 `ut devices rm <id>` 删掉手机原来那台（如果有）。
2. 出一个给手机的码，任选其一（10 分钟、只能用一次，当密码看待）：
   - Mac 终端：`ut pair --phone`，手机扫二维码；
   - 飞书私聊里发 `/pair phone`（码会经过飞书服务器，§底3.8）。
   码里的中继地址是 `wss://relay.example.com/v1/peer`。开关还没开时码照出，但会提示现在连不上。
3. 手机 App 扫码或粘贴链接，配上后应显示已连接。合上 Mac 再看，应显示「等主上线」而不是报错。

## 撤掉

- Mac：`relay.remote.enabled: false`，重启主（立刻不再外连）；需要的话删 `secrets.env` 里的 `RELAY_REMOTE_TOKEN`。
- VPS：从 `relay.yaml` 删这条、`systemctl reload ut-relay`（被拿掉的主立刻断）；不再用就删 nginx 站点并 reload，`systemctl disable --now ut-relay`。
- 手机：设备页删掉它。
