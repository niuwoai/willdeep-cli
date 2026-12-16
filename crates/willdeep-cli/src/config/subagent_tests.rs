use super::*;
use willdeep_core::agent_definition::store::{AgentLibrary, ModelBinding, private_write};
use willdeep_core::agent_definition::{AgentDefinition, AgentPackage};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("wd-subagent-config-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn config(&self, contents: &str) -> PathBuf {
        let path = self.0.join("config.toml");
        private_write(&path, contents.as_bytes()).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("clean isolated subagent fixture");
    }
}

#[test]
fn model_pools_are_optional_and_validate_entries_and_selection_mode() {
    for suffix in [
        "model='legacy'",
        "models=[]\nmodel='legacy'",
        "models=['a','私有/model']",
        "models=['a']\nmodel_selection='random'",
    ] {
        let file: ConfigFile =
            toml::from_str(&format!("version=1\n[subagents.reader]\n{suffix}\n")).unwrap();
        validate(&file, Path::new("fixture.toml")).unwrap();
        assert_eq!(
            subagent_settings(&file, "generalist").unwrap().models,
            file.subagents["reader"].models
        );
    }
    for suffix in [
        "models=['a','a']",
        "models=['']",
        "models=[' a']",
        "models=[\"a\\nb\"]",
        "model_selection='shuffle'",
        "models=[1]",
    ] {
        let parsed =
            toml::from_str::<ConfigFile>(&format!("version=1\n[subagents.generalist]\n{suffix}\n"));
        assert!(
            parsed.is_err() || validate(&parsed.unwrap(), Path::new("fixture.toml")).is_err(),
            "{suffix}"
        );
    }
    let file: ConfigFile =
        toml::from_str("version=1\n[subagents.generalist]\nmodel='legacy'\n").unwrap();
    let settings = &file.subagents["generalist"];
    assert!(settings.models.is_empty());
    assert_eq!(
        settings.model_selection,
        willdeep_core::subagent::ModelSelection::RoundRobin
    );
}

#[test]
fn unknown_subagent_points_to_config_section_and_library_commands() {
    for (language, explanation) in [
        ("zh-CN", "仅覆盖内置工种参数"),
        ("en", "only overrides built-in worker settings"),
        ("ja", "組み込みロールの設定専用"),
    ] {
        let fixture = Fixture::new();
        let path = fixture.config(&format!(
            "version=1\n[agent]\nlanguage='{language}'\n[subagents.doc-multilingual]\ncontext_window=65536\n"
        ));
        let error = LoadedConfig::load(Some(&path)).err().unwrap().to_string();
        for expected in [
            "unknown subagent profile: doc-multilingual",
            path.to_str().unwrap(),
            "[subagents.doc-multilingual]",
            "willdeep agents create/import",
            "willdeep agents bind <definition_id>",
            explanation,
        ] {
            assert!(error.contains(expected), "missing {expected:?}: {error}");
        }
    }
}

#[test]
fn built_in_and_legacy_subagent_sections_remain_valid() {
    for role in [
        "generalist",
        "implementer",
        "tester",
        "reviewer",
        "ops_runner",
        "scout",
        "reader",
        "deep",
        "judge",
        "editor",
        "test_fixer",
        "build_fixer",
        "log_inspector",
        "git_detective",
    ] {
        let file: ConfigFile = toml::from_str(&format!(
            "version=1\n[subagents.{role}]\ncontext_window=65536\n"
        ))
        .unwrap();
        validate(&file, Path::new("config.toml")).unwrap();
    }
}

