use super::*;

const PEER_REQUEST_ATTEMPTS: usize = 2;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameInstanceArgs {
    name: String,
}

pub(crate) async fn peer_operation(
    home: &Path,
    operation: &str,
    params: serde_json::Value,
    request_id: Option<uuid::Uuid>,
) -> Result<serde_json::Value> {
    anyhow::ensure!(
        matches!(
            operation,
            "session.peers"
                | "session.authorized_projects"
                | "session.peer.send"
                | "session.peer.inbox"
                | "session.peer.read"
                | "session.child.start"
                | "session.child.continue"
                | "session.child.retry"
                | "session.child.task.get"
                | "session.child.task.list"
                | "session.child.task.stop"
        ),
        "unsupported coordination operation"
    );
    if operation.starts_with("session.child.") {
        return child_operation(home, operation, params, request_id).await;
    }
    let request_id = request_id.unwrap_or_else(uuid::Uuid::new_v4);
    let params = &params;
    request_with_retry(request_id, |id| async move {
        let state = state_for_operation(home, operation, params).await?;
        Ok(runtime_client(&state)?
            .call::<_, serde_json::Value>(operation, params, Some(id))
            .await?)
    })
    .await
}

async fn request_with_retry<F, Fut>(
    request_id: uuid::Uuid,
    mut call: F,
) -> Result<serde_json::Value>
where
    F: FnMut(uuid::Uuid) -> Fut,
    Fut: std::future::Future<
            Output = Result<willdeep_runtime_protocol::ApiResponse<serde_json::Value>>,
        >,
{
    let mut last_error = None;
    for _ in 0..PEER_REQUEST_ATTEMPTS {
        match call(request_id).await {
            Ok(response) => {
                return response
                    .into_result()
                    .map_err(|error| anyhow::anyhow!("Coordination request refused: {error:?}"));
            }
            Err(error) => last_error = Some(error),
        }
    }
    bail!(
        "Coordination request was not confirmed (request_id={request_id}). Before resending a note, check its inbox status; do not assume it was not queued. Last transport error: {}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_default()
    )
}

pub(crate) struct PeerSessionClient {
    pub home: PathBuf,
    pub session_id: uuid::Uuid,
    pub turn_id: Option<uuid::Uuid>,
    pub maintenance_enabled: bool,
    pub delegation_only: bool,
    pub notifications_only: bool,
}

#[async_trait]
impl willdeep_core::tools::SessionCollaboration for PeerSessionClient {
    fn supports_session_maintenance(&self) -> bool {
        self.maintenance_enabled && self.turn_id.is_some()
    }

