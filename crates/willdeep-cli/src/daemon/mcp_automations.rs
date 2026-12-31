//! Local stdio MCP server exposing WillDeep GitHub Automations.
//!
//! All state reads and mutations delegate over the local Runtime transport
//! (Unix domain socket / Windows named pipe) to the daemon's existing
//! `automation.*` control protocol and single durable ledger. Stdout is
//! strictly reserved for newline-delimited MCP JSON-RPC 2.0 frames.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;
use willdeep_core::provider::safe_error_detail;
use willdeep_runtime_protocol::{ApiResponse, ErrorCode};

const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "willdeep-automations";
const MAX_LINE_BYTES: usize = 2 * 1024 * 1024;

const OVERVIEW_RESOURCE_URI: &str = "willdeep://automations/overview";
const SKILLS_RESOURCE_URI: &str = "willdeep://automations/skills";
const PROJECT_RESOURCE_PREFIX: &str = "willdeep://automations/projects/";
const PROJECT_RESOURCE_TEMPLATE: &str = "willdeep://automations/projects/{workspace_id}";

const READ_ONLY_TOOLS: &[&str] = &["automation_overview", "automation_list"];
const MUTATING_TOOLS: &[&str] = &[
    "automation_add_project",
    "automation_remove_project",
    "automation_save_global",
    "automation_save",
    "automation_scan",
    "automation_cancel_scan",
    "automation_reject",
    "automation_approve",
    "automation_cancel",
    "automation_resume",
    "automation_check_ci",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct ToolFailure {
    code: &'static str,
    message: String,
    retryable: bool,
    request_id: Option<Uuid>,
}

impl ToolFailure {
    fn new(code: &'static str, message: impl AsRef<str>, retryable: bool) -> Self {
        let sanitized = sanitize_error_message(message.as_ref());
        let message = if sanitized.is_empty() {
            "Automation request failed".to_owned()
        } else {
            sanitized
        };
        Self {
            code,
            message,
            retryable,
            request_id: None,
        }
    }

    fn with_request_id(mut self, request_id: Uuid) -> Self {
        self.request_id = Some(request_id);
        self
    }

    fn to_json(&self) -> Value {
        let mut error = Map::new();
        error.insert("code".into(), json!(self.code));
        error.insert("message".into(), json!(self.message));
        error.insert("retryable".into(), json!(self.retryable));
        if let Some(request_id) = self.request_id {
            error.insert("request_id".into(), json!(request_id.to_string()));
        }
        json!({ "error": Value::Object(error) })
    }
}

fn sanitize_error_message(message: &str) -> String {
    let redacted = willdeep_core::judge::redact_credentials_preserving_layout(message);
    safe_error_detail(&redacted)
}

fn error_code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::InvalidRequest => "invalid_request",
        ErrorCode::Unauthorized => "unauthorized",
        ErrorCode::Forbidden => "forbidden",
        ErrorCode::NotFound => "not_found",
        ErrorCode::Conflict => "conflict",
        ErrorCode::Unavailable => "unavailable",
        ErrorCode::UnsupportedProtocol => "unsupported_protocol",
        ErrorCode::UnsupportedOperation => "unsupported_operation",
        ErrorCode::StaleSnapshot => "stale_snapshot",
        ErrorCode::RateLimited => "rate_limited",
        ErrorCode::Internal => "internal",
    }
}

/// Run the newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout.
pub(crate) async fn serve_stdio(home: &Path, read_only: bool) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    serve_streams(home, read_only, stdin, &mut stdout).await
}

async fn serve_streams<R, W>(home: &Path, read_only: bool, reader: R, writer: &mut W) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = read_bounded_line(&mut lines, &mut buffer, MAX_LINE_BYTES).await?;
        let Some(bytes) = read else {
            break;
        };
        let line = match std::str::from_utf8(bytes) {
            Ok(text) => text.trim(),
            Err(_) => {
                write_frame(writer, &rpc_error(Value::Null, -32700, "Parse error")).await?;
                continue;
            }
        };
        if line.is_empty() {
            continue;
        }
        if let Some(response) = handle_line(home, read_only, line).await {
            write_frame(writer, &response).await?;
        }
    }
    Ok(())
}

async fn read_bounded_line<'a, R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &'a mut Vec<u8>,
    limit: usize,
) -> Result<Option<&'a [u8]>> {
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        let eof = available.is_empty();
        let newline = available.iter().position(|&b| b == b'\n');
        let count = newline.unwrap_or(available.len());
        oversized |= buf.len().saturating_add(count) > limit;
        if !oversized {
            buf.extend_from_slice(&available[..count]);
        }
        reader.consume(count + usize::from(newline.is_some()));
        if eof || newline.is_some() {
            // Finish draining the frame even when its last chunk crosses the
            // limit. Never interpret a suffix as the next request.
            return Ok(if oversized {
                Some(b"__oversized__")
            } else if eof && buf.is_empty() {
                None
            } else {
                Some(buf.as_slice())
            });
        }
    }
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(writer: &mut W, body: &Value) -> Result<()> {
    let encoded = serde_json::to_string(body)?;
    writer.write_all(encoded.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

async fn handle_line(home: &Path, read_only: bool, line: &str) -> Option<Value> {
    if line == "__oversized__" {
        return Some(rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: message exceeds maximum size",
        ));
    }
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => return Some(rpc_error(Value::Null, -32700, "Parse error")),
    };
    handle_message(home, read_only, message).await
}

