//! Chat and page controls share the Runtime-owned full-film production queue.
use anyhow::Context;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;
use willdeep_core::mcp::HostRequestError;
use willdeep_runtime_protocol::production::{ProductionStart, SeriesSpec};

pub(crate) const CONTROL: &str = "willdeep/production/control";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    #[serde(default)]
    arguments: Value,
}

pub(crate) async fn routing_guidance(home: &Path, allowed: bool) -> Option<String> {
    if !allowed {
        return None;
    }
    let host = willdeep_core::plugin::PluginHost::discover(home).ok()?;
    let id = crate::video_studio_plugin::ID;
    let package = host.package(id).ok()?;
    if !host.is_enabled(id).await || host.approval_gap_preview(id).await.ok()?.is_some() {
        return None;
    }
    let manifest = package.manifest.as_ref()?;
    let mut guidance = String::new();
    if [
        "studio.list",
        "studio.plan",
        "studio.render",
        "studio.status",
    ]
    .iter()
    .all(|command| manifest.command(command).is_some())
    {
        guidance.push_str(
            "\n\n# Music videos and tutorials\n\
             For an MV, 音乐视频 or 教程视频, use list_mcp_tools with query __studio_ and the exact discovered tool names. \
             Use studio.list to find user-selected local media. Keep the brief and select mode mv or business (tutorials including business explainers). \
             Use studio.plan locally by default. Get consent before sending any material or description to AI services. \
             If available, use studio.search for requested stock footage or photos with just the approved keywords. Check attribution and rights before studio.download. \
             Assign the downloaded asset ID to the shot. Never pass external URLs as paths. Brand, presenter, cropped avatar, watermark and audio-driven animation are optional. \
             Only invoke studio.lipsync with explicit authorization for sending the source face and voice. Use studio.status to retrieve each job result. Render the chosen plan with studio.render for a requested MP4. \
             Report the actual output only after completion.\n",
        );
    }
    if manifest.command("studio.recipe").is_some() {
        guidance.push_str(
            "\nUse direction for the audience, opening hook, character, scene, style, ending and approved lessons. Keep direction consistent through the cut. \
             A studio.recipe saves a local preset. Name saved versions with revision. A studio.restore project needs a new review. \
             Candidate vision ranking and overnight autoResume each require separate user approval. Preserve the original limits and deadline.\n",
        );
    }
    if manifest.command("studio.foley").is_some() {
        guidance.push_str(
            "\nCompose local sound effects within the storyboard. Use up to three shot.effects with kind footsteps, knock, rain, heartbeat, whoosh or roomtone, optional shot-relative offsetMs, durationMs and gainDb. \
             Avoid duplicating location audio. Normal rendering mixes these automatically. Use studio.foley with events and absolute atMs only for a separate WAV preview. Mark each additional audioClips entry role=voice for narration ducking or role=effect for other sounds. \
             Episode settings.effects use mode auto/manual/off and shotEffects by shot ID. A music model is unnecessary.\n",
        );
    }
    if manifest.command("studio.score").is_some() {
        guidance.push_str(
            "\n# Short film delivery\n\
             Turn the brief into a testable checklist of audience, opening, required visuals, exact facts and ending. \
             For background music use studio.score locally with durationSec, preset and a repeatable seed. If the tool accepts cues, supply only data: map each shot musicCue to {startMs, role} on the cumulative cut clock starting at zero. \
             Choose suspense, narration, steady, build, impact or resolve. Place impact on the reveal, leave room for speech, and regenerate after retiming. \
             Add the result to assetIds, set musicId, keep audioId and enable duckMusic. For manual episode composition save bgm.source=local and optional shotCues by shot ID. No music model is needed. \
             Silence, graphic backgrounds and still images are not footage. Use visualRequirement for media, video or user recordings. \
             Use studio.fill for missing shots only with explicit external and paid approval for the exact candidate count. Reuse requestID and resume interrupted jobs with studio.resume. \
             For final studio.render provide review mode local by default, or a consented content review with separate requirements. Paid retakes require explicit authorization. \
             Check review.accepted, stop, checks, unresolved issues and uploadFailed. Local technical checks cannot verify the story. Return deliveryPath for sharing and label archivePath private because it contains entire source files.\n",
        );
    }
    if manifest.command("production.start").is_some() {
        guidance.push_str("\n\n# Complete-film automatic production\nFor a rough-topic request to produce a complete series including 图片、配音、音乐、视频、审核、修订、成片, use list_mcp_tools query production and the exact discovered production.start tool. Preserve the requested episode count (commonly 20-80); the visible default is 40, never silently substitute the three-episode screenplay pilot. Keep the rough topic as brief; the workflow decides missing creative details. Require a human-approved cumulative media budget or an existing approved preset; an old screenplay token allowance does not authorize new media purchases. Ask only for missing run conditions, not an outline. Generate one UUID requestID and reuse it unchanged on transport retries. Use production.inspect/list for progress, not another start. Report real IDs, status, pauses and usage honestly. A script or one clip is not a completed film. Do not inspect repository source, write helper loops or substitute manual per-episode tools for the durable workflow. Screenplay-only requests must not purchase media.\n");
    }
    (!guidance.is_empty()).then_some(guidance)
}

