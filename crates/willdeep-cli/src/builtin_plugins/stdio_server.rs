//! 内置插件的 MCP 服务端：willdeep 自己以 `plugin serve-builtin <id>` 跑在
//! 插件宿主的 stdio 另一头。
//!
//! 协议是逐行 JSON-RPC，与宿主侧 `willdeep_core::mcp::stdio` 对称：
//!
//! - 宿主发来的请求（有 `method` 有 `id`）：`initialize`、`tools/list`、
//!   `tools/call`。每条起一个任务处理——`tools/call` 可能要几分钟（圆桌讨论），
//!   而且中途要发反向请求，不能堵住读循环。
//! - 宿主对反向请求的响应（有 `id`、没有 `method`）：按 id 交给等它的调用。
//! - 取消通知按原请求 ID 送达，其他通知忽略。
//!
//! 写 stdout 的只有一把锁，行不会交错。stdout 只放协议，诊断写 stderr。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};
use uuid::Uuid;
use willdeep_core::plugin::operations::{CANCEL, META, STATUS, State};

struct LiveOperation {
    request: Value,
    state: State,
    stop: Option<oneshot::Sender<()>>,
}
#[derive(Default)]
struct Operations {
    entries: HashMap<Uuid, LiveOperation>,
    recent: std::collections::VecDeque<Uuid>,
}
impl Operations {
    fn cancel(&mut self, id: Uuid) -> State {
        let Some(item) = self.entries.get_mut(&id) else {
            return State::Unknown;
        };
        if let Some(stop) = item.stop.take() {
            item.state = State::CancelRequested;
            let _ = stop.send(());
        }
        item.state
    }
    fn finish(&mut self, id: Uuid, state: State) {
        if let Some(item) = self.entries.get_mut(&id) {
            item.stop = None;
            item.state = state;
        }
        self.recent.push_back(id);
        if self.recent.len() > 512
            && let Some(old) = self.recent.pop_front()
        {
            self.entries.remove(&old);
        }
    }
}

async fn execute_operation(
    plugin: &dyn BuiltinPlugin,
    method: &str,
    params: Value,
    host: &HostClient,
    booking: Option<(Uuid, oneshot::Receiver<()>)>,
    operations: Arc<std::sync::Mutex<Operations>>,
) -> Result<Value, (i64, String)> {
    if matches!(method, STATUS | CANCEL) {
        let id = serde_json::from_value::<Uuid>(params["operationId"].clone())
            .map_err(|_| (-32602, "expected operation ID".into()))?;
        let mut book = operations.lock().expect("plugin operations");
        let state = if method == CANCEL {
            book.cancel(id)
        } else {
            book.entries
                .get(&id)
                .map_or(State::Unknown, |entry| entry.state)
        };
        return Ok(json!({"operationId":id,"state":state}));
    }
    let Some((id, mut stop)) = booking else {
        return handle(plugin, method, params, host).await;
    };
    let (state, response) = tokio::select! {
        biased;
        _=&mut stop=>(State::Cancelled,Ok(json!({"isError":true,"content":[{"type":"text","text":"Operation cancelled. Check any prior effects."}],"_meta":{(META):id,"im.willdeep/state":"cancelled"}}))),
        reply=handle(plugin,method,params,host)=>{
            let failed=!reply.as_ref().is_ok_and(|v|v["isError"]!=true);
            (if failed {State::Failed}else{State::Completed},reply)
        }
    };
    operations
        .lock()
        .expect("plugin operations")
        .finish(id, state);
    response
}

/// 一个内置插件：声明工具，处理调用。
#[async_trait]
pub(crate) trait BuiltinPlugin: Send + Sync {
    /// MCP 服务名（插件包 `mcp.json` 里的键），也是 `serverInfo.name`。
    fn server_name(&self) -> &'static str;
    /// `tools/list` 的 `tools` 数组：`{name, description, inputSchema}`。
    fn tools(&self) -> Vec<Value>;
    /// 处理一次 `tools/call`。`Err` 以 `isError: true` 回给模型，不是协议错误。
    async fn call(&self, name: &str, arguments: Value, host: &HostClient)
    -> Result<String, String>;
}

type Writer = Arc<Mutex<Box<dyn AsyncWrite + Send + Unpin>>>;

/// 向宿主发反向请求（`willdeep/ai/complete` 等）的句柄。
#[derive(Clone)]
pub(crate) struct HostClient {
    writer: Writer,
    pending: Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: Arc<AtomicU64>,
}