async fn handle_message(home: &Path, read_only: bool, message: Value) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected a single JSON-RPC object",
        ));
    };
    let id = object.get("id").cloned();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || id
            .as_ref()
            .is_some_and(|v| !(v.is_string() || v.is_i64() || v.is_u64()))
        || (object.contains_key("method")
            && (object.contains_key("result") || object.contains_key("error")))
    {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        // Ignore responses sent by a client.
        if id.is_some() && (object.contains_key("result") || object.contains_key("error")) {
            return None;
        }
        return Some(rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request",
        ));
    };
    // JSON-RPC notifications omit `id` and expect no reply.
    let id = id?;
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    let response = match method {
        "initialize" => initialize(id, read_only),
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools(read_only)}}),
        "tools/call" => call_tool(home, read_only, id, &params).await,
        "resources/list" => list_resources(home, id).await,
        "resources/templates/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"resourceTemplates": resource_templates()}
        }),
        "resources/read" => read_resource(home, id, &params).await,
        _ => rpc_error(id, -32601, "Method not found"),
    };
    Some(response)
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn initialize(id: Value, read_only: bool) -> Value {
    let mode_note = if read_only {
        "Running in --read-only mode: only inspection tools and read-only resources are enabled; all mutations are refused."
    } else {
        "Mutations require a running local WillDeep Runtime Daemon (`willdeep daemon start`) and respect workspace registration, read-only permissions, request_id idempotency, and optimistic concurrency tokens (revision, fingerprint, base_sha, generation)."
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": {},
                "resources": {},
            },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": format!(
                "WillDeep GitHub Automations MCP server. {mode_note}"
            ),
        }
    })
}

fn tool_def(
    name: &str,
    description: &str,
    schema: Value,
    read_only_hint: bool,
    destructive_hint: bool,
    idempotent_hint: bool,
    open_world_hint: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": read_only_hint,
            "destructiveHint": destructive_hint,
            "idempotentHint": idempotent_hint,
            "openWorldHint": open_world_hint,
        }
    })
}

fn route_schema() -> Value {
    json!({
        "type": "object",
        "description": "Stage execution route. External executors ('codex', 'agy', 'claude') require allow_external=true, token_budget=0, and an empty profile.",
        "properties": {
            "executor": {
                "type": "string",
                "enum": ["builtin", "codex", "agy", "claude"],
                "default": "builtin"
            },
            "model": {
                "type": "string",
                "default": ""
            },
            "profile": {
                "type": "string",
                "default": "",
                "description": "WillDeep provider profile name (only valid when executor is 'builtin')."
            }
        },
        "additionalProperties": false
    })
}

fn request_id_schema() -> Value {
    json!({
        "type": "string",
        "format": "uuid",
        "description": "Optional non-nil UUID for idempotent replay. Reusing the same request_id with identical arguments replays safely; reusing it with different arguments returns a conflict error."
    })
}

