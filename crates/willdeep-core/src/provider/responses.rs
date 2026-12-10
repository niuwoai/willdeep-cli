use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::common::{client, endpoint, openai_auth, send_retrying};
use super::{Provider, ProviderConfig, ProviderError};
use crate::types::{Completion, Message, MessageAttachment, Role, ToolCall, ToolDefinition, Usage};
mod streaming;

#[cfg(test)]
mod reasoning_tests;

pub struct ResponsesProvider {
    config: ProviderConfig,
    client: Client,
    endpoint: reqwest::Url,
}

impl ResponsesProvider {
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            endpoint: endpoint(&config.base_url, "responses")?,
            client: client(&config)?,
            config,
        })
    }
}

#[async_trait]
impl Provider for ResponsesProvider {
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
        let (instructions, input) = encode_input(messages);
        let wire_tools = tools.iter().map(ResponseTool::from).collect::<Vec<_>>();
        let prompt_tokens = crate::token_estimate::estimate_tokens(messages)
            .saturating_add(crate::token_estimate::tool_schema_tokens(tools));
        let body = ResponsesRequest {
            model: &self.config.model,
            instructions: (!instructions.is_empty()).then_some(instructions),
            input,
            tools: wire_tools,
            stream: false,
            store: false,
            max_output_tokens: self.config.output_token_limit(prompt_tokens),
            reasoning: self
                .config
                .non_thinking
                .then_some(ResponseReasoning { effort: "none" }),
        };
        let mut body = serde_json::to_value(body)
            .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;
        self.config.apply_reasoning(&mut body, "reasoning.effort")?;
        let request =
            openai_auth(self.client.post(self.endpoint.clone()), &self.config).json(&body);
        let bytes = send_retrying(request, &self.config).await?;
        decode_completion(&bytes)
    }
}

fn encode_input(messages: &[Message]) -> (String, Vec<ResponseInputItem>) {
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    // 空串也算数：压缩把带思维链的批次换成摘要或归档引用时，原文回不来，
    // 只留一个空标记证明这段历史来自要求回传思维链的上游。只认非空原文的话，
    // 标记一被压缩掉，下一轮就整条 400。
    let backfill_reasoning = messages.iter().any(Message::requires_reasoning_replay);
    for message in messages {
        match message.role {
            Role::System => instructions.push(message.content.clone()),
            Role::User => input.push(ResponseInputItem::user_message(message)),
            Role::Assistant => {
                // thinking 模式带 tools 时，上游要求**每一条** assistant 消息都回传
                // `reasoning_text`：模型某一步没吐思维链（`git commit` 这类直给的
                // 步骤），或是压缩器把带推理的工具批次替换成的摘要与归档引用，缺了一条
                // 整个请求就 400（`The reasoning_text in the thinking mode must be
                // passed back`）。只有历史里真出现过思维链，才能确认对端认这个字段，
                // 这时给缺的补空串；没有证据的端点不发，免得严格校验的上游拒绝未知项。
                // 与 chat-completions 的 `reasoning_content` 补空同一口径。
                match message.reasoning.as_deref().filter(|text| !text.is_empty()) {
                    Some(reasoning) => input.push(ResponseInputItem::reasoning(reasoning)),
                    None if backfill_reasoning => {
                        input.push(ResponseInputItem::reasoning(""));
                    }
                    None => {}
                }
                if !message.content.is_empty() {
                    input.push(ResponseInputItem::message("assistant", &message.content));
                }
                input.extend(message.tool_calls.iter().map(|call| ResponseInputItem {
                    kind: "function_call",
                    role: None,
                    content: Vec::new(),
                    call_id: Some(call.id.clone()),
                    name: Some(call.name.clone()),
                    arguments: Some(call.arguments.clone()),
                    output: None,
                }));
            }
            Role::Tool => input.push(ResponseInputItem {
                kind: "function_call_output",
                role: None,
                content: Vec::new(),
                call_id: message.tool_call_id.clone(),
                name: None,
                arguments: None,
                output: Some(tool_output(message)),
            }),
        }
    }
    (instructions.join("\n\n"), input)
}

#[derive(Serialize)]
struct ResponsesRequest<'a> {
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
    input: Vec<ResponseInputItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ResponseTool<'a>>,
    stream: bool,
    store: bool,
    max_output_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<ResponseReasoning>,
}

#[derive(Serialize)]
struct ResponseReasoning {
    effort: &'static str,
}

