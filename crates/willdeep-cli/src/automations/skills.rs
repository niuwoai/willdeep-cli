//! Built-in and discovered skills for GitHub Automations.
//!
//! Global automation skill selection defaults to the bundled Magpie paradigm
//! skill and lets users pick from every skill discovered across global roots
//! and tracked repositories.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use willdeep_core::SkillCatalog;
use willdeep_core::judge::redact_credentials_preserving_layout;

pub(crate) const DEFAULT_MAGPIE_SKILL_ID: &str = "magpie-style-dev-paradigm";
const BUILTIN_MAGPIE_SKILL_MD: &str =
    include_str!("../../assets/skills/magpie-style-dev-paradigm/SKILL.md");

const MAX_SELECTED_SKILLS: usize = 12;
const MAX_SINGLE_SKILL_BYTES: usize = 6 * 1024;
const MAX_TOTAL_SKILLS_BYTES: usize = 24 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AvailableSkill {
    pub identifier: String,
    pub name: String,
    pub description: String,
    pub builtin: bool,
}

pub(crate) fn default_skill_ids() -> Vec<String> {
    vec![DEFAULT_MAGPIE_SKILL_ID.to_owned()]
}

/// Ensure the bundled Magpie skill exists under `<home>/skills/` so it is
/// immediately discoverable by `SkillCatalog`, the Skill Library, and `$`
/// suggestions. Existing user-modified files are never overwritten.
pub(crate) fn ensure_builtin_skills(home: &Path) {
    let dir = home.join("skills").join(DEFAULT_MAGPIE_SKILL_ID);
    let path = dir.join("SKILL.md");
    if path.exists() {
        return;
    }
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(&path, BUILTIN_MAGPIE_SKILL_MD);
    }
}

fn configured_skill_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![home.join("skills")];
    let config_path = home.join("config.toml");
    let explicit = config_path.is_file()
        || crate::config::default_config_path()
            .map(|default| default != config_path)
            .unwrap_or(false);
    if let Ok(loaded) = crate::config::LoadedConfig::load(explicit.then_some(config_path.as_path()))
    {
        roots.extend(loaded.file.skills.roots);
    }
    roots
}

fn parse_frontmatter(body: &str, fallback: &str) -> (String, String) {
    let mut name = None;
    let mut description = None;
    if body.starts_with("---") {
        for line in body.lines().skip(1).take_while(|line| *line != "---") {
            if let Some(value) = line.strip_prefix("name:") {
                name = Some(value.trim().trim_matches(['\'', '"']).to_owned());
            } else if let Some(value) = line.strip_prefix("description:") {
                description = Some(value.trim().trim_matches(['\'', '"']).to_owned());
            }
        }
    }
    (
        name.filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_owned()),
        description.unwrap_or_default(),
    )
}

fn strip_frontmatter(body: &str) -> &str {
    if !body.starts_with("---") {
        return body.trim();
    }
    let mut offset = 0usize;
    let mut lines = body.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return body.trim();
    };
    if first.trim() != "---" {
        return body.trim();
    }
    offset += first.len();
    for line in lines {
        offset += line.len();
        if line.trim() == "---" {
            return body[offset..].trim();
        }
    }
    body.trim()
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn builtin_entry() -> AvailableSkill {
    let (name, description) = parse_frontmatter(BUILTIN_MAGPIE_SKILL_MD, DEFAULT_MAGPIE_SKILL_ID);
    AvailableSkill {
        identifier: DEFAULT_MAGPIE_SKILL_ID.to_owned(),
        name,
        description,
        builtin: true,
    }
}