fn tools(read_only: bool) -> Vec<Value> {
    let mut list = vec![
        tool_def(
            "automation_overview",
            "Read the GitHub Automations overview across all tracked local Git repositories, including global skills, available skills (including built-in magpie-style-dev-paradigm), and registered unregistered Git workspaces ready to add (available_workspaces).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_list",
            "Read the complete GitHub Automation view for a single registered local Git workspace: GitHub repository binding, saved configuration, active/last scan progress, triaged issue briefs, delivery runs, and locally supported verification programs.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path to a registered local Git workspace."
                    }
                },
                "required": ["workspace"],
                "additionalProperties": false
            }),
            true,
            false,
            true,
            false,
        ),
    ];

    if read_only {
        return list;
    }

    list.extend([
        tool_def(
            "automation_add_project",
            "Register a local Git repository (if not already registered) and add it to GitHub Automations, returning the updated overview.",
            json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path (or ~/...) to a local Git repository directory."
                    },
                    "request_id": request_id_schema()
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_remove_project",
            "Remove a tracked repository from GitHub Automations (disabling scheduled scans while allowing it to be re-added later) and return the updated overview.",
            json!({
                "type": "object",
                "properties": {
                    "workspace_id": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Non-nil workspace UUID from automation_overview."
                    },
                    "request_id": request_id_schema()
                },
                "required": ["workspace_id"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_save_global",
            "Update the globally selected automation skill IDs (such as 'magpie-style-dev-paradigm') applied to automation runs and return the updated overview.",
            json!({
                "type": "object",
                "properties": {
                    "skills": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of skill IDs to enable globally."
                    },
                    "request_id": request_id_schema()
                },
                "required": ["skills"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_save",
            "Save per-repository GitHub Automation configuration (remote, branch, schedule interval/page size, approval mode, repair/timeout/token limits, external executor toggle, and stage routing). HIGH RISK: enabling allow_external, auto_comment, or auto_deliver (especially with delivery_target='push' or 'pr') authorizes external agent execution or automated remote GitHub actions; verify workspace permissions and revision carefully.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path to a registered local Git workspace."
                    },
                    "config": {
                        "type": "object",
                        "properties": {
                            "revision": { "type": "integer", "minimum": 0, "description": "Optimistic concurrency revision (0 for initial configuration, otherwise current config.revision)." },
                            "enabled": { "type": "boolean" },
                            "interval_minutes": { "type": "integer", "minimum": 15, "maximum": 10080 },
                            "remote": { "type": "string", "maxLength": 255 },
                            "branch": { "type": "string", "maxLength": 255 },
                            "approval": { "type": "string", "enum": ["strict", "smart", "autonomous"] },
                            "max_repairs": { "type": "integer", "minimum": 0, "maximum": 6 },
                            "timeout_secs": { "type": "integer", "minimum": 30, "maximum": 86400 },
                            "token_budget": { "type": "integer", "minimum": 0 },
                            "allow_external": { "type": "boolean", "description": "HIGH RISK: explicitly allow external executors (codex/agy/claude). Requires token_budget=0 and a writable workspace for write stages." },
                            "roles": {
                                "type": "object",
                                "properties": {
                                    "triage": route_schema(),
                                    "implementation": route_schema(),
                                    "review": route_schema(),
                                    "diagnosis": route_schema()
                                },
                                "required": ["triage", "implementation", "review", "diagnosis"],
                                "additionalProperties": false
                            },
                            "page_size": { "type": "integer", "minimum": 1, "maximum": 30 },
                            "auto_comment": { "type": "boolean", "default": false, "description": "HIGH RISK: allow automated clarification comments on GitHub issues." },
                            "auto_deliver": { "type": "boolean", "default": false, "description": "HIGH RISK: allow automatic delivery of ready issues in a writable workspace." },
                            "delivery_target": { "type": "string", "enum": ["local", "push", "pr"], "default": "local" },
                            "continuous": { "type": "boolean", "default": false, "description": "HIGH RISK: enable recurring unattended delivery for eligible issues." },
                            "auto_merge": { "type": "boolean", "default": false, "description": "HIGH RISK: merge a verified automatic PR after successful checks on its exact head." },
                            "develop_pipeline": { "type": "string", "enum": ["off","standard","xcode"], "default":"off", "description":"HIGH RISK. Requires develop, label scope, built-in implementation, local tests and continuous automatic PR merge. xcode additionally runs native project scripts and tests outside the sandbox. Enable only with explicit trust." },
                            "batch_size": { "type": "integer", "minimum": 1, "maximum": 3, "description": "1 keeps issues separate. 2 or 3 lets the triage model group related eligible issues up to this limit, sharing one worktree and one PR per batch when enabled." },
                            "issue_scope": { "type": "string", "enum": ["members","label","all"], "description": "Use members for owners, collaborators and members only. All allows untrusted authors." },
                            "builtin_fallback": { "type": "boolean" },
                            "fallback_route": route_schema(),
                            "recovery_route": route_schema(),
                            "executor_timeout_secs": { "type": "integer", "minimum": 10, "maximum": 86400 },
                            "verification_mode": { "type": "string", "enum": ["smart", "custom", "ci_only", "skip"], "description": "Defaults to smart unless a legacy test_command is present. ci_only requires PR delivery. skip requires auto_merge=false. All modes require independent review." },
                            "test_command": { "type": "array", "items": { "type": "string" }, "description": "Only for custom verification. Required sandbox runner and arguments, no shell." }
                        },
                        "required": [
                            "revision",
                            "enabled",
                            "interval_minutes",
                            "remote",
                            "branch",
                            "approval",
                            "max_repairs",
                            "timeout_secs",
                            "token_budget",
                            "allow_external",
                            "roles",
                            "page_size"
                        ],
                        "additionalProperties": false
                    },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "config"],
                "additionalProperties": false
            }),
            false,
            true,
            false,
            true,
        ),
        tool_def(
            "automation_scan",
            "Scan one page or only the specified issues. Existing project permissions still apply, including automatic comments, delivery and merge when enabled.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "restart": { "type": "boolean", "default": false },
                    "issue_numbers": {
                        "type": "array", "minItems": 1, "maxItems": crate::automations::MAX_SCAN_ISSUES,
                        "uniqueItems": true, "items": {"type":"integer","minimum":1,"maximum":i32::MAX},
                        "description": "Only inspect these issue numbers. Omit restart or set it to false. Preserves the scheduled scan cursor."
                    },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision"],
                "additionalProperties": false
            }),
            false,
            false,
            false,
            true,
        ),
        tool_def(
            "automation_cancel_scan",
            "Cancel an active GitHub issue scan by its scan_id UUID.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "scan_id": { "type": "string", "format": "uuid" },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "scan_id"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_reject",
            "Reject a triaged local issue brief from the repository inbox using its exact revision, issue number, fingerprint, and base_sha.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "number": { "type": "integer", "minimum": 1 },
                    "fingerprint": { "type": "string", "minLength": 1 },
                    "base_sha": { "type": "string", "minLength": 1 },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision", "number", "fingerprint", "base_sha"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_approve",
            "Approve an explicit delivery grant and start automated repair in an isolated Git worktree. HIGH RISK: requires a writable registered workspace; setting allow_push=true pushes a branch to the remote (requires exclusive_writer=true) and allow_pr=true opens a GitHub Pull Request (requires allow_push=true). Manual grants must specify bounded relative files/test_files, a supported sandboxed test command, and expected_failure.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "number": { "type": "integer", "minimum": 1 },
                    "fingerprint": { "type": "string", "minLength": 1 },
                    "base_sha": { "type": "string", "minLength": 1 },
                    "approval": {
                        "type": "object",
                        "properties": {
                            "autonomous": { "type": "boolean", "default": false, "description": "When true, uses the project's implementation executor and verification mode. files, test_files, command and expected_failure must be empty. ci_only requires allow_pr." },
                            "files": { "type": "array", "items": { "type": "string" }, "default": [], "description": "1-16 unique relative file paths without hidden paths or credential files." },
                            "test_files": { "type": "array", "items": { "type": "string" }, "default": [], "description": "Subset of files containing regression tests." },
                            "command": { "type": "array", "items": { "type": "string" }, "default": [], "description": "Argv array for an allowed local verification program (no credentials)." },
                            "expected_failure": { "type": "string", "default": "", "description": "Specific single-line failure string expected to reproduce on the unpatched base." },
                            "allow_push": { "type": "boolean", "description": "HIGH RISK: authorize pushing the verified branch to the remote repository." },
                            "allow_pr": { "type": "boolean", "description": "HIGH RISK: authorize creating a GitHub Pull Request (requires allow_push=true)." },
                            "exclusive_writer": { "type": "boolean", "description": "Required to be true whenever allow_push=true, confirming no competing writer is active." }
                        },
                        "required": ["allow_push", "allow_pr", "exclusive_writer"],
                        "additionalProperties": false
                    },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision", "number", "fingerprint", "base_sha", "approval"],
                "additionalProperties": false
            }),
            false,
            true,
            false,
            true,
        ),
        tool_def(
            "automation_cancel",
            "Cancel an active or awaiting_ci delivery run using its current revision, run_id, and generation.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "run_id": { "type": "string", "format": "uuid" },
                    "generation": { "type": "integer", "minimum": 0 },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision", "run_id", "generation"],
                "additionalProperties": false
            }),
            false,
            false,
            true,
            false,
        ),
        tool_def(
            "automation_resume",
            "Resume an interrupted (or expired awaiting_ci) delivery using its original scope and remaining budget. Set restart_builtin only for explicitly requested restarts of unpublished blocked or interrupted autonomous repairs. Keeps the old checkout and renews the original publication permissions.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "run_id": { "type": "string", "format": "uuid" },
                    "generation": { "type": "integer", "minimum": 0 },
                    "restart_builtin": { "type": "boolean", "const": true },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision", "run_id", "generation"],
                "additionalProperties": false
            }),
            false,
            false,
            false,
            true,
        ),
        tool_def(
            "automation_check_ci",
            "Trigger a CI status check for an awaiting_ci delivery run with an open PR using its exact revision, run_id, and generation.",
            json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "run_id": { "type": "string", "format": "uuid" },
                    "generation": { "type": "integer", "minimum": 0 },
                    "request_id": request_id_schema()
                },
                "required": ["workspace", "revision", "run_id", "generation"],
                "additionalProperties": false
            }),
            false,
            false,
            false,
            true,
        ),
    ]);

    list
}

