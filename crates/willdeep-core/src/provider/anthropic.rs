use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::common::{anthropic_auth, anthropic_endpoint, client, send_retrying};
use super::{Provider, ProviderConfig, ProviderError};
use crate::types::{Completion, Message, MessageAttachment, Role, ToolCall, ToolDefinition, Usage};
mod streaming;

pub struct AnthropicMessagesProvider {
    config: ProviderConfig,
    client: Client,
    endpoint: reqwest::Url,
}

impl AnthropicMessagesProvider {
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            endpoint: anthropic_endpoint(&config.base_url)?,
            client: client(&config)?,
            config,
        })
    }

    /// 模型自己的输出上限，再收进端点窗口留给提示词之外的空间。
    fn request_max_tokens(&self, prompt_tokens: u64) -> u32 {
        max_output_tokens(
            &self.config.model,
            self.config.output_token_limit(prompt_tokens),
        )
    }
}

fn apply_reasoning(
    config: &ProviderConfig,
    body: &mut serde_json::Value,
) -> Result<(), ProviderError> {
    if !config.non_thinking
        && config.will_apply_reasoning()
        && config
            .reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.parameter.as_deref())
            .is_none_or(|parameter| parameter == "output_config.effort")
    {
        body["thinking"] = serde_json::json!({ "type": "adaptive" });
    }
    config.apply_reasoning(body, "output_config.effort")
}

#[async_trait]
impl Provider for AnthropicMessagesProvider {
    fn policy_context(&self) -> Option<super::ModelPolicyContext> {
        self.config.policy_context.clone()
    }

    fn with_policy_context(
        &self,
        context: super::ModelPolicyContext,
    ) -> Result<std::sync::Arc<dyn Provider>, ProviderError> {
        let mut config = self.config.clone();
        config.policy_context = Some(context);
        super::build_provider(config)
    }

    async fn complete_with_events(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        events: &dyn super::ProviderEventSink,
    ) -> Result<Completion, ProviderError> {
        streaming::complete(self, messages, tools, events).await
    }

    fn ledger_identity(&self) -> Option<super::ProviderIdentity> {
        Some(super::ProviderIdentity::from_config(&self.config))
    }

    fn max_output_tokens(&self) -> Option<u32> {
        Some(self.config.max_output_tokens.max(1))
    }

    fn with_model(&self, model: &str) -> Result<std::sync::Arc<dyn Provider>, ProviderError> {
        let mut config = self.config.clone();
        config.model = model.to_owned();
        super::build_provider(config)
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let (system, wire_messages) = encode_messages(messages);
        let wire_tools = tools.iter().map(AnthropicTool::from).collect::<Vec<_>>();
        let prompt_tokens = crate::token_estimate::estimate_tokens(messages)
            .saturating_add(crate::token_estimate::tool_schema_tokens(tools));
        let body = AnthropicRequest {
            model: &self.config.model,
            max_tokens: self.request_max_tokens(prompt_tokens),
            system: cached_system(&system),
            messages: wire_messages,
            tools: wire_tools,
            stream: false,
        };
        let mut body = serde_json::to_value(body)
            .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;
        apply_reasoning(&self.config, &mut body)?;
        let request =
            anthropic_auth(self.client.post(self.endpoint.clone()), &self.config).json(&body);
        let bytes = send_retrying(request, &self.config).await?;
        decode_completion(&bytes)
    }
}

fn max_output_tokens(model: &str, configured: u32) -> u32 {
    let model = model.to_ascii_lowercase();
    if model.contains("claude-3-opus")
        || model.contains("claude-3-haiku")
        || model.contains("claude-3-sonnet")
    {
        configured.min(4_096)
    } else if model.contains("claude-3-5")
        || model.contains("claude-3.5")
        || model.contains("claude-3-7")
    {
        configured.min(8_192)
    } else {
        configured
    }
}

fn encode_messages(messages: &[Message]) -> (String, Vec<AnthropicMessage>) {
    let mut system = Vec::new();
    let mut output = Vec::new();
    let mut pending_tool_results = Vec::new();
    for message in messages {
        match message.role {
            Role::System => system.push(message.content.clone()),
            Role::Tool => pending_tool_results.push(AnthropicContent::ToolResult {
                tool_use_id: message.tool_call_id.clone().unwrap_or_default(),
                content: tool_result_content(message),
            }),
            Role::User => {
                let mut content = std::mem::take(&mut pending_tool_results);
                content.push(AnthropicContent::Text {
                    text: message.content.clone(),
                });
                content.extend(
                    message
                        .attachments
                        .iter()
                        .map(|attachment| match attachment {
                            MessageAttachment::Text { name, content } => AnthropicContent::Text {
                                text: super::common::pasted_text_block(name, content),
                            },
                            MessageAttachment::Image {
                                media_type, data, ..
                            } => AnthropicContent::Image {
                                source: AnthropicImageSource {
                                    kind: "base64",
                                    media_type: media_type.clone(),
                                    data: data.clone(),
                                },
                            },
                        }),
                );
                push_user_content(&mut output, content);
            }
            Role::Assistant => {
                flush_tool_results(&mut output, &mut pending_tool_results);
                let mut content = Vec::new();
                if !message.content.is_empty() {
                    content.push(AnthropicContent::Text {
                        text: message.content.clone(),
                    });
                }
                content.extend(
                    message
                        .tool_calls
                        .iter()
                        .map(|call| AnthropicContent::ToolUse {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            input: serde_json::from_str(&call.arguments).unwrap_or_default(),
                        }),
                );
                output.push(AnthropicMessage {
                    role: "assistant",
                    content,
                });
            }
        }
    }
    flush_tool_results(&mut output, &mut pending_tool_results);
    (system.join("\n\n"), output)
}

