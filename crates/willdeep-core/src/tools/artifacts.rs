//! Parent-only, explicit delivery of workspace files. Only the host chooses
//! the owning task, session, workspace and private destination.
use super::*;

pub(super) type Sink = dyn Fn(Vec<String>, bool) -> std::io::Result<()> + Send + Sync;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    files: Vec<String>,
    #[serde(default)]
    intermediate: bool,
}

pub(super) fn definition() -> ToolDefinition {
    super::definition(
        "save_artifacts",
        "After generating user-requested files, save snapshots to this session's Artifacts panel. Give exact workspace-relative paths, no directories, links, hidden files or secrets. Supports PDF, Office, ZIP, text, Markdown, HTML, CSV, JSON, subtitles, images and audio. Max 32 MiB per file and 64 MiB per call. Set intermediate for supporting files. Does not upload files or return their contents.",
        json!({"type":"object","properties":{
            "files":{"type":"array","items":{"type":"string","minLength":1,"maxLength":512},"minItems":1,"maxItems":16,"uniqueItems":true},
            "intermediate":{"type":"boolean"}
        },"required":["files"],"additionalProperties":false}),
    )
}

impl ToolRegistry {
    pub fn with_artifact_sink(
        mut self,
        sink: impl Fn(Vec<String>, bool) -> std::io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        if !self.delegation_read_only && self.parent_approval_mode.is_none() {
            self.artifact_sink = Some(Arc::new(sink));
        }
        self
    }

    pub(super) async fn save_artifacts(&self, call: &ToolCall) -> Result<String, ToolError> {
        let Some(sink) = self
            .artifact_sink
            .clone()
            .filter(|_| self.allows_agent_tool(&call.name))
        else {
            return Err(ToolError::UnknownTool(call.name.clone()));
        };
        let Args {
            files,
            intermediate,
        } = parse(call)?;
        let mut seen = HashSet::new();
        if !(1..=16).contains(&files.len())
            || files.iter().any(|name| {
                name.len() > 512
                    || name.contains(['\\', ':'])
                    || name.chars().any(|ch| {
                        ch.is_control()
                            || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    })
                    || name
                        .split('/')
                        .any(|part| part.is_empty() || part.starts_with('.') || part.trim() != part)
                    || !seen.insert(name)
            })
        {
            return Err(ToolError::HookDenied(
                "Expected 1–16 distinct, non-hidden workspace-relative file paths.".into(),
            ));
        }
        let count = files.len();
        let action = format!(
            "Save {count} file(s) for download in this session's Artifacts panel:\n{}",
            files.join("\n")
        );
        if !self.allowed_by_full_access(&action) {
            self.require_approval(&action, false).await?;
        }
        self.check_tool_policy(&call.name)?;
        tokio::task::spawn_blocking(move || sink(files, intermediate))
            .await
            .map_err(|_| std::io::Error::other("Could not save session artifacts"))??;
        Ok(json!({"status":"saved","files":count,"intermediate":intermediate}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(paths: &[&str]) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "save_artifacts".into(),
            arguments: json!({"files":paths,"intermediate":true}).to_string(),
        }
    }

    #[tokio::test]
    async fn only_approved_parent_calls_can_send_named_files_to_the_host() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let registry = |mode| {
            let seen = seen.clone();
            ToolRegistry::new(std::env::temp_dir(), mode)
                .unwrap()
                .with_artifact_sink(move |names, intermediate| {
                    seen.lock().unwrap().push((names, intermediate));
                    Ok(())
                })
        };
        let valid = call(&["output/报告.pdf"]);
        for mode in [
            ApprovalMode::ReadOnly,
            ApprovalMode::Smart,
            ApprovalMode::Strict,
        ] {
            assert!(registry(mode).execute(&valid).await.is_err());
        }
        let parent = registry(ApprovalMode::FullAccess);
        let child = registry(ApprovalMode::FullAccess).with_delegation_read_only();
        assert!(
            !child
                .definitions()
                .iter()
                .any(|tool| tool.name == valid.name)
        );
        assert!(child.execute(&valid).await.is_err());
        for path in [
            "../secret.pdf",
            "/a.pdf",
            ".config/private.csv",
            "test\n.txt",
            "a\\b.zip",
            "a//b.zip",
        ] {
            assert!(parent.execute(&call(&[path])).await.is_err());
        }
        assert!(parent.execute(&call(&["a.pdf", "a.pdf"])).await.is_err());
        assert!(seen.lock().unwrap().is_empty());
        let response = parent.execute(&valid).await.unwrap();
        assert!(!response.contains("报告"));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(vec![String::from("output/报告.pdf")], true)]
        );
    }
}
