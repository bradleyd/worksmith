//! OpenAI-compatible streaming client. Works against vLLM (Qwen via the
//! `hermes` tool-call parser), OpenRouter, RunPod, and local servers — only
//! the base URL and (optional) API key change.

use anyhow::{Context, bail};
use futures_util::StreamExt;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    ChatRequest, Completion, DialectSource, LlmClient, Message, Role, StreamEvent, Thinking,
    ToolCall, Usage,
};

/// OpenAI-compatible chat client.
pub struct OpenAiCompatClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    thinking_dialect: crate::llm::ThinkingDialect,
    dialect_source: DialectSource,
    /// Request field for a reasoning budget, when this provider has one.
    budget_param: Option<String>,
    /// OpenRouter provider routing preference.
    sort: Option<String>,
    /// OpenRouter providers pinned for this model, no fallback.
    only: Option<Vec<String>>,
    /// A dropped reasoning budget is worth saying once, not once per step.
    warned_no_budget: std::sync::atomic::AtomicBool,
    /// Same, for a budget that was sent and ignored.
    warned_unenforced: std::sync::atomic::AtomicBool,
    /// What the client's `read_timeout` was set to, so a stall can name the
    /// setting that ended it instead of reporting "operation timed out".
    stream_idle: std::time::Duration,
}

impl OpenAiCompatClient {
    /// `base_url` should include the API root (e.g. `http://host:8000/v1`).
    pub fn new(
        http: reqwest::Client,
        base_url: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        let base_url = base_url.into();
        let base_url = base_url.trim_end_matches('/').to_string();
        let thinking_dialect = crate::llm::ThinkingDialect::guess_from_url(&base_url);
        Self {
            http,
            base_url,
            api_key,
            thinking_dialect,
            dialect_source: DialectSource::Guessed,
            budget_param: None,
            sort: None,
            only: None,
            warned_no_budget: std::sync::atomic::AtomicBool::new(false),
            warned_unenforced: std::sync::atomic::AtomicBool::new(false),
            stream_idle: std::time::Duration::from_secs(crate::llm::DEFAULT_STREAM_IDLE_SECS),
        }
    }

    /// Tell the client the idle timeout its HTTP client was built with, purely
    /// so an error can name it.
    pub fn with_stream_idle(mut self, idle: std::time::Duration) -> Self {
        self.stream_idle = idle;
        self
    }

    /// Override the guessed dialect (config `thinking-param`).
    pub fn with_thinking_dialect(
        mut self,
        d: crate::llm::ThinkingDialect,
        source: DialectSource,
    ) -> Self {
        self.thinking_dialect = d;
        self.dialect_source = source;
        self
    }

    /// The field this provider uses for a reasoning token budget (vLLM's
    /// `thinking_token_budget`), when it has one.
    pub fn with_budget_param(mut self, param: Option<String>) -> Self {
        self.budget_param = param;
        self
    }

    /// OpenRouter provider routing (`throughput` | `latency` | `price`).
    pub fn with_only(mut self, only: Option<Vec<String>>) -> Self {
        self.only = only;
        self
    }

    pub fn with_sort(mut self, sort: Option<String>) -> Self {
        self.sort = sort;
        self
    }

    /// The resolved dialect and where it came from, for status display.
    pub fn dialect(&self) -> (crate::llm::ThinkingDialect, DialectSource) {
        (self.thinking_dialect, self.dialect_source)
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }
}

#[async_trait::async_trait]
impl LlmClient for OpenAiCompatClient {
    async fn stream(
        &self,
        req: ChatRequest,
        sink: mpsc::Sender<StreamEvent>,
        cancel: CancellationToken,
    ) -> anyhow::Result<Completion> {
        // A reasoning budget this dialect cannot express is dropped, not
        // silently downgraded to plain "think as long as you like" — say so once
        // so the setting isn't trusted to be doing something it isn't.
        if let Some(Thinking::Budget(n)) = req.thinking
            && !self.thinking_dialect.supports_budget()
            && self.budget_param.is_none()
            && !self
                .warned_no_budget
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let _ = sink
                .send(StreamEvent::Warning(format!(
                    "this provider speaks `{}` ({}), which has no reasoning budget — \
                     the {n}-token budget is ignored and thinking is simply on",
                    self.thinking_dialect.field(),
                    self.dialect_source.describe(),
                )))
                .await;
        }

        let mut body = build_request_body(
            &req,
            self.thinking_dialect,
            self.budget_param.as_deref(),
            req.sort.as_deref().or(self.sort.as_deref()),
        );
        if let Some(only) = &self.only {
            pin_providers(&mut body, only);
        }

        let sent_budget = sent_reasoning_budget(&body, self.budget_param.as_deref());
        let mut builder = self.http.post(self.endpoint()).json(&body);
        if let Some(key) = &self.api_key {
            builder = builder.bearer_auth(key);
        }

