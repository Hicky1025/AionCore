use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aion_protocol::events::ToolCategory;
use aion_tools::Tool;
use aion_types::tool::ToolResult;
use async_trait::async_trait;
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use tracing::info;

pub(crate) const SKILL: &str = include_str!("SKILL.md");
const GENAI_HOST: &str = "genai.mlplatform.apis.platform.cycloud.jp";
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Credentials remain inside the host tool and never enter model-visible input.
pub(crate) struct GenaiWebSearch {
    client: Client,
    endpoint: Url,
    api_key: String,
    model: String,
    calls: Mutex<VecDeque<Instant>>,
}

impl GenaiWebSearch {
    /// Enable only the service/model family whose native search contract was verified.
    pub(crate) fn for_model(base_url: Option<&str>, model: &str, api_key: &str) -> Result<Option<Self>, String> {
        let Some(base_url) = base_url else { return Ok(None) };
        let Ok(url) = Url::parse(base_url) else { return Ok(None) };
        if url.scheme() != "https"
            || url.host_str() != Some(GENAI_HOST)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.port_or_known_default() != Some(443)
            || !matches!(
                url.path().trim_end_matches('/'),
                "" | "/v1" | "/v1/chat/completions" | "/v1/responses" | "/v1/messages"
            )
            || !model.to_ascii_lowercase().starts_with("glm-")
        {
            return Ok(None);
        }
        let endpoint = url.join("/v1/messages").map_err(|_| "Invalid GenAI endpoint")?;
        Self::new(endpoint, model, api_key).map(Some)
    }

    fn new(endpoint: Url, model: &str, api_key: &str) -> Result<Self, String> {
        let client = Client::builder()
            .timeout(Duration::from_secs(45))
            .connect_timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .build()
            .map_err(|_| "Could not initialize GenAI search client")?;
        Ok(Self {
            client,
            endpoint,
            model: model.into(),
            api_key: api_key.into(),
            calls: Mutex::new(VecDeque::new()),
        })
    }

    async fn search(&self, input: &Value) -> Result<Value, String> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 2048)
            .ok_or("query must contain 1 to 2048 characters")?;
        let max_results = match input.get("max_results") {
            None => 5,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=10).contains(n))
                .ok_or("max_results must be an integer from 1 to 10")? as usize,
        };
        if self.api_key.trim().is_empty() {
            return Err("GenAI search requires a configured provider credential".into());
        }
        {
            let mut calls = self.calls.lock().map_err(|_| "Search rate limiter unavailable")?;
            let now = Instant::now();
            while calls
                .front()
                .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
            {
                calls.pop_front();
            }
            if calls.len() >= 6 {
                return Err("WebSearch rate limit: wait a minute before searching again".into());
            }
            calls.push_back(now);
        }
        // One server-side search per invocation, no automatic retry or redirect.
        let body = json!({
            "model": self.model,
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": query}],
            "tools": [{"type": "web_search_20250305", "name": "web_search", "max_uses": 1}]
        });
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .bearer_auth(&self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(|_| "GenAI search connection failed or timed out")?;
        let status = response.status();
        info!(status = status.as_u16(), "GenAI web search response");
        if !status.is_success() {
            return Err(format!("GenAI search returned HTTP {}", status.as_u16()));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Could not read GenAI search response")?
        {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("GenAI search response exceeded size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| "GenAI search returned invalid JSON")?;
        let results = parse_results(&data, max_results)?;
        info!(result_count = results.len(), "GenAI web search completed");
        Ok(json!({"status": "ok", "query": query, "results": results}))
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Accept native search results only, never an unverified model-generated answer.
fn parse_results(data: &Value, max_results: usize) -> Result<Vec<Value>, String> {
    let blocks = data
        .get("content")
        .and_then(Value::as_array)
        .ok_or("GenAI returned no native search content")?;
    let mut results = Vec::new();
    let mut found = false;
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("web_search_tool_result") {
            continue;
        }
        found = true;
        let content = block
            .get("content")
            .and_then(Value::as_array)
            .ok_or("GenAI web search reported an error")?;
        for result in content {
            if result.get("type").and_then(Value::as_str) != Some("web_search_result") {
                return Err("GenAI web search returned an unsupported result or error".into());
            }
            let Some(raw_url) = result.get("url").and_then(Value::as_str) else {
                continue;
            };
            let Ok(url) = Url::parse(raw_url) else { continue };
            if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
                continue;
            }
            if results.len() >= max_results {
                continue;
            }
            let mut source = json!({"url": url.as_str(), "title": clip(result.get("title").and_then(Value::as_str).unwrap_or(""), 500)});
            if let Some(snippet) = result.get("snippet").and_then(Value::as_str) {
                source["snippet"] = json!(clip(snippet, 1500));
            }
            results.push(source);
        }
    }
    if !found {
        return Err("GenAI did not execute the native web search tool".into());
    }
    Ok(results)
}

#[async_trait]
impl Tool for GenaiWebSearch {
    fn name(&self) -> &str {
        "WebSearch"
    }
    fn description(&self) -> &str {
        "Search the public web through GenAI. Returns source titles, URLs and available snippets. Use for current facts and citations; never send private data. No browser or extra API key is needed."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{"query":{"type":"string","minLength":1,"maxLength":2048},"max_results":{"type":"integer","minimum":1,"maximum":10,"default":5}},"required":["query"],"additionalProperties":false})
    }
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }
    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }
    async fn execute(&self, input: Value) -> ToolResult {
        match self.search(&input).await {
            Ok(result) => ToolResult {
                content: result.to_string(),
                is_error: false,
            },
            Err(error) => ToolResult {
                content: json!({"status":"error","message":error}).to_string(),
                is_error: true,
            },
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