#[test]
fn custom_agent_binding_loads_without_a_toml_subagent_section() {
    let fixture = Fixture::new();
    let path = fixture.config(
        "version=1\n[providers.fixture]\nprovider='openai-compatible'\napi_base='http://127.0.0.1:1/v1'\napi_key='loopback-fixture'\nmodel='parent-model'\n",
    );
    let loaded = LoadedConfig::load(Some(&path)).unwrap();
    let definition = AgentDefinition::parse(
        &serde_json::to_vec(&serde_json::json!({
            "schema": "willdeep.agent-definition.v1",
            "definition_id": "user/doc-multilingual",
            "version": "1.0.0",
            "name": {"en": "Document specialist"},
            "purpose": "Translate a bounded document",
            "base_role": "generalist",
            "instructions": "Preserve the complete source structure and terminology.",
            "input_modalities": ["text"],
            "tools": ["workspace.read"],
            "skills": [],
            "forked_from": null
        }))
        .unwrap(),
    )
    .unwrap();
    let package = AgentPackage::local(definition.clone()).unwrap();
    AgentLibrary::new(&fixture.0)
        .create_bound(
            &package,
            ModelBinding {
                provider_profile: Some("fixture".to_owned()),
                model: Some("specialist-model".to_owned()),
                context_window: Some(65_536),
                max_turns: Some(12),
            },
        )
        .unwrap();
    let parent = crate::provider_config_from_profile(&loaded.file, "fixture").unwrap();
    let bases =
        willdeep_core::builtin_profiles(willdeep_core::build_provider(parent.clone()).unwrap());
    let profiles =
        crate::agent_registry::runtime_profiles(&fixture.0, &bases, &loaded.file, &parent).unwrap();
    let profile = profiles
        .iter()
        .find(|item| item.id == definition.definition_id)
        .unwrap();
    assert!(loaded.file.subagents.is_empty());
    assert_eq!(profile.context_window, 65_536);
    assert_eq!(profile.max_turns, 12);
    assert_eq!(profile.model.as_deref(), Some("specialist-model"));
    assert_eq!(
        profile.definition.as_ref().unwrap().instructions,
        definition.instructions
    );
    assert!(profile.capability_prompt.contains(&definition.instructions));
}

#[test]
fn external_permissions_are_opt_in_and_invalid_combinations_are_rejected() {
    use willdeep_core::subagent::DelegationMode;
    let file: ConfigFile = toml::from_str("version=1").unwrap();
    assert_eq!(file.external_agents.claude, DelegationMode::Ask);
    assert_eq!(file.external_agents.codex, DelegationMode::Ask);
    assert_eq!(file.external_agents.agy, DelegationMode::Ask);
    let file: ConfigFile = toml::from_str(
        "[external_agents]\nclaude='auto'\ncodex='auto'\nagy='off'\n[subagents.reviewer]\nexternal_executor='claude'",
    )
    .unwrap();
    validate(&file, Path::new("fixture.toml")).unwrap();
    assert_eq!(file.external_agents.claude, DelegationMode::Auto);
    assert_eq!(file.external_agents.codex, DelegationMode::Auto);
    assert_eq!(file.external_agents.agy, DelegationMode::Off);
    for bad in [
        "[external_agents]\ncodex='always'",
        "[external_agents]\nclaude_model='--force'",
        "[external_agents]\nagy_model='--force'",
        "[external_agents]\ncodxe='off'",
        "[subagents.ops_runner]\nexternal_executor='codex'",
        "[subagents.ops_runner]\nexternal_executor='claude'",
        "[subagents.reviewer]\nexternal_executor='codex'\nexternal_effort='high'",
        "[subagents.reviewer]\nexternal_executor='claude'\nexternal_effort='high'",
        "[subagents.reader]\nexternal_executor='/tmp/bin'",
    ] {
        if let Ok(file) = toml::from_str::<ConfigFile>(bad) {
            assert!(validate(&file, Path::new("fixture.toml")).is_err(), "{bad}");
        }
    }
}

#[test]
fn model_selection_loader_tolerates_unknown_subagent_profile() {
    let dir = std::env::temp_dir().join(format!("willdeep-model-cfg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "version = 1\ndefault_provider = 'magpie'\n[providers.magpie]\nprovider = 'openai-compatible'\nmodel = 'gpt-5'\n[subagents.agy]\nmax_turns = 10\n",
    )
    .unwrap();
    assert!(LoadedConfig::load(Some(&path)).is_err());
    let loaded = LoadedConfig::load_for_model_selection(Some(&path)).unwrap();
    assert_eq!(loaded.file.default_provider.as_deref(), Some("magpie"));
    assert_eq!(
        loaded.file.providers["magpie"].model.as_deref(),
        Some("gpt-5")
    );
    assert!(!loaded.file.subagents.contains_key("agy"));
    let _ = std::fs::remove_dir_all(&dir);
}
