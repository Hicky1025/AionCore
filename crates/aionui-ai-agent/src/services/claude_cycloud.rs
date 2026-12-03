//! Isolated Claude Code profiles using the existing encrypted provider store.
//!
//! CLI contract: verified with Claude Code 2.1.318 `--help` (`--model`,
//! `--disallowedTools`, `--setting-sources`) and the opt-in packaged live test.
//! Environment contract: Cycloud `docs/features/claude-codex/design-integration.md`
//! at 51aaf2474a9cbe11cfac17cec0929c41e9b23a81. The context value is a
//! client compaction budget, never a way to enlarge the served model's limit.

use aionui_api_types::{AgentEnvEntry, ClaudeCycloudProfile};
use aionui_db::{IProviderRepository, models::Provider};
use reqwest::Url;

use crate::error::AgentError;

pub(crate) fn base_url(raw: &str) -> Result<String, AgentError> {
    let invalid = || AgentError::bad_request("Claude CyCloud requires the HTTPS CyCloud GenAI endpoint");
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host_str() != Some("genai.mlplatform.apis.platform.cycloud.jp")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default() != Some(443)
        || !matches!(
            url.path().trim_end_matches('/'),
            "" | "/v1" | "/v1/chat/completions" | "/v1/messages" | "/v1/responses"
        )
    {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

pub(crate) async fn load_provider(
    repo: &dyn IProviderRepository,
    user_id: &str,
    profile: &ClaudeCycloudProfile,
) -> Result<Provider, AgentError> {
    if profile.provider_id.trim().is_empty() {
        return Err(AgentError::bad_request("Claude CyCloud provider_id is required"));
    }
    if profile.model.is_empty() || profile.model.len() > 256 || profile.model.chars().any(char::is_whitespace) {
        return Err(AgentError::bad_request(
            "Claude CyCloud model must contain 1 to 256 non-whitespace characters",
        ));
    }
    if profile.context_limit.is_some_and(|limit| limit.get() > 1_048_576) {
        return Err(AgentError::bad_request(
            "Claude CyCloud context_limit must be between 1 and 1048576",
        ));
    }
    let row = repo
        .find_by_id(user_id, &profile.provider_id)
        .await
        .map_err(|_| AgentError::internal("Could not load Claude CyCloud provider"))?
        .ok_or_else(|| AgentError::bad_request("Claude CyCloud provider not found"))?;
    if !row.enabled {
        return Err(AgentError::bad_request("Claude CyCloud provider is disabled"));
    }
    base_url(&row.base_url)?;
    Ok(row)
}

pub(crate) fn environment(
    profile: &ClaudeCycloudProfile,
    url: String,
    api_key: String,
    config_dir: String,
) -> Result<Vec<AgentEnvEntry>, AgentError> {
    if api_key.trim().is_empty() {
        return Err(AgentError::bad_request("Claude CyCloud API key is empty"));
    }
    let mut values = vec![
        ("ANTHROPIC_BASE_URL", url),
        ("ANTHROPIC_API_KEY", api_key),
        ("ANTHROPIC_AUTH_TOKEN", String::new()),
        ("CLAUDE_CODE_OAUTH_TOKEN", String::new()),
        ("CLAUDE_CONFIG_DIR", config_dir),
        ("CLAUDE_CODE_USE_BEDROCK", "0".into()),
        ("CLAUDE_CODE_USE_VERTEX", "0".into()),
        ("CLAUDE_CODE_USE_FOUNDRY", "0".into()),
        (
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            profile.context_limit.map(|v| v.to_string()).unwrap_or_default(),
        ),
    ];
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        values.push((key, profile.model.clone()));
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

pub(crate) fn configure_session(profile: &ClaudeCycloudProfile, config: &mut aionui_session::SessionConfig) {
    // An old Anthropic picker selection must never override the profile model.
    config.model = Some(profile.model.clone());
    config
        .extra_args
        .extend(["--setting-sources".into(), "project,local".into()]);
    if profile.disable_web_search {
        config
            .extra_args
            .extend(["--disallowedTools".into(), "WebSearch".into()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_known_provider_paths_but_rejects_credential_redirection() {
        for path in ["", "/v1/", "/v1/chat/completions", "/v1/messages"] {
            assert_eq!(
                base_url(&format!("https://genai.mlplatform.apis.platform.cycloud.jp{path}")).unwrap(),
                "https://genai.mlplatform.apis.platform.cycloud.jp"
            );
        }
        for url in [
            "http://genai.mlplatform.apis.platform.cycloud.jp",
            "https://example.com",
            "https://genai.mlplatform.apis.platform.cycloud.jp/other",
            "https://user@genai.mlplatform.apis.platform.cycloud.jp",
            "https://genai.mlplatform.apis.platform.cycloud.jp?token=x",
        ] {
            assert!(
                base_url(url)
                    .unwrap_err()
                    .to_string()
                    .contains("HTTPS CyCloud GenAI endpoint")
            );
        }
    }

    fn profile() -> ClaudeCycloudProfile {
        serde_json::from_value(json!({"provider_id":"genai", "model":"GLM-5.3-Flash-NVFP4", "context_limit":1048576}))
            .unwrap()
    }

    #[test]
    fn isolates_authentication_and_maps_all_model_aliases() {
        let p = profile();
        let env = environment(
            &p,
            "https://genai.mlplatform.apis.platform.cycloud.jp".into(),
            "test-secret".into(),
            "/tmp/isolated".into(),
        )
        .unwrap();
        let values: std::collections::HashMap<_, _> = env.iter().map(|e| (e.name.as_str(), e.value.as_str())).collect();
        assert_eq!(values["ANTHROPIC_DEFAULT_HAIKU_MODEL"], p.model);
        assert_eq!(values["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "1048576");
        assert_eq!(values["ANTHROPIC_AUTH_TOKEN"], "");
        assert_eq!(values["CLAUDE_CONFIG_DIR"], "/tmp/isolated");
    }

    #[test]
    fn rejects_missing_secret_and_zero_context() {
        assert!(
            environment(&profile(), "url".into(), "".into(), "dir".into())
                .unwrap_err()
                .to_string()
                .contains("API key is empty")
        );
        assert!(
            serde_json::from_value::<ClaudeCycloudProfile>(json!({"provider_id":"p","model":"m","context_limit":0}))
                .is_err()
        );
    }

    #[test]
    fn pins_glm_and_disables_only_web_search_when_requested() {
        let mut p = profile();
        let mut config = aionui_session::SessionConfig {
            model: Some("opus".into()),
            ..Default::default()
        };
        configure_session(&p, &mut config);
        assert_eq!(config.model.as_deref(), Some(p.model.as_str()));
        assert!(
            config
                .extra_args
                .windows(2)
                .any(|args| args == ["--disallowedTools", "WebSearch"])
        );
        p.disable_web_search = false;
        let mut config = aionui_session::SessionConfig::default();
        configure_session(&p, &mut config);
        assert!(!config.extra_args.iter().any(|arg| arg == "--disallowedTools"));
    }
}
