# Tiku-Bridge-Rust

OCS 与 AI API 之间的 Rust 桥接，带桌面 GUI。旧版 Node 版 Tiku-Bridge 保留为参考实现。

仓库：https://github.com/morangsu/tiku-bridge-rust

## 功能

- **HTTP 服务**：POST /query 接收 OCS 的 {title, options, type, images}，调用 OpenAI 兼容 API，返回 {code:1, q, a} 或 {code:0}。
- **桌面 GUI**（egui）：状态 / 复核 / 最近回复（可关闭）/ 配置页签；顶部显示服务运行状态、启动/停止、一键复制 OCS 配置。
- **状态页**：模型、key 是否配置、缓存条数、复核待处理数、查询/成功/失败/缓存/人工命中、Tokens、平均延迟、最近日志；可清空缓存、打开日志目录、清空日志。
- **复核页**：失败题列表（只看待处理/全部），查看题干和选项，点击选项或手填答案保存；人工答案压过 API 和缓存；可清除或删除记录。
- **配置页**：编辑并保存 baseURL、model、apiKeyEnv、timeoutMs、maxTokens、temperature、thinkingMode、reasoningEffort、vision 配置、端口、并发、缓存/复核开关、日志配置（previewChars、maxLines、maxBytes、keepFiles、recordReplies、maxReplies）；改端口后自动重启服务。API Key 与启动口令在「密钥（本机加密）」区单独保存。
- **答案格式**：单选/多选返回选项文本；判断返回 对/错；填空按题干空位标记（____、（））输出对应长度的 JSON 数组；问答题合并为单元素数组（修复 OCS 无法填写的问题）。
- **模型与准确率**：默认使用 DeepSeek 官方当前模型 `deepseek-flash`（旧 `deepseek-chat` / `deepseek-reasoner` 已于 2026-07-24 停用）。默认对官方地址开启思考模式（`thinking` / `reasoning_effort=high`）：先推理再输出 JSON，答案更准，但更慢、消耗更多输出 token；可在配置页切换 low/high/max 或关闭。默认 `maxTokens=8192`、`timeoutMs=55000`；OCS 单次请求约 60 秒超时，建议 `maxTokens` 不低于 2048、`timeoutMs` 不超过 55000。非 DeepSeek 官方地址默认不发送 DeepSeek 专有字段，需要时手动选「开启」。
- **缓存**：按题干+选项+题型+图片+baseURL+模型+思考模式+思考强度哈希，落 data/cache.json，版本 4；重启后仍有效。修改模型或思考设置会自动切换到新缓存，不会复用旧设置下的答案。
- **日志与最近回复**：data/bridge.log 为 JSON Lines；默认单文件 5 MB 自动轮转为 bridge.log.1 ... .3，界面只加载最近 500 行；previewChars 控制题干预览长度。状态页可打开日志目录或清空日志（含轮转备份）。默认在内存保留最近 50 条完整 API 回复（content / reasoning_content / usage），可在配置页关闭或调整条数；不写入磁盘，退出即清空。
- **图片题**：OCS 传 images 时按 OpenAI 兼容 image_url 发送；可单独配置 vision provider。
- **并发**：默认 3，可配置；建议保持 3 以降低触发 API 限流的概率。
- **key 安全**：key 存入本机加密的 secrets.bin（TPM 首选、DPAPI 降级）或环境变量，不写入 config.json，不进 exe、不进日志、不进 OCS 配置；错误信息里的 key 替换为 ***。OCS 配置里只包含本机随机 API 令牌（api-token），不包含 API Key。
- **本机接口安全**：/query 必须携带本机 API 令牌（请求体 token 字段或 X-Tiku-Token 请求头）；令牌随机 32 字节，用 TPM/DPAPI 加密保存在 api-token.bin（换机或换 Windows 用户后无法解密，会自动重新生成）；默认只监听回环地址；不发送浏览器 CORS 头；非回环 baseURL 强制 HTTPS；apiKeyEnv 只接受 DEEPSEEK_* / TIKU_* 变量名；上游响应体上限 4 MB。

## 使用

