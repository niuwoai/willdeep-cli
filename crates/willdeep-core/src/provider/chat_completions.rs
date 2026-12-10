use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::common::{client, endpoint, openai_auth, send_retrying};
use super::{Provider, ProviderConfig, ProviderError};
use crate::types::{Completion, Message, MessageAttachment, Role, ToolCall, ToolDefinition, Usage};
mod streaming;
mod timings;

pub struct ChatCompletionsProvider {
    config: ProviderConfig,
    client: Client,
    endpoint: reqwest::Url,
}

impl ChatCompletionsProvider {
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            endpoint: endpoint(&config.base_url, "chat/completions")?,
            client: client(&config)?,
            config,
        })
    }
}

#[async_trait]
impl Provider for ChatCompletionsProvider {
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
        let body = self.request_body(messages, tools, false)?;
        let request =
            openai_auth(self.client.post(self.endpoint.clone()), &self.config).json(&body);
        let bytes = send_retrying(request, &self.config).await?;
        decode_completion(&bytes)
    }
}

impl ChatCompletionsProvider {
    fn request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        stream: bool,
    ) -> Result<serde_json::Value, ProviderError> {
        let mut wire_messages = wire_messages(messages);
        // Compression can remove the last thinking message. DeepSeek still requires
        // this field on assistant summaries and tool calls in the remaining history.
        if self
            .config
            .model
            .to_ascii_lowercase()
            .starts_with("deepseek-")
        {
            for message in &mut wire_messages {
                if message.role == "assistant" && message.reasoning_content.is_none() {
                    message.reasoning_content = Some("");
                }
            }
        }
        let wire_tools = tools.iter().map(WireTool::from).collect::<Vec<_>>();
        let configured_reasoning = self.config.will_apply_reasoning();
        // Explicit profile mappings and explicitly chosen built-in levels also apply
        // to local/credential-free providers. Preserve their legacy non-thinking
        // default only when the request would not carry a reasoning field at all.
        let local_non_thinking = self.is_auxiliary_or_loopback() && !configured_reasoning;
        let body = ChatRequest {
            model: &self.config.model,
            messages: &wire_messages,
            tools: &wire_tools,
            tool_choice: (!tools.is_empty()).then_some("auto"),
            stream,
            reasoning_effort: (local_non_thinking || self.config.non_thinking).then_some("none"),
            think: local_non_thinking.then_some(false),
        };
        let mut body = serde_json::to_value(body)
            .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;
        let prompt_tokens = crate::token_estimate::estimate_tokens(messages)
            .saturating_add(crate::token_estimate::tool_schema_tokens(tools));
        self.apply_output_limit(&mut body, prompt_tokens);
        self.config.apply_reasoning(&mut body, "reasoning_effort")?;
        Ok(body)
    }
}

