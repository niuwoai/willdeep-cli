//! 工具执行结果类型：模型可见的文本，加上受控的图片附件。

use crate::types::MessageAttachment;

/// 一次工具执行的结果。
///
/// 纯文本工具保持 `attachments` 为空，出站载荷与扩展前逐字节一致；只有
/// `view_image` 这类显式声明多模态能力的只读工具才会附带受控图片。附件在
/// Agent 侧写入对应的 `role=tool` 消息，由 Provider 适配器转成原生视觉载荷。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    pub attachments: Vec<MessageAttachment>,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            attachments: Vec::new(),
        }
    }

    pub fn with_attachments(mut self, attachments: Vec<MessageAttachment>) -> Self {
        self.attachments = attachments;
        self
    }

    pub fn into_parts(self) -> (String, Vec<MessageAttachment>) {
        (self.text, self.attachments)
    }

    pub fn has_image_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|attachment| matches!(attachment, MessageAttachment::Image { .. }))
    }
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self {
            text,
            attachments: Vec::new(),
        }
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl std::ops::Deref for ToolOutput {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl std::fmt::Display for ToolOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl PartialEq<str> for ToolOutput {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for ToolOutput {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for ToolOutput {
    fn eq(&self, other: &String) -> bool {
        self.text == *other
    }
}