1. 从 GitHub Releases 下载 `Tiku-Bridge-Rust-<tag>-windows-x64.zip`，解压后双击 `Tiku-Bridge.exe` 直接运行（release 版已切成 Windows GUI 子系统，不弹命令行窗口）；也可双击 `start.vbs`（同样无黑框，首次会复制 config.json）。`start.cmd` 仍保留给需要看控制台的场景。
2. 设置 key：环境变量 DEEPSEEK_API_KEY，或在 GUI 配置页「密钥（本机加密）」区填写并保存。
3. GUI 会自动在 127.0.0.1:8321 启动 HTTP 服务；顶部可停止/启动。
4. 在 GUI 顶部点「复制 OCS 配置」，粘贴到 OCS 的 通用 → 全局设置 → 题库配置，只留这一个源并关闭 OCS 题库缓存。配置包含本机随机 API 令牌，必须由 GUI 生成（dist/copy-ocs.cmd 仅提示操作，不再复制静态模板）。旧版明文 api-token 会在首次启动时自动加密迁入 api-token.bin 并删除明文。

无界面模式（用于脚本/测试；release exe 无控制台，输出写入 data/bridge.log）：

    Tiku-Bridge.exe --headless --config config.json

> Debug 构建（`cargo run`）保留控制台用于查看日志；只要双击 release exe 就不会出现命令行框。

## 配置位置

- 程序优先读取 exe 同目录的 config.json；可用环境变量 TIKU_BRIDGE_CONFIG 指定配置文件，TIKU_BRIDGE_ROOT 指定根目录。
- 数据（cache.json / review.json / bridge.log）写到 config.json 的 dataDir 目录。
- `bridge.log` 的时间戳使用北京时间（UTC+8，ISO 8601，带 `+08:00`）；旧日志里带 `+00:00` 的历史记录仍表示 UTC。

## 从源码构建

    cargo build --release
    cargo test

产物在 target/release/Tiku-Bridge-Rust.exe。需要 Rust 工具链；Windows 上 eframe 使用 wgpu 渲染。


## 密钥加密（本机绑定）

API key 不再写入 config.json。运行时在 GUI 的「配置 → 密钥（本机加密）」区填写并保存，会加密存到 config.json 同目录的 secrets.bin：

- 首选 **TPM 2.0**：通过 Windows CNG 的 Microsoft Platform Crypto Provider 在芯片内生成不可导出的 RSA 密钥，用它加密随机数据密钥（DEK）；私钥永远留在 TPM。
- TPM 不可用（如设备未就绪 / 无 TPM）时自动降级 **DPAPI（当前用户 + 本机）**，界面上会显示实际方案。
- 加密原语全部来自公开 crate：`aes-gcm`（AES-256-GCM）、`argon2`（Argon2id）、`getrandom`；Windows API 由 `windows` crate 封装，不自行实现密码学。

效果：secrets.bin 或整个文件夹被拷到另一台电脑、换 Windows 用户、重装系统后都无法解密（TPM 方案下整盘镜像换机也解不开）。

### TPM 一直显示 DPAPI 怎么办

保存密钥时程序会先尝试 TPM。若失败会记下具体错误原因，并在配置页显示「TPM 未使用（已降级 DPAPI）: …」；`data/bridge.log` 里也有一条 `secrets-tpm-fallback`。可点「测试 TPM」单独查看错误。

- 如果错误含 `0x80090030`（`NTE_DEVICE_NOT_READY`）：Windows 的 `Microsoft Platform Crypto Provider` 认为 TPM 设备未就绪，还没走到创建密钥那一步。常见处理：
  1. 直接从资源管理器双击 `Tiku-Bridge.exe`，不要从受限终端/服务/受限制的进程里启动（受限令牌或服务的 TPM 访问可能被拒绝）；
  2. 用管理员 PowerShell 执行 `Initialize-Tpm`、`Get-Tpm`，确认 `TpmReady=True`；若 `RestartPending=True`，重启后再试；
  3. 仍失败时执行 `certutil -csp "Microsoft Platform Crypto Provider" -key` 验证：若它也报 `0x80090030`，说明是系统 TPM 提供程序/固件状态问题，程序无法绕过，只能继续 DPAPI 降级；
  4. 反过来，如果普通 PowerShell 里 `certutil -csp "Microsoft Platform Crypto Provider" -key` 能成功，但程序报 `0x80090030`，通常是程序从受限终端/服务/代理进程启动、继承了受限令牌；请改用资源管理器直接双击 `Tiku-Bridge.exe`（或 `start.vbs`）；
  5. 可在 BIOS/UEFI 中确认 TPM/fTPM 已启用；必要时更新 BIOS/Windows。