fn resource_templates() -> Vec<Value> {
    vec![json!({
        "uriTemplate": PROJECT_RESOURCE_TEMPLATE,
        "name": "GitHub Automation Repository View",
        "description": "Full read-only automation state for one tracked Git repository identified by its workspace_id UUID.",
        "mimeType": "application/json",
    })]
}

async fn list_resources(home: &Path, id: Value) -> Value {
    let mut resources = vec![
        json!({
            "uri": OVERVIEW_RESOURCE_URI,
            "name": "GitHub Automations Overview",
            "description": "Overview of tracked Git repositories, available local Git workspaces, and global skill settings.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": SKILLS_RESOURCE_URI,
            "name": "GitHub Automations Skills",
            "description": "Available automation skills (including built-in magpie-style-dev-paradigm) and currently selected global skills.",
            "mimeType": "application/json",
        }),
    ];
    if let Ok(overview) = fetch_overview(home).await
        && let Some(projects) = overview.get("projects").and_then(Value::as_array)
    {
        for project in projects {
            if let Some(workspace_id) = project.get("workspace_id").and_then(Value::as_str) {
                let name = project
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(workspace_id);
                let workspace = project
                    .get("workspace")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                resources.push(json!({
                    "uri": format!("{PROJECT_RESOURCE_PREFIX}{workspace_id}"),
                    "name": format!("Automation: {name}"),
                    "description": format!("Read-only GitHub Automation state for {workspace}"),
                    "mimeType": "application/json",
                }));
            }
        }
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "resources": resources }
    })
}

async fn read_resource(home: &Path, id: Value, params: &Value) -> Value {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return rpc_error(id, -32602, "Invalid params: uri is required");
    };
    let result = if uri == OVERVIEW_RESOURCE_URI {
        fetch_overview(home).await
    } else if uri == SKILLS_RESOURCE_URI {
        fetch_overview(home).await.map(|overview| {
            json!({
                "global": overview.get("global").cloned().unwrap_or(Value::Null),
                "available_skills": overview.get("available_skills").cloned().unwrap_or_else(|| json!([])),
            })
        })
    } else if let Some(raw_id) = uri.strip_prefix(PROJECT_RESOURCE_PREFIX) {
        match Uuid::try_parse(raw_id).ok().filter(|u| !u.is_nil()) {
            Some(workspace_id) => fetch_project_by_id(home, workspace_id).await,
            None => {
                return rpc_error(id, -32002, "Resource not found: invalid workspace_id");
            }
        }
    } else {
        return rpc_error(id, -32002, "Resource not found");
    };

    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text,
                    }]
                }
            })
        }
        Err(failure) if failure.code == "not_found" => rpc_error(id, -32002, &failure.message),
        Err(failure) => rpc_error(id, -32000, &failure.message),
    }
}

fn is_known_tool(name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&name) || MUTATING_TOOLS.contains(&name)
}

fn is_mutating_tool(name: &str) -> bool {
    MUTATING_TOOLS.contains(&name)
}

async fn call_tool(home: &Path, read_only: bool, id: Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return rpc_error(id, -32602, "Invalid params: tool name is required");
    };
    if !is_known_tool(name) {
        return rpc_error(id, -32602, "Unknown tool");
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return tool_result(
                id,
                Err(ToolFailure::new(
                    "invalid_request",
                    "Tool arguments must be a JSON object",
                    false,
                )),
            );
        }
    };
    if read_only && is_mutating_tool(name) {
        return tool_result(
            id,
            Err(ToolFailure::new(
                "read_only",
                format!(
                    "Tool `{name}` is disabled because the MCP server is running in --read-only mode"
                ),
                false,
            )),
        );
    }
    let outcome = execute_tool(home, name, arguments).await;
    tool_result(id, outcome)
}

fn tool_result(id: Value, outcome: std::result::Result<Value, ToolFailure>) -> Value {
    let (value, is_error) = match outcome {
        Ok(value) => (value, false),
        Err(failure) => (failure.to_json(), true),
    };
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": text }],
            "isError": is_error,
        }
    })
}