        let resp = builder
            .send()
            .await
            .context("sending chat completion request")?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            // A 400 right after we volunteered a thinking field is nearly always
            // the wrong spelling for this provider — and if the spelling was a
            // guess off the hostname, the fix is one config line the user has no
            // reason to know about. Say which field we sent and where it came from.
            // Only when the complaint is plausibly *about* thinking. Appending
            // it to every 400 put a paragraph about chat_template_kwargs under a
            // context-length error, which is noise pretending to be a diagnosis.
            let about_thinking = {
                let t = text.to_ascii_lowercase();
                ["reasoning", "thinking", "chat_template", "effort", "budget"]
                    .iter()
                    .any(|k| t.contains(k))
            };
            if status == reqwest::StatusCode::BAD_REQUEST
                && req.thinking.is_some()
                && about_thinking
            {
                // Report what was actually sent, rather than assuming the
                // dialect field is at fault. A server rejecting the *value* of
                // `reasoning_effort` was being blamed on `chat_template_kwargs`,
                // which sends the reader to change a setting that is correct.
                let sent: Vec<String> = ["reasoning", "chat_template_kwargs", "reasoning_effort"]
                    .iter()
                    .chain(self.budget_param.as_deref().iter())
                    .filter_map(|k| body.get(*k).map(|v| format!("{k}={v}")))
                    .collect();
                bail!(
                    "LLM HTTP {status}: {text}\n\nworksmith sent: {}. The dialect ({}) came \
                     {}. If the server rejected a *value*, its message above lists what it \
                     accepts; if it wants a different spelling, set `thinking-param` under its \
                     [providers.*] section.",
                    if sent.is_empty() {
                        "no thinking fields".to_string()
                    } else {
                        sent.join(", ")
                    },
                    self.thinking_dialect.field(),
                    self.dialect_source.describe(),
                );
            }
            // 429 and 5xx are the server saying "not now", not "never".
            if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Err(anyhow::Error::new(crate::llm::Transient)
                    .context(format!("LLM HTTP {status}: {text}")));
            }
            bail!("LLM HTTP {status}: {text}");
        }

        let mut stream = resp.bytes_stream();
        // Bounded: `buf` holds one not-yet-complete SSE line, and a peer that
        // never sends a newline would otherwise grow it until the process dies.
        // A real `data:` line carries one delta and runs to hundreds of bytes;
        // even a whole completion in a single line stays far under this.
        const MAX_SSE_LINE: usize = 8 * 1024 * 1024;
        let mut buf: Vec<u8> = Vec::new();
        let mut acc = Accumulator::default();

        'outer: loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => break 'outer,
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = next else { break };
            let bytes = chunk.map_err(|e| {
                if e.is_timeout() {
                    anyhow::Error::new(crate::llm::Transient).context(format!(
                        "the provider sent nothing for {}s and the request was abandoned. \
                         If this model is simply slow to start, raise \
                         `stream-idle-timeout` under its [providers.*] section.",
                        self.stream_idle.as_secs()
                    ))
                } else if dropped_connection(&e) {
                    anyhow::Error::new(crate::llm::Transient)
                        .context(format!("connection dropped mid-reply: {e}"))
                } else {
                    anyhow::Error::new(e).context("reading stream chunk")
                }
            })?;
            buf.extend_from_slice(&bytes);
            if buf.len() > MAX_SSE_LINE {
                bail!(
                    "LLM stream error: {} bytes with no line break; giving up rather than \
                     growing without bound",
                    buf.len()
                );
            }

            // Process complete newline-delimited SSE lines. Splitting on '\n'
            // (ASCII) never bisects a multibyte char, so lossy decode is safe.
            while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim();
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    break 'outer;
                }
                if data.is_empty() {
                    continue;
                }
                // Providers report mid-stream failures *in band*: HTTP 200,
                // then `data: {"error": {...}}`. Dropping those as unparseable
                // turns a rate-limited request into an empty, successful-looking
                // answer — which is exactly how a 429'd planner came back as
                // "the model said nothing" instead of "the call failed".
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(data)
                    && let Some(err) = v.get("error")
                {
                    let msg = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| err.to_string());
                    // Classify it the way an HTTP status is classified above.
                    // Without this, the *same* condition retried three times as
                    // a status code and not at all in band: "Upstream idle
                    // timeout exceeded" killed two workers outright while a 503
                    // on the same provider would have been retried.
                    if in_band_is_transient(err) {
                        return Err(anyhow::Error::new(crate::llm::Transient)
                            .context(format!("LLM stream error: {msg}")));
                    }
                    bail!("LLM stream error: {msg}");
                }
                let chunk: ChunkResp = match serde_json::from_str(data) {
                    Ok(c) => c,
                    Err(_) => continue, // tolerate keep-alives / partials
                };
                acc.apply(chunk, &sink).await;
            }
        }

        let mut completion = acc.into_completion();
        // Last, with `content`, `reasoning` and `tool_calls` all known: if the
        // model wrote a tool call as prose because it dropped the format, read
        // it rather than scoring the turn empty. Does nothing at all unless
        // `tool_calls` came back empty.
        // The note rides on the completion rather than going down the sink.
        // A `StreamEvent::Warning` reaches the display and stops there — the
        // forwarder that handles it holds the bus, not the session — so the
        // first fan-out to lean on this rescued 24 of 39 calls and left no
        // record of a single one. Worse, the warn-once flag lived on the
        // client, and a fan-out's workers share one: "once per session" was
        // really once per process.
        completion.rescued =
            crate::llm::rescue::rescue_text_tool_calls(&mut completion, &req.tools);
        if let Some(note) = sent_budget
            .and_then(|sent| unenforced_budget_note(sent, completion.usage.reasoning_tokens))
            && !self
                .warned_unenforced
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let _ = sink.send(StreamEvent::Warning(note)).await;
        }
        Ok(completion)
    }
}

/// A reasoning budget that fits the room this request actually has: never more
/// than three quarters of its `max_tokens`, so a quarter stays clear for the
/// answer. `max_tokens` is clamped per request to what the context window has
/// left, so a fixed budget can be larger than the whole reply. Measured on the
/// 27B in a 12,000-token window: `thinking = 2000` with replies squeezed to
/// 256-1,448 tokens, every one all reasoning and cut off with no answer.
fn fit_to_room(budget: u32, max_tokens: Option<u32>) -> u32 {
    match max_tokens {
        Some(m) => budget.min(m / 4 * 3),
        None => budget,
    }
}

/// The reasoning budget this request actually carried, in whichever field the
/// dialect uses for it.
/// The most reasoning "off" allows on a server that can enforce a budget.
const OFF_BUDGET: u32 = 256;

fn sent_reasoning_budget(body: &serde_json::Value, budget_param: Option<&str>) -> Option<u32> {
    body.get("reasoning")
        .and_then(|r| r.get("max_tokens"))
        .or_else(|| budget_param.and_then(|k| body.get(k)))
        .and_then(|v| v.as_u64())
        .map(|n| n as u32)
}

