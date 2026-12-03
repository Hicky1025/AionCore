use super::*;
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router, routing::post};
use tokio::sync::mpsc;

fn native_results() -> Value {
    json!({"content":[{"type":"server_tool_use","name":"web_search","input":{"query":"example"}},
        {"type":"web_search_tool_result","content":[{"type":"web_search_result","url":"https://example.com/","title":"Example","snippet":"Source excerpt","encrypted_content":"opaque-do-not-expose"}]}]})
}

#[test]
fn restricts_automatic_activation_to_verified_genai_glm_connections() {
    for (base, model) in [
        (
            "https://genai.mlplatform.apis.platform.cycloud.jp/v1",
            "GLM-5.3-Flash-NVFP4",
        ),
        (
            "https://genai.mlplatform.apis.platform.cycloud.jp/v1/chat/completions",
            "glm-test",
        ),
    ] {
        assert!(GenaiWebSearch::for_model(Some(base), model, "test").unwrap().is_some());
    }
    for (base, model) in [
        ("https://example.com/v1", "GLM-test"),
        ("http://genai.mlplatform.apis.platform.cycloud.jp/v1", "GLM-test"),
        ("https://genai.mlplatform.apis.platform.cycloud.jp/v1", "Qwen-test"),
        (
            "https://genai.mlplatform.apis.platform.cycloud.jp.evil.test/v1",
            "GLM-test",
        ),
        (
            "https://genai.mlplatform.apis.platform.cycloud.jp/v1?token=secret",
            "GLM-test",
        ),
        ("https://genai.mlplatform.apis.platform.cycloud.jp/other", "GLM-test"),
    ] {
        assert!(GenaiWebSearch::for_model(Some(base), model, "test").unwrap().is_none());
    }
}

#[test]
fn rejects_answers_and_native_errors_instead_of_claiming_search_success() {
    for value in [
        json!({"content":[{"type":"text","text":"I searched the web"}]}),
        json!({"content":[{"type":"web_search_tool_result","content":{"type":"web_search_tool_result_error","error_code":"unavailable"}}]}),
    ] {
        assert!(parse_results(&value, 5).is_err());
    }
    assert_eq!(
        parse_results(&json!({"content":[{"type":"web_search_tool_result","content":[]}]}), 5).unwrap(),
        Vec::<Value>::new()
    );
}

#[test]
fn preserves_citations_and_snippets_but_not_opaque_content() {
    let result = parse_results(&native_results(), 5).unwrap();
    assert_eq!(
        result,
        vec![json!({"url":"https://example.com/","title":"Example","snippet":"Source excerpt"})]
    );
    let unsafe_url = json!({"content":[{"type":"web_search_tool_result","content":[{"type":"web_search_result","url":"javascript:alert(1)","title":"bad"}]}]});
    assert!(parse_results(&unsafe_url, 5).unwrap().is_empty());
}

async fn mock_server(
    status: StatusCode,
    response: Value,
) -> (Url, mpsc::Receiver<(HeaderMap, Value)>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(10);
    let app = Router::new().route(
        "/v1/messages",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let tx = tx.clone();
            let response = response.clone();
            async move {
                tx.send((headers, body)).await.unwrap();
                (status, Json(response))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/v1/messages", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, rx, task)
}

#[tokio::test]
async fn sends_one_native_search_and_keeps_credentials_out_of_results() {
    let (url, mut requests, task) = mock_server(StatusCode::OK, native_results()).await;
    let tool = GenaiWebSearch::new(url, "GLM-test", "private-test-key").unwrap();
    let result = tool.execute(json!({"query":"public docs","max_results":1})).await;
    assert!(!result.is_error);
    assert!(!result.content.contains("private-test-key"));
    let (headers, body) = requests.recv().await.unwrap();
    assert_eq!(headers["authorization"], "Bearer private-test-key");
    assert_eq!(
        body["tools"],
        json!([{"type":"web_search_20250305","name":"web_search","max_uses":1}])
    );
    assert_eq!(body["messages"], json!([{"role":"user","content":"public docs"}]));
    assert!(requests.try_recv().is_err());
    task.abort();
}

#[tokio::test]
async fn rejects_bad_input_before_network_and_sanitizes_server_errors() {
    let (url, mut requests, task) = mock_server(StatusCode::UNAUTHORIZED, json!({"error":"private-test-key"})).await;
    let tool = GenaiWebSearch::new(url, "GLM-test", "private-test-key").unwrap();
    for input in [
        json!({}),
        json!({"query":" "}),
        json!({"query":"a".repeat(2049)}),
        json!({"query":"docs","max_results":0}),
    ] {
        assert!(tool.execute(input).await.is_error);
    }
    assert!(requests.try_recv().is_err());
    let result = tool.execute(json!({"query":"docs"})).await;
    assert!(result.is_error);
    assert!(result.content.contains("HTTP 401"));
    assert!(!result.content.contains("private-test-key"));
    task.abort();
}

#[tokio::test]
async fn bounds_search_rate_and_does_not_retry_http_failures() {
    let (url, mut requests, task) = mock_server(StatusCode::TOO_MANY_REQUESTS, json!({})).await;
    let tool = GenaiWebSearch::new(url, "GLM-test", "test").unwrap();
    for _ in 0..6 {
        assert!(tool.execute(json!({"query":"docs"})).await.is_error);
        requests.recv().await.unwrap();
    }
    let result = tool.execute(json!({"query":"docs"})).await;
    assert!(result.content.contains("wait a minute"));
    assert!(requests.try_recv().is_err());
    task.abort();
}