fn flush_tool_results(messages: &mut Vec<AnthropicMessage>, pending: &mut Vec<AnthropicContent>) {
    if pending.is_empty() {
        return;
    }
    messages.push(AnthropicMessage {
        role: "user",
        content: std::mem::take(pending),
    });
}

/// 纯文本工具结果仍编码成一个字符串，出站载荷与扩展前完全一致；只有带附件
/// 的工具结果（目前是 `view_image`）才变成内容块数组，图片按 Anthropic 原生
/// `image` 块嵌在同一个 `tool_result` 里。
fn tool_result_content(message: &Message) -> AnthropicToolResultContent {
    if message.attachments.is_empty() {
        return AnthropicToolResultContent::Text(message.content.clone());
    }
    let mut blocks = Vec::with_capacity(message.attachments.len() + 1);
    if !message.content.is_empty() {
        blocks.push(AnthropicResultBlock::Text {
            text: message.content.clone(),
        });
    }
    blocks.extend(
        message
            .attachments
            .iter()
            .map(|attachment| match attachment {
                MessageAttachment::Text { name, content } => AnthropicResultBlock::Text {
                    text: super::common::pasted_text_block(name, content),
                },
                MessageAttachment::Image {
                    media_type, data, ..
                } => AnthropicResultBlock::Image {
                    source: AnthropicImageSource {
                        kind: "base64",
                        media_type: media_type.clone(),
                        data: data.clone(),
                    },
                },
            }),
    );
    AnthropicToolResultContent::Blocks(blocks)
}

/// 连续两条 user 消息在 Anthropic 上是非法的：请求末尾的实时宿主指令
/// 必须并进紧挨着的那条 user 消息，而不是另起一条。
fn push_user_content(messages: &mut Vec<AnthropicMessage>, content: Vec<AnthropicContent>) {
    if let Some(last) = messages.last_mut()
        && last.role == "user"
    {
        last.content.extend(content);
        return;
    }
    messages.push(AnthropicMessage {
        role: "user",
        content,
    });
}

#[derive(Serialize)]
struct AnthropicRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: Vec<AnthropicSystemBlock>,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<AnthropicTool<'a>>,
    stream: bool,
}

/// One piece of the system prompt. Anthropic caches a prefix only up to an
/// explicit breakpoint, so the stable part carries one and the per-turn tail
/// does not: a changing tail then misses only itself.
#[derive(Serialize)]
struct AnthropicSystemBlock {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<AnthropicCacheControl>,
}

#[derive(Serialize)]
struct AnthropicCacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

fn cached_system(system: &str) -> Vec<AnthropicSystemBlock> {
    let cache_control = Some(AnthropicCacheControl { kind: "ephemeral" });
    match system.split_once(crate::prompt::CACHE_BOUNDARY) {
        Some((stable, dynamic)) => vec![
            AnthropicSystemBlock {
                kind: "text",
                text: stable.to_owned(),
                cache_control,
            },
            AnthropicSystemBlock {
                kind: "text",
                text: format!("{}{dynamic}", crate::prompt::CACHE_BOUNDARY.trim_start()),
                cache_control: None,
            },
        ],
        // A prompt without the boundary is stable in its entirety, which is the
        // case for the safety judge and for workers.
        None => vec![AnthropicSystemBlock {
            kind: "text",
            text: system.to_owned(),
            cache_control,
        }],
    }
}

#[derive(Serialize)]
struct AnthropicMessage {
    role: &'static str,
    content: Vec<AnthropicContent>,
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum AnthropicContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { source: AnthropicImageSource },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: AnthropicToolResultContent,
    },
}

/// `tool_result.content` 接受字符串或内容块数组。字符串分支保持旧载荷不变，
/// 数组分支用于工具返回的图片。
#[derive(Serialize)]
#[serde(untagged)]
enum AnthropicToolResultContent {
    Text(String),
    Blocks(Vec<AnthropicResultBlock>),
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum AnthropicResultBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { source: AnthropicImageSource },
}

