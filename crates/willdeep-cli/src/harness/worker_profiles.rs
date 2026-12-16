//! 工种（`[subagents.*]`）兑现成哪个模型。
//!
//! 从 `harness::build` 里拆出来，是为了能单独测：运行时与设置面板必须对同一份
//! config 说出同一个模型，以前两边各有一套解析，面板显示的并不是实际在跑的。

use std::sync::Arc;

use anyhow::{Context, Result};
use willdeep_core::provider::{Provider, ProviderConfig, ProviderKind};
use willdeep_core::{SubagentProfile, build_provider, builtin_profiles};

use crate::config::ConfigFile;
use crate::provider_config_from_profile;

// Keep a worker's explicit model while following the session connection. Hosted
// some.im bindings apply only while the session still uses that provider.
struct FollowingWorker {
    parent: Arc<dyn Provider>,
    model: String,
    hosted: bool,
}

impl FollowingWorker {
    fn current(
        &self,
    ) -> std::result::Result<Arc<dyn Provider>, willdeep_core::provider::ProviderError> {
        if self.hosted
            && self
                .parent
                .ledger_identity()
                .is_none_or(|id| id.provider != "some.im")
        {
            Ok(self.parent.clone())
        } else {
            self.parent.with_model(&self.model)
        }
    }
}

#[async_trait::async_trait]
impl Provider for FollowingWorker {
    fn policy_context(&self) -> Option<willdeep_core::provider::ModelPolicyContext> {
        self.parent.policy_context()
    }
    fn with_policy_context(
        &self,
        context: willdeep_core::provider::ModelPolicyContext,
    ) -> std::result::Result<Arc<dyn Provider>, willdeep_core::provider::ProviderError> {
        Ok(Arc::new(Self {
            parent: self.parent.with_policy_context(context)?,
            model: self.model.clone(),
            hosted: self.hosted,
        }))
    }
    fn ledger_identity(&self) -> Option<willdeep_core::provider::ProviderIdentity> {
        self.current().ok()?.ledger_identity()
    }
    fn max_output_tokens(&self) -> Option<u32> {
        self.current().ok()?.max_output_tokens()
    }
    fn with_model(
        &self,
        model: &str,
    ) -> std::result::Result<Arc<dyn Provider>, willdeep_core::provider::ProviderError> {
        self.parent.with_model(model)
    }
    async fn complete(
        &self,
        messages: &[willdeep_core::Message],
        tools: &[willdeep_core::types::ToolDefinition],
    ) -> std::result::Result<willdeep_core::types::Completion, willdeep_core::provider::ProviderError>
    {
        self.current()?.complete(messages, tools).await
    }
    async fn complete_with_events(
        &self,
        messages: &[willdeep_core::Message],
        tools: &[willdeep_core::types::ToolDefinition],
        events: &dyn willdeep_core::provider::ProviderEventSink,
    ) -> std::result::Result<willdeep_core::types::Completion, willdeep_core::provider::ProviderError>
    {
        self.current()?
            .complete_with_events(messages, tools, events)
            .await
    }
}

/// Rebind library-defined connections without freezing inherited followers.
pub(super) fn bind_library_policy(
    profiles: &mut [SubagentProfile],
    parent: &ProviderConfig,
) -> Result<()> {
    if let Some(context) = &parent.policy_context {
        for profile in profiles {
            if profile.definition_model_bound {
                profile.provider = profile.provider.with_policy_context(context.clone())?;
            }
        }
    }
    Ok(())
}