#[derive(Serialize)]
struct ResponseInputItem {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    /// 补空的 `reasoning` 项只有一段空文本，也必须发出去：缺这一项整条请求 400。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    content: Vec<ResponseContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arguments: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<serde_json::Value>,
}

/// `function_call_output.output` 接受字符串或内容项数组。纯文本工具继续发
/// 字符串，带图片的工具结果（`view_image`）发 `input_text` / `input_image` 数组。
fn tool_output(message: &Message) -> serde_json::Value {
    if message.attachments.is_empty() {
        return serde_json::Value::String(message.content.clone());
    }
    let mut parts = Vec::with_capacity(message.attachments.len() + 1);
    if !message.content.is_empty() {
        parts.push(serde_json::json!({
            "type": "input_text",
            "text": message.content
        }));
    }
    parts.extend(
        message
            .attachments
            .iter()
            .map(|attachment| match attachment {
                MessageAttachment::Text { name, content } => serde_json::json!({
                    "type": "input_text",
                    "text": super::common::pasted_text_block(name, content)
                }),
                MessageAttachment::Image {
                    media_type, data, ..
                } => serde_json::json!({
                    "type": "input_image",
                    "image_url": format!("data:{media_type};base64,{data}")
                }),
            }),
    );
    serde_json::Value::Array(parts)
}

impl ResponseInputItem {
    fn reasoning(text: &str) -> Self {
        let mut item = Self::message("assistant", text);
        item.kind = "reasoning";
        item.role = None;
        // 空串也要留着：补空补的就是 `""`，`message` 会把空文本丢掉。
        item.content = vec![ResponseContent::text("reasoning_text", text.to_owned())];
        item
    }

    fn message(role: &'static str, text: &str) -> Self {
        Self {
            kind: "message",
            role: Some(role),
            // 空文本不发：正文为空的 assistant 消息只靠 tool_calls 表达。
            // reasoning 的空串不走这里，它在 `reasoning` 里单独保留。
            content: if text.is_empty() {
                Vec::new()
            } else {
                vec![ResponseContent::text(
                    if role == "assistant" {
                        "output_text"
                    } else {
                        "input_text"
                    },
                    text.to_owned(),
                )]
            },
            call_id: None,
            name: None,
            arguments: None,
            output: None,
        }
    }

    fn user_message(message: &Message) -> Self {
        let mut value = Self::message("user", &message.content);
        for attachment in &message.attachments {
            match attachment {
                MessageAttachment::Text { name, content } => {
                    value.content.push(ResponseContent::text(
                        "input_text",
                        super::common::pasted_text_block(name, content),
                    ))
                }
                MessageAttachment::Image {
                    media_type, data, ..
                } => value.content.push(ResponseContent {
                    kind: "input_image",
                    text: None,
                    image_url: Some(format!("data:{media_type};base64,{data}")),
                }),
            }
        }
        value
    }
}

#[derive(Serialize)]
struct ResponseContent {
    #[serde(rename = "type")]
    kind: &'static str,
    /// 空串也要发出去：thinking 模式缺的 `reasoning_text` 补的就是 `""`，
    /// 省掉这个字段等于没补。
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_url: Option<String>,
}

impl ResponseContent {
    fn text(kind: &'static str, text: String) -> Self {
        Self {
            kind,
            text: Some(text),
            image_url: None,
        }
    }
}

#[derive(Serialize)]
struct ResponseTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
}

impl<'a> From<&'a ToolDefinition> for ResponseTool<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            kind: "function",
            name: &tool.name,
            description: &tool.description,
            parameters: &tool.parameters,
        }
    }
}

#[derive(Deserialize)]
struct ResponsesResponse {
    #[serde(default)]
    output: Vec<ResponseOutputItem>,
    status: Option<String>,
    usage: Option<ResponseUsage>,
}

#[derive(Deserialize)]
struct ResponseOutputItem {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
    #[serde(default)]
    content: Vec<ResponseOutputContent>,
}

#[derive(Deserialize)]
struct ResponseOutputContent {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

#[derive(Deserialize)]
struct ResponseUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    input_tokens_details: Option<ResponseInputTokensDetails>,
}

#[derive(Deserialize)]
struct ResponseInputTokensDetails {
    cached_tokens: Option<u64>,
}