impl ChatCompletionsProvider {
    fn apply_output_limit(&self, body: &mut serde_json::Value, prompt_tokens: u64) {
        let model = self.config.model.to_ascii_lowercase();
        let modern = ["gpt-5", "o1", "o3", "o4"]
            .iter()
            .any(|prefix| model.starts_with(prefix));
        let key = if modern {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[key] = serde_json::json!(self.config.output_token_limit(prompt_tokens));
    }

    fn is_auxiliary_or_loopback(&self) -> bool {
        if super::is_magpie_gateway(&self.config.base_url, &self.config.api_key) {
            return self.config.allow_unauthenticated;
        }
        self.config.allow_unauthenticated
            || reqwest::Url::parse(&self.config.base_url)
                .ok()
                .is_some_and(|url| super::is_loopback_base_url(&url))
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [WireMessage<'a>],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: &'a Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<bool>,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: serde_json::Value,
    /// DeepSeek 等 thinking 模型要求上一轮的思维链原样回传，少了这一条，
    /// 只要历史里出现过工具调用，整条请求就是 400。
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireOutgoingToolCall<'a>>,
}

impl<'a> From<&'a Message> for WireMessage<'a> {
    fn from(message: &'a Message) -> Self {
        Self {
            role: match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            },
            content: chat_content(message),
            reasoning_content: message.reasoning.as_deref(),
            tool_call_id: &message.tool_call_id,
            tool_calls: message
                .tool_calls
                .iter()
                .map(|call| WireOutgoingToolCall {
                    id: &call.id,
                    kind: "function",
                    function: WireOutgoingFunction {
                        name: &call.name,
                        // 最后一道闸：历史可能来自非流式解码或旧会话导入，
                        // 那些路径没经过流式解码器的 JSON 对象校验。
                        arguments: call.normalized_arguments(),
                    },
                })
                .collect(),
        }
    }
}

/// 带 tools 的 thinking 模式下，上游要求**每一条** assistant 消息都带
/// `reasoning_content`：模型某一步没吐思维链（常见于 `git commit` 这类直给的
/// 工具调用），或是压缩器插入的归档引用/摘要，缺了这个字段整条请求照样 400。
/// 只有历史里真出现过思维链，才能确认对端认这个字段，这时给缺的补空串；
/// 没有证据的端点保持不发，免得严格校验的上游拒绝未知字段。
fn wire_messages(messages: &[Message]) -> Vec<WireMessage<'_>> {
    let backfill = messages.iter().any(Message::requires_reasoning_replay);
    let mut output = Vec::with_capacity(messages.len());
    // Chat Completions 的 `role: "tool"` 正文只认文本；图片载荷放在紧随其后
    // 的一条 user 消息里。连续的工具结果先全部发完再补这条 user 消息，避免
    // 打断 assistant tool_calls 与 tool 结果之间的配对。
    let mut pending_tool_images: Vec<(String, Vec<MessageAttachment>)> = Vec::new();
    for message in messages {
        if message.role != Role::Tool {
            flush_tool_images(&mut output, &mut pending_tool_images);
        }
        let mut wire = WireMessage::from(message);
        if backfill && message.role == Role::Assistant && wire.reasoning_content.is_none() {
            wire.reasoning_content = Some("");
        }
        if message.role == Role::Tool {
            let images = message
                .attachments
                .iter()
                .filter(|attachment| matches!(attachment, MessageAttachment::Image { .. }))
                .cloned()
                .collect::<Vec<_>>();
            if !images.is_empty() {
                pending_tool_images
                    .push((message.tool_call_id.clone().unwrap_or_default(), images));
            }
        }
        output.push(wire);
    }
    flush_tool_images(&mut output, &mut pending_tool_images);
    output
}

static NO_TOOL_CALL_ID: Option<String> = None;

/// 把工具返回的图片补成一条 user 消息。OpenAI 与兼容网关都不接受
/// `role: "tool"` 里的 `image_url` 内容块，但紧跟着的 user 消息可以。
fn flush_tool_images<'a>(
    output: &mut Vec<WireMessage<'a>>,
    pending: &mut Vec<(String, Vec<MessageAttachment>)>,
) {
    if pending.is_empty() {
        return;
    }
    let mut parts = Vec::new();
    for (call_id, attachments) in pending.drain(..) {
        parts.push(serde_json::json!({
            "type": "text",
            "text": format!("Images returned by tool call {call_id}. Inspect them as part of that tool result.")
        }));
        parts.extend(
            attachments
                .into_iter()
                .filter_map(|attachment| match attachment {
                    MessageAttachment::Image {
                        media_type, data, ..
                    } => Some(serde_json::json!({
                        "type": "image_url",
                        "image_url": {"url": format!("data:{media_type};base64,{data}")}
                    })),
                    MessageAttachment::Text { .. } => None,
                }),
        );
    }
    output.push(WireMessage {
        role: "user",
        content: serde_json::Value::Array(parts),
        reasoning_content: None,
        tool_call_id: &NO_TOOL_CALL_ID,
        tool_calls: Vec::new(),
    });
}

