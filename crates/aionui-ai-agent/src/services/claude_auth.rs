//! Explicit authentication source for direct Claude CLI spawns.
//!
//! The Claude child inherits the backend process environment, so a variable
//! exported for an unrelated tool (for example another provider's key in
//! `ANTHROPIC_API_KEY`) silently outranks the stored Claude CLI login. That
//! surfaced as `Invalid API key · Fix external API key` for the builtin Claude
//! agent while the CyCloud profile, which configures its credentials
//! explicitly, kept working.
//!
//! Selection is fixed per launch path, never a retry or fallback:
//! - a CyCloud profile keeps its own provider credentials;
//! - credentials configured for this agent (agent env overrides or the
//!   cc-switch provider env) are used as configured;
//! - otherwise the stored Claude CLI login is used, and the inherited
//!   credential/endpoint variables are blanked for this child only. Nothing
//!   in the backend or parent environment, or any credential store, changes.
//!
//! CLI contract (Claude Code 2.1.318, observed via `claude auth status --json`
//! and a live `-p` probe): an empty `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`
//! and `CLAUDE_CODE_OAUTH_TOKEN` leave `apiKeySource` unset and select the
//! `claude.ai` login, and an empty `ANTHROPIC_BASE_URL` reaches the default
//! endpoint. The CyCloud profile relies on the same empty-value contract.

use aionui_common::EnvVar;

/// Variables that choose the credential or the endpoint the credential is
/// sent to. Any of them set for the agent means its auth is configured.
pub(crate) const CLAUDE_AUTH_ENV_KEYS: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaudeAuthSource {
    /// Isolated CyCloud profile with its own provider credentials.
    CycloudProfile,
    /// Credentials configured for this agent (agent env or cc-switch).
    Configured,
    /// The stored Claude CLI login; inherited credentials are not used.
    CliLogin,
}

impl ClaudeAuthSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CycloudProfile => "cycloud-profile",
            Self::Configured => "configured-env",
            Self::CliLogin => "cli-login",
        }
    }
}

/// Decide the auth source from what this spawn configures explicitly. The
/// inherited process environment is deliberately not an input.
pub(crate) fn resolve(has_cycloud_profile: bool, spawn_env: &[EnvVar]) -> ClaudeAuthSource {
    if has_cycloud_profile {
        return ClaudeAuthSource::CycloudProfile;
    }
    if spawn_env
        .iter()
        .any(|entry| CLAUDE_AUTH_ENV_KEYS.contains(&entry.name.as_str()))
    {
        return ClaudeAuthSource::Configured;
    }
    ClaudeAuthSource::CliLogin
}

/// Apply the resolved source to the spawn env. Only [`ClaudeAuthSource::CliLogin`]
/// adds entries: blank overrides that win over the inherited environment
/// because the spawner applies `spawn_env` last.
pub(crate) fn apply(source: ClaudeAuthSource, spawn_env: &mut Vec<EnvVar>) {
    if source != ClaudeAuthSource::CliLogin {
        return;
    }
    spawn_env.extend(CLAUDE_AUTH_ENV_KEYS.iter().map(|name| EnvVar {
        name: (*name).to_string(),
        value: String::new(),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, value: &str) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: value.into(),
        }
    }

    fn resolved_env(has_cycloud_profile: bool, mut env: Vec<EnvVar>) -> (ClaudeAuthSource, Vec<EnvVar>) {
        let source = resolve(has_cycloud_profile, &env);
        apply(source, &mut env);
        (source, env)
    }

    #[test]
    fn unconfigured_claude_uses_cli_login_and_blanks_every_inherited_auth_variable() {
        let runtime = vec![var("AIONUI_CONVERSATION_ID", "conv-1")];
        let (source, env) = resolved_env(false, runtime);
        assert_eq!(source, ClaudeAuthSource::CliLogin);
        assert_eq!(source.label(), "cli-login");
        assert_eq!(env[0], var("AIONUI_CONVERSATION_ID", "conv-1"));
        let blanked: Vec<&str> = env[1..].iter().map(|e| e.name.as_str()).collect();
        assert_eq!(blanked, CLAUDE_AUTH_ENV_KEYS);
        assert!(env[1..].iter().all(|e| e.value.is_empty()));
    }

    #[test]
    fn cycloud_profile_keeps_its_api_credentials_untouched() {
        let profile_env = vec![
            var("ANTHROPIC_BASE_URL", "https://genai.example"),
            var("ANTHROPIC_API_KEY", "profile-key"),
            var("ANTHROPIC_AUTH_TOKEN", ""),
        ];
        let (source, env) = resolved_env(true, profile_env.clone());
        assert_eq!(source, ClaudeAuthSource::CycloudProfile);
        assert_eq!(env, profile_env);
    }

    #[test]
    fn cycloud_profile_wins_even_without_auth_variables_in_the_env() {
        let (source, env) = resolved_env(true, Vec::new());
        assert_eq!(source, ClaudeAuthSource::CycloudProfile);
        assert!(env.is_empty(), "a profile must never be rewritten to login: {env:?}");
    }

    #[test]
    fn any_configured_auth_variable_is_kept_as_configured() {
        for name in CLAUDE_AUTH_ENV_KEYS {
            let configured = vec![var(name, "configured"), var("AIONUI_USER_ID", "u")];
            let (source, env) = resolved_env(false, configured.clone());
            assert_eq!(source, ClaudeAuthSource::Configured, "{name}");
            assert_eq!(env, configured, "{name} must not be blanked or duplicated");
        }
    }

    #[test]
    fn unrelated_anthropic_variables_do_not_count_as_configured_auth() {
        let env = vec![var("ANTHROPIC_MODEL", "sonnet"), var("CLAUDE_CONFIG_DIR", "/tmp/x")];
        assert_eq!(resolve(false, &env), ClaudeAuthSource::CliLogin);
    }
}
