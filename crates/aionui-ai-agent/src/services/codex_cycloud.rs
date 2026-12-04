//! Direct Codex CLI profiles for CyCloud GenAI (Responses API).
//!
//! CLI contract: verified with Codex CLI 0.172.0 (`wire_api = "responses"` is
//! the only supported value; `codex app-server` rejects `--profile`, so every
//! setting is passed as a `-c key=value` override). The provider catalog is a
//! `model_catalog_json` file because unknown model slugs otherwise have no
//! reasoning-effort levels, so the GUI cannot offer a thought-level selector.
//! The context value is a client compaction budget, never a way to enlarge the
//! served model's limit.

use aionui_api_types::{AgentEnvEntry, CodexCycloudProfile};
use aionui_db::{IProviderRepository, models::Provider};
use serde_json::{Value, json};

use crate::error::AgentError;

/// Env var carrying the CyCloud key to `model_providers.cycloud.env_key`.
pub(crate) const API_KEY_ENV: &str = "CYCLOUD_GENAI_API_KEY";
/// Non-secret env entry that hands the generated catalog path from the factory
/// (which owns the data dir) to [`configure_session`].
pub(crate) const CATALOG_ENV: &str = "AIONUI_CODEX_CYCLOUD_CATALOG";

const DEFAULT_CONTEXT: u32 = 1_048_576;
const RESPONSES_BASE_URL: &str = "https://genai.mlplatform.apis.platform.cycloud.jp/v1";
const REASONING_LEVELS: [(&str, &str); 5] = [
    ("low", "Fast responses with lighter reasoning"),
    ("medium", "Balances speed and reasoning depth for everyday tasks"),
    ("high", "Greater reasoning depth for complex problems"),
    ("xhigh", "Extra high reasoning depth for complex problems"),
    ("max", "Maximum reasoning depth for the hardest problems"),
];

pub(crate) async fn load_provider(
    repo: &dyn IProviderRepository,
    user_id: &str,
    profile: &CodexCycloudProfile,
) -> Result<Provider, AgentError> {
    if profile.provider_id.trim().is_empty() {
        return Err(AgentError::bad_request("Codex CyCloud provider_id is required"));
    }
    if profile.model.is_empty() || profile.model.len() > 256 || profile.model.chars().any(char::is_whitespace) {
        return Err(AgentError::bad_request(
            "Codex CyCloud model must contain 1 to 256 non-whitespace characters",
        ));
    }
    if profile.context_limit.is_some_and(|limit| limit.get() > DEFAULT_CONTEXT) {
        return Err(AgentError::bad_request(
            "Codex CyCloud context_limit must be between 1 and 1048576",
        ));
    }
    let row = repo
        .find_by_id(user_id, &profile.provider_id)
        .await
        .map_err(|_| AgentError::internal("Could not load Codex CyCloud provider"))?
        .ok_or_else(|| AgentError::bad_request("Codex CyCloud provider not found"))?;
    if !row.enabled {
        return Err(AgentError::bad_request("Codex CyCloud provider is disabled"));
    }
    // Same host/path allow-list as the Claude profile: the key may only ever be
    // sent to the CyCloud GenAI endpoint.
    super::claude_cycloud::base_url(&row.base_url)
        .map_err(|_| AgentError::bad_request("Codex CyCloud requires the HTTPS CyCloud GenAI endpoint"))?;
    Ok(row)
}