pub(crate) fn sanitize_selection(skills: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in skills {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || trimmed.chars().any(char::is_control)
            || !seen.insert(trimmed.to_owned())
        {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= MAX_SELECTED_SKILLS {
            break;
        }
    }
    out
}

/// Discover every available skill across built-in skills, user global skill
/// roots, `[skills].roots`, and the provided workspace directories.
pub(crate) fn list_available(home: &Path, workspaces: &[PathBuf]) -> Vec<AvailableSkill> {
    ensure_builtin_skills(home);
    let extra_roots = configured_skill_roots(home);
    let mut by_id: BTreeMap<String, AvailableSkill> = BTreeMap::new();
    let fallback_workspace = home.to_path_buf();
    let roots: Vec<&Path> = if workspaces.is_empty() {
        vec![fallback_workspace.as_path()]
    } else {
        workspaces.iter().map(PathBuf::as_path).collect()
    };
    for workspace in roots {
        let catalog = SkillCatalog::discover(workspace, &extra_roots);
        for skill in catalog.list() {
            by_id
                .entry(skill.identifier.clone())
                .or_insert_with(|| AvailableSkill {
                    identifier: skill.identifier.clone(),
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    builtin: skill.identifier == DEFAULT_MAGPIE_SKILL_ID,
                });
        }
    }
    by_id
        .entry(DEFAULT_MAGPIE_SKILL_ID.to_owned())
        .and_modify(|entry| entry.builtin = true)
        .or_insert_with(builtin_entry);
    let mut list: Vec<_> = by_id.into_values().collect();
    list.sort_by(|left, right| {
        right
            .builtin
            .cmp(&left.builtin)
            .then_with(|| left.identifier.cmp(&right.identifier))
    });
    list
}

/// Render selected global skill instructions for injection into an automation
/// stage system prompt. Returns an empty string if no selected skills match.
pub(crate) fn render_prompt_section(home: &Path, workspace: &Path, selected: &[String]) -> String {
    if selected.is_empty() {
        return String::new();
    }
    ensure_builtin_skills(home);
    let extra_roots = configured_skill_roots(home);
    let catalog = SkillCatalog::discover(workspace, &extra_roots);
    let mut sections = Vec::new();
    let mut total_bytes = 0usize;

    for id in selected.iter().take(MAX_SELECTED_SKILLS) {
        // A same-named skill in a checkout or another HOME must not replace
        // the user's installed automation policy.
        let raw_body = if id == DEFAULT_MAGPIE_SKILL_ID {
            std::fs::read_to_string(home.join("skills").join(id).join("SKILL.md"))
                .ok()
                .or_else(|| Some(BUILTIN_MAGPIE_SKILL_MD.to_owned()))
        } else if let Some(skill) = catalog
            .list()
            .iter()
            .find(|item| item.identifier == *id || item.name == *id)
        {
            std::fs::read_to_string(&skill.path).ok()
        } else {
            None
        };
        let Some(raw_body) = raw_body else {
            continue;
        };
        let cleaned = redact_credentials_preserving_layout(strip_frontmatter(&raw_body));
        let body = truncate_utf8(cleaned.trim(), MAX_SINGLE_SKILL_BYTES);
        if body.is_empty() {
            continue;
        }
        let chunk = format!("### Skill: {id}\n{body}");
        if total_bytes.saturating_add(chunk.len()) > MAX_TOTAL_SKILLS_BYTES {
            let remaining = MAX_TOTAL_SKILLS_BYTES.saturating_sub(total_bytes);
            if remaining > 64 {
                sections.push(truncate_utf8(&chunk, remaining).to_owned());
            }
            break;
        }
        total_bytes += chunk.len();
        sections.push(chunk);
    }

    if sections.is_empty() {
        return String::new();
    }
    format!(
        "\n\n## Active Automation Skills\nFollow these user-selected engineering guidelines in addition to the stage contract (never violate the stage JSON schema or safety boundaries):\n\n{}",
        sections.join("\n\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_magpie_skill_is_installed_listed_and_rendered() {
        let home = std::env::temp_dir().join(format!("wd-auto-skills-{}", uuid::Uuid::new_v4()));
        let workspace = home.join("repo");
        std::fs::create_dir_all(&workspace).unwrap();

        let listed = list_available(&home, std::slice::from_ref(&workspace));
        assert!(listed.iter().any(|skill| {
            skill.identifier == DEFAULT_MAGPIE_SKILL_ID
                && skill.builtin
                && !skill.description.is_empty()
        }));
        assert!(
            home.join("skills")
                .join(DEFAULT_MAGPIE_SKILL_ID)
                .join("SKILL.md")
                .is_file()
        );

        let rendered = render_prompt_section(&home, &workspace, &default_skill_ids());
        assert!(rendered.contains("Active Automation Skills"));
        assert!(rendered.contains("magpie-style-dev-paradigm"));
        assert!(rendered.contains("先红后绿"));

        // User edits to the installed skill are preserved on subsequent ensure calls.
        let installed = home
            .join("skills")
            .join(DEFAULT_MAGPIE_SKILL_ID)
            .join("SKILL.md");
        std::fs::write(
            &installed,
            "---\nname: magpie-style-dev-paradigm\ndescription: custom\n---\nCustom guidance.",
        )
        .unwrap();
        ensure_builtin_skills(&home);
        let updated = render_prompt_section(&home, &workspace, &default_skill_ids());
        assert!(updated.contains("Custom guidance."));

        let _ = std::fs::remove_dir_all(home);
    }
}
