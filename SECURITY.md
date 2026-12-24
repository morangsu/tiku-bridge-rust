# 安全策略

## 报告漏洞

请不要在公开 Issue 中粘贴密钥、`secrets.bin`、`config.json`、运行日志或可用来复现凭据泄露的数据。优先使用 GitHub 仓库的 **Security → Report a vulnerability** 私密漏洞报告功能。

报告时请尽量说明：

- 受影响的版本或提交；
- 复现步骤和实际影响；
- 是否涉及本机 TPM/DPAPI 密钥保护、本地 HTTP 服务或 OCS 请求边界；
- 必要的脱敏日志或最小复现。

## 范围

本项目是运行在本机 Windows 上的桌面桥接程序，默认只应监听 `127.0.0.1`。以下内容不建议作为公开 Issue 提交：

- API key、`secrets.bin`、`config.json`；
- `api-token` / `api-token.bin` 文件，以及包含该令牌的 OCS 配置；
- `data/` 下的缓存、复核记录、`bridge.log`；
- 其它包含个人设备信息、题目内容或对话内容的文件。

## 依赖与自动化

- Cargo 依赖和 GitHub Actions 由 Dependabot 每周检查；
- 仓库启用 GitHub 的漏洞告警、Dependabot 安全更新、Secret Scanning 与 Push Protection；
- `main` 分支通过 PR 和 CI 检查后才能合并，开发更新先进入 `pending`。
- CI 运行测试、release 构建和 RustSec `cargo audit`；GitHub Actions 固定到 commit SHA。
- 本地 /query 需要 API 令牌，令牌用 TPM/DPAPI 加密保存在 api-token.bin；默认只监听回环地址；非回环 baseURL 强制 HTTPS。