/// Say so when a provider ignores the budget it was sent. Measured on
/// OpenRouter's qwen3.5-9b: asked for 2,000, replies reasoned up to 8,329,
/// filling max-tokens, and those runaways were the run's failures. Without
/// this, `/think` looks like it is working until turns start failing.
/// The slack covers a server stopping at the next boundary and a count
/// estimated from text; a budget that held is never close to it.
fn unenforced_budget_note(sent: u32, used: u32) -> Option<String> {
    if used <= sent + sent / 4 + 256 {
        return None;
    }
    Some(format!(
        "this provider is not enforcing the reasoning budget: asked for {sent} tokens, the \
         reply reasoned {used}. `/think` cannot cap it here, so a long reasoning run can still \
         fill max-tokens. A provider with an enforced budget, or `/fast`, avoids that."
    ))
}

/// Build the JSON request body by hand — this gives us exact control over the
/// assistant `tool_calls` / tool-result shapes that OpenAI-compat servers are
/// picky about.
/// Is an in-band stream error worth trying again?
///
/// Providers report mid-stream failures inside a 200 response: `data: {"error":
/// {...}}`. Those need the same 429/5xx judgement the HTTP path already makes,
/// or an overloaded server is permanent when it arrives one way and temporary
/// when it arrives the other.
///
/// Codes first, because they are the provider actually telling us. The message
/// match is a fallback for payloads that carry no code at all — OpenRouter's
/// idle timeout is exactly `{"error":{"message":"Upstream idle timeout
/// exceeded"}}` — and it is kept deliberately narrow. Guessing at another
/// vendor's wording is fragile, and guessing *wide* is the expensive
/// direction: a permanent failure retried three times costs three calls and
/// still fails. A 400 stays permanent — retrying an illegal parameter just
/// spends the budget re-learning it, which is what Z.AI's temperature
/// rejection would have done.
/// Did the connection go away under the reply, as opposed to the server
/// sending something unreadable? Measured: a laptop sleeping mid-stream comes
/// back as "error decoding response body … Connection reset by peer (os error
/// 54)", which is a decode error on the outside and a reset underneath.
fn dropped_connection(err: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind::*;
    let mut cause = Some(err);
    while let Some(e) = cause {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | TimedOut
            )
        {
            return true;
        }
        // hyper says this in words, not with an io::Error underneath.
        if e.to_string()
            .contains("connection closed before message completed")
        {
            return true;
        }
        cause = e.source();
    }
    false
}

fn in_band_is_transient(err: &serde_json::Value) -> bool {
    // `code` is a number for some providers and a string for others.
    let code = err.get("code").and_then(|c| {
        c.as_u64()
            .or_else(|| c.as_str().and_then(|s| s.parse::<u64>().ok()))
    });
    if let Some(c) = code {
        return c == 429 || (500..600).contains(&c);
    }
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    [
        "idle timeout",
        "timed out",
        "timeout",
        "overloaded",
        "temporarily unavailable",
        "try again",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

/// Pin OpenRouter to these providers, in order, with no fallback: a model's
/// reasoning budget only holds on the hosts that enforce it, and the default
/// route picks the cheapest, which did not.
fn pin_providers(body: &mut serde_json::Value, only: &[String]) {
    let routing = body
        .as_object_mut()
        .expect("a request body is an object")
        .entry("provider")
        .or_insert_with(|| serde_json::json!({}));
    routing["order"] = serde_json::json!(only);
    routing["allow_fallbacks"] = serde_json::json!(false);
}

fn build_request_body(
    req: &ChatRequest,
    dialect: crate::llm::ThinkingDialect,
    budget_param: Option<&str>,
    sort: Option<&str>,
) -> serde_json::Value {
    let messages: Vec<serde_json::Value> = req.messages.iter().map(message_to_json).collect();

    let mut body = serde_json::json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });

    if !req.tools.is_empty() {
        let tools: Vec<serde_json::Value> = req
            .tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = serde_json::Value::Array(tools);
    }
    // OpenRouter provider routing. Other servers ignore an unknown field, and
    // it is only sent when asked for.
    if let Some(sort) = sort {
        body["provider"] = serde_json::json!({ "sort": sort });
    }
    if let Some(t) = req.temperature {
        body["temperature"] = serde_json::json!(t);
    }
    if let Some(p) = req.top_p {
        body["top_p"] = serde_json::json!(p);
    }
    if let Some(k) = req.top_k {
        body["top_k"] = serde_json::json!(k);
    }
    if let Some(m) = req.max_tokens {
        body["max_tokens"] = serde_json::json!(m);
    }
    // Only speak up when the caller asked. Reasoning is on by default at every
    // provider, and an unrecognized field is a 400, not a shrug.
    if let Some(think) = req.thinking {
        match dialect {
            crate::llm::ThinkingDialect::Reasoning => {
                // A budget is the useful setting here: `max_tokens` caps the
                // reasoning alone, leaving the rest of the request's budget for
                // an actual answer. OpenRouter converts it to an effort level
                // for models that only understand effort.
                body["reasoning"] = match (think.budget(), think.effort()) {
                    (Some(n), _) => {
                        serde_json::json!({ "max_tokens": fit_to_room(n, req.max_tokens) })
                    }
                    (_, Some(e)) => serde_json::json!({ "effort": e.as_str() }),
                    _ => serde_json::json!({ "enabled": think.enabled() }),
                };
            }
            crate::llm::ThinkingDialect::ChatTemplate => {
                body["chat_template_kwargs"] =
                    serde_json::json!({ "enable_thinking": think.enabled() });
                // vLLM enforces `thinking_token_budget` server-side: it forces
                // the reasoning to end when the budget is spent, rather than
                // asking the model to be brief. Sent only when the provider
                // says it has the field, since llama.cpp and friends do not.
                if let (Some(n), Some(key)) = (think.budget(), budget_param) {
                    body[key] = serde_json::json!(fit_to_room(n, req.max_tokens));
                }
                // Off is also a small budget where there is a budget field:
                // `enable_thinking` is Qwen's template switch, and a template
                // without it ignores it. Measured on Inkling-2-Mini (vLLM,
                // streamed): off still reasoned 360-700 tokens, and 3,070 of a
                // 3,072-token compaction, which came back empty. A budget of 256
                // held exactly, three of three, with the answer after it. Not 0:
                // 0 reported no reasoning but once generated 1,659 tokens that
                // reached neither field, the same invisible spend that produced
                // an empty 8,192-token reply. A model that obeys the switch
                // never reaches the cap.
                if !think.enabled()
                    && let Some(key) = budget_param
                {
                    body[key] = serde_json::json!(fit_to_room(OFF_BUDGET, req.max_tokens));
                }
                // vLLM takes reasoning_effort directly and injects
                // enable_thinking from it.
                if let Some(e) = think.effort() {
                    body["reasoning_effort"] = serde_json::json!(e.as_str());
                    // The level is advice to the model; the budget is what the
                    // server enforces. A quarter of max_tokens stays clear for
                    // the answer — a budget at the cap is the truncation it is
                    // meant to prevent.
                    if let (Some(n), Some(key)) = (e.budget_tokens(), budget_param) {
                        body[key] = serde_json::json!(fit_to_room(n, req.max_tokens));
                    }
                }
            }
        }
    }
    body
}

