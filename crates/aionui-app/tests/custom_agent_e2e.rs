//! E2E integration tests for Custom Agent CRUD and try-connect endpoints.
//!
//! Covers:
//!   - Create / update / delete / toggle-enable happy paths
//!   - Empty-field validation (name, command)
//!   - NotFound on missing id
//!   - Forbidden when operating on a builtin id through the custom-only paths
//!   - Test-on-save CLI-not-found rejection (runs the real probe)
//!
//! Gates the probe with AIONUI_BYPASS_PROBE for happy paths so CI does not
//! need an ACP CLI installed. Unset bypass for the single test that
//! verifies the CLI-not-found path.
//!
//! Thread safety: `AIONUI_BYPASS_PROBE` is a process-wide env var.  Tests
//! that set or clear it hold `ENV_MUTEX` for their entire body so no two
//! tests race on the var simultaneously.

mod common;

use std::sync::OnceLock;

use tokio::sync::Mutex;

use axum::http::StatusCode;
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use tower::ServiceExt;

use common::{body_json, build_app, get_with_token, json_with_token, setup_and_login};

// ── Global lock for env-var mutation ─────────────────────────────────────────
//
// Any test that reads or writes AIONUI_BYPASS_PROBE must hold this lock for
// its entire body.  This serialises all probe-sensitive tests within a single
// test binary regardless of how many threads `cargo test` uses.

static ENV_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

fn env_mutex() -> &'static Mutex<()> {
    ENV_MUTEX.get_or_init(|| Mutex::new(()))
}

/// Acquire ENV_MUTEX.  `tokio::sync::Mutex` guards are async-aware and
/// may be held across await points without triggering clippy's
/// `await_holding_lock` lint.
async fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
    env_mutex().lock().await
}

// ── Helper: create a custom agent and return (status, body) ──────────────────

async fn create_agent(app: &mut axum::Router, token: &str, csrf: &str, body: Value) -> (StatusCode, Value) {
    let req = json_with_token("POST", "/api/agents/custom", body, token, csrf);
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let json = body_json(resp).await;
    (status, json)
}

async fn list_management_agents(app: &mut axum::Router, token: &str) -> Value {
    let req = get_with_token("/api/agents/management", token);
    let resp = app.clone().oneshot(req).await.unwrap();
    body_json(resp).await
}

// ── Happy path: create → list → update → toggle → delete ─────────────────────