/// Single-model catalog so the GUI lists only the profile's model with the
/// reasoning levels GLM accepts.
pub(crate) fn model_catalog(profile: &CodexCycloudProfile) -> Value {
    let window = profile.context_limit.map_or(DEFAULT_CONTEXT, |v| v.get());
    let levels: Vec<Value> = REASONING_LEVELS
        .iter()
        .map(|(effort, description)| json!({"effort": effort, "description": description}))
        .collect();
    json!({"models": [{
        "slug": profile.model,
        "display_name": profile.model,
        "description": "CyCloud GenAI",
        "default_reasoning_level": "medium",
        "supported_reasoning_levels": levels,
        "shell_type": "shell_command",
        "visibility": "list",
        "supported_in_api": true,
        "priority": 1,
        "additional_speed_tiers": [],
        "service_tiers": [],
        "include_skills_usage_instructions": false,
        "include_plugin_usage_instructions": false,
        "include_apps_usage_instructions": false,
        "default_reasoning_summary": "none",
        "support_verbosity": true,
        "default_verbosity": "low",
        "apply_patch_tool_type": null,
        "web_search_tool_type": "text",
        "truncation_policy": {"mode": "tokens", "limit": 10000},
        "supports_image_detail_original": false,
        "context_window": window,
        "max_context_window": window,
        "effective_context_window_percent": 95,
        "experimental_supported_tools": [],
        "input_modalities": ["text"],
        "supports_search_tool": false,
        "supports_experimental_context": false,
        "use_responses_lite": false,
        "supports_reasoning_effort_updates": true,
        "supports_reasoning_summaries": false,
        "supports_parallel_tool_calls": false,
        "reasoning_summary_format": "none",
        "upgrade": null,
        "availability_nux": null,
        "base_instructions": "You are a coding agent running in Codex. Follow the user's instructions and any AGENTS.md in the workspace. Inspect files with tools before changing them, make focused edits, run relevant checks, and report results accurately, including anything you could not verify.",
    }]})
}

pub(crate) fn environment(
    profile: &CodexCycloudProfile,
    api_key: String,
    catalog_path: String,
    isolated_home: Option<String>,
) -> Result<Vec<AgentEnvEntry>, AgentError> {
    if api_key.trim().is_empty() {
        return Err(AgentError::bad_request("Codex CyCloud API key is empty"));
    }
    let mut values = vec![(API_KEY_ENV, api_key), (CATALOG_ENV, catalog_path)];
    if !profile.inherit_codex_login {
        values.push(("CODEX_HOME", isolated_home.unwrap_or_default()));
    }
    Ok(values
        .into_iter()
        .map(|(name, value)| AgentEnvEntry {
            name: name.into(),
            value,
            description: None,
        })
        .collect())
}

/// `-c` overrides for `codex app-server`. TOML string values are JSON-quoted,
/// which is a valid TOML basic string for every value used here.
pub(crate) fn config_args(profile: &CodexCycloudProfile, catalog_path: &str) -> Vec<String> {
    let q = |s: &str| Value::String(s.to_owned()).to_string();
    let window = profile.context_limit.map_or(DEFAULT_CONTEXT, |v| v.get());
    let overrides = [
        format!("model_provider={}", q("cycloud")),
        format!("model={}", q(&profile.model)),
        format!("model_context_window={window}"),
        format!("model_catalog_json={}", q(catalog_path)),
        format!("model_reasoning_effort={}", q("medium")),
        format!("web_search={}", q(if profile.web_search { "live" } else { "disabled" })),
        format!(
            "model_providers.cycloud={{name={},base_url={},wire_api={},env_key={}}}",
            q("Cycloud GenAI API"),
            q(RESPONSES_BASE_URL),
            q("responses"),
            q(API_KEY_ENV),
        ),
        // Tool shells inherit the runtime env (see codex_conn), but must not
        // see the CyCloud key.
        format!("shell_environment_policy.exclude=[{}]", q(API_KEY_ENV)),
    ];
    overrides
        .into_iter()
        .flat_map(|value| ["-c".to_owned(), value])
        .collect()
}

