# v0.30 服务端发布（12 §7.2 G1：VPS 不编译）

`.github/workflows/release-v030.yml`。打 `ut-v<主>.<次>.<补丁>` tag（如 `ut-v0.30.0`）触发；带 `-` 后缀的（如 `ut-v0.31.0-rc.1`）是测试版，自动发成 **prerelease**，线上 `ut-deploy` 自动模式不拿，只有显式 `--version` 才装。和客户端的 `client-v*` 分开。两种 release 在 GitHub 上都**不标 latest**（`--latest=false`）：服务端不看 GitHub 的 “latest”，`ut-deploy` 自己列 release、按 `ut-v` 前缀挑版本号最高的（`README.md`）。

## 产物（一个 GitHub release）
| 文件 | 内容 |
|---|---|
| `<bin>-<arch>-linux` | `bin` ∈ `ut`、`ut-hub`、`ut-relay`、`ut-node`、`ut-deploy`（`ut-hub`/`ut-relay`/`ut-node`/`ut-deploy` 四个包的全部 bin，去掉测试用的 `fake-acp`；这五个缺一个就不发，`ut-deploy` 也是必需的：服务器只靠 release 自带的 deployer 升级）；`arch` ∈ `x86_64`、`aarch64`。glibc 动态链接，下限 2.35（Ubuntu 22.04 构建机），日志里打印每个文件实际需要的最高 glibc 版本 |
| `VERSION` | 两行：tag、提交 SHA |
| `SHA256SUMS` | 上面所有文件，每行 `<sha256 hex>  <文件名>`，按文件名字节序排，`sha256sum -c` 可直接用 |
| `SHA256SUMS.sig` | Ed25519 对 `SHA256SUMS` 原始字节的签名，64 字节二进制（纯 Ed25519，不预哈希） |

信任链：`ut-deploy` 编译期烤入的公钥（一把，换钥期间两把）→ `SHA256SUMS.sig` → `SHA256SUMS` → 每个文件。`VERSION` 也在 `SHA256SUMS` 里，所以版本号同样受签名保护。

谁能让服务器跑新代码：只有 owner。真正的闸是两道：打 `ut-v*` tag 只有 owner 能做（tag 规则），签名还要 owner 在浏览器里批一次（`release` environment 的 Required reviewers）。`publish` 第一步查被签的提交已经在 `refactor/rust-v030` 或 `main` 上，这是**防误打 tag**（打在侧分支、没合的 PR 上），不是权限闸。

## 流水线怎么隔离密钥
- `build`（每架构一台原生 runner，不交叉编译）：`cargo build --release --locked`，**不碰任何 secret、不用构建缓存**——依赖的 build script 在这里跑，碰不到私钥，也不吃 PR 留下的缓存。
- `publish`：第一步查 tag 指的提交是 `refactor/rust-v030` 或 `main` 的祖先，不是就失败（防误打 tag；权限靠上面两道闸）。然后 sparse checkout 拿 `release-signing.pub`（历史按需取 blob，只为上面的祖先检查），下载两份产物，生成 `VERSION`、`SHA256SUMS`，用 secret 签名，再用仓库里的公钥验一遍（私钥和烤入的任何一把公钥都不配对就失败，不发布），最后建 release。私钥写进 `$RUNNER_TEMP` 的 0600 文件，步骤结束删掉；不打印。
- 工具链锁到具体版本（workflow 里的 `RUSTUP_TOOLCHAIN`，不跟浮动的 `stable`），升级走 PR。
- action 一律锁 commit SHA。

## owner 要在 GitHub 上配的
1. **Environment `release`**（Settings → Environments）：
   - Deployment branches and tags → 只允许 tag 规则 `ut-v*`。
   - **Required reviewers 必配**：填自己；**不要**勾 “Prevent self-review”（tag 是自己推的，勾了自己就批不了）。每次发布 `publish` 停在 “Waiting”，owner 在浏览器里看一眼 tag 和提交再点批准；不批就不签。
   - Environment secret **`UT_RELEASE_SIGNING_KEY`**：私钥 PEM 全文（见下）。放 environment 而不是仓库级，别的 workflow 拿不到。