#[tokio::test]
async fn custom_agent_full_roundtrip() {
    let _guard = lock_env().await;
    // SAFETY: single env-var mutation under ENV_MUTEX; restored at function end.
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }

    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    // Create — use "sh" so which::which resolves it and the registry marks
    // the new row as available (list_all filters out unavailable rows).
    let (status, json) = create_agent(
        &mut app,
        &token,
        &csrf,
        json!({
            "name": "My Claude",
            "command": "sh",
            "icon": "🤖",
            "args": ["--acp"],
            "env": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["success"], true);
    let id = json["data"]["id"].as_str().expect("id in response").to_owned();
    assert_eq!(json["data"]["name"], "My Claude");
    assert_eq!(json["data"]["agent_source"], "custom");
    assert_eq!(json["data"]["icon"], "🤖");

    // List — agent should be visible
    let listed = list_management_agents(&mut app, &token).await;
    let agents = listed["data"].as_array().expect("array");
    assert!(
        agents.iter().any(|a| a["id"] == id),
        "newly created agent should appear in GET /api/agents/management"
    );

    // Update — keep "sh" so the row stays available after rehydrate.
    let req = json_with_token(
        "PUT",
        &format!("/api/agents/custom/{id}"),
        json!({
            "name": "My Claude v2",
            "command": "sh",
            "icon": "🚀",
            "args": [],
            "env": []
        }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["data"]["id"], id, "id must survive update");
    assert_eq!(json["data"]["name"], "My Claude v2");
    assert_eq!(json["data"]["icon"], "🚀");

    // Toggle disabled
    let req = json_with_token(
        "PATCH",
        &format!("/api/agents/{id}/enabled"),
        json!({ "enabled": false }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["data"]["enabled"], false);

    // Re-enable
    let req = json_with_token(
        "PATCH",
        &format!("/api/agents/{id}/enabled"),
        json!({ "enabled": true }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Delete
    let req = json_with_token(
        "DELETE",
        &format!("/api/agents/custom/{id}"),
        json!(null),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json = body_json(resp).await;
    assert_eq!(json["data"]["deleted"], true);

    // Post-delete list must not contain the id
    let listed = list_management_agents(&mut app, &token).await;
    let agents = listed["data"].as_array().unwrap();
    assert!(
        agents.iter().all(|a| a["id"] != id),
        "deleted agent should disappear from GET /api/agents/management"
    );

    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

// ── Advanced overrides flow ───────────────────────────────────────────────────

#[tokio::test]
async fn custom_agent_advanced_overrides_persist() {
    let _guard = lock_env().await;
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }

    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let (status, json) = create_agent(
        &mut app,
        &token,
        &csrf,
        json!({
            "name": "With Advanced",
            "command": "sh",
            "advanced": {
                "yolo_id": "bypassPermissions",
                "native_skills_dirs": [".claude/skills"],
                "description": "test",
                "unknown_ignored_key": 42
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["data"]["yolo_id"], "bypassPermissions");
    assert_eq!(json["data"]["native_skills_dirs"], json!([".claude/skills"]));
    assert_eq!(json["data"]["description"], "test");

    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

// ── Bad path: validation ──────────────────────────────────────────────────────
//
// These tests exercise the validate_upsert() path which fires before the
// probe, so they do not need AIONUI_BYPASS_PROBE and do not need the lock.

#[tokio::test]
async fn create_rejects_empty_name() {
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let (status, json) = create_agent(&mut app, &token, &csrf, json!({ "name": "", "command": "sh" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["success"], false);
    assert!(json["error"].as_str().unwrap().to_lowercase().contains("name"));
}

#[tokio::test]
async fn create_rejects_empty_command() {
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let (status, json) = create_agent(&mut app, &token, &csrf, json!({ "name": "x", "command": "   " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(json["error"].as_str().unwrap().to_lowercase().contains("command"));
}

// ── Bad path: 404 and 403 ─────────────────────────────────────────────────────

#[tokio::test]
async fn update_unknown_id_returns_404() {
    let _guard = lock_env().await;
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }

    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let req = json_with_token(
        "PUT",
        "/api/agents/custom/does-not-exist",
        json!({ "name": "x", "command": "sh" }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

#[tokio::test]
async fn update_builtin_id_returns_403() {
    let _guard = lock_env().await;
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }

    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    // 2d23ff1c is the seeded Claude id (builtin) from migration 006.
    let req = json_with_token(
        "PUT",
        "/api/agents/custom/2d23ff1c",
        json!({ "name": "hacked", "command": "sh" }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

#[tokio::test]
async fn delete_builtin_id_returns_403() {
    // delete_custom_agent checks agent_source before calling the probe,
    // so no bypass needed here.
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let req = json_with_token("DELETE", "/api/agents/custom/2d23ff1c", json!(null), &token, &csrf);
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn set_enabled_unknown_id_returns_404() {
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let req = json_with_token(
        "PATCH",
        "/api/agents/missing-id/enabled",
        json!({ "enabled": false }),
        &token,
        &csrf,
    );
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// ── Test-on-save: CLI not found ───────────────────────────────────────────────

#[tokio::test]
async fn test_on_save_cli_not_found_blocks_upsert() {
    // Hold ENV_MUTEX to guarantee AIONUI_BYPASS_PROBE is unset for the
    // duration of this test — no bypass-setting test can interleave.
    let _guard = lock_env().await;
    unsafe {
        // Ensure clean state regardless of test ordering.
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }

    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;

    let (status, json) = create_agent(
        &mut app,
        &token,
        &csrf,
        json!({
            "name": "bad",
            "command": "aionui-definitely-nonexistent-xyz"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err = json["error"].as_str().expect("error string");
    // ApiError::BadRequest is serialized as "Bad request: <msg>", so we
    // check that the marker string appears anywhere in the error field.
    assert!(
        err.contains("cli_not_found:"),
        "error must carry cli_not_found: marker, got: {err}"
    );

    // DB must not have the row.
    let listed = list_management_agents(&mut app, &token).await;
    let agents = listed["data"].as_array().unwrap();
    assert!(
        agents.iter().all(|a| a["name"] != "bad"),
        "rejected create must not leave rows behind"
    );
}

#[tokio::test]
async fn claude_cycloud_profile_roundtrip_keeps_secrets_in_provider_store() {
    let _guard = lock_env().await;
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;
    let req = json_with_token(
        "POST",
        "/api/providers",
        json!({
            "id":"cycloud-profile-provider", "name":"CyCloud", "platform":"new-api",
            "base_url":"https://genai.mlplatform.apis.platform.cycloud.jp/v1",
            "api_key":"dummy-cycloud-secret", "models":["GLM-5.3-Flash-NVFP4"]
        }),
        &token,
        &csrf,
    );
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::CREATED);
    let mut payload = json!({"name":"Claude Code / CyCloud GLM", "command":"sh", "claude_cycloud":{
        "provider_id":"cycloud-profile-provider", "model":"GLM-5.3-Flash-NVFP4", "context_limit":1048576,
        "disable_web_search":true
    }});
    let (status, created) = create_agent(&mut app, &token, &csrf, payload.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["data"]["backend"], "claude");
    assert_eq!(created["data"]["agent_source"], "custom");
    assert!(!created.to_string().contains("dummy-cycloud-secret"));
    let id = created["data"]["id"].as_str().unwrap();
    let persisted: (Option<String>, String) =
        sqlx::query_as("SELECT env, agent_source_info FROM agent_metadata WHERE agent_id = ?")
            .bind(id)
            .fetch_one(services.database.pool())
            .await
            .unwrap();
    assert!(!format!("{persisted:?}").contains("dummy-cycloud-secret"));
    assert_eq!(
        serde_json::from_str::<Value>(&persisted.1).unwrap()["claude_cycloud"]["context_limit"],
        1048576
    );
    payload["claude_cycloud"]["disable_web_search"] = json!(false);
    let response = app
        .clone()
        .oneshot(json_with_token(
            "PUT",
            &format!("/api/agents/custom/{id}"),
            payload.clone(),
            &token,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await["data"]["agent_source_info"]["claude_cycloud"]["disable_web_search"],
        false
    );
    let (other_token, other_csrf) = setup_and_login(&mut app, &services, "other-cycloud-user", "StrongP@ss2").await;
    let (status, error) = create_agent(&mut app, &other_token, &other_csrf, payload.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("provider not found"));
    payload["env"] = json!([{"name":"ANTHROPIC_API_KEY", "value":"must-not-persist"}]);
    let (status, error) = create_agent(&mut app, &token, &csrf, payload).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("dedicated settings"));
    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

#[tokio::test]
async fn codex_cycloud_profile_roundtrip_keeps_secrets_in_provider_store() {
    let _guard = lock_env().await;
    unsafe {
        std::env::set_var("AIONUI_BYPASS_PROBE", "1");
    }
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;
    let req = json_with_token(
        "POST",
        "/api/providers",
        json!({
            "id":"codex-cycloud-provider", "name":"CyCloud", "platform":"new-api",
            "base_url":"https://genai.mlplatform.apis.platform.cycloud.jp/v1",
            "api_key":"dummy-cycloud-secret", "models":["GLM-5.3-Flash-NVFP4"]
        }),
        &token,
        &csrf,
    );
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::CREATED);
    let mut payload = json!({"name":"Codex / CyCloud GLM", "command":"sh", "codex_cycloud":{
        "provider_id":"codex-cycloud-provider", "model":"GLM-5.3-Flash-NVFP4", "context_limit":1048576
    }});
    let (status, created) = create_agent(&mut app, &token, &csrf, payload.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["data"]["backend"], "codex");
    assert_eq!(created["data"]["agent_source"], "custom");
    assert_eq!(created["data"]["yolo_id"], "agent-full-access");
    assert!(!created.to_string().contains("dummy-cycloud-secret"));
    let id = created["data"]["id"].as_str().unwrap();
    let persisted: (Option<String>, String) =
        sqlx::query_as("SELECT env, agent_source_info FROM agent_metadata WHERE agent_id = ?")
            .bind(id)
            .fetch_one(services.database.pool())
            .await
            .unwrap();
    assert!(!format!("{persisted:?}").contains("dummy-cycloud-secret"));
    let info = serde_json::from_str::<Value>(&persisted.1).unwrap();
    assert_eq!(info["codex_cycloud"]["context_limit"], 1048576);
    // Defaults are applied and persisted so the editor can show them.
    assert_eq!(info["codex_cycloud"]["web_search"], true);
    assert_eq!(info["codex_cycloud"]["inherit_codex_login"], true);
    payload["codex_cycloud"]["web_search"] = json!(false);
    let response = app
        .clone()
        .oneshot(json_with_token(
            "PUT",
            &format!("/api/agents/custom/{id}"),
            payload.clone(),
            &token,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await["data"]["agent_source_info"]["codex_cycloud"]["web_search"],
        false
    );
    // A profile agent cannot be downgraded to a plain custom agent.
    let (status, error) = {
        let response = app
            .clone()
            .oneshot(json_with_token(
                "PUT",
                &format!("/api/agents/custom/{id}"),
                json!({"name":"plain", "command":"sh"}),
                &token,
                &csrf,
            ))
            .await
            .unwrap();
        (response.status(), body_json(response).await)
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("Codex CyCloud profile editor")
    );
    let (other_token, other_csrf) = setup_and_login(&mut app, &services, "other-codex-user", "StrongP@ss2").await;
    let (status, error) = create_agent(&mut app, &other_token, &other_csrf, payload.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("provider not found"));
    payload["env"] = json!([{"name":"CYCLOUD_GENAI_API_KEY", "value":"must-not-persist"}]);
    let (status, error) = create_agent(&mut app, &token, &csrf, payload.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("dedicated settings"));
    payload["env"] = json!([]);
    payload["claude_cycloud"] = json!({"provider_id":"codex-cycloud-provider", "model":"GLM-5.3-Flash-NVFP4"});
    let (status, error) = create_agent(&mut app, &token, &csrf, payload).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("cannot be combined"));
    unsafe {
        std::env::remove_var("AIONUI_BYPASS_PROBE");
    }
}

#[tokio::test]
async fn claude_cycloud_rejects_missing_provider_before_cli_probe() {
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;
    let (status, error) = create_agent(
        &mut app,
        &token,
        &csrf,
        json!({
            "name":"CyCloud", "command":"not-a-real-cli", "claude_cycloud":{
                "provider_id":"missing", "model":"GLM-5.3-Flash-NVFP4"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("provider not found"));
}

#[tokio::test]
async fn claude_cycloud_write_requires_auth_and_csrf() {
    let (mut app, services) = build_app().await;
    let (token, csrf) = setup_and_login(&mut app, &services, "admin", "StrongP@ss1").await;
    let body = json!({"name":"CyCloud", "command":"claude", "claude_cycloud":{
        "provider_id":"p", "model":"GLM-5.3-Flash-NVFP4"
    }});
    let request = Request::builder()
        .method("POST")
        .uri("/api/agents/custom")
        .header("content-type", "application/json")
        .header("x-csrf-token", &csrf)
        .header("cookie", format!("aionui-csrf-token={csrf}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let request = Request::builder()
        .method("POST")
        .uri("/api/agents/custom")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::FORBIDDEN);
}