async fn execute_tool(
    home: &Path,
    name: &str,
    mut args: Map<String, Value>,
) -> std::result::Result<Value, ToolFailure> {
    match name {
        "automation_overview" => {
            ensure_no_extra_keys(&args)?;
            fetch_overview(home).await
        }
        "automation_add_project" => {
            let request_id = take_optional_request_id(&mut args)?;
            let raw_path = take_non_empty_string(&mut args, "path")?;
            ensure_no_extra_keys(&args)?;
            let expanded = expand_home(raw_path.trim());
            if expanded.is_empty() || !Path::new(&expanded).is_absolute() {
                return Err(ToolFailure::new(
                    "invalid_request",
                    "An absolute local Git directory path is required",
                    false,
                )
                .with_request_id(request_id));
            }
            let payload = call_daemon(
                home,
                "automation.add_project",
                json!({ "path": expanded }),
                Some(request_id),
            )
            .await?;
            enrich_overview(home, payload).await
        }
        "automation_remove_project" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace_id = take_uuid(&mut args, "workspace_id")?;
            ensure_no_extra_keys(&args)?;
            let payload = call_daemon(
                home,
                "automation.remove_project",
                json!({ "workspace_id": workspace_id.to_string() }),
                Some(request_id),
            )
            .await?;
            enrich_overview(home, payload).await
        }
        "automation_save_global" => {
            let request_id = take_optional_request_id(&mut args)?;
            let skills = take_string_array(&mut args, "skills")?;
            ensure_no_extra_keys(&args)?;
            let payload = call_daemon(
                home,
                "automation.save_global",
                json!({ "skills": skills }),
                Some(request_id),
            )
            .await?;
            enrich_overview(home, payload).await
        }
        "automation_list" => {
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            ensure_no_extra_keys(&args)?;
            forward_workspace(home, &workspace, "automation.list", None, Map::new()).await
        }
        "automation_save" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let config = take_object_value(&mut args, "config")?;
            ensure_no_extra_keys(&args)?;
            let mut params = Map::new();
            params.insert("config".into(), config);
            forward_workspace(
                home,
                &workspace,
                "automation.save",
                Some(request_id),
                params,
            )
            .await
        }
        "automation_scan" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let revision = take_u64(&mut args, "revision")?;
            let restart = take_optional_bool(&mut args, "restart")?.unwrap_or(false);
            let selection = args.remove("issue_numbers");
            ensure_no_extra_keys(&args)?;
            let mut params = Map::new();
            if let Some(ids) = selection {
                params.insert("issue_numbers".into(), ids);
            }
            params.insert("revision".into(), json!(revision));
            params.insert("restart".into(), json!(restart));
            forward_workspace(
                home,
                &workspace,
                "automation.scan",
                Some(request_id),
                params,
            )
            .await
        }
        "automation_cancel_scan" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let scan_id = take_uuid(&mut args, "scan_id")?;
            ensure_no_extra_keys(&args)?;
            let mut params = Map::new();
            params.insert("scan_id".into(), json!(scan_id.to_string()));
            forward_workspace(
                home,
                &workspace,
                "automation.cancel_scan",
                Some(request_id),
                params,
            )
            .await
        }
        "automation_reject" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let revision = take_u64(&mut args, "revision")?;
            let number = take_u64(&mut args, "number")?;
            let fingerprint = take_non_empty_string(&mut args, "fingerprint")?;
            let base_sha = take_non_empty_string(&mut args, "base_sha")?;
            ensure_no_extra_keys(&args)?;
            let mut params = Map::new();
            params.insert("revision".into(), json!(revision));
            params.insert("number".into(), json!(number));
            params.insert("fingerprint".into(), json!(fingerprint));
            params.insert("base_sha".into(), json!(base_sha));
            forward_workspace(
                home,
                &workspace,
                "automation.reject",
                Some(request_id),
                params,
            )
            .await
        }
        "automation_approve" => {
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let revision = take_u64(&mut args, "revision")?;
            let number = take_u64(&mut args, "number")?;
            let fingerprint = take_non_empty_string(&mut args, "fingerprint")?;
            let base_sha = take_non_empty_string(&mut args, "base_sha")?;
            let approval = take_object_value(&mut args, "approval")?;
            ensure_no_extra_keys(&args)?;
            let mut params = Map::new();
            params.insert("revision".into(), json!(revision));
            params.insert("number".into(), json!(number));
            params.insert("fingerprint".into(), json!(fingerprint));
            params.insert("base_sha".into(), json!(base_sha));
            params.insert("approval".into(), approval);
            forward_workspace(
                home,
                &workspace,
                "automation.approve",
                Some(request_id),
                params,
            )
            .await
        }
        "automation_cancel" | "automation_resume" | "automation_check_ci" => {
            let operation = match name {
                "automation_cancel" => "automation.cancel",
                "automation_resume" => "automation.resume",
                "automation_check_ci" => "automation.check_ci",
                _ => unreachable!(),
            };
            let request_id = take_optional_request_id(&mut args)?;
            let workspace = take_non_empty_string(&mut args, "workspace")?;
            let revision = take_u64(&mut args, "revision")?;
            let run_id = take_uuid(&mut args, "run_id")?;
            let generation = take_u64(&mut args, "generation")?;
            let mut params = Map::new();
            if operation == "automation.resume"
                && args.get("restart_builtin") == Some(&Value::Bool(true))
            {
                args.remove("restart_builtin");
                params.insert("restart_builtin".into(), json!(true));
            }
            ensure_no_extra_keys(&args)?;
            params.insert("revision".into(), json!(revision));
            params.insert("run_id".into(), json!(run_id.to_string()));
            params.insert("generation".into(), json!(generation));
            forward_workspace(home, &workspace, operation, Some(request_id), params).await
        }
        _ => Err(ToolFailure::new("invalid_request", "Unknown tool", false)),
    }
}