    fn allows_peer_operations(&self) -> bool {
        !self.delegation_only
    }
    fn notifications_only(&self) -> bool {
        self.notifications_only
    }
    fn pending(
        &self,
    ) -> std::result::Result<
        Vec<willdeep_core::peer_sessions::PeerMessage>,
        willdeep_core::tools::ToolError,
    > {
        if self.delegation_only {
            return Ok(Vec::new());
        }
        let session = willdeep_core::SessionStore::new(&self.home)
            .load(self.session_id)
            .map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))?;
        let project = willdeep_core::peer_sessions::project_key(&session.workspace)
            .map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))?;
        willdeep_core::peer_sessions::PeerMessageStore::new(&self.home)
            .list(self.session_id)
            .map(|messages| {
                messages
                    .into_iter()
                    .filter(|message| {
                        message.to_session == self.session_id
                            && message.consumed_at.is_none()
                            && message.project_key == project
                    })
                    .collect()
            })
            .map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))
    }
    fn consumed(
        &self,
        ids: &[uuid::Uuid],
    ) -> std::result::Result<(), willdeep_core::tools::ToolError> {
        let store = willdeep_core::peer_sessions::PeerMessageStore::new(&self.home);
        for id in ids {
            store
                .mark_consumed(self.session_id, *id, now())
                .map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))?;
        }
        Ok(())
    }
    fn delegated_sessions_in_flight(
        &self,
    ) -> std::result::Result<Vec<String>, willdeep_core::tools::ToolError> {
        child_sessions::ChildStore::new(&self.home)
            .delegated_in_flight(self.session_id)
            .map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))
    }

    fn cross_project_target(
        &self,
        target: &str,
    ) -> std::result::Result<bool, willdeep_core::tools::ToolError> {
        if self.delegation_only {
            return Ok(false);
        }
        let Ok(target_id) = uuid::Uuid::parse_str(target) else {
            return Ok(false);
        };
        let store = willdeep_core::SessionStore::new(&self.home);
        let (Ok(source), Ok(target)) = (store.load(self.session_id), store.load(target_id)) else {
            // Missing Sessions are reported by the send path with a precise error.
            return Ok(false);
        };
        let (Ok(source_key), Ok(target_key)) = (
            willdeep_core::peer_sessions::project_key(&source.workspace),
            willdeep_core::peer_sessions::project_key(&target.workspace),
        ) else {
            return Ok(false);
        };
        if source_key == target_key {
            return Ok(false);
        }
        let authorized = super::local_authorized_project_keys(&self.home)
            .map_err(|error| willdeep_core::tools::ToolError::Network(format!("{error:#}")))?;
        if authorized.contains(&target_key) {
            return Ok(true);
        }
        // Replies inside an already admitted cross-project thread are still
        // cross-project sends; gate them even when the original sender's
        // project is not itself in the catalog.
        Ok(
            willdeep_core::peer_sessions::PeerMessageStore::new(&self.home)
                .list(self.session_id)
                .ok()
                .is_some_and(|notes| {
                    notes.iter().any(|note| {
                        note.from_session == target_id
                            && note.to_session == self.session_id
                            && note.sender_project_key() == target_key.as_path()
                            && note.project_key == source_key
                    })
                }),
        )
    }

    fn host_context(
        &self,
    ) -> std::result::Result<Vec<(uuid::Uuid, String)>, willdeep_core::tools::ToolError> {
        child_sessions::ChildStore::new(&self.home)
            .host_context_for_turn(self.session_id, self.turn_id)
            .map_err(
                |error| match error.downcast::<willdeep_core::tools::ToolError>() {
                    Ok(error) => error,
                    Err(error) => willdeep_core::tools::ToolError::Network(error.to_string()),
                },
            )
    }

    fn commit_host_context(
        &self,
        candidates: &[(uuid::Uuid, String)],
        commit: &mut willdeep_core::tools::HostContextCommit<'_>,
    ) -> std::result::Result<(), willdeep_core::AgentError> {
        child_sessions::ChildStore::new(&self.home)
            .commit_host_context_for_turn(self.session_id, self.turn_id, candidates, commit)
            .map_err(
                |error| match error.downcast::<willdeep_core::AgentError>() {
                    Ok(error) => error,
                    Err(error) => match error.downcast::<willdeep_core::tools::ToolError>() {
                        Ok(error) => error.into(),
                        Err(error) => {
                            willdeep_core::tools::ToolError::Network(error.to_string()).into()
                        }
                    },
                },
            )
    }

    async fn execute_call(
        &self,
        call: &willdeep_core::ToolCall,
    ) -> std::result::Result<String, willdeep_core::tools::ToolError> {
        let arguments = serde_json::from_str(&call.arguments).map_err(|error| {
            willdeep_core::tools::ToolError::Network(format!(
                "invalid collaboration arguments: {error}"
            ))
        })?;
        if call.name == "propose_session_maintenance" {
            use willdeep_core::tools::ToolError;
            use willdeep_runtime_protocol::session_maintenance::*;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Params {
                action: MaintenanceAction,
            }
            let turn = self
                .turn_id
                .filter(|_| self.maintenance_enabled)
                .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
            let params: Params = serde_json::from_value(arguments).map_err(|source| {
                ToolError::InvalidArguments {
                    tool: call.name.clone(),
                    source,
                }
            })?;
            let request_id =
                child_sessions::stable_id(&["maintenance-proposal", &turn.to_string(), &call.id]);
            let value = super::runtime_operation(
                &self.home,
                PROPOSE,
                serde_json::json!(ProposeMaintenanceParams {
                    session_id: self.session_id,
                    source_turn_id: turn,
                    action: params.action,
                }),
                Some(request_id),
            )
            .await
            .map_err(|error| ToolError::Network(error.to_string()))?;
            return Ok(value.to_string());
        }
        if call.name == "send_session_message" {
            use serde::de::Error as _;
            if self.delegation_only {
                return Err(willdeep_core::tools::ToolError::UnknownTool(
                    call.name.clone(),
                ));
            }
            // Replays of the same tool call must reuse one durable request ID,
            // so a lost acknowledgement cannot enqueue the note twice.
            let request_id = self
                .turn_id
                .map(|turn| uuid::Uuid::new_v5(&turn, call.id.as_bytes()))
                .unwrap_or_else(uuid::Uuid::new_v4);
            let target = arguments
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| willdeep_core::tools::ToolError::InvalidArguments {
                    tool: call.name.clone(),
                    source: serde_json::Error::custom("session_id is required"),
                })?;
            let message = arguments
                .get("message")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| willdeep_core::tools::ToolError::InvalidArguments {
                    tool: call.name.clone(),
                    source: serde_json::Error::custom("message is required"),
                })?;
            let mut params = serde_json::json!({
                "source_session_id": self.session_id,
                "session_id": target,
                "message": message,
                "reply_to": arguments.get("reply_to"),
            });
            if let Some(refs) = model_attachment_refs(&arguments, &call.name)? {
                params["attachment_refs"] = refs;
            }
            let value = peer_operation(&self.home, "session.peer.send", params, Some(request_id))
                .await
                .map_err(|error| willdeep_core::tools::ToolError::Network(format!("{error:#}")))?;
            return Ok(value.to_string());
        }
        if matches!(
            call.name.as_str(),
            "start_session" | "continue_session" | "retry_session_task" | "get_session_task"
        ) {
            let turn = self.turn_id.ok_or_else(|| {
                willdeep_core::tools::ToolError::Network(
                    "child tasks require a Runtime Turn".into(),
                )
            })?;
            let request_id = uuid::Uuid::new_v5(&turn, call.id.as_bytes());
            return self
                .execute_child(&call.name, arguments, request_id)
                .await
                .map_err(|error| willdeep_core::tools::ToolError::Network(format!("{error:#}")));
        }
        self.execute(&call.name, arguments).await
    }

    async fn execute(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> std::result::Result<String, willdeep_core::tools::ToolError> {
        if self.delegation_only {
            return Err(willdeep_core::tools::ToolError::UnknownTool(
                name.to_owned(),
            ));
        }
        if name == "rename_instance" {
            let args: RenameInstanceArgs = serde_json::from_value(arguments).map_err(|source| {
                willdeep_core::tools::ToolError::InvalidArguments {
                    tool: name.to_owned(),
                    source,
                }
            })?;
            let identity = crate::identity::rename(&self.home, &args.name).map_err(|error| {
                willdeep_core::tools::ToolError::Network(format!("rename this instance: {error:#}"))
            })?;
            return Ok(serde_json::json!({"name": identity.name}).to_string());
        }
        let result = async {
            let (operation, params) = match name {
                "list_workspace_sessions" => {
                    let scope = arguments
                        .get("scope")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("current_project");
                    anyhow::ensure!(
                        matches!(scope, "current_project" | "authorized_projects"),
                        "unsupported session scope"
                    );
                    anyhow::ensure!(
                        arguments.as_object().is_some_and(|params| params
                            .keys()
                            .all(|key| key == "scope")),
                        "list_workspace_sessions only accepts scope"
                    );
                    (
                        "session.peers",
                        serde_json::json!({"id": self.session_id, "scope": scope}),
                    )
                }
                "list_authorized_projects" => {
                    anyhow::ensure!(
                        arguments.as_object().is_some_and(|params| params.is_empty()),
                        "list_authorized_projects accepts no arguments"
                    );
                    (
                        "session.authorized_projects",
                        serde_json::json!({"session_id": self.session_id}),
                    )
                }
                "read_session_messages" => ("session.peer.inbox", serde_json::json!({"session_id": self.session_id})),
                "send_session_message" => {
                    let target = arguments.get("session_id").and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("session_id is required"))?;
                    let message = arguments.get("message").and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("message is required"))?;
                    let mut params = serde_json::json!({"source_session_id": self.session_id,
                        "session_id": target, "message": message, "reply_to": arguments.get("reply_to")});
                    if let Some(refs) = model_attachment_refs(&arguments, name)? {
                        params["attachment_refs"] = refs;
                    }
                    ("session.peer.send", params)
                }
                _ => bail!("Unknown coordination tool"),
            };
            let value = peer_operation(&self.home, operation, params, None).await?;
            Ok::<_, anyhow::Error>(serde_json::to_string(&value)?)
        }.await;
        result.map_err(|error| willdeep_core::tools::ToolError::Network(error.to_string()))
    }
}

