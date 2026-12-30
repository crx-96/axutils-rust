//! 邮件内容、多收件人/抄送/密送、有界附件与防头部注入构建器。

use std::fmt;

use lettre::message::{Mailbox, header::ContentType};
#[cfg(any(feature = "sync", feature = "async"))]
use lettre::{
    Message as LettreMessage,
    message::{Attachment, MultiPart, SinglePart},
};

use crate::{
    EmailError,
    address::{contains_control, parse_mailbox, parse_mailbox_list},
};

/// 单封邮件允许的最大总收件人数（`to + cc + bcc`）。
pub(crate) const MAX_RECIPIENTS: usize = 100;
/// 主题允许的最大 UTF-8 字节数。
pub(crate) const MAX_SUBJECT_BYTES: usize = 16 * 1024;
/// 正文允许的最大 UTF-8 字节数。
pub(crate) const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// 单封邮件允许的最大附件数量。
pub(crate) const MAX_ATTACHMENTS: usize = 20;
/// 单个附件文件名允许的最大字节数。
pub(crate) const MAX_ATTACHMENT_FILENAME_BYTES: usize = 255;
/// 单个附件允许的最大字节数（10 MiB）。
pub(crate) const MAX_SINGLE_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
/// 整封邮件全部附件累计允许的最大字节数（20 MiB）。
pub(crate) const MAX_TOTAL_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// 邮件正文的 MIME 类型。
pub enum EmailBody {
    /// UTF-8 `text/plain` 纯文本正文。
    Text(String),
    /// UTF-8 `text/html` HTML 正文（不自动转义或生成纯文本 fallback）。
    Html(String),
}

impl fmt::Debug for EmailBody {
    /// 仅输出正文 MIME 类型与字节数，不回显正文内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, bytes) = match self {
            Self::Text(text) => ("text", text.len()),
            Self::Html(html) => ("html", html.len()),
        };
        formatter
            .debug_struct("EmailBody")
            .field("kind", &kind)
            .field("bytes", &bytes)
            .finish()
    }
}

/// 经过大小、文件名防注入与 MIME 类型校验的有界邮件附件。
pub struct EmailAttachment {
    /// 已校验的附件文件名，不包含控制字符或路径分隔符。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    filename: String,
    /// 已解析的 MIME 类型。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    content_type: ContentType,
    /// 附件原始字节数据。
    data: Vec<u8>,
}

impl EmailAttachment {
    /// 创建并校验有界附件。
    ///
    /// 文件名须非空、不超过 255 字节，且不得包含控制字符、`/` 或 `\`；`content_type`
    /// 必须是合法 MIME 类型；附件字节大小不得超过 10 MiB。
    pub fn new(
        filename: impl Into<String>,
        content_type: &str,
        data: impl Into<Vec<u8>>,
    ) -> Result<Self, EmailError> {
        let filename = filename.into();
        let data = data.into();
        validate_attachment_fields(&filename, content_type, data.len(), 0)?;
        let parsed_type =
            ContentType::parse(content_type).map_err(|_| EmailError::InvalidAttachment {
                index: 0,
                field: "content_type",
            })?;
        Ok(Self {
            filename,
            content_type: parsed_type,
            data,
        })
    }