fn ensure_no_extra_keys(args: &Map<String, Value>) -> std::result::Result<(), ToolFailure> {
    if let Some(unexpected) = args.keys().next() {
        return Err(ToolFailure::new(
            "invalid_request",
            format!("Unexpected parameter `{unexpected}`"),
            false,
        ));
    }
    Ok(())
}

fn take_optional_request_id(
    args: &mut Map<String, Value>,
) -> std::result::Result<Uuid, ToolFailure> {
    match args.remove("request_id") {
        None | Some(Value::Null) => Ok(Uuid::new_v4()),
        Some(Value::String(raw)) => Uuid::try_parse(raw.trim())
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(|| {
                ToolFailure::new(
                    "invalid_request",
                    "`request_id` must be a non-nil UUID string",
                    false,
                )
            }),
        Some(_) => Err(ToolFailure::new(
            "invalid_request",
            "`request_id` must be a non-nil UUID string",
            false,
        )),
    }
}

fn take_non_empty_string(
    args: &mut Map<String, Value>,
    key: &str,
) -> std::result::Result<String, ToolFailure> {
    match args.remove(key) {
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(value),
        _ => Err(ToolFailure::new(
            "invalid_request",
            format!("`{key}` must be a non-empty string"),
            false,
        )),
    }
}

fn take_uuid(args: &mut Map<String, Value>, key: &str) -> std::result::Result<Uuid, ToolFailure> {
    let raw = take_non_empty_string(args, key)?;
    Uuid::try_parse(raw.trim())
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| {
            ToolFailure::new(
                "invalid_request",
                format!("`{key}` must be a non-nil UUID string"),
                false,
            )
        })
}

fn take_u64(args: &mut Map<String, Value>, key: &str) -> std::result::Result<u64, ToolFailure> {
    match args.remove(key) {
        Some(value) => value.as_u64().ok_or_else(|| {
            ToolFailure::new(
                "invalid_request",
                format!("`{key}` must be a non-negative integer"),
                false,
            )
        }),
        None => Err(ToolFailure::new(
            "invalid_request",
            format!("`{key}` is required"),
            false,
        )),
    }
}

fn take_optional_bool(
    args: &mut Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<bool>, ToolFailure> {
    match args.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(flag)),
        Some(_) => Err(ToolFailure::new(
            "invalid_request",
            format!("`{key}` must be a boolean"),
            false,
        )),
    }
}

fn take_object_value(
    args: &mut Map<String, Value>,
    key: &str,
) -> std::result::Result<Value, ToolFailure> {
    match args.remove(key) {
        Some(value) if value.is_object() => Ok(value),
        _ => Err(ToolFailure::new(
            "invalid_request",
            format!("`{key}` must be a JSON object"),
            false,
        )),
    }
}