fn decode_completion(bytes: &[u8]) -> Result<Completion, ProviderError> {
    let response: ResponsesResponse = serde_json::from_slice(bytes)
        .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;

    let mut text = Vec::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    for item in response.output {
        match item.kind.as_str() {
            "reasoning" => {
                for content in item.content {
                    if content.kind == "reasoning_text"
                        && let Some(value) = content.text
                    {
                        reasoning.push_str(&value);
                    }
                }
            }
            "message" => {
                for content in item.content {
                    if matches!(content.kind.as_str(), "output_text" | "text")
                        && let Some(value) = content.text
                    {
                        text.push(value);
                    }
                }
            }
            "function_call" => {
                tool_calls.push(ToolCall {
                    id: item
                        .call_id
                        .or(item.id)
                        .unwrap_or_else(|| "call_unknown".to_owned()),
                    name: item.name.unwrap_or_default(),
                    arguments: item.arguments.unwrap_or_else(|| "{}".to_owned()),
                });
            }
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
        cache_read_tokens: usage
            .input_tokens_details
            .and_then(|details| details.cached_tokens),
        ..Usage::default()
    });
    if text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::empty_response(usage));
    }
    Ok(Completion {
        reasoning: (!reasoning.is_empty()).then_some(reasoning),
        content: text.join(""),
        tool_calls,
        finish_reason: response.status,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolCall;

    #[test]
    fn empty_non_streaming_response_keeps_reported_usage() {
        let err =
            decode_completion(br#"{"output":[],"usage":{"input_tokens":19,"output_tokens":2}}"#)
                .unwrap_err();
        let usage = err.reported_usage().unwrap();
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (Some(19), Some(2))
        );
    }

    #[test]
    fn input_preserves_function_call_pairing() {
        let call = ToolCall {
            id: "call_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: r#"{"path":"README.md"}"#.to_owned(),
        };
        let messages = vec![
            Message::system("rules"),
            Message::assistant("", vec![call.clone()]),
            Message::tool(&call, "contents"),
        ];
        let (instructions, input) = encode_input(&messages);
        assert_eq!(instructions, "rules");
        assert_eq!(input.len(), 2);
        assert_eq!(input[0].call_id.as_deref(), Some("call_1"));
        assert_eq!(input[1].call_id.as_deref(), Some("call_1"));
        // 纯文本工具结果仍是字符串，载荷不变。
        let value = serde_json::to_value(&input[1]).unwrap();
        assert_eq!(value["output"], "contents");
    }

    #[test]
    fn tool_result_images_use_typed_output_content() {
        let call = ToolCall {
            id: "call_1".to_owned(),
            name: "view_image".to_owned(),
            arguments: r#"{"path":"shot.png"}"#.to_owned(),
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
        let (_, input) = encode_input(&messages);
        let value = serde_json::to_value(&input[1]).unwrap();
        assert_eq!(value["type"], "function_call_output");
        assert_eq!(value["output"][0]["type"], "input_text");
        assert_eq!(value["output"][0]["text"], "shot");
        assert_eq!(value["output"][1]["type"], "input_image");
        assert_eq!(
            value["output"][1]["image_url"],
            "data:image/png;base64,YWJj"
        );
    }

    /// 记下的模型名只给界面看，出站的输入里不能出现。
    #[test]
    fn recorded_model_never_reaches_the_wire() {
        let messages = vec![
            Message::system("rules"),
            Message::assistant("answer", Vec::new()).with_model(Some("glm-5".into())),
        ];
        let (_, input) = encode_input(&messages);
        let wire = serde_json::to_string(&input).unwrap();
        assert!(!wire.contains("glm-5"), "{wire}");
        assert!(!wire.contains("\"model\""), "{wire}");
    }

    #[test]
    fn image_attachment_becomes_input_image() {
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
        let (_, input) = encode_input(&[message]);
        assert_eq!(input[0].content[1].kind, "input_image");
        assert_eq!(
            input[0].content[1].image_url.as_deref(),
            Some("data:image/png;base64,YWJj")
        );
    }

    #[test]
    fn cache_reads_are_lifted_from_the_input_token_details() {
        let usage: ResponseUsage = serde_json::from_str(
            r#"{"input_tokens":2000,"output_tokens":40,"input_tokens_details":{"cached_tokens":1600}}"#,
        )
        .expect("usage");
        assert_eq!(
            usage
                .input_tokens_details
                .and_then(|details| details.cached_tokens),
            Some(1600)
        );

        let silent: ResponseUsage =
            serde_json::from_str(r#"{"input_tokens":2000,"output_tokens":40}"#).expect("usage");
        assert!(silent.input_tokens_details.is_none());
    }
}