- 如果错误含 `0x80090010`（`NTE_PERM`，常见于 `create key: 拒绝访问`）：创建持久化 TPM 密钥需要管理员权限。点界面「初始化 TPM（管理员）」并在 UAC 中允许一次（请用当前 Windows 账号，不要换成另一个管理员账号），成功后再点「保存密钥（本机加密）」即可切换到 TPM。初始化只需要一次；普通权限启动仍能打开并使用已创建的密钥。
- 如果错误是其他 `open key` / `create key` / `finalize key` 等：把界面上的完整错误发给开发者定位。
- 本机 TPM 密钥名：`TikuBridge.Secrets.v1`（API Key / 启动口令）与 `TikuBridge.ApiToken.v1`（本机 API 令牌），均为 RSA-2048、私钥不可导出，仅用于封装随机 DEK。点「初始化 TPM（管理员）」会同时创建两个密钥；重置密钥只删除前者，不影响已加密的 api-token.bin。

### 可选启动口令

保存密钥时可勾选「启用启动口令」：会用 Argon2id 从口令派生 KEK，再包一层 TPM/DPAPI 保护后的数据密钥（双重保护）。启用后：

- GUI 启动时自动弹出解锁窗口，输入口令并解锁后才会启动本地 HTTP 服务；也可稍后在顶部「解锁密钥」或配置页解锁；
- 无界面模式用环境变量 `TIKU_PASSPHRASE`；
- 口令遗忘则无法解密，只能「重置密钥」重新填写。重置会删除 secrets.bin；TPM 方案下同时尝试删除持久 TPM 密钥。若之前有旧 secrets.bin 备份，且备份未启用口令，旧副本可能仍可解密，请一并清理或轮换 API Key；DPAPI 方案下同用户旧副本无法远程撤销。

### 优先级

`DEEPSEEK_API_KEY` 环境变量 > secrets.bin 解密结果 > 旧 config.json 明文（仅用于一次性自动迁移）。

### 兼容与迁移

- 旧版 config.json 里的明文 key 会在首次启动时自动加密迁移到 secrets.bin，并清空 config.json 中的 key 字段。
- 解密失败不会删除 secrets.bin，只提示「不属于本机/当前用户」，服务仍可启动但查询返回 code:0。

## 已知边界

- 填空题的空数 OCS 不传给题库；按题干空位标记估算，问答题按单答案处理；多空题数量不符会进复核页。
- 默认只监听 127.0.0.1，/query 需要本机 API 令牌；仍不建议把监听地址改成 0.0.0.0（需显式勾选「允许非回环地址监听」）。OCS 的 GM_xmlhttpRequest 不需要 CORS 头。
- 缓存、复核、日志和最近回复会包含题目与答案内容，属于本机敏感数据：默认明文保存在 data/ 与内存中；不要公开分享、提交或同步到公共位置。可随时在状态页清空缓存/日志，最近回复仅内存且退出即清空。
- 旧 config.json 中残留的明文 API Key：启动时若发现 secrets.bin 已存在，会立即把明文 key 从 config.json 清除并暂存内存，解锁后再迁入 secrets.bin；headless 模式在密钥未解锁时会拒绝启动。
- 同 Windows 用户下的其他进程仍可能被用来调用系统接口解密（本机自动读取的固有限制）；但密钥文件被拷走无法解密。
- DeepSeek 官方 API 的视觉能力以官方文档为准；vision 可指向任意 OpenAI 兼容服务。
- exe 未签名，SmartScreen 可能提示未知发布者。

## 开发分支与发布流程

- `pending` 是默认开发分支：后续更新优先提交并推送到 `pending`。
- `main` 是稳定分支，受分支保护：只接受来自 `pending` 的 PR，必须通过 `build-test` 和 `guard-main` 检查后才能合并；不允许绕过 PR 的直接推送。
- 发布：在 `main` 上打 `v*` 标签并推送，`Release` workflow 会自动测试、构建 Windows exe、生成 zip 与 `SHA256SUMS.txt`，并创建 GitHub Release。
- 仓库不提交 `secrets.bin`、`config.json`、`data/`、日志、`target/` 和 exe；这些由 `.gitignore` 排除。

