# v0.30 服务端发布（12 §7.2 G1：VPS 不编译）

`.github/workflows/release-v030.yml`。打 `ut-v<版本>` tag（如 `ut-v0.30.0`）触发；和客户端的 `client-v*` 分开。

## 产物（一个 GitHub release）
| 文件 | 内容 |
|---|---|
| `<bin>-<arch>-linux` | `bin` ∈ `ut`、`ut-hub`、`ut-relay`、`ut-node`、`ut-deploy`（`ut-hub`/`ut-relay`/`ut-node`/`ut-deploy` 四个包的全部 bin，去掉测试用的 `fake-acp`）；`arch` ∈ `x86_64`、`aarch64`。glibc 动态链接，下限 2.35（Ubuntu 22.04 构建机），日志里打印每个文件实际需要的最高 glibc 版本 |
| `VERSION` | 两行：tag、提交 SHA |
| `SHA256SUMS` | 上面所有文件，每行 `<sha256 hex>  <文件名>`，按文件名字节序排，`sha256sum -c` 可直接用 |
| `SHA256SUMS.sig` | Ed25519 对 `SHA256SUMS` 原始字节的签名，64 字节二进制（纯 Ed25519，不预哈希） |

信任链：`ut-deploy` 编译期烤入的公钥 → `SHA256SUMS.sig` → `SHA256SUMS` → 每个文件。`VERSION` 也在 `SHA256SUMS` 里，所以版本号同样受签名保护。

## 流水线怎么隔离密钥
- `build`（每架构一台原生 runner，不交叉编译）：`cargo build --release --locked`，**不碰任何 secret、不用构建缓存**——依赖的 build script 在这里跑，碰不到私钥，也不吃 PR 留下的缓存。
- `publish`：只做 sparse checkout 拿 `release-signing.pub`，下载两份产物，生成 `VERSION`、`SHA256SUMS`，用 secret 签名，再用仓库里的公钥验一遍（私钥和烤入的公钥不配对就失败，不发布），最后建 release。私钥写进 `$RUNNER_TEMP` 的 0600 文件，步骤结束删掉；不打印。
- action 一律锁 commit SHA。

## owner 要在 GitHub 上配的
1. **Environment `release`**（Settings → Environments）：
   - Deployment branches and tags → 只允许 tag 规则 `ut-v*`。
   - 可选：Required reviewers 填自己，每次发布前手点一次批准。
   - Environment secret **`UT_RELEASE_SIGNING_KEY`**：私钥 PEM 全文（见下）。放 environment 而不是仓库级，别的 workflow 拿不到。
2. **Tag 保护**（Settings → Rules → Rulesets → New tag ruleset）：目标 `ut-v*`，限制创建 / 更新 / 删除只有自己（bypass list），防止别人推 tag 触发签名。
3. **Actions 权限**（Settings → Actions → General）：保持 “Read repository contents”。`publish` 在 job 里单独要 `contents: write`，不用改全局。
4. ARM runner：`ubuntu-22.04-arm` 对公开仓库免费可用，不用配；仓库若改私有，需要换成付费 larger runner 或改交叉编译。

## 签名密钥
生成（在自己的机器上，私钥不进仓库、不进任何 agent 上下文）：
```sh
openssl genpkey -algorithm ed25519 -out ut-release.pem        # 私钥，PEM
chmod 600 ut-release.pem
openssl pkey -in ut-release.pem -pubout -outform DER | tail -c 32 | xxd -p -c 64   # 公钥 64 位 hex
```
- 私钥：整个 PEM 文件内容粘进 `release` environment 的 `UT_RELEASE_SIGNING_KEY`；本地离线备份一份（密码管理器），然后删掉明文文件。
- 公钥：把 `deploy/v030/release-signing.pub` 里的 `PLACEHOLDER-…` 那一行换成上面打印的 64 位 hex，开 PR 合进去。之后编出来的 `ut-deploy` 才认这把钥；占位符状态下 `ut-deploy` 拒绝部署，`publish` 拒绝发布。
- 换钥：新公钥合进去 → 打一个用**旧**私钥签的 release（里面的新 `ut-deploy` 已烤入新公钥）→ 线上 `ut-deploy` 用旧钥验过、切到新版 → 再把 secret 换成新私钥。私钥泄露时跳过中间一步：换 secret、合新公钥、在服务器上手动装一次新 `ut-deploy`（`README.md`「首次安装」）。

## 发一版
```sh
git tag -s ut-v0.30.0 <commit on refactor/rust-v030 或 main>   # 带签名的 tag 更好，非必需
git push origin ut-v0.30.0
```
线上 `ut-deploy.timer` 会自己取 `releases/latest`；要指定版本或回滚到旧版用 `ut-deploy --version <tag>`（`README.md`）。注意 GitHub 的 “latest” 是最新一个非 prerelease 的 release，测试版本打完把它标成 prerelease 就不会被线上自动拿走。

## macOS 桌面打包（空位）
workflow 里的 `macos-desktop` job 是空位（仓库变量 `UT_MACOS_DESKTOP` 不设就不跑，step 只有一行 echo），等 `ut-app` 桌面端能打包时补：由内向外逐个 `codesign`（先内嵌的 helper / dylib，最后 `.app`）→ `notarytool` 公证 → `stapler`；`nsh-updater` 的 Ed25519 验签公钥编译期烤入（可复用本节的密钥，也可单独一把，届时定）。预计要的 secret（现在都不存在，不用配）：`MACOS_CERT_P12`、`MACOS_CERT_PASSWORD`、`MACOS_NOTARY_KEY`（App Store Connect API key）、`MACOS_NOTARY_KEY_ID`、`MACOS_NOTARY_ISSUER`。苹果证书和公证费用由 owner 定（design/08 D10）。