#[derive(Serialize)]
struct AnthropicImageSource {
    #[serde(rename = "type")]
    kind: &'static str,
    media_type: String,
    data: String,
}

#[derive(Serialize)]
struct AnthropicTool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a serde_json::Value,
}

impl<'a> From<&'a ToolDefinition> for AnthropicTool<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            name: &tool.name,
            description: &tool.description,
            input_schema: &tool.parameters,
        }
    }
}

#[derive(Deserialize)]
struct AnthropicResponse {
    #[serde(default)]
    content: Vec<AnthropicResponseBlock>,
    stop_reason: Option<String>,
    usage: Option<AnthropicUsage>,
}

#[derive(Deserialize)]
struct AnthropicResponseBlock {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

fn decode_completion(bytes: &[u8]) -> Result<Completion, ProviderError> {
    let response: AnthropicResponse = serde_json::from_slice(bytes)
        .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;
    let mut text = Vec::new();
    let mut tool_calls = Vec::new();
    for block in response.content {
        match block.kind.as_str() {
            "text" => {
                if let Some(value) = block.text {
                    text.push(value);
                }
            }
            "tool_use" => tool_calls.push(ToolCall {
                id: block.id.unwrap_or_else(|| "tool_unknown".to_owned()),
                name: block.name.unwrap_or_default(),
                arguments: serde_json::to_string(&block.input.unwrap_or_default())
                    .unwrap_or_else(|_| "{}".to_owned()),
            }),
            _ => {}
        }
    }
    let usage = response.usage.map(|usage| Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: match (usage.input_tokens, usage.output_tokens) {
            (Some(input), Some(output)) => Some(input + output),
            _ => None,
        },
        cache_read_tokens: usage.cache_read_input_tokens,
        ..Usage::default()
    });
    if text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::empty_response(usage));
    }
    Ok(Completion {
        reasoning: None,
        content: text.join(""),
        tool_calls,
        finish_reason: response.stop_reason,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_non_streaming_response_keeps_reported_usage() {
        let err =
            decode_completion(br#"{"content":[],"usage":{"input_tokens":19,"output_tokens":2}}"#)
                .unwrap_err();
        let usage = err.reported_usage().unwrap();
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (Some(19), Some(2))
        );
    }

    #[test]
    fn tool_results_are_replayed_as_user_blocks() {
        let call = ToolCall {
            id: "tool_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
        };
        let messages = vec![
            Message::system("system"),
            Message::assistant("", vec![call.clone()]),
            Message::tool(&call, "result"),
        ];
        let (system, encoded) = encode_messages(&messages);
        assert_eq!(system, "system");
        assert_eq!(encoded.len(), 2);
        assert_eq!(encoded[1].role, "user");
    }

    /// 连续两条 user 消息在 Anthropic 上是非法的。请求末尾的实时宿主指令
    /// 紧跟在用户消息或工具结果之后时，必须并进同一条 user 消息。
    #[test]
    fn adjacent_user_turns_merge_into_one_message() {
        let call = ToolCall {
            id: "tool_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
        };
        let messages = vec![
            Message::system("system"),
            Message::user("task"),
            Message::host_instruction("[execution-budget] round 1"),
            Message::assistant("", vec![call.clone()]),
            Message::tool(&call, "result"),
            Message::host_instruction("[execution-budget] round 2"),
        ];
        let (_, encoded) = encode_messages(&messages);
        let roles: Vec<_> = encoded.iter().map(|message| message.role).collect();
        assert_eq!(roles, ["user", "assistant", "user"]);
        let first = serde_json::to_string(&encoded[0]).unwrap();
        assert!(first.contains("task") && first.contains("[execution-budget] round 1"));
        let last = serde_json::to_string(&encoded[2]).unwrap();
        assert!(last.contains("tool_1") && last.contains("[execution-budget] round 2"));
    }

    /// 记下的模型名只给界面看，出站的消息里不能出现。
    #[test]
    fn recorded_model_never_reaches_the_wire() {
        let messages = vec![
            Message::system("system"),
            Message::assistant("answer", Vec::new()).with_model(Some("glm-5".into())),
        ];
        let (_, encoded) = encode_messages(&messages);
        let wire = serde_json::to_string(&encoded).unwrap();
        assert!(!wire.contains("glm-5"), "{wire}");
        assert!(!wire.contains("\"model\""), "{wire}");
    }

    /// The breakpoint lands on the stable prefix only. A per-turn change behind
    /// the boundary must not move the cached bytes, and a prompt with no
    /// boundary is cached whole.
    #[test]
    fn the_cache_breakpoint_covers_only_the_stable_prefix() {
        let system = format!(
            "stable rules{}workspace /tmp",
            crate::prompt::CACHE_BOUNDARY
        );
        let blocks = cached_system(&system);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "stable rules");
        assert!(blocks[0].cache_control.is_some());
        assert!(blocks[1].text.contains("workspace /tmp"));
        assert!(blocks[1].cache_control.is_none());

        let whole = cached_system("judge prompt");
        assert_eq!(whole.len(), 1);
        assert!(whole[0].cache_control.is_some());

        let wire = serde_json::to_value(&whole[0]).unwrap();
        assert_eq!(wire["cache_control"]["type"], "ephemeral");
        let tail = serde_json::to_value(&blocks[1]).unwrap();
        assert!(tail.get("cache_control").is_none());
    }

    #[test]
    fn legacy_claude_caps_are_preserved() {
        assert_eq!(max_output_tokens("claude-3-opus", 16_384), 4_096);
        assert_eq!(max_output_tokens("claude-3-5-sonnet", 16_384), 8_192);
        assert_eq!(max_output_tokens("claude-sonnet-4", 16_384), 16_384);
    }

    #[test]
    fn image_attachment_becomes_native_image_block() {
        let message = Message::user_with_attachments(
            "look",
            vec![MessageAttachment::Image {
                name: "a.png".into(),
                media_type: "image/png".into(),
                data: "YWJj".into(),
                width: 1,
                height: 1,
            }],
        );
        let (_, encoded) = encode_messages(&[message]);
        let value = serde_json::to_value(&encoded[0]).unwrap();
        assert_eq!(value["content"][1]["type"], "image");
        assert_eq!(value["content"][1]["source"]["data"], "YWJj");
    }

    /// 工具返回的图片嵌在 `tool_result` 的内容块数组里；纯文本工具结果仍然
    /// 是一个字符串，载荷与扩展前逐字节一致。
    #[test]
    fn tool_result_images_use_native_image_blocks() {
        let call = ToolCall {
            id: "tool_1".to_owned(),
            name: "view_image".to_owned(),
            arguments: "{}".to_owned(),
        };
        let messages = vec![
            Message::assistant("", vec![call.clone()]),
            Message::tool_with_attachments(
                &call,
                "shot",
                vec![MessageAttachment::Image {
                    name: "shot.png".into(),
                    media_type: "image/png".into(),
                    data: "YWJj".into(),
                    width: 2,
                    height: 1,
                }],
            ),
        ];
        let (_, encoded) = encode_messages(&messages);
        let value = serde_json::to_value(&encoded[1]).unwrap();
        assert_eq!(value["content"][0]["type"], "tool_result");
        assert_eq!(value["content"][0]["content"][0]["type"], "text");
        assert_eq!(value["content"][0]["content"][0]["text"], "shot");
        assert_eq!(value["content"][0]["content"][1]["type"], "image");
        assert_eq!(value["content"][0]["content"][1]["source"]["data"], "YWJj");

        let plain = Message::tool(&call, "plain result");
        let (_, encoded) = encode_messages(&[Message::assistant("", vec![call]), plain]);
        let value = serde_json::to_value(&encoded[1]).unwrap();
        assert_eq!(value["content"][0]["content"], "plain result");
    }

    #[test]
    fn cache_reads_are_lifted_from_the_anthropic_usage_block() {
        let usage: AnthropicUsage = serde_json::from_str(
            r#"{"input_tokens":1200,"output_tokens":80,"cache_read_input_tokens":900}"#,
        )
        .expect("usage");
        assert_eq!(usage.cache_read_input_tokens, Some(900));

        let silent: AnthropicUsage =
            serde_json::from_str(r#"{"input_tokens":1200,"output_tokens":80}"#).expect("usage");
        assert_eq!(silent.cache_read_input_tokens, None);
    }

    /// 没配映射时也能显式选内置档位：沿用仓库里唯一已知的联动，
    /// adaptive thinking 与 effort 一起发。
    #[test]
    fn builtin_level_without_a_mapping_enables_adaptive_thinking() {
        let mut config = ProviderConfig::new(
            crate::provider::ProviderKind::Anthropic,
            crate::provider::ApiDialect::AnthropicMessages,
            "https://api.anthropic.com",
            "key",
            "claude-opus",
        );
        config.reasoning_level = Some("high".into());
        let mut body = serde_json::json!({});
        apply_reasoning(&config, &mut body).unwrap();
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "high");

        // 没选等级：两个字段都不出现，保持既有契约。
        let mut idle = ProviderConfig::new(
            crate::provider::ProviderKind::Anthropic,
            crate::provider::ApiDialect::AnthropicMessages,
            "https://api.anthropic.com",
            "key",
            "claude-opus",
        );
        idle.reasoning_level = None;
        let mut empty = serde_json::json!({});
        apply_reasoning(&idle, &mut empty).unwrap();
        assert_eq!(empty, serde_json::json!({}));
    }
}