fn role_str(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn message_to_json(m: &Message) -> serde_json::Value {
    let mut obj = serde_json::json!({ "role": role_str(m.role) });
    // Content is always present (null allowed) except we keep it simple.
    obj["content"] = match &m.content {
        Some(c) if !m.images.is_empty() => {
            // The OpenAI vision layout: text first, then each image.
            let mut parts = vec![serde_json::json!({ "type": "text", "text": c })];
            for img in &m.images {
                parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": img.data_url() }
                }));
            }
            serde_json::Value::Array(parts)
        }
        Some(c) => serde_json::json!(c),
        None => serde_json::Value::Null,
    };
    if !m.tool_calls.is_empty() {
        let calls: Vec<serde_json::Value> = m
            .tool_calls
            .iter()
            .map(|tc| {
                serde_json::json!({
                    "id": tc.id,
                    "type": "function",
                    "function": { "name": tc.name, "arguments": tc.arguments }
                })
            })
            .collect();
        obj["tool_calls"] = serde_json::Value::Array(calls);
    }
    if let Some(id) = &m.tool_call_id {
        obj["tool_call_id"] = serde_json::json!(id);
    }
    obj
}

// ---- Streaming chunk deserialization -------------------------------------

#[derive(Deserialize)]
struct ChunkResp {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<UsageResp>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    /// Reasoning/thinking. Providers disagree on the field name: OpenRouter
    /// uses `reasoning`, vLLM uses `reasoning_content`. Accept both.
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<DeltaToolCall>,
}

#[derive(Deserialize)]
struct DeltaToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<DeltaFunction>,
}