fn roots(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<_> = paths
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| path.is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}
fn workspace(value: Option<&str>, roots: &[PathBuf]) -> anyhow::Result<PathBuf> {
    let path = match value {
        Some(value) => PathBuf::from(value).canonicalize()?,
        None if roots.len() == 1 => roots[0].clone(),
        _ => anyhow::bail!("production_workspace_required"),
    };
    anyhow::ensure!(roots.contains(&path), "production_workspace_denied");
    Ok(path)
}
fn permitted(value: &Value, roots: &[PathBuf]) -> bool {
    value["input"]["workspace"]
        .as_str()
        .is_some_and(|value| workspace(Some(value), roots).is_ok())
}
pub(crate) async fn control(
    home: &Path,
    workspaces: &[PathBuf],
    origin: Option<Uuid>,
    params: Value,
) -> Result<Value, HostRequestError> {
    let request: Request = serde_json::from_value(params)
        .map_err(|error| HostRequestError::invalid_params(error.to_string()))?;
    dispatch(home, &roots(workspaces), origin, request)
        .await
        .map_err(|error| {
            HostRequestError::failed(willdeep_core::judge::redact_credentials(&format!(
                "{error:#}"
            )))
        })
}
fn resume_parameters(id: Uuid, args: &Value) -> Value {
    let mut params = json!({"id":id,"detail":false});
    for key in [
        "retryUnknownTextRequests",
        "retryUnknownImageRequests",
        "historicalUsageHold",
        "imageRetryPolicy",
    ] {
        if let Some(value) = args.get(key) {
            params[key] = value.clone();
        }
    }
    params
}