fn chat_content(message: &Message) -> serde_json::Value {
    if message.attachments.is_empty() {
        return serde_json::Value::String(message.content.clone());
    }
    // tool 消息的图片走 [`flush_tool_images`]；这里只留文字与一条说明。
    if message.role == Role::Tool {
        return serde_json::Value::String(tool_result_text(message));
    }
    let mut parts = vec![serde_json::json!({"type":"text","text":message.content})];
    for attachment in &message.attachments {
        match attachment {
            MessageAttachment::Text { name, content } => parts.push(serde_json::json!({"type":"text","text":super::common::pasted_text_block(name, content)})),
            MessageAttachment::Image { media_type, data, .. } => parts.push(serde_json::json!({"type":"image_url","image_url":{"url":format!("data:{media_type};base64,{data}")}})),
        }
    }
    serde_json::Value::Array(parts)
}

fn tool_result_text(message: &Message) -> String {
    let mut text = message.content.clone();
    for attachment in &message.attachments {
        match attachment {
            MessageAttachment::Image {
                name,
                media_type,
                width,
                height,
                ..
            } => text.push_str(&format!(
                "\n[image attachment \"{name}\" ({media_type}, {width}×{height}) is delivered in the user message that follows this tool result.]"
            )),
            MessageAttachment::Text { name, content } => text.push_str(&format!(
                "\n\n[attached text \"{name}\"]\n{content}"
            )),
        }
    }
    text
}

#[derive(Serialize)]
struct WireOutgoingToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireOutgoingFunction<'a>,
}

#[derive(Serialize)]
struct WireOutgoingFunction<'a> {
    name: &'a str,
    arguments: std::borrow::Cow<'a, str>,
}

#[derive(Serialize)]
struct WireTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunctionDefinition<'a>,
}

impl<'a> From<&'a ToolDefinition> for WireTool<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            kind: "function",
            function: WireFunctionDefinition {
                name: &tool.name,
                description: &tool.description,
                parameters: &tool.parameters,
            },
        }
    }
}

#[derive(Serialize)]
struct WireFunctionDefinition<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    usage: Option<ChatUsage>,
    timings: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatAssistantMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChatAssistantMessage {
    content: Option<String>,
    /// 各家字段名不统一：DeepSeek/GLM/vLLM 用 `reasoning_content`，
    /// 另有网关平铺成 `reasoning`。两个都收，回传时统一成前者。
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireIncomingToolCall>,
}

#[derive(Deserialize)]
struct WireIncomingToolCall {
    id: String,
    function: WireIncomingFunction,
}

#[derive(Deserialize)]
struct WireIncomingFunction {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct ChatUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
    /// OpenAI 与多数兼容网关走这里。
    prompt_tokens_details: Option<PromptTokensDetails>,
    /// DeepSeek 等网关把命中数平铺在顶层，字段名也不一样。
    prompt_cache_hit_tokens: Option<u64>,
}

impl ChatUsage {
    fn cache_read_tokens(&self) -> Option<u64> {
        self.prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .or(self.prompt_cache_hit_tokens)
    }
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    cached_tokens: Option<u64>,
}

#[cfg(test)]
mod generation_limit_tests {
    use super::*;
    use crate::provider::{ApiDialect, ProviderKind};

    #[test]
    fn deepseek_compressed_history_keeps_required_reasoning_field() {
        let config = ProviderConfig::new(
            ProviderKind::SomeIm,
            ApiDialect::ChatCompletions,
            "https://some.im/v1",
            "test-key",
            "deepseek-v4-flash",
        );
        let history = [
            Message::user("topic"),
            Message::assistant("summary", vec![]),
        ];
        let body = ChatCompletionsProvider::new(config)
            .unwrap()
            .request_body(&history, &[], true)
            .unwrap();
        assert_eq!(body["messages"][1]["reasoning_content"], "");
        assert!(body["messages"][0].get("reasoning_content").is_none());
    }