fn model_attachment_refs(
    arguments: &serde_json::Value,
    tool: &str,
) -> Result<Option<serde_json::Value>, willdeep_core::tools::ToolError> {
    let Some(refs) = arguments.get("attachment_refs") else {
        return Ok(None);
    };
    let refs: Vec<String> = serde_json::from_value(refs.clone()).map_err(|source| {
        willdeep_core::tools::ToolError::InvalidArguments {
            tool: tool.to_owned(),
            source,
        }
    })?;
    willdeep_runtime_protocol::child_session::validate_attachment_refs(&refs).map_err(
        |message| willdeep_core::tools::ToolError::InvalidArguments {
            tool: tool.to_owned(),
            source: <serde_json::Error as serde::de::Error>::custom(message),
        },
    )?;
    Ok(Some(serde_json::json!(refs)))
}

fn model_child_params(
    name: &str,
    arguments: serde_json::Value,
) -> Result<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    let (operation, allowed): (_, &[&str]) = match name {
        "start_session" => (
            "session.child.start",
            &[
                "title",
                "prompt",
                "context",
                "through_turn_id",
                "target_project_id",
                "target_workspace_id",
                "workspace_mode",
                "worktree_base",
                "model",
                "notify",
                "subscription",
                "depends_on",
                "forward_current_turn_images",
                "attachment_refs",
            ],
        ),
        "continue_session" => (
            "session.child.continue",
            &[
                "child_session_id",
                "prompt",
                "notify",
                "subscription",
                "depends_on",
                "forward_current_turn_images",
                "attachment_refs",
            ],
        ),
        "retry_session_task" => (
            "session.child.retry",
            &["assignment_id", "expected_result_revision"],
        ),
        "get_session_task" => ("session.child.task.get", &["assignment_id"]),
        _ => bail!("unknown child session tool"),
    };
    let params = arguments
        .as_object()
        .cloned()
        .context("child tool arguments must be an object")?;
    anyhow::ensure!(
        params.keys().all(|key| allowed.contains(&key.as_str())),
        "child tool parameters cannot override host identity or user controls"
    );
    Ok((operation, params))
}

