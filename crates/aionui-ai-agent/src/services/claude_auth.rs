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
//! - a CyCloud profile keeps its own provider environment untouched;
//! - otherwise only what this spawn sets explicitly (agent env overrides or
//!   the cc-switch provider env) decides auth and route. Every credential,
//!   endpoint and provider-route variable it does not set is neutralised for
//!   this child only, so an inherited value from an unrelated tool can neither
//!   outrank the CLI login nor mix with a partially configured agent. With
//!   nothing configured, that is the stored Claude CLI login. Nothing in the
//!   backend or parent environment, or any credential store, changes;
//! - out of scope: an endpoint or route configured WITHOUT its own credential
//!   keeps the inherited environment untouched (the pre-existing behaviour),
//!   because neutralising the credentials there would send the stored
//!   claude.ai login to that endpoint.
//!
//! CLI contract (Claude Code 2.1.318, observed via `claude auth status --json`
//! and a live `-p` probe):
//! - empty `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` and
//!   `CLAUDE_CODE_OAUTH_TOKEN` leave `apiKeySource` unset and select the
//!   `claude.ai` login; an empty `ANTHROPIC_BASE_URL` reaches the default
//!   endpoint;
//! - an inherited `ANTHROPIC_API_KEY` stays an `apiKeySource` even when an
//!   explicit `ANTHROPIC_AUTH_TOKEN` is set, so partial configuration mixes;
//! - `CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY}=1` switch `apiProvider` away
//!   from first party, and `=0` keeps the `claude.ai` login.
//!
//! The CyCloud profile relies on the same neutral values.

use aionui_common::EnvVar;

/// Variables that choose the credential, the endpoint or the provider route,
/// each with the value that neutralises it when this spawn does not set it.
pub(crate) const CLAUDE_AUTH_ENV_DEFAULTS: [(&str, &str); 7] = [
    ("ANTHROPIC_API_KEY", ""),
    ("ANTHROPIC_AUTH_TOKEN", ""),
    ("CLAUDE_CODE_OAUTH_TOKEN", ""),
    ("ANTHROPIC_BASE_URL", ""),
    ("CLAUDE_CODE_USE_BEDROCK", "0"),
    ("CLAUDE_CODE_USE_VERTEX", "0"),
    ("CLAUDE_CODE_USE_FOUNDRY", "0"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaudeAuthSource {
    /// Isolated CyCloud profile with its own provider credentials.
    CycloudProfile,
    /// Auth or route configured for this agent (agent env or cc-switch).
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
/// inherited process environment is deliberately not an input, and an
/// explicit neutral value (empty, or `0` for a route flag) configures nothing.
pub(crate) fn resolve(has_cycloud_profile: bool, spawn_env: &[EnvVar]) -> ClaudeAuthSource {
    if has_cycloud_profile {
        return ClaudeAuthSource::CycloudProfile;
    }
    let configures = |entry: &EnvVar| {
        CLAUDE_AUTH_ENV_DEFAULTS
            .iter()
            .any(|(name, neutral)| entry.name == *name && entry.value != *neutral && !entry.value.is_empty())
    };
    if spawn_env.iter().any(configures) {
        return ClaudeAuthSource::Configured;
    }
    ClaudeAuthSource::CliLogin
}

fn configures_credential(spawn_env: &[EnvVar]) -> bool {
    spawn_env
        .iter()
        .any(|entry| CLAUDE_CREDENTIAL_KEYS.contains(&entry.name.as_str()) && !entry.value.is_empty())
}

/// Variables that carry a credential (a subset of [`CLAUDE_AUTH_ENV_DEFAULTS`]).
const CLAUDE_CREDENTIAL_KEYS: [&str; 3] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"];

/// Apply the resolved source to the spawn env: outside a CyCloud profile, add
/// the neutral value for every auth/route variable the spawn does not set, so
/// the inherited environment cannot contribute. The spawner applies
/// `spawn_env` last, so these win over inherited values and never displace an
/// explicit entry.
pub(crate) fn apply(source: ClaudeAuthSource, spawn_env: &mut Vec<EnvVar>) {
    if source == ClaudeAuthSource::CycloudProfile {
        return;
    }
    // An endpoint or route configured without its own credential keeps the
    // inherited credentials exactly as before. Neutralising them there would
    // make the CLI fall back to the stored claude.ai login and send it to that
    // endpoint (2.1.318: an explicit `ANTHROPIC_BASE_URL` with empty
    // credentials reports `authMethod: claude.ai`).
    if source == ClaudeAuthSource::Configured && !configures_credential(spawn_env) {
        return;
    }
    for (name, neutral) in CLAUDE_AUTH_ENV_DEFAULTS {
        if spawn_env.iter().any(|entry| entry.name == name) {
            continue;
        }
        spawn_env.push(EnvVar {
            name: name.to_string(),
            value: neutral.to_string(),
        });
    }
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

    fn neutral_entries() -> Vec<EnvVar> {
        CLAUDE_AUTH_ENV_DEFAULTS.iter().map(|(n, v)| var(n, v)).collect()
    }

    #[test]
    fn unconfigured_claude_uses_cli_login_and_neutralises_every_inherited_auth_variable() {
        let runtime = vec![var("AIONUI_CONVERSATION_ID", "conv-1")];
        let (source, env) = resolved_env(false, runtime);
        assert_eq!(source, ClaudeAuthSource::CliLogin);
        assert_eq!(source.label(), "cli-login");
        assert_eq!(env[0], var("AIONUI_CONVERSATION_ID", "conv-1"));
        assert_eq!(env[1..].to_vec(), neutral_entries());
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
    fn an_endpoint_or_route_without_a_credential_keeps_the_inherited_environment() {
        for name in [
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            let configured = vec![var(name, "1")];
            let (source, env) = resolved_env(false, configured.clone());
            assert_eq!(source, ClaudeAuthSource::Configured, "{name}");
            assert_eq!(
                env, configured,
                "{name}: the CLI login must never be sent to a configured endpoint"
            );
        }
    }

    #[test]
    fn configured_credentials_are_kept_and_everything_else_is_neutralised() {
        for name in CLAUDE_CREDENTIAL_KEYS {
            let configured = vec![var(name, "1"), var("AIONUI_USER_ID", "u")];
            let (source, env) = resolved_env(false, configured.clone());
            assert_eq!(source, ClaudeAuthSource::Configured, "{name}");
            assert_eq!(env[..2].to_vec(), configured, "{name} must stay first and unchanged");
            let rest: Vec<EnvVar> = neutral_entries().into_iter().filter(|e| e.name != name).collect();
            assert_eq!(env[2..].to_vec(), rest, "{name}: inherited peers must not mix in");
        }
    }

    #[test]
    fn explicit_neutral_values_configure_nothing() {
        let env = vec![var("ANTHROPIC_API_KEY", ""), var("CLAUDE_CODE_USE_BEDROCK", "0")];
        assert_eq!(resolve(false, &env), ClaudeAuthSource::CliLogin);
        let (_, env) = resolved_env(false, env);
        assert_eq!(env.iter().filter(|e| e.name == "ANTHROPIC_API_KEY").count(), 1);
    }

    #[test]
    fn unrelated_anthropic_variables_do_not_count_as_configured_auth() {
        let env = vec![var("ANTHROPIC_MODEL", "sonnet"), var("CLAUDE_CONFIG_DIR", "/tmp/x")];
        assert_eq!(resolve(false, &env), ClaudeAuthSource::CliLogin);
    }
}