2. **Tag 保护**（Settings → Rules → Rulesets → New tag ruleset）：目标 `ut-v*`，限制创建 / 更新 / 删除只有自己（bypass list），防止别人推 tag 触发签名。
3. **给 agent 用的 token 不能有这两项权限**：推 `ut-v*` tag（bypass list 里只有 owner 本人账号；agent 不用 owner 的完整 token，用 fine-grained token 或单独账号，不进 bypass list）和批 deployment（不在 `release` 的 reviewers 里）。否则上面两道闸对 agent 等于没有。
4. **Actions 权限**（Settings → Actions → General）：保持 “Read repository contents”。`publish` 在 job 里单独要 `contents: write`，不用改全局。
5. ARM runner：`ubuntu-22.04-arm` 对公开仓库免费可用，不用配；仓库若改私有，需要换成付费 larger runner 或改交叉编译。

## 签名密钥
生成（在自己的机器上，私钥不进仓库、不进任何 agent 上下文）：
```sh
openssl genpkey -algorithm ed25519 -out ut-release.pem        # 私钥，PEM
chmod 600 ut-release.pem
openssl pkey -in ut-release.pem -pubout -outform DER | tail -c 32 | xxd -p -c 64   # 公钥 64 位 hex
```
- 私钥：整个 PEM 文件内容粘进 `release` environment 的 `UT_RELEASE_SIGNING_KEY`；本地离线备份一份（密码管理器），然后删掉明文文件。
- 公钥：把 `deploy/v030/release-signing.pub` 里的 `PLACEHOLDER-…` 那一行换成上面打印的 64 位 hex，开 PR 合进去。之后编出来的 `ut-deploy` 才认这把钥；占位符状态下 `ut-deploy` 拒绝部署，`publish` 拒绝发布。
- 公钥文件可以有**两行**（现用 + 下一把）：`ut-deploy` 和 `publish` 都是任一把验过即可，多于两行拒绝。
- 换钥（计划内）：
  1. 生成新钥对，把新公钥作为**第二行**加进 `release-signing.pub`（第一行旧钥不动），PR 合进去。
  2. 用**旧**私钥（secret 还没换）发一版：线上 `ut-deploy` 用旧钥验过、切过去；这版里的 `ut-deploy` 两把都认。
  3. **先确认线上已是第 2 步那版**（服务器上 `sudo /srv/data/ut-app/current/ut-deploy --status` 显示的 tag 就是它，`/srv/data/ut-app/deploys.log` 最后一条是它的 `ok`）——还在旧版上的 `ut-deploy` 只认旧钥，这时换钥线上就再也升不上去。确认后把 secret `UT_RELEASE_SIGNING_KEY` 换成新私钥，再发一版：线上用新钥验过。
  4. 删掉 `release-signing.pub` 里的旧钥那行，PR 合进去，下一版起只认新钥。旧私钥销毁。
- 私钥泄露：换 secret、把公钥文件改成只有新钥一行、合进去，在服务器上手动装一次新版（`README.md`「首次安装」用 checkout 里的新公钥验签），因为线上的旧 `ut-deploy` 还认泄露的那把。

## 发一版
```sh
git tag -s ut-v0.30.0 <commit on refactor/rust-v030 或 main>   # 带签名的 tag 更好，非必需
git push origin ut-v0.30.0
```
推完 tag，到 Actions 里批 `publish`（Required reviewers）。线上 `ut-deploy.timer` 每 5 分钟用 GitHub API 列一次 release，只看 `ut-v` 开头、不是 draft 也不是 prerelease 的，挑版本号最高的那个；不用 GitHub 的 “latest”（客户端 release 会抢它）。测试版本打带 `-` 的 tag（`ut-v0.31.0-rc.1`），workflow 自动标 prerelease，线上不会自动拿走；`ut-deploy` 自动模式也直接跳过带后缀的版本号，就算有人手动把 prerelease 勾掉也一样，要装只能 `--version <tag>`。定时器只往上升：不高于「曾上线最高版本」的不装；要回滚到旧版用 `ut-deploy --version <tag> --allow-downgrade`（`README.md`）。

## macOS 桌面打包（空位）
workflow 里的 `macos-desktop` job 是空位（仓库变量 `UT_MACOS_DESKTOP` 不设就不跑，step 只有一行 echo），等 `ut-app` 桌面端能打包时补：由内向外逐个 `codesign`（先内嵌的 helper / dylib，最后 `.app`）→ `notarytool` 公证 → `stapler`；`nsh-updater` 的 Ed25519 验签公钥编译期烤入（可复用本节的密钥，也可单独一把，届时定）。预计要的 secret（现在都不存在，不用配）：`MACOS_CERT_P12`、`MACOS_CERT_PASSWORD`、`MACOS_NOTARY_KEY`（App Store Connect API key）、`MACOS_NOTARY_KEY_ID`、`MACOS_NOTARY_ISSUER`。苹果证书和公证费用由 owner 定（design/08 D10）。