pub(crate) fn configure_session(
    profile: &CodexCycloudProfile,
    env: &[AgentEnvEntry],
    config: &mut aionui_session::SessionConfig,
) -> Result<(), AgentError> {
    let catalog = env
        .iter()
        .find(|entry| entry.name == CATALOG_ENV)
        .map(|entry| entry.value.as_str())
        .filter(|path| !path.is_empty())
        .ok_or_else(|| AgentError::internal("Codex CyCloud model catalog path is missing"))?;
    // A stale picker selection must never override the profile model.
    config.model = Some(profile.model.clone());
    config.extra_args.extend(config_args(profile, catalog));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> CodexCycloudProfile {
        serde_json::from_value(json!({"provider_id":"genai", "model":"GLM-5.3-Flash-NVFP4"})).unwrap()
    }

    #[test]
    fn defaults_enable_web_search_and_inherit_login() {
        let p = profile();
        assert!(p.web_search);
        assert!(p.inherit_codex_login);
        assert!(
            serde_json::from_value::<CodexCycloudProfile>(json!({"provider_id":"p","model":"m","context_limit":0}))
                .is_err()
        );
    }

    #[test]
    fn catalog_lists_only_the_profile_model_with_all_effort_levels() {
        let catalog = model_catalog(&profile());
        let models = catalog["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["slug"], "GLM-5.3-Flash-NVFP4");
        assert_eq!(models[0]["context_window"], 1_048_576);
        let efforts: Vec<_> = models[0]["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["effort"].as_str().unwrap())
            .collect();
        assert_eq!(efforts, ["low", "medium", "high", "xhigh", "max"]);
    }

    #[test]
    fn config_args_route_to_the_responses_endpoint_and_hide_the_key_from_tool_shells() {
        let args = config_args(&profile(), "/data/models.json");
        assert!(args.iter().step_by(2).all(|a| a == "-c"));
        let joined = args.join("\n");
        assert!(joined.contains("model_provider=\"cycloud\""));
        assert!(joined.contains("model=\"GLM-5.3-Flash-NVFP4\""));
        assert!(joined.contains("model_catalog_json=\"/data/models.json\""));
        assert!(joined.contains("web_search=\"live\""));
        assert!(joined.contains("wire_api=\"responses\""));
        assert!(joined.contains("base_url=\"https://genai.mlplatform.apis.platform.cycloud.jp/v1\""));
        assert!(joined.contains("shell_environment_policy.exclude=[\"CYCLOUD_GENAI_API_KEY\"]"));
        assert!(!joined.contains("secret"));
    }

    #[test]
    fn web_search_can_be_disabled() {
        let mut p = profile();
        p.web_search = false;
        assert!(config_args(&p, "/c").join("\n").contains("web_search=\"disabled\""));
    }

    #[test]
    fn environment_keeps_the_user_codex_home_unless_isolated() {
        let p = profile();
        let env = environment(&p, "test-secret".into(), "/c".into(), None).unwrap();
        assert!(env.iter().any(|e| e.name == API_KEY_ENV && e.value == "test-secret"));
        assert!(!env.iter().any(|e| e.name == "CODEX_HOME"));
        let mut isolated = p;
        isolated.inherit_codex_login = false;
        let env = environment(&isolated, "test-secret".into(), "/c".into(), Some("/home".into())).unwrap();
        assert!(env.iter().any(|e| e.name == "CODEX_HOME" && e.value == "/home"));
        assert!(
            environment(&isolated, "".into(), "/c".into(), None)
                .unwrap_err()
                .to_string()
                .contains("API key is empty")
        );
    }

    #[test]
    fn configure_session_pins_the_model_and_requires_the_catalog() {
        let p = profile();
        let mut config = aionui_session::SessionConfig {
            model: Some("gpt-5".into()),
            ..Default::default()
        };
        assert!(configure_session(&p, &[], &mut config).is_err());
        let env = environment(&p, "test-secret".into(), "/data/models.json".into(), None).unwrap();
        configure_session(&p, &env, &mut config).unwrap();
        assert_eq!(config.model.as_deref(), Some("GLM-5.3-Flash-NVFP4"));
        assert!(config.extra_args.iter().any(|a| a.starts_with("model_catalog_json=")));
    }
}