#[derive(Deserialize)]
struct DeltaFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct UsageResp {
    #[serde(default)]
    prompt_tokens: Option<u32>,
    #[serde(default)]
    completion_tokens: Option<u32>,
    #[serde(default)]
    total_tokens: u32,
    /// OpenAI-style breakdown; absent on servers that don't report it.
    #[serde(default)]
    completion_tokens_details: Option<CompletionTokensDetails>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

// Wire names and inclusive-count semantics stay inside this adapter.
impl From<UsageResp> for Usage {
    fn from(u: UsageResp) -> Self {
        Self {
            reported: u.prompt_tokens.is_some() && u.completion_tokens.is_some(),
            prompt_tokens: u.prompt_tokens.unwrap_or(0),
            completion_tokens: u.completion_tokens.unwrap_or(0),
            total_tokens: u.total_tokens,
            reasoning_tokens: u
                .completion_tokens_details
                .map(|d| d.reasoning_tokens)
                .unwrap_or(0),
            cached_tokens: u.prompt_tokens_details.and_then(|d| d.cached_tokens),
            cache_write_tokens: None,
        }
    }
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    cached_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct CompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: u32,
}

/// Most parallel tool calls one completion may accumulate.
///
/// `index` arrives from the network and is fed straight to `resize_with`, so
/// without a ceiling one chunk saying `{"index": 100000000}` asks for a 7 GB
/// allocation, and `usize::MAX` overflows capacity outright. Either kills the
/// process. A hostile endpoint is not a stretch here: `trust.rs` exists because
/// a project config can point `base-url` anywhere, and a merely buggy provider
/// gets there by accident.
///
/// 64 is far past what any model emits in one turn, so a legitimate stream
/// never meets it.
const MAX_TOOL_CALLS: usize = 64;

#[derive(Default)]
struct AccTool {
    id: String,
    name: String,
    args: String,
    announced: bool,
}

#[derive(Default)]
struct Accumulator {
    content: String,
    reasoning: String,
    tools: Vec<AccTool>,
    finish_reason: Option<String>,
    usage: Usage,
}

/// Strip stray `<tool_call>` wrapper fragments that leaky providers bleed into
/// content. Only exact tag tokens (and the specific broken tails we've seen) are
/// removed, so normal prose is untouched.
fn strip_toolcall_noise(s: &str) -> String {
    let mut out = s.to_string();
    for tok in [
        "</tool_call>",
        "<tool_call>",
        "</tool_call",
        "<tool_call",
        "ool_call>",
    ] {
        if out.contains(tok) {
            out = out.replace(tok, "");
        }
    }
    out
}

impl Accumulator {
    async fn apply(&mut self, chunk: ChunkResp, sink: &mpsc::Sender<StreamEvent>) {
        if let Some(u) = chunk.usage {
            self.usage = u.into();
            let _ = sink.send(StreamEvent::Usage(self.usage)).await;
        }

        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(reason);
            }
            if let Some(reasoning) = choice.delta.reasoning.or(choice.delta.reasoning_content)
                && !reasoning.is_empty()
            {
                self.reasoning.push_str(&reasoning);
                let _ = sink.send(StreamEvent::ReasoningDelta(reasoning)).await;
            }
            if let Some(text) = choice.delta.content {
                // Some providers (e.g. OpenRouter for Qwen) leak fragments of the
                // `<tool_call>` wrapper into content; strip that noise.
                let text = strip_toolcall_noise(&text);
                if !text.is_empty() {
                    self.content.push_str(&text);
                    let _ = sink.send(StreamEvent::TextDelta(text)).await;
                }
            }
            for dtc in choice.delta.tool_calls {
                let idx = dtc.index;
                if idx >= MAX_TOOL_CALLS {
                    // Say so rather than dropping it silently: a real stream
                    // never gets here, so this is a provider misbehaving and
                    // the completion that follows will be missing a call.
                    let _ = sink
                        .send(StreamEvent::Warning(format!(
                            "provider sent tool_call index {idx}; ignoring it \
                             (more than {MAX_TOOL_CALLS} parallel calls)"
                        )))
                        .await;
                    continue;
                }
                if self.tools.len() <= idx {
                    self.tools.resize_with(idx + 1, AccTool::default);
                }
                let slot = &mut self.tools[idx];
                if let Some(id) = dtc.id {
                    slot.id = id;
                }
                if let Some(f) = dtc.function {
                    if let Some(name) = f.name
                        && !name.is_empty()
                    {
                        slot.name = name;
                    }
                    if let Some(args) = f.arguments
                        && !args.is_empty()
                    {
                        slot.args.push_str(&args);
                        let _ = sink
                            .send(StreamEvent::ToolCallArgsDelta {
                                index: idx,
                                delta: args,
                            })
                            .await;
                    }
                }
                if !slot.announced && !slot.name.is_empty() {
                    slot.announced = true;
                    let _ = sink
                        .send(StreamEvent::ToolCallStarted {
                            index: idx,
                            id: slot.id.clone(),
                            name: slot.name.clone(),
                        })
                        .await;
                }
            }
        }
    }

    fn into_completion(self) -> Completion {
        let tool_calls: Vec<ToolCall> = self
            .tools
            .into_iter()
            .filter(|t| !t.name.is_empty())
            .enumerate()
            .map(|(i, t)| ToolCall {
                id: if t.id.is_empty() {
                    format!("call_{i}")
                } else {
                    t.id
                },
                name: t.name,
                arguments: if t.args.is_empty() {
                    "{}".to_string()
                } else {
                    t.args
                },
            })
            .collect();

        let content = if self.content.is_empty() {
            None
        } else {
            Some(self.content)
        };
        let reasoning = if self.reasoning.is_empty() {
            None
        } else {
            Some(self.reasoning)
        };

        // Not every server breaks reasoning out of `completion_tokens` (vLLM
        // generally doesn't). An estimate beats a zero here: this number is the
        // whole point of the display, and "0" on a turn that visibly thought for
        // a minute reads as "reasoning is off".
        let mut usage = self.usage;
        if usage.reasoning_tokens == 0
            && let Some(r) = &reasoning
        {
            usage.reasoning_tokens = (r.len() / 4) as u32;
        }

        Completion {
            content,
            reasoning,
            tool_calls,
            // Filled in by `stream()` once the whole reply is known.
            rescued: None,
            usage,
            finish_reason: self.finish_reason,
        }
    }
}

#[cfg(test)]
mod image_wire_tests {
    use super::*;

    #[test]
    fn a_message_with_images_goes_out_in_the_vision_layout() {
        let img = crate::image::Image {
            name: "closet.jpg".into(),
            mime: "image/jpeg".into(),
            data: "AAAA".into(),
            width: 2,
            height: 2,
        };
        let wire = message_to_json(&Message::user("what goes with this?").with_images(vec![img]));
        assert_eq!(
            wire["content"][0],
            serde_json::json!({"type": "text", "text": "what goes with this?"})
        );
        assert_eq!(wire["content"][1]["type"], "image_url");
        assert_eq!(
            wire["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,AAAA"
        );
        // No images: content stays a plain string, so text-only requests are
        // byte-for-byte what they were.
        assert_eq!(message_to_json(&Message::user("hi"))["content"], "hi");
    }
}

#[cfg(test)]
mod thinking_tests {
    use super::*;
    use crate::llm::{Thinking, ThinkingDialect};

    #[tokio::test]
    async fn provider_cache_telemetry_preserves_absent_zero_and_nonzero() {
        for (details, expected) in [
            (serde_json::Value::Null, None),
            (serde_json::json!({"cached_tokens": 0}), Some(0)),
            (serde_json::json!({"cached_tokens": 900}), Some(900)),
        ] {
            let chunk = serde_json::from_value(serde_json::json!({
                "choices": [], "usage": { "prompt_tokens": 1000, "completion_tokens": 10,
                    "prompt_tokens_details": details }
            }))
            .unwrap();
            let (tx, _rx) = mpsc::channel(8);
            let mut acc = Accumulator::default();
            acc.apply(chunk, &tx).await;
            assert_eq!(acc.usage.cached_tokens, expected);
            assert_eq!(
                acc.usage.prompt_tokens, 1000,
                "cached input is already included"
            );
            assert_eq!(acc.usage.cache_write_tokens, None);
        }
    }

    #[tokio::test]
    async fn missing_and_partial_usage_are_distinct_from_reported_zero() {
        for (wire, expected) in [
            (serde_json::Value::Null, false),
            (serde_json::json!({}), false),
            (serde_json::json!({"prompt_tokens": 12}), false),
            (serde_json::json!({"completion_tokens": 12}), false),
            (
                serde_json::json!({"prompt_tokens": 0, "completion_tokens": 0}),
                true,
            ),
        ] {
            let chunk = serde_json::from_value(serde_json::json!({
                "choices": [], "usage": wire
            }))
            .unwrap();
            let (tx, _rx) = mpsc::channel(8);
            let mut acc = Accumulator::default();
            acc.apply(chunk, &tx).await;
            assert_eq!(acc.into_completion().usage.reported, expected);
        }
    }

