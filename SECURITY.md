# 安全策略（Security Policy）

## 支持版本

当前维护以下版本系列的安全修复：

| 版本 | 支持状态 |
| --- | --- |
| `4.0.x` | 支持 |
| `3.3.x` | 仅关键安全问题参考迁移至 `4.0.x` |
| `< 3.3.0` | 不再维护，请升级至最新 `4.0.x` |

## 报告安全漏洞

如果发现与密钥管理、轮密钥清零、错误/日志脱敏、内存或嵌套深度预算、JWT 验签、HTTP/Redis/SQL/SMTP/Axum 安全边界或第三方依赖漏洞相关的问题，**请勿在公开 Issue 中直接披露可复现细节**。

请通过 GitHub 仓库的私密安全通告入口（Repository Security Advisories：`https://github.com/crx-96/axutils-rust/security/advisories/new`）提交报告，并尽量附带：

1. 受影响的 `axutils` / 子包版本、启用的 feature 组合与 Rust 工具链版本；
2. 最小复现步骤或概念验证代码（请使用占位值，严禁包含真实生产凭据）；
3. 预期行为、实际影响范围及建议的缓解方向。

维护者会在确认问题后优先评估影响、补充脱敏回归测试，并在发布修复版本后统一披露。

## 4.0 安全边界与防护基线

- **零 `unsafe` 生产基线**：全部发布子包强制 `#![cfg_attr(not(test), forbid(unsafe_code))]`；
- **全链路脱敏**：全部领域错误实现 `ErrorMeta`，`Display`、`Debug`、`Error::source()` 与 `tracing` 观测事件均不回显密钥、口令、连接 URL、原始请求/响应体、SQL 语句或第三方未脱敏底层错误；
- **敏感内存自动擦除**：密码、对称密钥、CSPRNG 栈缓冲及预展开 AES 轮密钥均受 `Zeroize` / `Zeroizing` / `SecretString` 保护，析构或卸载时自动清零；
- **显式预算与依赖合规**：所有外部输入读取、JSON/TOML/YAML/JWT 嵌套深度、并发连接与 `AxumServer` 优雅停机 `drain_timeout` 均设有限上界；依赖树持续受 `cargo xtask check-deps` 与 `cargo-deny`（`deny.toml`）门禁核查。