impl PeerSessionClient {
    pub(crate) fn for_harness(
        home: &Path,
        session_id: uuid::Uuid,
        turn_id: Option<uuid::Uuid>,
        lineage: Option<child_sessions::ChildLineage>,
        read_only: bool,
        maintenance_enabled: bool,
    ) -> Option<Self> {
        let may_delegate = lineage.is_none_or(|item| item.may_delegate && !read_only);
        let receives_child_reports =
            lineage.is_some_and(|item| item.receives_child_reports(read_only));
        (may_delegate || receives_child_reports).then(|| Self {
            home: home.to_path_buf(),
            session_id,
            turn_id,
            maintenance_enabled,
            delegation_only: lineage.is_some(),
            notifications_only: !may_delegate,
        })
    }

    async fn execute_child(
        &self,
        name: &str,
        arguments: serde_json::Value,
        request_id: uuid::Uuid,
    ) -> Result<String> {
        let (operation, mut params) = model_child_params(name, arguments)?;
        params.insert(
            "parent_session_id".into(),
            serde_json::to_value(self.session_id)?,
        );
        if name != "get_session_task" {
            params.insert(
                "created_from_turn_id".into(),
                serde_json::to_value(self.turn_id.context("child tool requires a Runtime Turn")?)?,
            );
        }
        let value = peer_operation(&self.home, operation, params.into(), Some(request_id)).await?;
        Ok(serde_json::to_string(&value)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use willdeep_core::peer_sessions::{PeerMessage, PeerMessageStore, PeerOrigin};
    use willdeep_core::tools::SessionCollaboration;
    use willdeep_runtime_protocol::{ApiResponse, ErrorCode};

    #[tokio::test]
    async fn model_maintenance_cannot_confirm_or_override_host_identity() {
        let client = PeerSessionClient {
            home: PathBuf::from("/unused-maintenance-fixture"),
            session_id: uuid::Uuid::new_v4(),
            turn_id: Some(uuid::Uuid::new_v4()),
            maintenance_enabled: true,
            delegation_only: false,
            notifications_only: false,
        };
        let proposal = willdeep_core::ToolCall {
            id: "fixture".into(),
            name: "propose_session_maintenance".into(),
            arguments: serde_json::json!({"action":"archive","session_id":uuid::Uuid::new_v4()})
                .to_string(),
        };
        assert!(matches!(
            client.execute_call(&proposal).await,
            Err(willdeep_core::tools::ToolError::InvalidArguments { .. })
        ));
        let confirm = willdeep_core::ToolCall {
            name: "session.maintenance.confirm".into(),
            ..proposal
        };
        assert!(
            client
                .execute_call(&confirm)
                .await
                .unwrap_err()
                .to_string()
                .contains("Unknown coordination tool")
        );
    }

    #[test]
    fn model_child_calls_cannot_select_user_controls_or_override_host_identity() {
        for name in [
            "takeover_session",
            "detach_session",
            "set_session_subscription",
            "session.child.takeover",
            "session.child.detach",
            "session.child.task.subscription.set",
        ] {
            assert!(model_child_params(name, serde_json::json!({})).is_err());
        }
        for key in [
            "parent_session_id",
            "created_from_turn_id",
            "request_id",
            "operation",
            "control_state",
            "expected_control_revision",
            "expected_subscription_revision",
        ] {
            let mut params = serde_json::json!({"title":"Read", "prompt":"Inspect files"});
            params[key] = serde_json::json!(uuid::Uuid::new_v4());
            assert!(
                model_child_params("start_session", params).is_err(),
                "accepted {key}"
            );
        }
        let (operation, params) = model_child_params("start_session", serde_json::json!({"title":"Read", "prompt":"Inspect files", "subscription":"inbox", "depends_on":[uuid::Uuid::new_v4()]})).unwrap();
        assert_eq!(operation, "session.child.start");
        assert_eq!(params["subscription"], "inbox");
    }

    #[tokio::test]
    async fn rename_instance_changes_only_the_name_and_rejects_invalid_arguments() {
        let home = std::env::temp_dir().join(format!("peer-rename-{}", uuid::Uuid::new_v4()));
        let original = crate::identity::load(&home).unwrap();
        let client = PeerSessionClient {
            home: home.clone(),
            session_id: uuid::Uuid::new_v4(),
            turn_id: None,
            maintenance_enabled: false,
            delegation_only: false,
            notifications_only: false,
        };
        let response = client
            .execute("rename_instance", serde_json::json!({"name": "滚小滚"}))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&response).unwrap()["name"],
            "滚小滚"
        );
        let renamed = crate::identity::load(&home).unwrap();
        assert_eq!(renamed.id, original.id);
        assert_eq!(renamed.name, "滚小滚");
        for arguments in [
            serde_json::json!({"name": "bad name"}),
            serde_json::json!({"name": "valid", "session_id": "other"}),
            serde_json::json!({}),
        ] {
            assert!(client.execute("rename_instance", arguments).await.is_err());
            assert_eq!(crate::identity::load(&home).unwrap(), renamed);
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn lost_ack_retry_uses_one_durable_message_identity() {
        let root = std::env::temp_dir().join(format!("peer-retry-{}", uuid::Uuid::new_v4()));
        let store = PeerMessageStore::new(&root);
        let source = uuid::Uuid::new_v4();
        let target = uuid::Uuid::new_v4();
        let request = uuid::Uuid::new_v4();
        let mut seen = Vec::new();
        let response = request_with_retry(request, |id| {
            seen.push(id);
            let note = store
                .enqueue(PeerMessage {
                    id,
                    from_session: source,
                    to_session: target,
                    project_key: root.clone(),
                    from_project_key: None,
                    origin: PeerOrigin::Model,
                    body: "keep the original commit".into(),
                    reply_to: None,
                    attachments: Vec::new(),
                    created_at: 1,
                    consumed_at: None,
                    read_by: Default::default(),
                })
                .unwrap();
            std::future::ready(if seen.len() == 1 {
                Err(anyhow::anyhow!("ack lost after durable write"))
            } else {
                Ok(ApiResponse::ok(
                    serde_json::to_value(note).unwrap(),
                    "fixture",
                    Some(id),
                ))
            })
        })
        .await
        .unwrap();
        assert_eq!(seen, vec![request, request]);
        assert_eq!(response["id"], request.to_string());
        assert!(response["consumed_at"].is_null());
        assert_eq!(PeerMessageStore::new(&root).list(target).unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn confirmed_refusal_does_not_retry() {
        let mut attempts = 0;
        let result = request_with_retry(uuid::Uuid::new_v4(), |id| {
            attempts += 1;
            std::future::ready(Ok(ApiResponse::error(
                ErrorCode::Forbidden,
                "outside project",
                false,
                "fixture",
                Some(id),
            )))
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("outside project"));
        assert_eq!(attempts, 1);
    }

    #[tokio::test]
    async fn exhausted_transport_failure_preserves_uncertainty_and_request_identity() {
        let id = uuid::Uuid::new_v4();
        let error = request_with_retry(id, |_| {
            std::future::ready(Err::<ApiResponse<serde_json::Value>, _>(anyhow::anyhow!(
                "socket closed"
            )))
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(&id.to_string()));
        assert!(error.contains("do not assume it was not queued"));
    }
}
