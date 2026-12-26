# 邮件发送示例（`axutils::email`）

`axutils::email` 将同步客户端 `EmailClient`（`email-sync`）与异步客户端 `AsyncEmailClient`
（`email-async`）正交拆分，凭据使用 `Zeroizing<String>` 保护，错误全链路脱敏。

以下示例仅展示配置与邮件消息构造（不连接真实 SMTP 服务器，所有地址与凭据均为占位值）。

## 构造安全配置与有界附件邮件

<!-- axutils-example: features=[email-sync] -->

```rust
use std::time::Duration;

use axutils::email::{
    EmailAttachment, EmailClient, EmailConfig, EmailMessage, EmailSecurity,
};

fn main() {
    let config = EmailConfig::builder()
        .host("smtp.example.com")
        .port(587)
        .security(EmailSecurity::StartTls)
        .credentials("demo-user", "demo-placeholder-password")
        .from_email("noreply@example.com")
        .from_name("Example Service")
        .timeout(Duration::from_secs(15))
        .max_connections(4)
        .build()
        .unwrap();

    let attachment = EmailAttachment::new("hello.txt", "text/plain", b"hello".to_vec()).unwrap();
    let message = EmailMessage::builder()
        .to("alice@example.com")
        .cc("team@example.com")
        .subject("axutils 4.0 notification")
        .text_body("Hello from axutils-email!")
        .attachment(attachment)
        .build()
        .unwrap();

    let client = EmailClient::new(config).unwrap();
    let _ = (client, message);
    // 实际环境调用：client.send(message)?;
}
```