impl HostClient {
    /// 发一条反向请求，等宿主的响应。宿主回 `error` 时返回它的 message。
    pub(crate) async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        // 与宿主自己的请求 id 分开计数也不会冲突：两个方向各管各的 id。
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "host client is unavailable".to_owned())?
            .insert(id, sender);
        struct Release<'a>(&'a HostClient, u64);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                if let Ok(mut pending) = self.0.pending.lock() {
                    pending.remove(&self.1);
                }
            }
        }
        let _release = Release(self, id);
        write_line(
            &self.writer,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await?;
        let response = receiver
            .await
            .map_err(|_| "the host closed the connection".to_owned())?;
        if let Some(error) = response.get("error") {
            return Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("host request failed")
                .to_owned());
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// `willdeep/ai/complete`：一问一答，返回模型的正文。
    pub(crate) async fn complete(
        &self,
        system: &str,
        user: &str,
        max_output_tokens: u32,
    ) -> Result<String, String> {
        let result = self
            .request(
                willdeep_core::plugin::host_requests::AI_COMPLETE,
                json!({
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
                    "max_output_tokens": max_output_tokens,
                }),
            )
            .await?;
        result
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "the host returned no text".to_owned())
    }
}

async fn write_line(writer: &Writer, message: &Value) -> Result<(), String> {
    let mut line = serde_json::to_vec(message).map_err(|error| error.to_string())?;
    line.push(b'\n');
    let mut writer = writer.lock().await;
    writer
        .write_all(&line)
        .await
        .map_err(|error| error.to_string())?;
    writer.flush().await.map_err(|error| error.to_string())
}

/// 跑到输入关闭为止。
pub(crate) async fn serve(
    plugin: Arc<dyn BuiltinPlugin>,
    input: impl AsyncRead + Send + Unpin + 'static,
    output: impl AsyncWrite + Send + Unpin + 'static,
) {
    let writer: Writer = Arc::new(Mutex::new(Box::new(output)));
    let host = HostClient {
        writer: writer.clone(),
        pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
        next_id: Arc::new(AtomicU64::new(1)),
    };
    let mut lines = BufReader::new(input).lines();
    let operations = Arc::new(std::sync::Mutex::new(Operations::default()));
    let mut tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message.get("id").cloned();
        match (message.get("method").and_then(Value::as_str), id) {
            (Some(method), Some(id)) => {
                let plugin = plugin.clone();
                let host = host.clone();
                let writer = writer.clone();
                let method = method.to_owned();
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let operations = operations.clone();
                // Register synchronously in wire order so an immediate cancellation
                // cannot run before the original request has acquired its key.
                let booking = if method == "tools/call"
                    && let Some(key) = params["_meta"].get(META)
                {
                    let Ok(op) = serde_json::from_value::<Uuid>(key.clone()) else {
                        let _=write_line(&writer,&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"invalid operation ID"}})).await;
                        continue;
                    };
                    let (tx, rx) = oneshot::channel();
                    let booked = {
                        let mut book = operations.lock().expect("plugin operations");
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            book.entries.entry(op)
                        {
                            entry.insert(LiveOperation {
                                request: id.clone(),
                                state: State::Running,
                                stop: Some(tx),
                            });
                            true
                        } else {
                            false
                        }
                    };
                    if !booked {
                        let _=write_line(&writer,&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32009,"message":"operation already registered; query receipt"}})).await;
                        continue;
                    }
                    Some((op, rx))
                } else {
                    None
                };
                tasks.retain(|task| !task.is_finished());
                tasks.push(tokio::spawn(async move {
                    let response = match execute_operation(
                        &*plugin, &method, params, &host, booking, operations,
                    )
                    .await
                    {
                        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                        Err((code, message)) => json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": code, "message": message}
                        }),
                    };
                    if let Err(error) = write_line(&writer, &response).await {
                        eprintln!("willdeep builtin plugin: cannot answer {method}: {error}");
                    }
                }));
            }
            (Some("notifications/cancelled"), None) => {
                let mut book = operations.lock().expect("plugin operations");
                if let Some(op) = book.entries.iter().find_map(|(op, item)| {
                    (item.stop.is_some() && item.request == message["params"]["requestId"])
                        .then_some(*op)
                }) {
                    book.cancel(op);
                }
            }
            (None, Some(id)) => {
                let waiter = id
                    .as_u64()
                    .and_then(|id| host.pending.lock().ok()?.remove(&id));
                if let Some(waiter) = waiter {
                    let _ = waiter.send(message);
                }
            }
            _ => {}
        }
    }
    // 输入关了（宿主退出）：等在飞的调用写完最后一行再走。
    host.pending.lock().expect("pending host requests").clear();
    for task in tasks {
        let _ = task.await;
    }
}

async fn handle(
    plugin: &dyn BuiltinPlugin,
    method: &str,
    params: Value,
    host: &HostClient,
) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params
                .get("protocolVersion")
                .cloned()
                .unwrap_or_else(|| json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": plugin.server_name(), "version": willdeep_core::VERSION},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": plugin.tools()})),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or((-32602, "tools/call needs a tool name".to_owned()))?;
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (text, is_error) = match plugin.call(name, arguments, host).await {
                Ok(text) => (text, false),
                Err(message) => (message, true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    }
}