## 界面卡顿/未响应排查

- Windows 默认使用 wgpu 的 **DX12** 后端；如显式设置了 `WGPU_BACKEND` 才会按该环境变量覆盖。AMD 某几个 Vulkan 驱动版本在首次加载和窗口拉伸时会卡死，改用 DX12 可规避。
- 需要尝试另一条渲染路径时，可在启动前设置 `TIKU_RENDERER=glow` 使用 OpenGL；正常默认仍是 wgpu。若 glow 启动失败，取消该环境变量即可。
- 已关闭 egui 的系统字体枚举回退（程序自带 SimHei 中文字体），减少启动时的后台扫描。
- `data/bridge.log` 中的 `auto-unlock` 记录 TPM/密钥解锁耗时，`gui-start` 记录实际使用的渲染后端，便于确认启动慢是解锁还是渲染导致。
- 如仍偶发卡顿，请记录卡顿发生的操作（首次打开/拉伸/切页签）、持续秒数，以及 `bridge.log` 末尾几行。

## 正确率低或响应慢排查

1. 确认运行的是当前 exe，且默认模型为 `deepseek-flash`；官方接口的旧 `deepseek-chat` / `deepseek-reasoner` 配置在加载时会自动迁移到 `deepseek-flash`，第三方兼容地址不会被自动改模型。
2. 配置页确认「思考模式」为「自动」或「开启」、「思考强度」为 `high`；第三方兼容地址需要手动选「开启」才会发送 `thinking` / `reasoning_effort`。思考模式下 `temperature` 不生效。
3. 确认关闭 OCS 自带的题库缓存，并在桥接状态页清空缓存；模型/思考设置变化后缓存键已不同，不会复用旧答案。
4. 若仍然偏低：把模型改为 `deepseek-v4-pro`（更强、更慢、更贵，当前不支持图片），或提供一条错题（题干+选项+桥接返回的答案+正确答案）核对是模型答错还是 OCS 选项匹配问题。
5. 超时或空响应先看 `data/bridge.log` 的 `fail` 原因：`truncated-response` 提高 `maxTokens`；`empty-response: reasoning-only` 提高 `maxTokens` 或降低思考强度。OCS 约 60 秒会主动超时，思考强度越高响应越慢，请结合并发和题量评估。

## 日志与最近 API 回复

- 日志写在 `data/bridge.log`，每行一条 JSON。单文件达到 `log.maxBytes`（默认 5 MB）后，在下一次写入前轮转：当前文件变成 `bridge.log.1`，旧备份依次后移，最多保留 `log.keepFiles` 份（默认 3）。`log.maxLines` 只控制启动加载和界面显示的行数，不删除磁盘上的旧日志。
- `log.previewChars`（默认 80）只控制日志里题干预览的长度；答案预览（120）、解析失败 raw（300）、错误原因（200）仍使用各自固定上限。
- 状态页「打开日志目录」打开日志所在目录；「清空日志」会清空内存日志、截断当前日志并删除轮转备份。
- 勾选配置页「记录最近 API 回复（仅内存）」（默认开启）后，顶部出现「最近回复」页，显示最近 `maxReplies`（默认 50）次成功返回的 API 调用的完整 `content`、`reasoning_content`、解析答案、模型、耗时和 token 用量。只保存在内存，退出程序即清空；缓存命中不会产生新记录，请求失败请查看复核/日志。原始回复可能包含题目和答案，请勿公开分享。

## 文件

    src/main.rs       入口（GUI / --headless）
    src/config.rs     配置读写、OCS 配置生成
    src/answer.rs     归一化、prompt、答案解析 + 单元测试
    src/core.rs       状态、缓存、复核、API 调用
    src/server.rs     axum /query 与 CORS
    src/gui.rs        egui 桌面界面
    .github/          CI、main 分支守卫、Release 自动化与 Dependabot
    dist/             启动脚本、OCS 配置与模板（exe 由 Releases 提供）