fn take_string_array(
    args: &mut Map<String, Value>,
    key: &str,
) -> std::result::Result<Vec<String>, ToolFailure> {
    let Some(Value::Array(items)) = args.remove(key) else {
        return Err(ToolFailure::new(
            "invalid_request",
            format!("`{key}` must be an array of strings"),
            false,
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(ToolFailure::new(
                "invalid_request",
                format!("`{key}` must contain only strings"),
                false,
            ));
        };
        out.push(text.to_owned());
    }
    Ok(out)
}

fn expand_home(path: &str) -> String {
    if path == "~" {
        return std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| path.to_owned());
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
    {
        return format!("{home}/{rest}");
    }
    path.to_owned()
}

struct RegisteredFolder {
    id: Uuid,
    root: PathBuf,
    name: String,
    writable: bool,
}

async fn connect_running(
    home: &Path,
) -> std::result::Result<willdeep_runtime_client::RuntimeClient, ToolFailure> {
    let state = super::require_running(home).await.map_err(|_| {
        ToolFailure::new(
            "unavailable",
            "Runtime Daemon is not running or unavailable. Start it with `willdeep daemon start`.",
            true,
        )
    })?;
    super::runtime_client(&state)
        .map_err(|error| ToolFailure::new("unavailable", error.to_string(), true))
}

async fn call_daemon(
    home: &Path,
    operation: &str,
    params: Value,
    request_id: Option<Uuid>,
) -> std::result::Result<Value, ToolFailure> {
    let client = connect_running(home).await?;
    let response = client
        .call::<_, Value>(operation, &params, request_id)
        .await
        .map_err(|error| {
            let mut failure = ToolFailure::new("unavailable", error.to_string(), true);
            if let Some(id) = request_id {
                failure = failure.with_request_id(id);
            }
            failure
        })?;
    match response {
        ApiResponse::Ok { data, .. } => Ok(data),
        ApiResponse::Error { error, meta, .. } => {
            let mut failure =
                ToolFailure::new(error_code_name(error.code), error.message, error.retryable);
            if let Some(id) = meta.request_id.or(request_id) {
                failure = failure.with_request_id(id);
            }
            Err(failure)
        }
    }
}

async fn registered_folders(
    home: &Path,
) -> std::result::Result<Vec<RegisteredFolder>, ToolFailure> {
    let raw = call_daemon(home, "project.list", json!({}), None).await?;
    let projects: Vec<super::RuntimeProject> = serde_json::from_value(raw).map_err(|_| {
        ToolFailure::new(
            "internal",
            "Invalid project catalog response from Runtime Daemon",
            false,
        )
    })?;
    let mut seen = BTreeSet::new();
    let mut folders = Vec::new();
    for project in projects {
        for folder in project.folders {
            if seen.insert(folder.id) {
                folders.push(RegisteredFolder {
                    id: folder.id,
                    root: folder.root,
                    name: folder.name,
                    writable: folder.access != super::WorkspaceAccess::ReadOnly,
                });
            }
        }
    }
    Ok(folders)
}

async fn enrich_overview(
    home: &Path,
    mut payload: Value,
) -> std::result::Result<Value, ToolFailure> {
    let tracked_paths: BTreeSet<String> = payload
        .get("projects")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("workspace")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    let folders = registered_folders(home).await?;
    let candidates = tokio::task::spawn_blocking(move || {
        folders
            .into_iter()
            .filter(|folder| {
                let path_str = folder.root.to_string_lossy();
                !tracked_paths.contains(path_str.as_ref()) && folder.root.join(".git").exists()
            })
            .map(|folder| {
                json!({
                    "id": folder.id.to_string(),
                    "path": folder.root.to_string_lossy(),
                    "name": folder.name,
                    "writable": folder.writable,
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| ToolFailure::new("internal", "Failed to inspect local Git workspaces", false))?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("available_workspaces".into(), Value::Array(candidates));
    }
    Ok(payload)
}

async fn fetch_overview(home: &Path) -> std::result::Result<Value, ToolFailure> {
    let payload = call_daemon(home, "automation.overview", json!({}), None).await?;
    enrich_overview(home, payload).await
}

async fn fetch_project_by_id(
    home: &Path,
    workspace_id: Uuid,
) -> std::result::Result<Value, ToolFailure> {
    let folders = registered_folders(home).await?;
    let Some(folder) = folders.into_iter().find(|f| f.id == workspace_id) else {
        return Err(ToolFailure::new(
            "not_found",
            "Automation workspace is not registered",
            false,
        ));
    };
    let mut params = Map::new();
    params.insert(
        "workspace".into(),
        json!(folder.root.to_string_lossy().into_owned()),
    );
    params.insert("workspace_id".into(), json!(folder.id.to_string()));
    call_daemon(home, "automation.list", Value::Object(params), None).await
}

async fn forward_workspace(
    home: &Path,
    workspace: &str,
    operation: &str,
    request_id: Option<Uuid>,
    mut params: Map<String, Value>,
) -> std::result::Result<Value, ToolFailure> {
    if !super::valid_automation_params(operation, &params) {
        let mut failure =
            ToolFailure::new("invalid_request", "Invalid automation parameters", false);
        if let Some(id) = request_id {
            failure = failure.with_request_id(id);
        }
        return Err(failure);
    }
    let trimmed = workspace.trim();
    let requested_path = Path::new(trimmed);
    if !requested_path.is_absolute() {
        let mut failure = ToolFailure::new(
            "invalid_request",
            "An absolute workspace path is required",
            false,
        );
        if let Some(id) = request_id {
            failure = failure.with_request_id(id);
        }
        return Err(failure);
    }
    let canonical = requested_path.canonicalize().ok();
    let folders = registered_folders(home).await?;
    let Some(folder) = folders.into_iter().find(|folder| {
        folder.root.to_string_lossy() == trimmed
            || canonical
                .as_ref()
                .is_some_and(|canon| folder.root == *canon)
    }) else {
        let mut failure =
            ToolFailure::new("forbidden", "Automation workspace is not registered", false);
        if let Some(id) = request_id {
            failure = failure.with_request_id(id);
        }
        return Err(failure);
    };
    params.insert(
        "workspace".into(),
        json!(folder.root.to_string_lossy().into_owned()),
    );
    params.insert("workspace_id".into(), json!(folder.id.to_string()));
    call_daemon(home, operation, Value::Object(params), request_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("willdeep-mcp-auto-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn malformed_envelopes_do_not_dispatch_mutations() {
        let home = temp_home();
        for mut msg in [
            json!({"id":1}),
            json!({"jsonrpc":"1.0","id":1}),
            json!({"jsonrpc":"2.0","id":{}}),
            json!({"jsonrpc":"2.0","id":[]}),
            json!({"jsonrpc":"2.0","id":null}),
            json!({"jsonrpc":"2.0","id":true}),
            json!({"jsonrpc":"2.0","id":1,"result":{}}),
        ] {
            msg["method"] = json!("tools/call");
            msg["params"] = json!({"name":"automation_save_global","arguments":{"skills":[]}});
            let response = handle_message(&home, false, msg).await.unwrap();
            assert_eq!(response["error"]["code"], -32600);
            assert!(response["id"].is_null());
        }
        std::fs::remove_dir(home).unwrap();
    }

    #[tokio::test]
    async fn oversized_frames_fail_once_regardless_of_chunk_boundary() {
        for capacity in [1, 4, 64] {
            let mut input = BufReader::with_capacity(capacity, &b"12345\nokay\n12345"[..]);
            let mut buf = Vec::new();
            for expected in ["__oversized__", "okay", "__oversized__"] {
                buf.clear();
                assert_eq!(
                    read_bounded_line(&mut input, &mut buf, 4).await.unwrap(),
                    Some(expected.as_bytes())
                );
            }
            buf.clear();
            assert!(
                read_bounded_line(&mut input, &mut buf, 4)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn stdio_handshake_ping_and_protocol_errors_emit_valid_frames_only() {
        let home = temp_home();
        let input = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
            json!({"jsonrpc":"2.0","id":2,"method":"ping"}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"unknown/method"}).to_string(),
            "{not-json".to_owned(),
            json!([1, 2, 3]).to_string(),
        ]
        .join("\n")
            + "\n";
        let mut output = Vec::new();
        serve_streams(&home, false, input.as_bytes(), &mut output)
            .await
            .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Notification produces no line -> 5 responses total.
        assert_eq!(lines.len(), 5);
        let frames: Vec<Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("valid json-rpc frame"))
            .collect();
        assert_eq!(frames[0]["id"], 1);
        assert_eq!(frames[0]["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(frames[0]["result"]["serverInfo"]["name"], SERVER_NAME);
        assert!(frames[0]["result"]["capabilities"]["tools"].is_object());
        assert!(frames[0]["result"]["capabilities"]["resources"].is_object());
        assert_eq!(frames[1]["id"], 2);
        assert_eq!(frames[1]["result"], json!({}));
        assert_eq!(frames[2]["id"], 3);
        assert_eq!(frames[2]["error"]["code"], -32601);
        assert_eq!(frames[3]["error"]["code"], -32700);
        assert_eq!(frames[4]["error"]["code"], -32600);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tool_schemas_cover_all_13_operations_with_strict_schemas_and_risk_warnings() {
        let all = tools(false);
        let names: Vec<&str> = all.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names.len(), 13);
        for expected in READ_ONLY_TOOLS.iter().chain(MUTATING_TOOLS.iter()) {
            assert!(names.contains(expected), "missing tool {expected}");
        }
        // `automation_comment` is explicitly out of scope.
        assert!(!names.contains(&"automation_comment"));

        for tool in &all {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object");
            assert_eq!(
                schema["additionalProperties"], false,
                "tool {} must reject extra keys",
                tool["name"]
            );
            assert!(tool["annotations"].is_object());
        }

        let approve = all
            .iter()
            .find(|t| t["name"] == "automation_approve")
            .unwrap();
        let approve_desc = approve["description"].as_str().unwrap();
        assert!(approve_desc.contains("HIGH RISK"));
        assert!(approve_desc.contains("allow_push"));
        assert!(approve_desc.contains("allow_pr"));
        assert_eq!(approve["annotations"]["destructiveHint"], true);

        let save = all.iter().find(|t| t["name"] == "automation_save").unwrap();
        let save_desc = save["description"].as_str().unwrap();
        assert!(save_desc.contains("HIGH RISK"));
        assert!(save_desc.contains("allow_external"));
        let policy = &save["inputSchema"]["properties"]["config"]["properties"];
        assert_eq!(policy["batch_size"]["maximum"], 3);
        assert_eq!(policy["auto_merge"]["default"], false);
        assert_eq!(
            policy["issue_scope"]["enum"],
            json!(["members", "label", "all"])
        );
        assert_eq!(save["annotations"]["destructiveHint"], true);

        let readonly = tools(true);
        let ro_names: Vec<&str> = readonly
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(ro_names, vec!["automation_overview", "automation_list"]);
    }

    #[tokio::test]
    async fn read_only_mode_blocks_all_mutating_tools_without_side_effects() {
        let home = temp_home();
        for tool_name in MUTATING_TOOLS {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": tool_name, "arguments": {} }
            });
            let resp = handle_message(&home, true, req).await.unwrap();
            assert_eq!(resp["result"]["isError"], true, "{tool_name}");
            let body: Value =
                serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(body["error"]["code"], "read_only", "{tool_name}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn unknown_tool_forged_fields_and_invalid_request_ids_are_rejected() {
        let home = temp_home();
        let unknown = handle_message(
            &home,
            false,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"automation_comment","arguments":{}}}),
        )
        .await
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32602);

        let forged = handle_message(
            &home,
            false,
            json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/call",
                "params":{
                    "name":"automation_scan",
                    "arguments":{
                        "workspace":"/tmp/demo",
                        "revision":1,
                        "restart":false,
                        "scheduled":true
                    }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(forged["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(forged["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "invalid_request");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("scheduled")
        );

        let nil_id = handle_message(
            &home,
            false,
            json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"tools/call",
                "params":{
                    "name":"automation_save_global",
                    "arguments":{
                        "skills":[],
                        "request_id":"00000000-0000-0000-0000-000000000000"
                    }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(nil_id["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(nil_id["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "invalid_request");

        let rel_path = handle_message(
            &home,
            false,
            json!({
                "jsonrpc":"2.0",
                "id":4,
                "method":"tools/call",
                "params":{
                    "name":"automation_add_project",
                    "arguments":{"path":"relative/repo"}
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(rel_path["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(rel_path["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(body["error"]["code"], "invalid_request");

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn unavailable_runtime_returns_structured_error_without_spawning_daemon() {
        let home = temp_home();
        let resp = handle_message(
            &home,
            true,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "automation_overview", "arguments": {} }
            }),
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "unavailable");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("willdeep daemon start")
        );
        assert_eq!(body["error"]["retryable"], true);
        // Ensure no daemon state file was created.
        assert!(!home.join("runtime/daemon.json").exists());

        // resources/list still succeeds gracefully with static resources when daemon is stopped.
        let list_res = handle_message(
            &home,
            true,
            json!({"jsonrpc":"2.0","id":6,"method":"resources/list"}),
        )
        .await
        .unwrap();
        let uris: Vec<&str> = list_res["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["uri"].as_str().unwrap())
            .collect();
        assert_eq!(uris, vec![OVERVIEW_RESOURCE_URI, SKILLS_RESOURCE_URI]);

        let templates = handle_message(
            &home,
            true,
            json!({"jsonrpc":"2.0","id":7,"method":"resources/templates/list"}),
        )
        .await
        .unwrap();
        assert_eq!(
            templates["result"]["resourceTemplates"][0]["uriTemplate"],
            PROJECT_RESOURCE_TEMPLATE
        );

        let missing = handle_message(
            &home,
            true,
            json!({"jsonrpc":"2.0","id":8,"method":"resources/read","params":{"uri":"willdeep://automations/unknown"}}),
        )
        .await
        .unwrap();
        assert_eq!(missing["error"]["code"], -32002);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn error_sanitization_strips_secrets_and_tokens() {
        let failure = ToolFailure::new(
            "conflict",
            "gh failed token=ghp_1234567890SECRETVALUE Authorization: Bearer sk-secret-999 at /Users/alice/private",
            false,
        );
        assert!(!failure.message.contains("ghp_1234567890SECRETVALUE"));
        assert!(!failure.message.contains("sk-secret-999"));
        assert!(!failure.message.contains("/Users/alice/private"));
    }
}