    /// 非 DeepSeek 模型没有按模型名强制补空。压缩只留下空标记时，后面没有
    /// 思维链的 assistant 消息仍要补 `reasoning_content`。
    #[test]
    fn compression_replay_marker_backfills_reasoning_content() {
        let config = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            "https://example.test/v1",
            "test-key",
            "other-model",
        );
        let call = ToolCall {
            id: "call-1".into(),
            name: "run".into(),
            arguments: "{}".into(),
        };
        let history = [
            Message::assistant("<context-summary>done</context-summary>", Vec::new())
                .with_reasoning_replay_marker(),
            Message::assistant("", vec![call]),
        ];
        let body = ChatCompletionsProvider::new(config)
            .unwrap()
            .request_body(&history, &[], false)
            .unwrap();
        assert_eq!(body["messages"][0]["reasoning_content"], "");
        assert_eq!(body["messages"][1]["reasoning_content"], "");
    }

    /// 记下的模型名只给界面看，出站请求里不能出现。
    #[test]
    fn recorded_model_never_reaches_the_wire() {
        let config = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            "https://example.test/v1",
            "test-key",
            "other-model",
        );
        let history = [
            Message::user("topic"),
            Message::assistant("answer", Vec::new()).with_model(Some("glm-5".into())),
        ];
        let body = ChatCompletionsProvider::new(config)
            .unwrap()
            .request_body(&history, &[], false)
            .unwrap();
        let wire = body.to_string();
        assert!(!wire.contains("glm-5"), "{wire}");
        assert!(body["messages"][1].get("model").is_none(), "{body}");
    }

    #[test]
    fn remote_main_reasoning_is_unchanged_but_explicit_structured_calls_disable_it() {
        let mut config = ProviderConfig::new(
            ProviderKind::SomeIm,
            ApiDialect::ChatCompletions,
            "https://some.im/v1",
            "test-key",
            "deepseek-v4-flash",
        );
        config.max_output_tokens = 512;
        let normal = ChatCompletionsProvider::new(config.clone())
            .unwrap()
            .request_body(&[Message::user("review")], &[], false)
            .unwrap();
        assert!(normal.get("reasoning_effort").is_none());
        config.non_thinking = true;
        let bounded = ChatCompletionsProvider::new(config.clone())
            .unwrap()
            .request_body(&[Message::user("review")], &[], false)
            .unwrap();
        assert_eq!(bounded["reasoning_effort"], "none");
        assert_eq!(bounded["max_tokens"], 512);
        config.api_key.clear();
        assert!(matches!(
            config.validate(),
            Err(ProviderError::MissingApiKey)
        ));
    }

    #[test]
    fn modern_chat_models_use_completion_token_limit_for_streaming_too() {
        for model in ["gpt-5", "o3", "o4-mini"] {
            let mut config = ProviderConfig::new(
                ProviderKind::OpenAiCompatible,
                ApiDialect::ChatCompletions,
                "https://example.test/v1",
                "test-key",
                model,
            );
            config.max_output_tokens = 700;
            let body = ChatCompletionsProvider::new(config)
                .unwrap()
                .request_body(&[Message::user("write")], &[], true)
                .unwrap();
            assert_eq!(body["max_completion_tokens"], 700);
            assert!(body.get("max_tokens").is_none());
        }
    }

    #[test]
    fn declared_window_shrinks_max_tokens_before_the_request_is_sent() {
        let mut config = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            "http://127.0.0.1:8000/v1",
            "local",
            "qwen3.8-27b",
        );
        config.max_output_tokens = 16_384;
        config.context_window = Some(16_384);
        // 12K token 的提示词（48K ASCII 字符）加上原来的 16K 输出必然超窗。
        let prompt = Message::user("a".repeat(48 * 1024));
        for stream in [false, true] {
            let body = ChatCompletionsProvider::new(config.clone())
                .unwrap()
                .request_body(std::slice::from_ref(&prompt), &[], stream)
                .unwrap();
            let limit = body["max_tokens"].as_u64().unwrap();
            assert!(limit < 16_384, "max_tokens was {limit}");
            assert!(limit > 0);
        }
    }
}

#[cfg(test)]
mod reasoning_level_tests {
    use super::*;
    use crate::provider::{ApiDialect, ProviderKind, ReasoningProfile};
    use serde_json::json;