    /// 返回附件字节大小。
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// 判断附件内容是否为空。
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl fmt::Debug for EmailAttachment {
    /// 仅输出字节数，避免回显附件名或二进制内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailAttachment")
            .field("bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// 已校验的邮件消息（支持多收件人、`cc`、`bcc`、纯文本/HTML 与有界附件）。
///
/// 类型不实现 `Clone` 以避免无意复制大正文或附件；[`fmt::Debug`] 脱敏，不输出地址、主题、
/// 正文或附件文件名。
pub struct EmailMessage {
    /// 主收件人列表（至少 1 项）。
    to: Vec<Mailbox>,
    /// 抄送收件人列表。
    cc: Vec<Mailbox>,
    /// 密送收件人列表。
    bcc: Vec<Mailbox>,
    /// 可选回复地址（`Reply-To`）。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    reply_to: Option<Mailbox>,
    /// 已校验的无控制字符主题。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    subject: String,
    /// 正文与 MIME 类别。
    body: EmailBody,
    /// 有界附件列表。
    attachments: Vec<EmailAttachment>,
}

impl fmt::Debug for EmailMessage {
    /// 仅输出数量与字节数摘要，严禁回显地址、主题、正文或附件名。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailMessage")
            .field("to_count", &self.to.len())
            .field("cc_count", &self.cc.len())
            .field("bcc_count", &self.bcc.len())
            .field("has_reply_to", &self.reply_to.is_some())
            .field("body", &self.body)
            .field("attachment_count", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

impl EmailMessage {
    /// 创建 [`EmailMessageBuilder`] 构造支持 `cc`/`bcc`/附件的完整邮件。
    #[must_use]
    pub fn builder() -> EmailMessageBuilder {
        EmailMessageBuilder::default()
    }

    /// 便捷创建纯文本邮件。
    pub fn text(
        to: Vec<String>,
        subject: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<Self, EmailError> {
        Self::builder()
            .to_many(to)
            .subject(subject)
            .text_body(body)
            .build()
    }

    /// 便捷创建 HTML 邮件。
    pub fn html(
        to: Vec<String>,
        subject: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<Self, EmailError> {
        Self::builder()
            .to_many(to)
            .subject(subject)
            .html_body(body)
            .build()
    }

    /// 消费消息并结合客户端固定发件人构建可发送的 `lettre` MIME 消息。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn into_lettre_from(self, from: &Mailbox) -> Result<LettreMessage, EmailError> {
        let mut builder = LettreMessage::builder()
            .from(from.clone())
            .subject(self.subject);

        for recipient in self.to {
            builder = builder.to(recipient);
        }
        for recipient in self.cc {
            builder = builder.cc(recipient);
        }
        for recipient in self.bcc {
            builder = builder.bcc(recipient);
        }
        if let Some(reply_to) = self.reply_to {
            builder = builder.reply_to(reply_to);
        }

        if self.attachments.is_empty() {
            match self.body {
                EmailBody::Text(body) => builder
                    .header(ContentType::TEXT_PLAIN)
                    .body(body)
                    .map_err(|_| EmailError::MessageBuild),
                EmailBody::Html(body) => builder
                    .header(ContentType::TEXT_HTML)
                    .body(body)
                    .map_err(|_| EmailError::MessageBuild),
            }
        } else {
            let body_part = match self.body {
                EmailBody::Text(body) => SinglePart::builder()
                    .header(ContentType::TEXT_PLAIN)
                    .body(body),
                EmailBody::Html(body) => SinglePart::builder()
                    .header(ContentType::TEXT_HTML)
                    .body(body),
            };
            let mut multipart = MultiPart::mixed().singlepart(body_part);
            for attachment in self.attachments {
                let part = Attachment::new(attachment.filename)
                    .body(attachment.data, attachment.content_type);
                multipart = multipart.singlepart(part);
            }
            builder
                .multipart(multipart)
                .map_err(|_| EmailError::MessageBuild)
        }
    }
}

/// [`EmailMessage`] 的链式构建器。
#[derive(Default)]
pub struct EmailMessageBuilder {
    /// 主收件人原始字符串列表。
    to: Vec<String>,
    /// 抄送收件人原始字符串列表。
    cc: Vec<String>,
    /// 密送收件人原始字符串列表。
    bcc: Vec<String>,
    /// 可选 `Reply-To` 原始地址字符串。
    reply_to: Option<String>,
    /// 邮件主题。
    subject: String,
    /// 正文内容。
    body: Option<EmailBody>,
    /// 附件列表。
    attachments: Vec<EmailAttachment>,
}

impl fmt::Debug for EmailMessageBuilder {
    /// 仅输出各集合计数与正文摘要，避免回显敏感内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailMessageBuilder")
            .field("to_count", &self.to.len())
            .field("cc_count", &self.cc.len())
            .field("bcc_count", &self.bcc.len())
            .field("has_reply_to", &self.reply_to.is_some())
            .field("has_body", &self.body.is_some())
            .field("attachment_count", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

impl EmailMessageBuilder {
    /// 追加一个主收件人。
    #[must_use]
    pub fn to(mut self, recipient: impl Into<String>) -> Self {
        self.to.push(recipient.into());
        self
    }

    /// 批量追加主收件人。
    #[must_use]
    pub fn to_many(mut self, recipients: impl IntoIterator<Item = String>) -> Self {
        self.to.extend(recipients);
        self
    }

    /// 追加一个抄送（CC）收件人。
    #[must_use]
    pub fn cc(mut self, recipient: impl Into<String>) -> Self {
        self.cc.push(recipient.into());
        self
    }

    /// 批量追加抄送（CC）收件人。
    #[must_use]
    pub fn cc_many(mut self, recipients: impl IntoIterator<Item = String>) -> Self {
        self.cc.extend(recipients);
        self
    }

    /// 追加一个密送（BCC）收件人。
    #[must_use]
    pub fn bcc(mut self, recipient: impl Into<String>) -> Self {
        self.bcc.push(recipient.into());
        self
    }

    /// 批量追加密送（BCC）收件人。
    #[must_use]
    pub fn bcc_many(mut self, recipients: impl IntoIterator<Item = String>) -> Self {
        self.bcc.extend(recipients);
        self
    }

    /// 设置可选的 `Reply-To` 回复地址（构建时执行与收件人一致的地址与防头部注入校验）。
    #[must_use]
    pub fn reply_to(mut self, address: impl Into<String>) -> Self {
        self.reply_to = Some(address.into());
        self
    }

    /// 设置邮件主题（构建时拒绝 CR/LF/NUL 等控制字符）。
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    /// 设置纯文本正文。
    #[must_use]
    pub fn text_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(EmailBody::Text(body.into()));
        self
    }

    /// 设置 HTML 正文。
    #[must_use]
    pub fn html_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(EmailBody::Html(body.into()));
        self
    }

    /// 追加一个已校验的有界附件。
    #[must_use]
    pub fn attachment(mut self, attachment: EmailAttachment) -> Self {
        self.attachments.push(attachment);
        self
    }

    /// 校验全部字段并构造 [`EmailMessage`]。
    pub fn build(self) -> Result<EmailMessage, EmailError> {
        let total_recipients = self.to.len() + self.cc.len() + self.bcc.len();
        if self.to.is_empty() || total_recipients > MAX_RECIPIENTS {
            return Err(EmailError::invalid_message("recipients"));
        }
        if self.subject.len() > MAX_SUBJECT_BYTES || contains_control(&self.subject) {
            return Err(EmailError::invalid_message("subject"));
        }
        let body = self.body.ok_or(EmailError::invalid_message("body"))?;
        let body_len = match &body {
            EmailBody::Text(value) | EmailBody::Html(value) => value.len(),
        };
        if body_len > MAX_BODY_BYTES {
            return Err(EmailError::invalid_message("body"));
        }
        if self.attachments.len() > MAX_ATTACHMENTS {
            return Err(EmailError::invalid_message("attachments"));
        }
        let mut total_attachment_bytes = 0usize;
        for (index, attachment) in self.attachments.iter().enumerate() {
            total_attachment_bytes = total_attachment_bytes.saturating_add(attachment.data.len());
            if total_attachment_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
                return Err(EmailError::InvalidAttachment {
                    index,
                    field: "total_size",
                });
            }
        }

        let to = parse_mailbox_list(self.to)?;
        let cc = parse_mailbox_list(self.cc)?;
        let bcc = parse_mailbox_list(self.bcc)?;
        let reply_to = match self.reply_to {
            Some(raw) => {
                Some(parse_mailbox(&raw, 0).map_err(|_| EmailError::invalid_message("reply_to"))?)
            }
            None => None,
        };

        Ok(EmailMessage {
            to,
            cc,
            bcc,
            reply_to,
            subject: self.subject,
            body,
            attachments: self.attachments,
        })
    }
}

/// 校验附件文件名与大小约束，阻止控制字符与路径穿越字符进入 MIME 头。
fn validate_attachment_fields(
    filename: &str,
    content_type: &str,
    data_len: usize,
    index: usize,
) -> Result<(), EmailError> {
    if filename.is_empty()
        || filename.len() > MAX_ATTACHMENT_FILENAME_BYTES
        || filename.trim() != filename
        || contains_control(filename)
        || filename.contains(['/', '\\'])
    {
        return Err(EmailError::InvalidAttachment {
            index,
            field: "filename",
        });
    }
    if content_type.is_empty() || contains_control(content_type) {
        return Err(EmailError::InvalidAttachment {
            index,
            field: "content_type",
        });
    }
    if data_len > MAX_SINGLE_ATTACHMENT_BYTES {
        return Err(EmailError::InvalidAttachment {
            index,
            field: "size",
        });
    }
    Ok(())
}