    #[test]
    fn inclusive_wire_counts_are_not_added_to_their_details() {
        let wire: UsageResp = serde_json::from_value(serde_json::json!({
            "prompt_tokens": 1000, "completion_tokens": 100, "total_tokens": 1100,
            "prompt_tokens_details": {"cached_tokens":700},
            "completion_tokens_details": {"reasoning_tokens":20}
        }))
        .unwrap();
        let usage = Usage::from(wire);
        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.completion_tokens, 100);
        assert_eq!(usage.total_tokens, 1100);
        assert_eq!(usage.reasoning_tokens, 20);
        assert_eq!(usage.cached_tokens, Some(700));
    }

    #[test]
    fn transcript_metadata_does_not_rewrite_wire_history() {
        let mut request = req(None);
        request.messages = vec![
            Message::assistant(
                Some("answer".into()),
                vec![crate::llm::ToolCall {
                    id: "original-id".into(),
                    name: "ls".into(),
                    arguments: r#"{"path":"."}"#.into(),
                }],
            ),
            Message::tool_result("original-id", "ls", "result"),
        ];
        let before = build_request_body(&request, ThinkingDialect::ChatTemplate, None, None);
        request.messages[0] = request.messages[0].clone().with_trace(
            Some("private trace".into()),
            Some("stop".into()),
            Some("provider/model".into()),
        );
        let after = build_request_body(&request, ThinkingDialect::ChatTemplate, None, None);
        assert_eq!(
            serde_json::to_vec(&before).unwrap(),
            serde_json::to_vec(&after).unwrap()
        );
        assert_eq!(after["messages"][0]["tool_calls"][0]["id"], "original-id");
        assert_eq!(
            after["messages"][0]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"."}"#
        );
        assert_eq!(after["messages"][1]["tool_call_id"], "original-id");
    }

    fn req(thinking: Option<Thinking>) -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![],
            tools: vec![],
            context_breakdown: None,
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: None,
            thinking,
            sort: None,
        }
    }

    #[tokio::test]
    async fn a_wild_tool_call_index_does_not_size_an_allocation() {
        // `index` comes off the wire and used to be handed straight to
        // `resize_with`. One chunk claiming index 100_000_000 asks for ~7 GB;
        // usize::MAX overflows capacity. Either one kills the process, and a
        // project config can point base-url at anything (see trust.rs).
        let (tx, mut rx) = mpsc::channel(64);
        let mut acc = Accumulator::default();

        let chunk: ChunkResp = serde_json::from_str(
            r#"{"choices":[{"delta":{"tool_calls":[
                 {"index": 100000000, "id":"x","function":{"name":"read","arguments":"{}"}}]}}]}"#,
        )
        .unwrap();
        acc.apply(chunk, &tx).await;

        assert!(acc.tools.is_empty(), "nothing was allocated for it");
        drop(tx);
        let mut warned = false;
        while let Some(ev) = rx.recv().await {
            if let StreamEvent::Warning(m) = ev {
                assert!(m.contains("100000000"), "{m}");
                warned = true;
            }
        }
        assert!(warned, "a dropped call is said out loud, not swallowed");
    }

    #[tokio::test]
    async fn ordinary_parallel_tool_calls_still_accumulate() {
        // The cap must not touch a normal stream: two calls, arguments arriving
        // in fragments the way providers actually send them.
        let (tx, mut rx) = mpsc::channel(64);
        let mut acc = Accumulator::default();
        for body in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{\"pa"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"grep","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
        ] {
            acc.apply(serde_json::from_str(body).unwrap(), &tx).await;
        }
        drop(tx);
        while rx.recv().await.is_some() {}

        let c = acc.into_completion();
        assert_eq!(c.tool_calls.len(), 2);
        assert_eq!(c.tool_calls[0].name, "read");
        assert_eq!(
            c.tool_calls[0].arguments, r#"{"path":"x"}"#,
            "fragments joined in order"
        );
        assert_eq!(c.tool_calls[1].name, "grep");
    }

    #[test]
    fn an_in_band_failure_is_retried_on_the_same_terms_as_an_http_one() {
        let t = |j: serde_json::Value| in_band_is_transient(&j);

        // What killed two workers: no code at all, just a message.
        assert!(t(
            serde_json::json!({"message": "Upstream idle timeout exceeded"})
        ));
        assert!(t(
            serde_json::json!({"message": "Server overloaded, try again"})
        ));

        // Codes win over wording, as numbers or as strings.
        assert!(t(serde_json::json!({"code": 429, "message": "slow down"})));
        assert!(t(
            serde_json::json!({"code": 503, "message": "bad gateway"})
        ));
        assert!(t(serde_json::json!({"code": "502", "message": "upstream"})));
    }

    #[test]
    fn a_permanent_in_band_failure_is_not_retried() {
        let t = |j: serde_json::Value| in_band_is_transient(&j);

        // Z.AI rejecting the temperature. Retrying spends three calls
        // re-learning the same thing.
        assert!(!t(serde_json::json!({
            "code": "1210",
            "message": "The temperature parameter is illegal."
        })));
        assert!(!t(
            serde_json::json!({"code": 400, "message": "bad request"})
        ));
        assert!(!t(serde_json::json!({"code": 401, "message": "no key"})));
        // A code that says permanent outranks a message that sounds transient.
        assert!(!t(
            serde_json::json!({"code": 400, "message": "please try again"})
        ));
        assert!(!t(
            serde_json::json!({"message": "context length exceeded"})
        ));
        assert!(!t(serde_json::json!({})));
    }

    #[test]
    fn sampling_numbers_go_out_as_written_not_as_float_noise() {
        // The bug: temperature was `f32`, `serde_json::Value` has no f32
        // variant, so 0.7 went out as 0.699999988079071. Most providers shrug;
        // Z.AI rejects it — "The temperature parameter is illegal.：限制小数点[2]位".
        let mut r = req(None);
        r.temperature = Some(0.7);
        r.top_p = Some(0.95);
        let b = build_request_body(&r, ThinkingDialect::Reasoning, None, None);

        assert_eq!(b["temperature"].to_string(), "0.7");
        assert_eq!(b["top_p"].to_string(), "0.95");
        // The whole body, because that is what the provider actually parses.
        let wire = serde_json::to_string(&b).unwrap();
        assert!(wire.contains(r#""temperature":0.7"#), "{wire}");
        assert!(
            !wire.contains("0.6999"),
            "float noise reached the wire: {wire}"
        );
    }

    #[test]
    fn silence_by_default() {
        // Sending nothing is what keeps every provider working; only opt-in.
        let b = build_request_body(&req(None), ThinkingDialect::Reasoning, None, None);
        assert!(b.get("reasoning").is_none());
        assert!(b.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn each_provider_gets_its_own_spelling() {
        let b = build_request_body(
            &req(Some(Thinking::Off)),
            ThinkingDialect::Reasoning,
            None,
            None,
        );
        assert_eq!(b["reasoning"], serde_json::json!({"enabled": false}));
        assert!(
            b.get("chat_template_kwargs").is_none(),
            "OpenRouter rejects this field"
        );

        let b = build_request_body(
            &req(Some(Thinking::Off)),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert_eq!(
            b["chat_template_kwargs"],
            serde_json::json!({"enable_thinking": false})
        );
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn a_budget_caps_reasoning_where_the_dialect_supports_it() {
        // The point of a budget: reasoning gets its own ceiling, so it cannot
        // eat all of max_tokens and leave nothing for the answer.
        let b = build_request_body(
            &req(Some(Thinking::Budget(2000))),
            ThinkingDialect::Reasoning,
            None,
            None,
        );
        assert_eq!(b["reasoning"], serde_json::json!({"max_tokens": 2000}));
    }

    #[test]
    fn vllm_gets_a_server_enforced_reasoning_budget() {
        // vLLM has `thinking_token_budget` and enforces it: when the budget is
        // spent it forces the reasoning to end, rather than asking the model to
        // be brief. Opt-in per provider, since llama.cpp and LM Studio share the
        // chat-template dialect and have no such field.
        let b = build_request_body(
            &req(Some(Thinking::Budget(2000))),
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
            None,
        );
        assert_eq!(b["thinking_token_budget"], serde_json::json!(2000));
        assert_eq!(
            b["chat_template_kwargs"],
            serde_json::json!({"enable_thinking": true})
        );

        // Without the opt-in the field must not appear at all: an unknown key
        // is a 400 on a strict server.
        let b = build_request_body(
            &req(Some(Thinking::Budget(2000))),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert!(b.get("thinking_token_budget").is_none());
    }

    #[test]
    fn an_effort_level_goes_to_each_provider_in_its_own_words() {
        // OpenRouter takes it inside `reasoning`; vLLM takes it top-level and
        // derives enable_thinking from it. Asking directly skips the conversion
        // OpenRouter would otherwise do from a budget.
        let b = build_request_body(
            &req(Some(Thinking::Effort(crate::llm::Effort::High))),
            ThinkingDialect::Reasoning,
            None,
            None,
        );
        assert_eq!(b["reasoning"], serde_json::json!({"effort": "high"}));

        let b = build_request_body(
            &req(Some(Thinking::Effort(crate::llm::Effort::Low))),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert_eq!(b["reasoning_effort"], serde_json::json!("low"));
        assert_eq!(
            b["chat_template_kwargs"],
            serde_json::json!({"enable_thinking": true})
        );
    }

    #[test]
    fn an_effort_level_is_backed_by_an_enforced_budget() {
        // `low` alone is a sentence in the prompt, and Qwen 3.8 reasoned past a
        // 6,000-token cap with it. The budget is the part the server enforces.
        let effort = |e, max_tokens| {
            let mut r = req(Some(Thinking::Effort(e)));
            r.max_tokens = max_tokens;
            build_request_body(
                &r,
                ThinkingDialect::ChatTemplate,
                Some("thinking_token_budget"),
                None,
            )
        };
        use crate::llm::Effort;

        let b = effort(Effort::Low, Some(8_192));
        assert_eq!(b["reasoning_effort"], serde_json::json!("low"));
        assert_eq!(b["thinking_token_budget"], serde_json::json!(1_024));

        // Never the whole of max_tokens: room is left for the answer.
        let b = effort(Effort::Xhigh, Some(8_192));
        assert_eq!(b["thinking_token_budget"], serde_json::json!(6_144));

        // `max` is uncapped, and no budget field means none is sent.
        assert!(
            effort(Effort::Max, Some(8_192))
                .get("thinking_token_budget")
                .is_none()
        );
        let mut r = req(Some(Thinking::Effort(Effort::Low)));
        r.max_tokens = Some(8_192);
        let b = build_request_body(&r, ThinkingDialect::ChatTemplate, None, None);
        assert!(b.get("thinking_token_budget").is_none());
    }

    #[test]
    fn a_connection_dropped_under_the_reply_is_worth_retrying() {
        // The measured shape: a decode error outside, a reset underneath.
        #[derive(Debug)]
        struct Decode(std::io::Error);
        impl std::fmt::Display for Decode {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "error decoding response body")
            }
        }
        impl std::error::Error for Decode {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let reset = Decode(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "Connection reset by peer (os error 54)",
        ));
        assert!(dropped_connection(&reset));

        // Garbage from a live server is not a dropped connection.
        let garbage = Decode(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid gzip header",
        ));
        assert!(!dropped_connection(&garbage));
    }

    #[test]
    fn a_fixed_budget_shrinks_with_the_room_the_request_has() {
        // The 27B in a 12,000-token window: replies squeezed to 256-1,448
        // tokens against `thinking = 2000`, all reasoning, no answer.
        let squeezed = |max_tokens, dialect, key| {
            let mut r = req(Some(Thinking::Budget(2000)));
            r.max_tokens = Some(max_tokens);
            build_request_body(&r, dialect, key, None)
        };
        let b = squeezed(
            1448,
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
        );
        assert_eq!(b["thinking_token_budget"], serde_json::json!(1086));
        let b = squeezed(256, ThinkingDialect::Reasoning, None);
        assert_eq!(b["reasoning"], serde_json::json!({"max_tokens": 192}));
        // With room to spare the budget is sent as set.
        let b = squeezed(
            8192,
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
        );
        assert_eq!(b["thinking_token_budget"], serde_json::json!(2000));
    }

    #[test]
    fn an_ignored_budget_is_named_once_it_is_clearly_exceeded() {
        // OpenRouter's qwen3.5-9b: asked 2,000, reasoned 8,329.
        let note = unenforced_budget_note(2000, 8329).expect("clearly ignored");
        assert!(note.contains("2000") && note.contains("8329"), "{note}");
        // A budget that held, or overshot by a boundary, says nothing.
        assert!(unenforced_budget_note(2000, 1990).is_none());
        assert!(unenforced_budget_note(2000, 2700).is_none());
        assert!(unenforced_budget_note(1024, 1023).is_none());
    }

    #[test]
    fn the_sent_budget_is_read_from_whichever_field_carried_it() {
        let or = build_request_body(
            &req(Some(Thinking::Budget(2000))),
            ThinkingDialect::Reasoning,
            None,
            None,
        );
        assert_eq!(sent_reasoning_budget(&or, None), Some(2000));
        let mut r = req(Some(Thinking::Effort(crate::llm::Effort::Low)));
        r.max_tokens = Some(8192);
        let vllm = build_request_body(
            &r,
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
            None,
        );
        assert_eq!(
            sent_reasoning_budget(&vllm, Some("thinking_token_budget")),
            Some(1024)
        );
        let none = build_request_body(
            &req(Some(Thinking::On)),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert_eq!(sent_reasoning_budget(&none, None), None);
    }

    #[test]
    fn effort_words_pass_through_rather_than_being_normalised() {
        // A vLLM build answered "Unexpected reasoning effort high. Supported
        // types are xhigh (default), medium, and low." Servers disagree about
        // which levels exist, so the word is passed through and the provider
        // gets to object.
        for (word, expected) in [("xhigh", "xhigh"), ("max", "max"), ("minimal", "minimal")] {
            let e = crate::llm::Effort::parse(word).expect(word);
            let b = build_request_body(
                &req(Some(Thinking::Effort(e))),
                ThinkingDialect::ChatTemplate,
                None,
                None,
            );
            assert_eq!(b["reasoning_effort"], serde_json::json!(expected));
        }
        assert!(crate::llm::Effort::parse("enormous").is_none());
    }

    #[test]
    fn provider_routing_is_only_sent_when_asked_for() {
        let b = build_request_body(&req(None), ThinkingDialect::Reasoning, None, None);
        assert!(
            b.get("provider").is_none(),
            "no routing preference by default"
        );

        let b = build_request_body(
            &req(None),
            ThinkingDialect::Reasoning,
            None,
            Some("throughput"),
        );
        assert_eq!(b["provider"], serde_json::json!({"sort": "throughput"}));
    }

    #[test]
    fn off_is_a_small_budget_where_the_server_has_a_budget_field() {
        let b = build_request_body(
            &req(Some(Thinking::Off)),
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
            None,
        );
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(b["thinking_token_budget"], OFF_BUDGET);
        assert_eq!(
            sent_reasoning_budget(&b, Some("thinking_token_budget")),
            Some(OFF_BUDGET),
            "so a server that reasons anyway is reported"
        );

        // No budget field: only the switch, as before.
        let b = build_request_body(
            &req(Some(Thinking::Off)),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert!(b.get("thinking_token_budget").is_none());

        // On stays unbudgeted unless asked.
        let b = build_request_body(
            &req(Some(Thinking::On)),
            ThinkingDialect::ChatTemplate,
            Some("thinking_token_budget"),
            None,
        );
        assert!(b.get("thinking_token_budget").is_none());
    }

    #[test]
    fn pinned_providers_go_out_beside_any_sort_with_no_fallback() {
        let only = vec!["SiliconFlow".to_string()];
        let mut b = build_request_body(&req(None), ThinkingDialect::Reasoning, None, None);
        pin_providers(&mut b, &only);
        assert_eq!(
            b["provider"],
            serde_json::json!({"order": ["SiliconFlow"], "allow_fallbacks": false})
        );

        let mut b = build_request_body(
            &req(None),
            ThinkingDialect::Reasoning,
            None,
            Some("throughput"),
        );
        pin_providers(&mut b, &only);
        assert_eq!(
            b["provider"],
            serde_json::json!({"sort": "throughput", "order": ["SiliconFlow"], "allow_fallbacks": false})
        );
    }

    #[test]
    fn a_budget_degrades_to_plain_on_where_it_cannot_be_expressed() {
        // enable_thinking is a bool; there is nowhere to put a number. The
        // client warns rather than letting the setting look effective.
        let b = build_request_body(
            &req(Some(Thinking::Budget(2000))),
            ThinkingDialect::ChatTemplate,
            None,
            None,
        );
        assert_eq!(
            b["chat_template_kwargs"],
            serde_json::json!({"enable_thinking": true})
        );
        assert!(!ThinkingDialect::ChatTemplate.supports_budget());
        assert!(ThinkingDialect::Reasoning.supports_budget());
    }

    #[test]
    fn dialect_is_guessed_from_the_endpoint() {
        use ThinkingDialect::*;
        assert_eq!(
            ThinkingDialect::guess_from_url("https://openrouter.ai/api/v1"),
            Reasoning
        );
        assert_eq!(
            ThinkingDialect::guess_from_url("http://127.0.0.1:8000/v1"),
            ChatTemplate
        );
        assert_eq!(ThinkingDialect::parse("chat-template"), Some(ChatTemplate));
        assert_eq!(ThinkingDialect::parse("nonsense"), None);
    }
}