/// 从工具参数里取字符串（去掉首尾空白，空串当没给）。
pub(crate) fn string_arg(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(|value| match value {
            Value::String(text) => Some(text.trim().to_owned()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct Echo;

    #[async_trait]
    impl BuiltinPlugin for Echo {
        fn server_name(&self) -> &'static str {
            "echo"
        }
        fn tools(&self) -> Vec<Value> {
            vec![
                json!({"name": "shout", "description": "ask the host", "inputSchema": {"type": "object"}}),
            ]
        }
        async fn call(
            &self,
            name: &str,
            arguments: Value,
            host: &HostClient,
        ) -> Result<String, String> {
            match name {
                "shout" => host
                    .complete(
                        "system",
                        &string_arg(&arguments, "text").unwrap_or_default(),
                        64,
                    )
                    .await
                    .map(|text| text.to_uppercase()),
                _ => Err(format!("unknown tool {name}")),
            }
        }
    }

    #[tokio::test]
    async fn duplicate_operation_is_not_dispatched_and_cancel_is_confirmed_by_the_original_call() {
        let (client, server) = tokio::io::duplex(16384);
        let (read, write) = tokio::io::split(server);
        let serving = tokio::spawn(serve(Arc::new(Echo), read, write));
        let (read, mut out) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let id = Uuid::new_v4();
        let send = |rpc_id, method, params| {
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":rpc_id,"method":method,"params":params})
            )
        };
        macro_rules! receive {
            () => {{
                let line =
                    tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                serde_json::from_str::<Value>(&line).unwrap()
            }};
        }
        let params = json!({"name":"shout","arguments":{"text":"hold"},"_meta":{(META):id}});
        out.write_all(send(1, "tools/call", params.clone()).as_bytes())
            .await
            .unwrap();
        assert_eq!(receive!()["method"], "willdeep/ai/complete");
        out.write_all(send(2, "tools/call", params).as_bytes())
            .await
            .unwrap();
        assert_eq!(receive!()["error"]["code"], -32009);
        out.write_all(send(3, STATUS, json!({"operationId":id})).as_bytes())
            .await
            .unwrap();
        assert_eq!(receive!()["result"]["state"], "running");
        out.write_all(send(4, CANCEL, json!({"operationId":id})).as_bytes())
            .await
            .unwrap();
        let replies = [receive!(), receive!()];
        assert!(
            replies
                .iter()
                .any(|v| v["id"] == 1 && v["result"]["_meta"]["im.willdeep/state"] == "cancelled")
        );
        assert!(
            replies
                .iter()
                .any(|v| v["id"] == 4 && v["result"]["state"] == "cancel_requested")
        );
        out.write_all(send(5, STATUS, json!({"operationId":id})).as_bytes())
            .await
            .unwrap();
        assert_eq!(receive!()["result"]["state"], "cancelled");
        out.shutdown().await.unwrap();
        serving.await.unwrap();
    }

    /// 宿主那一头：发请求、答反向请求，全走真实的逐行 JSON-RPC。
    #[tokio::test]
    async fn serves_tools_and_round_trips_a_reverse_request() {
        let (host_side, plugin_side) = tokio::io::duplex(64 * 1024);
        let (plugin_read, plugin_write) = tokio::io::split(plugin_side);
        let server = tokio::spawn(serve(Arc::new(Echo), plugin_read, plugin_write));
        let (host_read, mut host_write) = tokio::io::split(host_side);
        let mut replies = BufReader::new(host_read).lines();
        async fn send_to(writer: &mut (impl AsyncWriteExt + Unpin), message: Value) {
            let mut line = message.to_string();
            line.push('\n');
            writer.write_all(line.as_bytes()).await.unwrap();
        }
        macro_rules! send {
            ($message:expr) => {
                send_to(&mut host_write, $message).await
            };
        }

        send!(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}})
        );
        let init: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "echo");

        send!(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        send!(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let list: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "shout");

        send!(
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "shout", "arguments": {"text": "hi"}}})
        );
        let reverse: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(reverse["method"], "willdeep/ai/complete");
        assert_eq!(reverse["params"]["messages"][0]["content"], "hi");
        send!(json!({"jsonrpc": "2.0", "id": reverse["id"], "result": {"text": "hello"}}));
        let called: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(called["id"], 3);
        assert_eq!(called["result"]["content"][0]["text"], "HELLO");
        assert_eq!(called["result"]["isError"], false);

        send!(
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "nope"}})
        );
        let failed: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(failed["result"]["isError"], true);

        send!(json!({"jsonrpc": "2.0", "id": 5, "method": "resources/list"}));
        let unknown: Value =
            serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);

        host_write.shutdown().await.unwrap();
        drop(host_write);
        server.await.unwrap();
    }
}
