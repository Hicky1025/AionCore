# GenAI web-search skill

`SKILL.md` is product prompt data, compiled into AionCore and automatically
injected into the embedded GLM conversation's system prompt. It is paired with
an ordinary, non-deferred `WebSearch` function tool. No manually selected skill
or MCP server is required, and no provider credential enters the prompt.

Activation is limited to HTTPS on `genai.mlplatform.apis.platform.cycloud.jp`,
the verified `/v1` API paths, and model IDs starting with `GLM-` (case-insensitive).
Other providers/models keep their existing behavior. New and resumed AionUi
embedded runtimes get the tool; already running runtimes require a restart.
This does not modify external Claude/Codex CLIs or SDK-spawned child agents.

The tool posts the public query to `/v1/messages` with
`web_search_20250305`, `name: web_search`, and `max_uses: 1`, using the currently
selected provider credential in memory. It returns only native
`web_search_tool_result` sources, not model-generated claims of a search.
Titles and URLs are always returned when supplied; snippets are optional.
The verified GenAI response currently supplies titles and URLs only. Opaque
`encrypted_content` is not exposed or treated as readable page content.

Existing tool-approval rules remain in force. Each invocation permits one
server-side search, has a 45-second request timeout, forbids HTTP redirects,
limits response bytes, and is limited to six requests per minute per runtime.
Errors are explicit and sanitized. Production logs contain status/result counts,
not queries, keys, result text, or response bodies. The host does not introduce
an OpenAI model or a separate search-service subscription.

The SDK's spawned child agents may inherit the prompt but not host-registered
tools; the skill therefore instructs them to use WebSearch only when available.