/// 组装全部内置工种，套上 `[subagents.*]` 的覆盖。
///
/// 解析阶梯（与 `model_routing::profile_settings` 同一条）：
///
/// 1. `[subagents.<工种>]`（找不到再认改名前的段落名，见
///    [`crate::config::subagent_section_id`]）里的 `provider_profile` / `model`；
/// 2. some.im 上这个工种的托管绑定（[`willdeep_core::subagent::hosted_worker_model`]）；
/// 3. 其余沿用会话主模型——`follow_main`，`/model` 一换跟着换。与 macOS 版一致
///    （它继承父会话配置）；以前 some.im 上这一档写死 `glm-5`，会话切到别的模型，
///    implementer / tester / reviewer / ops_runner 仍悄悄跑 glm-5。
///
/// 第 3 种情况 `model` 留空，展示与派工记录在派工那一刻按 follower 现取。
pub(super) fn configure_worker_profiles(
    file: &ConfigFile,
    parent: &ProviderConfig,
    follow_main: &Arc<dyn Provider>,
    kind: ProviderKind,
) -> Result<Vec<SubagentProfile>> {
    let mut profiles = builtin_profiles(follow_main.clone());
    for subagent in &mut profiles {
        // some.im 上基础档统一是 `someim-32b`：同一个网关、同一批账号，同一个
        // 职责在两个客户端必须解析到同一个模型。历史上的 `someim-32b-<工种>`
        // 已经退役，职责提示词改由客户端随请求发送。
        let hosted = (kind == ProviderKind::SomeIm)
            .then(|| willdeep_core::subagent::hosted_worker_model(&subagent.id))
            .flatten();
        if let Some(hosted_model) = &hosted {
            subagent.model = None;
            subagent.provider = Arc::new(FollowingWorker {
                parent: follow_main.clone(),
                model: hosted_model.clone(),
                hosted: true,
            });
        }
        // 段落按正名找，找不到再认改名前的旧名（`[subagents.deep]` →
        // generalist、`[subagents.judge]` → reviewer），与设置面板同一个解析。
        if let Some(settings) = crate::config::subagent_settings(file, &subagent.id) {
            subagent.models = settings.models.clone();
            subagent.model_selection = settings.model_selection;
            // A pool uses the same connection as the single-model override. The
            // actual entry is chosen only when a new dispatch is accepted.
            let model = settings.models.first().or(settings.model.as_ref());
            if let Some(executor) = settings.external_executor.as_deref() {
                use willdeep_core::subagent::{
                    AgySubagentConfig, ClaudeSubagentConfig, CodexSubagentConfig,
                    ExternalSubagentExecutor,
                };
                // A native pool or inherited provider is never a CLI model ID.
                let binding = match executor.trim().to_ascii_lowercase().as_str() {
                    "claude" | "claude_code" | "claude-code" => {
                        ExternalSubagentExecutor::Claude(ClaudeSubagentConfig {
                            model: settings
                                .model
                                .clone()
                                .or_else(|| file.external_agents.claude_model.clone()),
                        })
                    }
                    "codex" => ExternalSubagentExecutor::Codex(CodexSubagentConfig {
                        model: settings
                            .model
                            .clone()
                            .or_else(|| file.external_agents.codex_model.clone()),
                    }),
                    "agy" | "antigravity" => ExternalSubagentExecutor::Agy(AgySubagentConfig {
                        model: settings
                            .model
                            .clone()
                            .or_else(|| file.external_agents.agy_model.clone()),
                        mode: settings
                            .external_mode
                            .as_deref()
                            .map(|v| v.trim().to_owned()),
                        effort: settings
                            .external_effort
                            .as_deref()
                            .map(|v| v.trim().to_owned()),
                        agent: settings
                            .external_agent
                            .as_deref()
                            .map(|v| v.trim().to_owned()),
                    }),
                    _ => anyhow::bail!("unknown external worker executor: {executor}"),
                };
                subagent.models.clear();
                subagent.model = binding.model().map(str::to_owned);
                subagent.external_executor = Some(binding);
            } else if let Some(provider_name) = settings.provider_profile.as_deref() {
                let mut configured = provider_config_from_profile(file, provider_name)?;
                configured.policy_context = parent.policy_context.clone();
                if let Some(model) = model {
                    configured.model = model.clone();
                }
                subagent.model = Some(configured.model.clone());
                subagent.provider = build_provider(configured)
                    .with_context(|| format!("initialize subagent profile {}", subagent.id))?;
            } else if let Some(model) = model {
                subagent.model = Some(model.clone());
                follow_main
                    .with_model(model)
                    .with_context(|| format!("initialize subagent profile {}", subagent.id))?;
                subagent.provider = Arc::new(FollowingWorker {
                    parent: follow_main.clone(),
                    model: model.clone(),
                    hosted: false,
                });
            }
            if let Some(max_turns) = settings.max_turns {
                subagent.max_turns = max_turns;
            }
            if let Some(window) = settings.context_window {
                subagent.context_window = window;
            }
            if let Some(token_budget) = settings.token_budget {
                subagent.token_budget = Some(token_budget);
            }
            if let Some(timeout_seconds) = settings.timeout_seconds {
                subagent.timeout_seconds = Some(timeout_seconds);
            }
            if let Some(max_failures) = settings.max_consecutive_failures {
                subagent.max_consecutive_failures = max_failures;
            }
            if let Some(limit) = settings.tool_output_limit {
                subagent.tool_output_limit = Some(limit);
            }
            if let Some(max_attempts) = settings.max_attempts {
                subagent.max_attempts = max_attempts;
            }
            if let Some(worktree) = settings.worktree.as_deref() {
                subagent.worktree = match worktree {
                    "dedicated" => willdeep_core::SubagentWorktreePolicy::Dedicated,
                    _ => willdeep_core::SubagentWorktreePolicy::Shared,
                };
            }
        }
        // 判定放在所有覆盖之后，跟着**最终**解析出的模型走。跟着工种名走是
        // 错的：工种绑成 `someim-32b` 时网关并不会 prepend 职责提示词，客户端
        // 若也把自己那份省掉，Worker 就只剩边界段落、不知道自己是干什么的。
        subagent.hosted_job_prompt = subagent.external_executor.is_none()
            && subagent
                .model
                .as_deref()
                .is_some_and(willdeep_core::hosts_job_prompt);
    }
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use willdeep_core::provider::{ApiDialect, MainModelHandle, provider_model};

    const SOMEIM_CONFIG: &str = r#"
version = 1
default_provider = "some-im"

[providers.some-im]
provider = "some-im"
api_base = "https://some.im/v1"
api_key_env = "WILLDEEP_WORKER_PROFILES_TEST_KEY"
model = "glm-5"
"#;

    fn parent(kind: ProviderKind, model: &str) -> ProviderConfig {
        ProviderConfig::new(
            kind,
            ApiDialect::ChatCompletions,
            "https://some.im/v1".to_owned(),
            "placeholder".to_owned(),
            model.to_owned(),
        )
    }

    /// 每个工种此刻实际会用的模型名：有固定的就是固定的，跟随主模型的按
    /// follower 现取。
    fn effective(profiles: &[SubagentProfile], id: &str) -> String {
        let profile = profiles
            .iter()
            .find(|profile| profile.id == id)
            .unwrap_or_else(|| panic!("profile {id}"));
        profile
            .model
            .clone()
            .or_else(|| provider_model(profile.provider.as_ref()))
            .unwrap_or_default()
    }

    fn build(
        source: &str,
        kind: ProviderKind,
        model: &str,
    ) -> (Vec<SubagentProfile>, MainModelHandle) {
        let file: ConfigFile = toml::from_str(source).expect("parse fixture");
        let parent = parent(kind, model);
        let main_model = MainModelHandle::new(build_provider(parent.clone()).expect("provider"));
        let profiles = configure_worker_profiles(&file, &parent, &main_model.follower(), kind)
            .expect("configure worker profiles");
        (profiles, main_model)
    }

    #[test]
    fn external_roles_use_only_cli_bindings() {
        let source = format!(
            "{SOMEIM_CONFIG}\n[external_agents]\ncodex_model='cli'\nagy_model='default'\n[subagents.reader]\nexternal_executor='codex'\nmodels=['native']\n[subagents.reviewer]\nexternal_executor='antigravity'\nmodel='review-cli'\n"
        );
        let (roles, _) = build(&source, ProviderKind::SomeIm, "parent");
        for (id, name, model) in [
            ("generalist", "codex", "cli"),
            ("reviewer", "agy", "review-cli"),
        ] {
            let role = roles.iter().find(|r| r.id == id).unwrap();
            assert_eq!(role.external_executor.as_ref().unwrap().name(), name);
            assert_eq!(role.model.as_deref(), Some(model));
            assert!(role.models.is_empty());
            assert!(!role.hosted_job_prompt);
        }
    }

    #[test]
    fn pools_take_priority_over_legacy_models_and_empty_lists_fall_back() {
        let source = format!(
            "{SOMEIM_CONFIG}\n[subagents.reader]\nmodel='stale'\nmodels=['first','private-second']\nmodel_selection='random'\n[subagents.tester]\nmodels=[]\nmodel='legacy'\n"
        );
        let (profiles, main) = build(&source, ProviderKind::SomeIm, "parent");
        assert_eq!(effective(&profiles, "generalist"), "first");
        let role = profiles.iter().find(|p| p.id == "generalist").unwrap();
        assert_eq!(role.models, ["first", "private-second"]);
        assert_eq!(
            role.model_selection,
            willdeep_core::subagent::ModelSelection::Random
        );
        assert_eq!(effective(&profiles, "tester"), "legacy");
        assert_eq!(
            provider_model(main.follower().as_ref()).as_deref(),
            Some("parent")
        );
    }

    #[test]
    fn legacy_deep_and_judge_sections_reach_the_runtime() {
        // 以前校验放行 `[subagents.deep]` / `[subagents.judge]`，面板也回落旧名
        // 显示它们的模型，运行时却只按正名找——显示的模型根本没在跑。
        let source = format!(
            "{SOMEIM_CONFIG}\n[subagents.deep]\nmodel = \"deep-model\"\nmax_turns = 7\n\n[subagents.judge]\nmodel = \"judge-model\"\n"
        );
        let (profiles, _) = build(&source, ProviderKind::SomeIm, "glm-5");
        assert_eq!(effective(&profiles, "generalist"), "deep-model");
        assert_eq!(
            profiles
                .iter()
                .find(|profile| profile.id == "generalist")
                .map(|profile| profile.max_turns),
            Some(7)
        );
        assert_eq!(effective(&profiles, "reviewer"), "judge-model");
    }

    #[test]
    fn the_canonical_section_wins_over_a_legacy_one() {
        let source = format!(
            "{SOMEIM_CONFIG}\n[subagents.generalist]\nmodel = \"new\"\n\n[subagents.deep]\nmodel = \"old\"\n"
        );
        let (profiles, _) = build(&source, ProviderKind::SomeIm, "glm-5");
        assert_eq!(effective(&profiles, "generalist"), "new");
    }

    #[test]
    fn runtime_and_settings_panel_agree_on_every_public_trade() {
        let source = format!(
            "{SOMEIM_CONFIG}\n[subagents.deep]\nmodel = \"deep-model\"\n\n[subagents.judge]\nmodel = \"judge-model\"\n"
        );
        let (profiles, _) = build(&source, ProviderKind::SomeIm, "glm-5");
        let dir =
            std::env::temp_dir().join(format!("willdeep-worker-profiles-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, &source).expect("write config");
        let panel = crate::model_routing::load(&path, None).expect("load routing settings");
        for row in &panel.profiles {
            assert_eq!(
                row.effective_model,
                effective(&profiles, &row.id),
                "面板与运行时对 {} 说的模型不一样",
                row.id
            );
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unhosted_trades_inherit_the_session_model_and_follow_a_switch() {
        // some.im 上没有托管绑定的工种以前写死 glm-5；现在跟会话主模型走。
        let (profiles, main_model) = build(SOMEIM_CONFIG, ProviderKind::SomeIm, "deepseek-v4-pro");
        for trade in ["implementer", "tester", "reviewer", "ops_runner"] {
            assert_eq!(effective(&profiles, trade), "deepseek-v4-pro", "{trade}");
        }
        // 托管绑定的照旧。
        assert_eq!(effective(&profiles, "generalist"), "someim-32b");

        main_model.set_model("glm-5.1").expect("switch");
        assert_eq!(effective(&profiles, "implementer"), "glm-5.1");
        assert_eq!(effective(&profiles, "generalist"), "someim-32b");
    }

    #[test]
    fn an_explicit_worker_model_does_not_follow_a_switch() {
        let source = format!("{SOMEIM_CONFIG}\n[subagents.implementer]\nmodel = \"pinned\"\n");
        let (profiles, main_model) = build(&source, ProviderKind::SomeIm, "glm-5");
        main_model.set_model("glm-5.1").expect("switch");
        assert_eq!(effective(&profiles, "implementer"), "pinned");
    }

    #[test]
    fn changing_provider_moves_inherited_workers_but_preserves_explicit_bindings() {
        let source = format!(
            "{SOMEIM_CONFIG}\n[providers.pinned]\nprovider = \"openai-compatible\"\napi_base = \"https://pinned.example/v1\"\napi_key = \"test-only\"\nmodel = \"pinned-profile-model\"\n[subagents.tester]\nprovider_profile = \"pinned\"\n[subagents.implementer]\nmodel = \"pinned-model\"\n"
        );
        let (profiles, handle) = build(&source, ProviderKind::SomeIm, "old-main");
        let next = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            "http://magpie.example/v1",
            "test-only-next",
            "flash",
        );
        handle.set_provider(build_provider(next).unwrap()).unwrap();
        for (id, expected_provider, expected_model) in [
            ("generalist", "magpie.example", "flash"),
            ("reviewer", "magpie.example", "flash"),
            ("implementer", "magpie.example", "pinned-model"),
            ("tester", "pinned.example", "pinned-profile-model"),
        ] {
            let worker = profiles.iter().find(|p| p.id == id).unwrap();
            let identity = worker.provider.ledger_identity().unwrap();
            assert_eq!(identity.provider, expected_provider, "{id}");
            assert_eq!(identity.model, expected_model, "{id}");
        }
    }
}