    fn configured(base: &str, parameter: Option<&str>, value: serde_json::Value) -> ProviderConfig {
        let mut config = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            base,
            "",
            "demo",
        );
        config.allow_unauthenticated = true;
        config.reasoning = Some(ReasoningProfile {
            default_level: Some("deep".into()),
            parameter: parameter.map(str::to_owned),
            levels: [("deep".into(), value)].into(),
        });
        config
    }

    #[test]
    fn configured_local_levels_override_legacy_defaults_for_both_request_modes() {
        for base in ["http://localhost:11434/v1", "https://models.example/v1"] {
            for stream in [false, true] {
                for (parameter, value) in [(None, json!("high")), (Some("think"), json!(true))] {
                    let config = configured(base, parameter, value.clone());
                    config.validate().unwrap();
                    let body = ChatCompletionsProvider::new(config)
                        .unwrap()
                        .request_body(&[Message::user("check")], &[], stream)
                        .unwrap();
                    assert_eq!(body[parameter.unwrap_or("reasoning_effort")], value);
                    assert_eq!(body["stream"], stream);
                    if parameter.is_none() {
                        assert!(body.get("think").is_none());
                    } else {
                        assert!(body.get("reasoning_effort").is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn builtin_level_on_a_local_endpoint_overrides_the_legacy_non_thinking_default() {
        for stream in [false, true] {
            let mut config = configured("http://localhost:11434/v1", Some("think"), json!(true));
            config.reasoning = None;
            config.reasoning_level = Some("high".into());
            config.validate().unwrap();
            let body = ChatCompletionsProvider::new(config)
                .unwrap()
                .request_body(&[Message::user("check")], &[], stream)
                .unwrap();
            assert_eq!(body["reasoning_effort"], "high");
            // 显式选了等级就不该再叠一层「本地默认关思考」。
            assert!(body.get("think").is_none());
        }
    }

    #[test]
    fn unmapped_local_and_explicit_non_thinking_requests_keep_disabled_defaults() {
        for stream in [false, true] {
            for non_thinking in [false, true] {
                let mut config =
                    configured("http://localhost:11434/v1", Some("think"), json!(true));
                config.non_thinking = non_thinking;
                if !non_thinking {
                    config.reasoning = None;
                }
                let body = ChatCompletionsProvider::new(config)
                    .unwrap()
                    .request_body(&[Message::user("check")], &[], stream)
                    .unwrap();
                assert_eq!(body["reasoning_effort"], "none");
                assert_eq!(body["think"], false);
            }
        }
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::*;
    #[test]
    fn image_attachment_becomes_data_url_part() {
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
        let value = chat_content(&message);
        assert_eq!(value[1]["type"], "image_url");
        assert_eq!(value[1]["image_url"]["url"], "data:image/png;base64,YWJj");
    }

    /// 粘贴文本必须连正文一起到达，并且说清楚它不是工作区里的文件。
    #[test]
    fn text_attachment_carries_its_content_and_denies_being_a_file() {
        let message = Message::user_with_attachments(
            "see below",
            vec![MessageAttachment::Text {
                name: "paste-1.txt".into(),
                content: "the code word is ZEBRA".into(),
            }],
        );
        let value = chat_content(&message);
        assert_eq!(value[0]["text"], "see below");
        let text = value[1]["text"].as_str().unwrap();
        assert!(text.contains("paste-1.txt"));
        assert!(text.contains("the code word is ZEBRA"));
        assert!(text.contains("not a file in the workspace"));
        assert!(text.ends_with("[End of pasted text \"paste-1.txt\"]"));
    }

    /// `role: "tool"` 只发文本，图片补在紧随其后的一条 user 消息里；纯文本
    /// 工具消息不会多出任何一条消息。
    #[test]
    fn tool_result_images_become_a_following_user_message() {
        let call = ToolCall {
            id: "tool_1".into(),
            name: "view_image".into(),
            arguments: "{}".into(),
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
        let wire = wire_messages(&messages);
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[1].role, "tool");
        let text = wire[1].content.as_str().expect("tool content stays text");
        assert!(text.contains("shot"));
        assert!(text.contains("delivered in the user message"));
        assert_eq!(wire[2].role, "user");
        let value = serde_json::to_value(&wire[2]).unwrap();
        assert_eq!(value["content"][0]["type"], "text");
        assert_eq!(value["content"][1]["type"], "image_url");
        assert_eq!(
            value["content"][1]["image_url"]["url"],
            "data:image/png;base64,YWJj"
        );

        let plain = vec![
            Message::assistant("", vec![call.clone()]),
            Message::tool(&call, "plain"),
        ];
        let wire = wire_messages(&plain);
        assert_eq!(wire.len(), 2);
        assert_eq!(wire[1].content, "plain");
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn native_timings_survive_buffered_responses_without_using_billing_counts() {
        let wire = serde_json::json!({
            "choices": [{"message": {"content": "ready"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 25,
                "prompt_tokens_details": {"cached_tokens": 900}},
            "timings": {"prompt_n": 100, "prompt_ms": 20.5,
                "predicted_n": 25, "predicted_ms": 500}
        });
        let result = decode_completion(&serde_json::to_vec(&wire).unwrap()).unwrap();
        let usage = result.usage.unwrap();
        assert_eq!(usage.input_tokens, Some(1000));
        assert_eq!(usage.cache_read_tokens, Some(900));
        let timing = usage.server_timing.unwrap();
        assert_eq!(timing.prefill.unwrap().tokens, 100);
        assert_eq!(timing.decode.unwrap().duration_us, 500_000);

        let mut timing_only = wire;
        timing_only.as_object_mut().unwrap().remove("usage");
        let usage = decode_completion(&serde_json::to_vec(&timing_only).unwrap())
            .unwrap()
            .usage
            .unwrap();
        assert!(usage.input_tokens.is_none());
        assert!(usage.server_timing.is_some());
    }

    /// OpenAI 兼容网关各报各的缓存字段，两种写法都得认。
    #[test]
    fn cache_hits_are_read_from_either_wire_shape() {
        let openai: ChatUsage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":20,"total_tokens":1020,
                "prompt_tokens_details":{"cached_tokens":768}}"#,
        )
        .expect("openai usage");
        assert_eq!(openai.cache_read_tokens(), Some(768));

        let deepseek: ChatUsage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":20,"total_tokens":1020,
                "prompt_cache_hit_tokens":512}"#,
        )
        .expect("deepseek usage");
        assert_eq!(deepseek.cache_read_tokens(), Some(512));

        let silent: ChatUsage =
            serde_json::from_str(r#"{"prompt_tokens":1000,"completion_tokens":20}"#)
                .expect("silent usage");
        assert_eq!(
            silent.cache_read_tokens(),
            None,
            "a gateway that says nothing must not be reported as a cache miss"
        );
    }
}

fn decode_completion(bytes: &[u8]) -> Result<Completion, ProviderError> {
    let response: ChatResponse = serde_json::from_slice(bytes)
        .map_err(|error| ProviderError::InvalidResponse(error.to_string()))?;
    let server_timing = response.timings.as_ref().and_then(timings::parse);
    let usage = response
        .usage
        .map(|usage| Usage {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cache_read_tokens: usage.cache_read_tokens(),
            server_timing: server_timing.clone(),
            ..Usage::default()
        })
        .or_else(|| {
            server_timing.map(|timing| Usage {
                server_timing: Some(timing),
                ..Usage::default()
            })
        });
    let Some(choice) = response.choices.into_iter().next() else {
        return Err(ProviderError::empty_response(usage));
    };
    Ok(Completion {
        content: choice.message.content.unwrap_or_default(),
        reasoning: choice
            .message
            .reasoning_content
            .or(choice.message.reasoning)
            .filter(|value| !value.is_empty()),
        tool_calls: choice
            .message
            .tool_calls
            .into_iter()
            .map(|call| {
                let mut call = ToolCall {
                    id: call.id,
                    name: call.function.name,
                    arguments: call.function.arguments,
                };
                // 非流式分支没有流式解码器那道校验，这里补上。
                call.normalize_arguments();
                call
            })
            .collect(),
        finish_reason: choice.finish_reason,
        usage,
    })
}