async fn dispatch(
    home: &Path,
    roots: &[PathBuf],
    origin: Option<Uuid>,
    request: Request,
) -> anyhow::Result<Value> {
    let args = request.arguments;
    let operation = request.operation.as_str();
    if operation == "list" {
        let value =
            crate::daemon::schedule_operation(home, "production.list", json!({}), None).await?;
        let mut items: Vec<_> = value
            .as_array()
            .context("production_list_invalid")?
            .iter()
            .filter(|item| permitted(item, roots))
            .cloned()
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item["createdAt"].as_u64().unwrap_or(0)));
        return Ok(json!({"ok":true,"workflows":items,"workspaces":roots,
            "defaults":{"episodeCount":40,"episodeSeconds":90,"aspect":"portrait","requiresMediaBudget":true}}));
    }
    anyhow::ensure!(
        [
            "start", "inspect", "cancel", "resume", "budget", "pause", "music"
        ]
        .contains(&operation),
        "production_operation_denied"
    );
    let (params, request_id) = if operation == "start" {
        let id: Uuid = serde_json::from_value(args["requestID"].clone())?;
        let default = SeriesSpec::default();
        let input = ProductionStart {
            origin_session_id: origin,
            brief: args["brief"].as_str().map(str::to_owned),
            source_screenplay_id: serde_json::from_value(
                args.get("sourceScreenplayID")
                    .cloned()
                    .unwrap_or(Value::Null),
            )?,
            workspace: workspace(args["workspace"].as_str(), roots)?,
            spec: serde_json::from_value(
                json!({"episode_count":args.get("episodeCount").cloned().unwrap_or(json!(default.episode_count)),
                "episode_seconds":args.get("episodeSeconds").cloned().unwrap_or(json!(default.episode_seconds)),
                "aspect":args.get("aspect").cloned().unwrap_or(json!(default.aspect))}),
            )?,
            limits: serde_json::from_value(args["limits"].clone())?,
            max_model_calls_per_episode: serde_json::from_value(
                args.get("maxModelCallsPerEpisode")
                    .cloned()
                    .unwrap_or(Value::Null),
            )?,
        };
        input.validate().map_err(anyhow::Error::msg)?;
        (serde_json::to_value(input)?, Some(id))
    } else {
        let id: Uuid = serde_json::from_value(args["id"].clone())?;
        let current = crate::daemon::schedule_operation(
            home,
            "production.status",
            json!({"id":id,"detail":false}),
            None,
        )
        .await?;
        anyhow::ensure!(permitted(&current, roots), "production_workspace_denied");
        let params = if operation == "budget" {
            json!({"id":id,"expected":args["expected"],"limits":args["limits"],"detail":false})
        } else if operation == "music" {
            json!({"id":id,"deferred":args["deferred"],"detail":false})
        } else if operation == "resume" {
            resume_parameters(id, &args)
        } else {
            json!({"id":id,"detail":args.get("detail").cloned().unwrap_or(json!(false))})
        };
        (params, None)
    };
    let operation = if operation == "inspect" {
        "status"
    } else {
        operation
    };
    let mut workflow = crate::daemon::schedule_operation(
        home,
        &format!("production.{operation}"),
        params,
        request_id,
    )
    .await?;
    workflow["conversationUsage"] =
        crate::daemon::production::accounting::conversation(home, &workflow);
    Ok(json!({"ok":true,"workflow":workflow}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_forwards_one_exact_image_recovery_without_an_implicit_override() {
        let args = json!({"retryUnknownImageRequests":[{"requestID":Uuid::new_v4(),"subject":"d".repeat(64)}],"overrideUnknown":true});
        let forwarded = resume_parameters(Uuid::new_v4(), &args);
        assert_eq!(
            forwarded["retryUnknownImageRequests"],
            args["retryUnknownImageRequests"]
        );
        assert!(forwarded.get("overrideUnknown").is_none());
    }
    #[test]
    fn requests_are_scoped_to_registered_host_roots() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(workspace(None, std::slice::from_ref(&root)).unwrap(), root);
        assert!(workspace(Some("/"), &[root]).is_err());
        assert!(workspace(None, &[]).is_err());
    }
    #[test]
    fn resume_forwards_the_exact_authorized_image_policy_with_existing_recovery_fields() {
        let id = Uuid::new_v4();
        let args = json!({"imageRetryPolicy":{"mode":"per_material_v1","legacyBindings":[{"requestID":Uuid::new_v4(),"subject":"a".repeat(64),"fileName":"old.png"}]},
            "historicalUsageHold":{"tokens":12},"retryUnknownTextRequests":[Uuid::new_v4()],"unrelated":"must not forward"});
        let forwarded = resume_parameters(id, &args);
        assert_eq!(forwarded["id"], json!(id));
        for key in [
            "imageRetryPolicy",
            "historicalUsageHold",
            "retryUnknownTextRequests",
        ] {
            assert_eq!(forwarded[key], args[key]);
        }
        assert_eq!(forwarded["detail"], false);
        assert!(forwarded.get("unrelated").is_none());
    }
}
