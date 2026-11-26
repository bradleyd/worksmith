//! The hand-rolled async agent loop.
//!
//! Two layers (this shape is what M6 workers and the M7 supervisor extend):
//! - **inner loop** (`run_until_idle`): stream a completion, run tool calls,
//!   feed results back, repeat until the model stops calling tools — with
//!   stuck detection (repeated identical calls → nudge → escalate).
//! - **outer loop** (`run_turn`): after the model goes idle, run the task's
//!   validator; on failure, inject a re-plan directive and try again, bounded
//!   by `max_retries`. Terminate on a *passing check*, not on "I'm done".

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::event::{Event, EventBus};
use crate::llm::{
    ChatRequest, ContextBreakdown, LlmClient, Message, ModelOverride, StreamEvent, Thinking,
    ToolDef,
};
use crate::memory::MemoryContext;
use crate::session::Session;
use crate::tools::{ToolContext, ToolRegistry};
use crate::validation::Validator;

/// Hard cap on the size of any single tool result fed back to the model, so one
/// runaway tool call (a huge grep, `cat` of a big file) can't blow the context
/// window. Full compaction is separate; this is the always-on backstop.
const MAX_TOOL_RESULT_BYTES: usize = 24_000;

/// `max-steps` is a progress check, not a stop. A window that ends with new
/// edits gets another one, up to this many in all; a window with none ends the
/// turn. Measured before this: long runs that were writing code stopped every
/// fifty steps for the user to type `continue`, which caught nothing — the
/// stuck, nothing-written and token-budget checks are what catch a lost model.
pub const STEP_WINDOWS: usize = 4;

/// How a user turn ended.
#[derive(Debug, Clone)]
pub enum TurnOutcome {
    /// Model finished and validation passed (or there was no validator).
    Done,
    /// Validation kept failing until retries were exhausted.
    ValidationFailed(String),
    /// The model got stuck repeating itself and was escalated.
    Stuck(String),
    /// A destructive command was refused and the turn was hard-stopped.
    Blocked(String),
    /// Ran out of steps: either a window passed with no new edits, or the
    /// ceiling was reached. Carries the steps run, so the message can say how
    /// far it got.
    MaxSteps(usize),
    /// Cancelled mid-turn.
    Aborted,
}

impl TurnOutcome {
    pub fn label(&self) -> String {
        match self {
            TurnOutcome::Done => "done".into(),
            TurnOutcome::ValidationFailed(r) => format!("validation failed: {r}"),
            TurnOutcome::Stuck(r) => format!("stuck: {r}"),
            TurnOutcome::Blocked(r) => format!("blocked: {r}"),
            TurnOutcome::MaxSteps(n) => format!("hit step limit ({n})"),
            TurnOutcome::Aborted => "aborted".into(),
        }
    }
    pub fn is_success(&self) -> bool {
        matches!(self, TurnOutcome::Done)
    }

    /// What the user can do about it, or `None` when there is nothing to say.
    ///
    /// A turn that ends badly used to leave four words in the footer, which the
    /// next keystroke overwrote. The outcome was the only signal that anything
    /// had gone wrong and it was the one thing not written down.
    pub fn advice(&self) -> Option<String> {
        match self {
            // Success needs no announcement, and an aborted turn was the user's
            // own doing — telling them what they just did is noise.
            TurnOutcome::Done | TurnOutcome::Aborted => None,
            TurnOutcome::MaxSteps(n) => Some(format!(
                "Stopped after {n} steps for a progress check: the last stretch made no new \
                 edits in the project, it was redirected mid-stretch, or the turn used every \
                 stretch it gets. Nothing is lost — `continue` picks up where it left off. If \
                 it was not getting anywhere, say what to do differently instead. \
                 `max-steps` under [agent] sets how often progress is checked."
            )),
            TurnOutcome::ValidationFailed(r) => Some(format!(
                "The check never passed: {r}. Retries are spent, but the work is still here — \
                 fix it and `continue`, or change what counts as done with `/validate`."
            )),
            TurnOutcome::Stuck(r) => Some(format!(
                "Stopped going in circles: {r}. Asking again the same way will loop the same \
                 way — say what to do differently."
            )),
            TurnOutcome::Blocked(r) => Some(format!(
                "Stopped: {r}. Nothing was run. Say what you want done instead."
            )),
        }
    }
}

/// Result of a user turn: the final assistant text plus the outcome.
pub struct TurnResult {
    pub text: String,
    pub outcome: TurnOutcome,
}

/// A mailbox for injecting messages into a *running* turn — supervisor nudges
/// today, interactive steering later. Cheap to clone; the agent drains it at the
/// top of every step, so a message lands before the next model call.
#[derive(Clone, Default)]
pub struct Steering {
    inbox: Arc<Mutex<Vec<String>>>,
}

impl Steering {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, message: impl Into<String>) {
        self.inbox.lock().unwrap().push(message.into());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.inbox.lock().unwrap())
    }

    /// Anything pushed but not yet drained. A message typed just as a turn ends
    /// would otherwise sit here unseen until some later turn happened to start.
    pub fn drain(&self) -> Vec<String> {
        self.take()
    }
}

/// How much the model deliberates before answering, toggleable while a session
/// is running — the "feeling lucky" switch, plus the budget in between. Shared
/// by handle so the TUI can flip it between turns without rebuilding the agent.
#[derive(Clone, Default)]
pub struct ThinkingMode(Arc<Mutex<Option<Thinking>>>);

impl ThinkingMode {
    pub fn new(value: Option<Thinking>) -> Self {
        ThinkingMode(Arc::new(Mutex::new(value)))
    }

    /// `None` = leave the provider's default alone (send nothing).
    pub fn get(&self) -> Option<Thinking> {
        *self.0.lock().unwrap()
    }

    pub fn set(&self, value: Option<Thinking>) {
        *self.0.lock().unwrap() = value;
    }

    /// Is thinking explicitly off (fast mode)?
    pub fn is_fast(&self) -> bool {
        self.get() == Some(Thinking::Off)
    }

    /// Flip between fast and thinking; an unset mode turns fast first. Returns
    /// whether fast mode is now on.
    pub fn toggle_fast(&self) -> bool {
        let fast = !self.is_fast();
        self.set(Some(if fast { Thinking::Off } else { Thinking::On }));
        fast
    }

    /// A short label for the footer: `off`, `on`, or the budget.
    pub fn label(&self) -> Option<String> {
        match self.get()? {
            Thinking::Off => Some("off".to_string()),
            Thinking::On => Some("on".to_string()),
            Thinking::Budget(n) if n >= 1000 => Some(format!("{}k", n / 1000)),
            Thinking::Budget(n) => Some(n.to_string()),
            Thinking::Effort(e) => Some(e.as_str().to_string()),
        }
    }
}

/// How many times a checkpoint will go round before it gives up on getting an
/// instruction. A question is answered and the checkpoint asks again — pairing
/// is a conversation — but a conversation that never reaches an instruction is
/// still a turn that never ends.
const MAX_CHECKPOINT_ROUNDS: usize = 4;

/// How many empty completions in a row to absorb with a nudge before calling
/// the turn stuck. One is usually a thinking model overshooting its budget and
/// it recovers when told to answer; a run of them is not going to.
const MAX_EMPTY_COMPLETIONS: u32 = 2;

/// Slack between our token estimate and the server's tokenizer. Ours counts
/// characters; theirs counts tokens, and only one of them decides.
const CONTEXT_RESERVE: usize = 512;

/// How many times to send a request that failed for transport reasons. The
/// waits between them double from 2s (2, 4, 8, 16: 30s in all), because the
/// common case is a laptop waking from sleep, and wifi takes 5-15s to come
/// back. Long enough for that without papering over a server that is down.
const TRANSPORT_ATTEMPTS: usize = 5;

/// Never clamp output to nothing. If the window is this tight the turn is
/// already in trouble and the server's own error is more useful than a request
/// that cannot produce an answer.
const MIN_OUTPUT_TOKENS: usize = 256;

/// Why the inner loop stopped.
enum IdleReason {
    ModelDone,
    Stuck(String),
    Blocked(String),
    MaxSteps,
    /// Completion tokens for this turn passed `token_budget`. Carries the
    /// total, because "it spent this much" is the whole message.
    Budget(u32),
    Aborted,
}

/// What one model *is*, as far as a request is concerned. Swapped as a set:
/// a new model with the old context window is a request that gets rejected.
#[derive(Clone)]
pub struct ActiveModel {
    pub model_key: String,
    pub prices: crate::config::ModelSettings,
    pub client: Arc<dyn LlmClient>,
    pub model: String,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub context_limit: usize,
}

impl From<ModelOverride> for ActiveModel {
    /// A resolved override *is* an active model — it already carries the
    /// window and sampling its own `[models."…"]` entry asks for. Going
    /// through here is what stops a fork from running a new model on the
    /// previous one's numbers.
    fn from(o: ModelOverride) -> ActiveModel {
        ActiveModel {
            model_key: o.model_key,
            prices: o.settings.clone(),
            client: o.client,
            model: o.model,
            temperature: o.temperature,
            top_p: o.settings.top_p,
            top_k: o.settings.top_k,
            context_limit: o.context_limit,
        }
    }
}

/// Drives one or more turns against a model + tools.
pub struct Agent {
    accounting_path: Mutex<Option<std::path::PathBuf>>,
    registry: Arc<ToolRegistry>,
    bus: EventBus,
    /// The model the session currently runs on, swapped as a set with
    /// `set_model`. `&self` + interior mutability so a front-end holding
    /// `&Arc<Agent>` (TUI) or an owned `Agent` (REPL) can both switch it,
    /// exactly like `route`.
    active: Arc<Mutex<ActiveModel>>,
    max_tokens: Option<u32>,
    max_steps: usize,
    max_retries: usize,
    stuck_threshold: u32,
    /// Completion tokens one turn may spend before it stops and says so.
    ///
    /// A worker has had one of these since M7 (`agents.token-budget`,
    /// escalating past it); the main session has had nothing but `max_steps`,
    /// which is the protection running backwards — the attended path is the
    /// unbounded one. Reported from real use: `max-steps = 100` reached
    /// repeatedly on a 32k window, an hour of wall clock, no result. Steps are
    /// also a poor proxy for cost: one step can be a 40-token tool call or an
    /// 8k rewrite.
    token_budget: Option<u32>,
    keep_recent_turns: usize,
    tool_ctx: ToolContext,
    steering: Steering,
    thinking: ThinkingMode,
    /// Provider routing preference, changeable mid-session with `/route`.
    route: Arc<Mutex<Option<String>>>,
    /// Whether the pairing checkpoint is offered at all (`/pair`). Off means
    /// the tool is not advertised rather than refused when called: `defs()`
    /// rides every request, and a schema for a tool that will never fire is
    /// real money in a 32k window.
    ///
    /// Unlike `route`, a fork does **not** share this. See `fork_with`.
    pairing: Arc<AtomicBool>,
    /// Review a turn's diff before calling it done (`[agent] review`,
    /// `/review`). Shared with the front end that toggles it; a fork never
    /// reviews, since workers have their own checks and a review per worker
    /// multiplies the cost.
    review: Arc<AtomicBool>,
    /// The model the reviewer runs on: `[agents] model` when set, so the check
    /// is cheap and independent of the session's model. `None` uses the
    /// session's own.
    reviewer: Option<crate::llm::ModelOverride>,
    /// How hard the reviewer thinks (`[agent] review-thinking`). Off unless
    /// set: the session's own level is for doing the work, and a review is one
    /// call where deliberation may be worth more.
    review_thinking: Thinking,
    /// The provider's prompt-token count for the most recent completion — what
    /// the next request will cost, as opposed to what we estimate it costs.
    last_prompt_tokens: AtomicU32,
    /// How many tool calls this agent has had to read out of the model's text
    /// so far. Counted rather than latched: the first occurrence is news, and
    /// the *rate* is the thing worth knowing — the first fan-out to use it ran
    /// at 62%, which is a different fact about the model than "it happened".
    rescued_calls: std::sync::atomic::AtomicUsize,
}

impl Agent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Arc<dyn LlmClient>,
        registry: Arc<ToolRegistry>,
        bus: EventBus,
        model: String,
        temperature: Option<f64>,
        max_tokens: Option<u32>,
        max_steps: usize,
        max_retries: usize,
        stuck_threshold: u32,
        context_limit: usize,
        keep_recent_turns: usize,
        tool_ctx: ToolContext,
    ) -> Self {
        Self {
            accounting_path: Mutex::new(None),
            registry,
            bus,
            active: Arc::new(Mutex::new(ActiveModel {
                model_key: model.clone(),
                prices: Default::default(),
                client,
                model,
                temperature,
                top_p: None,
                top_k: None,
                context_limit,
            })),
            max_tokens,
            max_steps,
            max_retries,
            stuck_threshold,
            token_budget: None,
            keep_recent_turns,
            tool_ctx,
            steering: Steering::new(),
            thinking: ThinkingMode::default(),
            route: Arc::new(Mutex::new(None)),
            pairing: Arc::new(AtomicBool::new(false)),
            review: Arc::new(AtomicBool::new(false)),
            reviewer: None,
            review_thinking: Thinking::Off,
            last_prompt_tokens: AtomicU32::new(0),
            rescued_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Cap what one turn may spend (`[agent] token-budget`). `None` is no cap,
    /// which is what it was before this existed.
    pub fn with_token_budget(mut self, tokens: Option<u32>) -> Self {
        self.token_budget = tokens;
        self
    }

    /// Offer the pairing checkpoint, or stop offering it (`[agent] pair`).
    pub fn with_pairing(mut self, on: bool) -> Self {
        self.pairing = Arc::new(AtomicBool::new(on));
        self
    }

    /// Turn the end-of-turn review on, run by `reviewer` (or the session's
    /// model when `None`).
    pub fn with_review(mut self, on: bool, reviewer: Option<crate::llm::ModelOverride>) -> Self {
        self.review = Arc::new(AtomicBool::new(on));
        self.reviewer = reviewer;
        self
    }

    pub fn with_review_thinking(mut self, thinking: Thinking) -> Self {
        self.review_thinking = thinking;
        self
    }

    pub fn review_on(&self) -> bool {
        self.review.load(Ordering::Relaxed)
    }

    pub fn set_review(&self, on: bool) {
        self.review.store(on, Ordering::Relaxed);
    }

    /// Who reviews, said plainly. Without `[agents] model` it is the session's
    /// own model in a fresh context: still independent of the transcript, which
    /// is what made the reviewer work, but the person should know it is not a
    /// second opinion from a different model.
    pub fn reviewer_note(&self) -> String {
        let thinking = match self.review_thinking {
            Thinking::Off => "thinking off".to_string(),
            Thinking::On => "thinking on".to_string(),
            Thinking::Budget(n) => format!("thinking up to {n} tokens"),
            Thinking::Effort(e) => format!("thinking {}", e.as_str()),
        };
        match &self.reviewer {
            Some(o) => format!("checked by {} ({thinking})", o.model_key),
            None => format!(
                "checked by {} ({thinking}), the session's own model in a fresh context. Set \
                 `[agents] model` for a different (and cheaper) reviewer",
                self.current().model_key
            ),
        }
    }

    /// Ask the model to skip its reasoning pass. On a small Qwen this is the
    /// difference between 500 completion tokens and 31 for the same question —
    /// the loop is expected to catch what the model no longer deliberates over.
    /// Sampling the model asks for (`[models."provider/model"]`). Unset fields
    /// leave the server's own defaults alone, which is what every request did
    /// before this table existed.
    pub fn with_sampling(
        self,
        temperature: Option<f64>,
        top_p: Option<f64>,
        top_k: Option<u32>,
    ) -> Self {
        {
            let mut active = self.active.lock().unwrap();
            // Same precedence as startup: an entry's temperature overrides only
            // when it is set; top_p/top_k are taken unconditionally (None clears).
            if let Some(t) = temperature {
                active.temperature = Some(t);
            }
            active.top_p = top_p;
            active.top_k = top_k;
        }
        self
    }

    /// Names currently pinned in the model's standing instructions.
    pub fn loaded_skill_names(&self) -> Vec<String> {
        self.tool_ctx
            .loaded_skills
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Inspect pinned text when loaded, otherwise preview the current file.
    /// Previewing never changes prompts or makes a model request.
    pub fn preview_skill(&self, name: &str) -> Result<String> {
        if let Some((_, text)) = self
            .tool_ctx
            .loaded_skills
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| n == name)
        {
            return Ok(text.clone());
        }
        let catalog = crate::skill::SkillCatalog::discover(&self.tool_ctx.cwd);
        let skill = catalog
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("no skill named `{name}`"))?;
        crate::tools::preview_skill_instructions(skill)
    }

    /// Remove standing instructions from subsequent requests, not past messages.
    pub fn unload_skill(&self, name: &str) -> String {
        let mut loaded = self.tool_ctx.loaded_skills.lock().unwrap();
        let before = loaded.len();
        loaded.retain(|(n, _)| n != name);
        if loaded.len() == before {
            format!("skill `{name}` is not loaded")
        } else {
            format!("skill `{name}` unloaded; applies from the next model request")
        }
    }

    /// Load standing instructions for the next request, including mid-turn.
    /// Uses the same pinned state and reference map as the model's skill tool.
    pub fn load_skill(&self, name: &str) -> Result<String> {
        let catalog = crate::skill::SkillCatalog::discover(&self.tool_ctx.cwd);
        let skill = catalog
            .get(name.trim())
            .ok_or_else(|| anyhow::anyhow!("no skill named `{name}`"))?;
        crate::tools::load_skill_instructions(skill, &self.tool_ctx)?;
        Ok(format!(
            "skill `{}` loaded; applies from the next model request",
            skill.name
        ))
    }

    pub fn set_session_path(&self, path: std::path::PathBuf) {
        *self.accounting_path.lock().unwrap() = Some(path);
    }

    /// Snapshot a background helper job's model and session before spawning it.
    /// All calls in the job retain that origin, even after the UI starts /new.
    pub fn helper_snapshot(&self) -> Agent {
        let helper = self.fork(self.bus.clone(), self.tool_ctx.session_id.clone());
        *helper.accounting_path.lock().unwrap() = self.accounting_path.lock().unwrap().clone();
        helper
    }

    pub fn with_session_path(self, path: std::path::PathBuf) -> Self {
        self.set_session_path(path);
        self
    }

    pub fn with_accounting(self, model_key: String, prices: crate::config::ModelSettings) -> Self {
        {
            let mut active = self.active.lock().unwrap();
            active.model_key = model_key;
            active.prices = prices;
        }
        self
    }

    pub fn with_thinking(mut self, thinking: Option<Thinking>) -> Self {
        self.thinking = ThinkingMode::new(thinking);
        self
    }

    /// Handle to this agent's thinking switch, so a front-end can flip it.
    /// Broadcast an event *and* write it to the session, so the loop's history
    /// survives the process. Everything structural goes through here; the two
    /// destinations drifting apart is how the history came to be missing.
    fn emit(&self, session: &mut Session, mut ev: Event) {
        if let Event::ModelMetrics { session_id, .. } = &mut ev {
            *session_id = Some(session.id.clone());
        }
        // Best-effort: a session that cannot be written must not kill a turn.
        let _ = session.append_event(&ev);
        self.bus.emit(ev);
    }

    /// Set the provider routing preference for subsequent requests.
    pub fn set_route(&self, sort: Option<String>) {
        *self.route.lock().unwrap() = sort;
    }

    #[cfg(test)]
    pub(crate) fn route_for_test(&self) -> Option<String> {
        self.route.lock().unwrap().clone()
    }

    /// Swap the model the session runs on. `&self` + interior mutability so it
    /// works from the TUI (`&Arc<Agent>`) and the REPL (owned `Agent`) alike,
    /// exactly like `set_route`.
    ///
    /// `last_prompt_tokens` is zeroed with the model: it is the *provider's*
    /// count for the previous model — a different tokenizer, over a different
    /// system prompt. Carrying a 200k-model count into a 32k model saturates
    /// `room` to zero and makes compaction fire every step, forever. Reset to
    /// 0 and let `estimate_tokens` carry it until the new model reports a
    /// number of its own.
    pub fn set_model(&self, active: ActiveModel) {
        self.last_prompt_tokens.store(0, Ordering::Relaxed);
        *self.active.lock().unwrap() = active;
    }

    /// The model the session currently runs on. Cheap to clone: the client is
    /// an `Arc`.
    pub fn current(&self) -> ActiveModel {
        self.active.lock().unwrap().clone()
    }

    /// Record that the session's model changed mid-run. The TUI swaps the model
    /// with `set_model` and then calls this so the change lands in the session
    /// log and the event bus like any other structural event — the transcript
    /// alone cannot say which model answered which part of the turn. A narrow
    /// method rather than exposing `emit` (which is private, and takes a
    /// `&mut Session` the TUI only holds behind an `AsyncMutex`).
    pub fn note_model_change(&self, session: &mut Session, from: &str, to: &str) {
        self.emit(
            session,
            Event::ModelChanged {
                from: from.to_string(),
                to: to.to_string(),
            },
        );
    }

    /// Turn pairing checkpoints on or off for subsequent requests (`/pair`).
    pub fn set_pairing(&self, on: bool) {
        self.pairing.store(on, Ordering::Relaxed);
    }

    pub fn pairing_on(&self) -> bool {
        self.pairing.load(Ordering::Relaxed)
    }

    pub fn context_limit(&self) -> usize {
        self.current().context_limit
    }

    pub fn thinking_mode(&self) -> ThinkingMode {
        self.thinking.clone()
    }

    /// Whether a tool is currently blocked on an approval prompt.
    ///
    /// The worker loop reads this so its idle clock does not run while a person
    /// is deciding — a question waiting on a human is not a hung worker.
    pub fn awaiting_approval(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.tool_ctx.awaiting_approval.clone()
    }

    /// Point this agent's tools at a cancellation token.
    ///
    /// A fork inherits the parent's, which is wrong for a worker: it has its
    /// own lifetime and its own kill switch. Without this the `cancel` field is
    /// inert and a running command answers to nobody — `/agents kill w1` said
    /// "killing w1" while the worker carried on, because the bash tool watched
    /// only its own timeout.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.tool_ctx.cancel = cancel;
        self
    }

    /// This agent's steering mailbox — push to it to inject a message into the
    /// next step of a running turn (worker reports, supervisor nudges).
    pub fn steering(&self) -> Steering {
        self.steering.clone()
    }

    /// Attach a steering mailbox (the supervisor's channel into this agent).
    pub fn with_steering(mut self, steering: Steering) -> Self {
        self.steering = steering;
        self
    }

    /// Create a sibling agent that shares this one's client, tools, and config
    /// but runs on its own event bus and session. Used to spawn workers.
    pub fn fork(&self, bus: EventBus, session_id: String) -> Agent {
        self.fork_with(bus, session_id, None)
    }

    /// Point worker tools at their checkout while retaining project memory identity.
    pub fn with_worker_cwd(mut self, cwd: std::path::PathBuf, project: std::path::PathBuf) -> Self {
        self.tool_ctx.cwd = cwd;
        self.tool_ctx.memory_cwd = Some(project);
        self
    }

    /// Fork onto a different model, with an independent tool context.
    pub fn fork_with(
        &self,
        bus: EventBus,
        session_id: String,
        model: Option<ModelOverride>,
    ) -> Agent {
        let mut tool_ctx = self.tool_ctx.clone();
        tool_ctx.session_id = session_id;
        // Workers inherit a snapshot; another agent's load/unload must not
        // rewrite their standing instructions mid-request.
        tool_ctx.loaded_skills = Arc::new(Mutex::new(
            self.tool_ctx.loaded_skills.lock().unwrap().clone(),
        ));
        tool_ctx.is_worker = true;
        // A worker never checkpoints. Nobody is watching a background task —
        // `/agents tail` is opt-in — so a blocking question would stall it
        // against a user who does not know it was asked, and a fan-out of five
        // would queue five questions behind one composer. It is also the
        // cheapest model in the session (`agents.model`) being asked to make
        // the most judgment-heavy call in the harness.
        //
        // Same rule the memory layer already follows: a worker proposes, the
        // parent decides (§8, `is_worker`). Escalation is the channel that
        // exists for a worker that genuinely needs a human.
        tool_ctx.asker = Arc::new(crate::tools::approval::NoOneToAsk);
        tool_ctx.checkpoints_left = Arc::new(AtomicUsize::new(0));
        // Inheriting (`None`) takes the *value* of the current model, not the
        // `Arc`: unlike `route`, a fork does not share it. A worker that
        // started on model A finishes on model A — a later `/model` must not
        // retarget a request already in flight in a worker.
        let active = match model {
            // The whole override, not just its client and name. Taking only
            // those two left a worker running a cheap 32k model on the
            // session's 128k window, so compaction never fired and the server
            // rejected the request — the failure `ModelSettings.context`
            // exists to prevent.
            Some(o) => ActiveModel::from(o),
            None => self.current(),
        };
        Agent {
            accounting_path: Mutex::new(None),
            registry: self.registry.clone(),
            bus,
            active: Arc::new(Mutex::new(active)),
            max_tokens: self.max_tokens,
            max_steps: self.max_steps,
            max_retries: self.max_retries,
            stuck_threshold: self.stuck_threshold,
            token_budget: self.token_budget,
            keep_recent_turns: self.keep_recent_turns,
            tool_ctx,
            // A fork gets a fresh mailbox — its supervisor attaches its own.
            steering: Steering::new(),
            // A worker takes the parent's setting as it stands now; flipping
            // the parent later shouldn't retroactively change a running worker.
            thinking: ThinkingMode::new(self.thinking.get()),
            route: self.route.clone(),
            // Not `self.pairing.clone()`: `/pair` in the session must not start
            // interrupting background work, and a worker must never inherit it.
            pairing: Arc::new(AtomicBool::new(false)),
            review: Arc::new(AtomicBool::new(false)),
            reviewer: None,
            review_thinking: Thinking::Off,
            // Its own context, so its own accounting.
            last_prompt_tokens: AtomicU32::new(0),
            rescued_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Run one user turn to completion. `validator` (if any) gates success:
    /// the turn isn't done until it passes or retries run out.
    pub async fn run_turn(
        &self,
        session: &mut Session,
        user_input: &str,
        system_prompt: &str,
        validator: Option<&dyn Validator>,
        cancel: CancellationToken,
    ) -> Result<TurnResult> {
        self.run_turn_with_context(session, user_input, system_prompt, None, validator, cancel)
            .await
    }

    pub async fn run_turn_with_context(
        &self,
        session: &mut Session,
        user_input: &str,
        system_prompt: &str,
        memory_context: Option<MemoryContext>,
        validator: Option<&dyn Validator>,
        cancel: CancellationToken,
    ) -> Result<TurnResult> {
        self.set_session_path(session.path().to_path_buf());
        // `@photo.jpg` attaches the image; text files were inlined upstream.
        let cwd = self.tool_ctx.cwd.clone();
        let (images, unreadable) = crate::image::mentioned(user_input, &cwd);
        for reason in unreadable {
            self.emit(
                session,
                Event::Warning {
                    message: format!("not attached: {reason}"),
                },
            );
        }
        if !images.is_empty() && !self.current().prices.vision.unwrap_or(false) {
            let active = self.current();
            self.emit(
                session,
                Event::Warning {
                    message: format!(
                        "{} not shown: {} is not set up for images. If it can see them, add \
                         `vision = true` under [models.\"{}\"] in config.toml.",
                        images
                            .iter()
                            .map(|i| i.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        active.model_key,
                        active.model_key
                    ),
                },
            );
        }
        session.append_message(Message::user(user_input).with_images(images))?;
        self.emit(
            session,
            Event::UserMessage {
                text: user_input.to_string(),
            },
        );
        if let Some(memory) = &memory_context {
            self.emit(
                session,
                Event::MemoryUsed {
                    ids: memory.ids.clone(),
                },
            );
        }
        // Checkpoints are budgeted per turn, so the budget refills here. A
        // running total would let one long turn spend the whole session's.
        self.tool_ctx
            .checkpoints_left
            .store(crate::tools::CHECKPOINTS_PER_TURN, Ordering::Relaxed);
        // A new message from the user can reopen anything they settled.
        self.tool_ctx.settled.lock().unwrap().clear();

        let mut final_text = String::new();
        let mut retries_left = self.max_retries;
        let mut validation_failures = ValidationFailureTracker::default();
        // Whether the turn has actually changed anything. Fifty steps and no
        // edits is the harness knowing the loop is not working, with nothing
        // to judge — the sharpest mechanical signal of the three.
        let edits = std::sync::Arc::new(AtomicUsize::new(0));
        // Offered once per turn, across *both* the stuck and step-limit
        // triggers. Without this, answering "it is going in circles" put the
        // model straight back into the same circle, which asked again, forever:
        // a loop the user could only leave by pressing Esc, which is worse than
        // a turn that ends. If one answer does not get it moving, a second ask
        // will not either.
        let mut offered_a_way_in = false;
        // Turn-wide, not per window: a budget that refilled with every window
        // or validation retry would not bound the turn at all.
        let mut spent = 0u32;
        let mut steps_run = 0usize;
        let mut edits_at_check = 0usize;
        // Someone had to step in during this stretch. Measured: a turn the user
        // called "spinning in circles" mid-stretch still extended itself twice
        // on debug edits. An intervention means a person is watching, and
        // stopping costs them one Enter.
        let mut steered = false;
        // Snapshot the model once, at the top. A switch landing mid-turn must
        // not change the model out from under an in-flight step, or hand the
        // clamp a context limit the current prompt was not built for. It lands
        // on the next turn.
        let active = self.current();
        // What the tree looked like before this turn, for the review's diff.
        // Taken only when reviewing, and outside git there is nothing to diff.
        let before = if self.review_on() {
            crate::review::snapshot(&self.tool_ctx.cwd).await
        } else {
            None
        };
        let mut reviewed = false;
        // Findings handed to the agent this turn, to match against the
        // `REVIEW n:` lines its last reply ends with.
        let mut review_findings = 0usize;

        let outcome = loop {
            let idle = self
                .run_until_idle(
                    session,
                    system_prompt,
                    memory_context.as_ref(),
                    &mut final_text,
                    &cancel,
                    &active,
                    &edits,
                    &mut spent,
                    &mut steered,
                )
                .await?;

            match idle {
                IdleReason::Aborted => break TurnOutcome::Aborted,
                IdleReason::MaxSteps => {
                    steps_run += self.max_steps;
                    // Edits since the last check mean a long job, not a lost
                    // one: give it another window without asking anyone.
                    // Silent to the model on purpose — a small model that
                    // sees a countdown starts wrapping up early.
                    let made = edits.load(Ordering::Relaxed);
                    let was_steered = std::mem::take(&mut steered);
                    if made > edits_at_check
                        && !was_steered
                        && steps_run < self.max_steps * STEP_WINDOWS
                    {
                        self.emit(
                            session,
                            Event::Nudge {
                                reason: format!(
                                    "{} more steps ({} edit(s) since the last check, \
                                         {steps_run} steps so far)",
                                    self.max_steps,
                                    made - edits_at_check
                                ),
                            },
                        );
                        edits_at_check = made;
                        continue;
                    }
                    // The cap reached with *nothing written* is evidence of
                    // trouble: it read and searched for fifty steps and never
                    // started. Measured: 46 reads, 21 greps, one file opened
                    // seventeen times, zero edits.
                    if made == 0
                        && !offered_a_way_in
                        && let Some(a) = self
                            .harness_checkpoint(
                                session,
                                &cancel,
                                &format!("{} steps, nothing written", self.max_steps),
                                &format!(
                                    "It has used all {} steps without editing anything in the \
                                     project — it is still trying to understand the code. \
                                     Point it at the right place, or say what to do first. \
                                     (Enter to answer, Esc to end the turn.)",
                                    self.max_steps
                                ),
                            )
                            .await
                    {
                        offered_a_way_in = true;
                        session.append_message(Message::user(format!(
                            "You used every step without changing anything. The user says:\n\n\
                             {a}\n\nStart there."
                        )))?;
                        continue;
                    }
                    break TurnOutcome::MaxSteps(steps_run);
                }
                IdleReason::Stuck(r) => {
                    // Going in circles is the other thing the harness knows
                    // without judging anything. Ask before ending the turn: a
                    // sentence from the user is worth more here than the whole
                    // re-plan machinery, and the alternative is stopping.
                    if offered_a_way_in {
                        break TurnOutcome::Stuck(r);
                    }
                    match self
                        .harness_checkpoint(
                            session,
                            &cancel,
                            "Going in circles",
                            &format!(
                                "{r}\n\nIt is repeating itself and the turn is about to end. \
                                 What should it do differently? (Enter to answer, Esc to stop \
                                 the turn.)"
                            ),
                        )
                        .await
                    {
                        Some(a) => {
                            offered_a_way_in = true;
                            session.append_message(Message::user(format!(
                                "You were repeating yourself ({r}). The user says:\n\n{a}\n\n\
                                 Follow that."
                            )))?;
                        }
                        None => break TurnOutcome::Stuck(r),
                    }
                }
                IdleReason::Budget(spent) => {
                    // Same shape as the step cap: the number on its own is not
                    // evidence of trouble, so offer a way in before ending it.
                    // Unattended this skips and the turn stops, which is the
                    // point — a background turn that has spent its budget
                    // should not keep spending.
                    if !offered_a_way_in
                        && let Some(a) = self
                            .harness_checkpoint(
                                session,
                                &cancel,
                                &format!("{spent} tokens spent, still going"),
                                &format!(
                                    "This turn has generated {spent} tokens without \
                                     finishing. Say what it should do differently, or how \
                                     to narrow the job. (Enter to answer, Esc to end the \
                                     turn.)"
                                ),
                            )
                            .await
                    {
                        offered_a_way_in = true;
                        session.append_message(Message::user(format!(
                            "You have spent {spent} tokens on this turn without finishing. \
                             The user says:\n\n{a}\n\nFollow that."
                        )))?;
                        continue;
                    }
                    break TurnOutcome::Stuck(format!(
                        "spent {spent} tokens on this turn without finishing"
                    ));
                }
                IdleReason::Blocked(r) => break TurnOutcome::Blocked(r),
                IdleReason::ModelDone => {
                    let Some(v) = validator else {
                        if !reviewed {
                            review_findings =
                                self.review_findings(session, user_input, &before).await?;
                            if review_findings > 0 {
                                reviewed = true;
                                continue;
                            }
                        }
                        break TurnOutcome::Done;
                    };

                    let check = crate::validation::CheckReport::record(
                        v.describe(),
                        v.validate().await,
                        session.path(),
                    )
                    .await;
                    let passed = check.passed;
                    let reason = check.failure_reason();
                    self.emit(
                        session,
                        Event::Validation {
                            ok: passed,
                            detail: check.display(),
                            report: Some(Box::new(check)),
                        },
                    );
                    if passed {
                        // The check passed; now the reviewer, once. A revision
                        // goes round the loop again, so the check re-runs on it.
                        if !reviewed {
                            review_findings =
                                self.review_findings(session, user_input, &before).await?;
                            if review_findings > 0 {
                                reviewed = true;
                                continue;
                            }
                        }
                        break TurnOutcome::Done;
                    } else {
                        if retries_left == 0 {
                            break TurnOutcome::ValidationFailed(reason);
                        }
                        retries_left -= 1;
                        let same_failure_count = validation_failures.record(&reason);
                        // One failure is the loop working — that is the
                        // whole differentiator. Two different failures can
                        // still be progress. The same failure twice means
                        // the re-plan did not move the check at all, and a
                        // second identical directive is unlikely to be what
                        // turns it around. Ask once, here, and only here.
                        let steer = if same_failure_count == 2 {
                            self.harness_checkpoint(
                                session,
                                &cancel,
                                &format!("`{}` has failed twice the same way", v.describe()),
                                &format!(
                                    "The check keeps failing:\n\n{}\n\nRe-planning has not \
                                     moved it. What should it do differently? (Enter to \
                                     answer, Esc to let it keep trying.)",
                                    truncate_reason(&reason)
                                ),
                            )
                            .await
                        } else {
                            None
                        };
                        let directive = match steer {
                            Some(a) => {
                                format!(
                                    "The validation check {} failed twice with the same \
                                     normalized failure:\n\n{}\n\nThe user was asked what \
                                     to do differently and said:\n\n{}\n\nFollow that. Do \
                                     not summarize success from a different command; make \
                                     this required check pass.",
                                    v.describe(),
                                    reason,
                                    a
                                )
                            }
                            None if same_failure_count > 1 => {
                                format!(
                                    "The validation check {} failed again with the same \
                                     normalized failure ({} times):\n\n{}\n\nDo not \
                                     summarize success from a different command. Inspect why \
                                     this required check is still failing, fix the underlying \
                                     problem, then make this required check pass.",
                                    v.describe(),
                                    same_failure_count,
                                    reason
                                )
                            }
                            None => {
                                format!(
                                    "The validation check {} did not pass:\n\n{}\n\nRevise \
                                     your approach and fix the underlying problem, then \
                                     finish.",
                                    v.describe(),
                                    reason
                                )
                            }
                        };
                        self.emit(
                            session,
                            Event::Nudge {
                                reason: if same_failure_count > 1 {
                                    format!(
                                        "validation failed the same way; re-planning \
                                     ({retries_left} retries left)"
                                    )
                                } else {
                                    format!(
                                        "validation failed; re-planning ({retries_left} retries \
                                     left)"
                                    )
                                },
                            },
                        );
                        session.append_message(Message::user(directive))?;
                    }
                }
            }
        };

        // What the agent made of each finding, from the `REVIEW n:` lines it
        // was asked to end with: the reviewer's precision, counted per turn.
        if review_findings > 0 {
            let verdicts = crate::review::verdicts(&final_text);
            let count = |v: &str| verdicts.iter().filter(|(_, x)| x == v).count();
            let answered: HashSet<usize> = verdicts
                .iter()
                .map(|(i, _)| *i)
                .filter(|i| *i < review_findings)
                .collect();
            self.emit(
                session,
                Event::Nudge {
                    reason: format!(
                        "review outcome: {} fixed, {} partly fixed, {} rejected, {} unanswered",
                        count("fixed"),
                        count("partly fixed"),
                        count("rejected"),
                        review_findings - answered.len()
                    ),
                },
            );
        }
        self.emit(
            session,
            Event::TurnComplete {
                outcome: outcome.label(),
            },
        );
        Ok(TurnResult {
            text: final_text,
            outcome,
        })
    }

    /// Run the end-of-turn review. Returns how many findings were handed to the
    /// agent; more than none means the turn should keep going. Every failure
    /// along the way ends in 0: a review that cannot run must never hold a
    /// finished turn hostage.
    async fn review_findings(
        &self,
        session: &mut Session,
        asked: &str,
        before: &Option<crate::review::Snapshot>,
    ) -> Result<usize> {
        if !self.review_on() {
            return Ok(0);
        }
        // Every skip says why. A silent skip looked the same as review being
        // off or broken: a turn that only committed work already on disk had
        // nothing to compare, and the person could not tell.
        let skipped = |why: &str| Event::Nudge {
            reason: format!("review: {why}"),
        };
        let Some(before) = before else {
            self.emit(session, skipped("skipped — not a git repository"));
            return Ok(0);
        };
        let Some(after) = crate::review::snapshot(&self.tool_ctx.cwd).await else {
            self.emit(
                session,
                skipped("skipped — could not read the project's files"),
            );
            return Ok(0);
        };
        let active = match &self.reviewer {
            Some(o) => ActiveModel::from(o.clone()),
            None => self.current(),
        };
        // Leave room for the request, the prompt and the answer.
        let max_chars = (active.context_limit / 2).saturating_mul(3).max(8_000);
        let diff = crate::review::diff(before, &after, max_chars).await;
        if diff.is_empty() {
            self.emit(
                session,
                skipped("nothing to check — this turn changed no project files"),
            );
            return Ok(0);
        }
        let reviewer = active.model_key.clone();
        let answer = self
            .ask_on(
                active,
                crate::review::REVIEW_PROMPT,
                &crate::review::request(asked, &diff),
                // The 27B reasons in prose before its verdict (about 600 tokens
                // on a small change); a cut-off answer has no verdict and
                // counts as a pass, so leave room, plus the reasoning budget.
                2_048 + review_budget(self.review_thinking),
                self.review_thinking,
            )
            .await;
        let review = match answer {
            Ok(text) => crate::review::parse(&text),
            Err(e) => {
                self.emit(
                    session,
                    Event::Warning {
                        message: format!("review skipped: {}", truncate_error(&e)),
                    },
                );
                return Ok(0);
            }
        };
        // Recorded either way, so how often it fires and what it finds can be
        // counted from sessions.
        let dropped = match review.unlocated {
            0 => String::new(),
            n => format!(" ({n} dropped: no line number)"),
        };
        self.emit(
            session,
            Event::Nudge {
                reason: if review.revise {
                    format!(
                        "review ({reviewer}): {} finding(s){dropped}\n{}",
                        review.findings.len(),
                        review
                            .findings
                            .iter()
                            .map(|f| format!("- {f}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                } else if review.unlocated > 0 {
                    format!("review ({reviewer}): no usable findings{dropped}")
                } else {
                    format!("review ({reviewer}): pass")
                },
            },
        );
        if !review.revise {
            return Ok(0);
        }
        session.append_message(Message::user(crate::review::directive(&review)))?;
        Ok(review.findings.len())
    }

    /// Inner loop: run model↔tool steps until the model stops calling tools,
    /// gets stuck, hits the step cap, or is cancelled.
    #[allow(clippy::too_many_arguments)]
    async fn run_until_idle(
        &self,
        session: &mut Session,
        system_prompt: &str,
        memory_context: Option<&MemoryContext>,
        final_text: &mut String,
        cancel: &CancellationToken,
        active: &ActiveModel,
        edits: &std::sync::Arc<AtomicUsize>,
        spent: &mut u32,
        steered: &mut bool,
    ) -> Result<IdleReason> {
        let mut tool_ctx = self.tool_ctx.clone();
        tool_ctx.cancel = cancel.clone();
        tool_ctx.session_id = session.id.clone();
        tool_ctx.mcp_session_path = Some(session.path().to_path_buf());
        let mut call_counts: HashMap<String, u32> = HashMap::new();
        let mut nudged: HashSet<String> = HashSet::new();
        let mut empty_completions = 0u32;
        // The fit-retry is routine; announce it once and record the rest.
        let mut fit_warned = false;

        for _step in 0..self.max_steps {
            if cancel.is_cancelled() {
                return Ok(IdleReason::Aborted);
            }

            // Steering: anything the supervisor (or the user) posted since the
            // last step lands as a user message before the next model call.
            for message in self.steering.take() {
                *steered = true;
                self.emit(
                    session,
                    Event::Nudge {
                        reason: message.clone(),
                    },
                );
                session.append_message(Message::user(message))?;
            }

            // Compact if the working history is approaching the context limit.
            // `estimate_tokens` only sees the session's messages — not the system
            // prompt, the tool schemas, or loaded skill text, all of which are in
            // every real request. It therefore reads low, by a margin that grows
            // with the toolset, so trust the provider's own count once we have
            // one and keep the estimate only for the first step of a session.
            if self.working_tokens(session) > compaction_trigger(active.context_limit) {
                let before = session.messages().len();
                if let Err(e) = self.compact(session).await {
                    // Compaction is best-effort; a failure shouldn't kill the turn.
                    self.emit(
                        session,
                        Event::Error {
                            message: format!("compaction failed: {e}"),
                        },
                    );
                } else if session.messages().len() != before {
                    // Stuck detection counts repeated calls as evidence the model
                    // is spinning. After a compaction that reasoning is unfair: we
                    // deleted the tool result it was working from, so reading the
                    // same file again is the correct response to what it can now
                    // see, not a loop. Start counting from here.
                    call_counts.clear();
                    nudged.clear();
                }
            }

            // One mode snapshot governs both guidance and tools, including fit retries.
            let pairing = self.pairing_on();
            let tools = self.tools_for_pairing(pairing);
            // Read per request, so a `/model` switch mid-session takes effect.
            let vision = self.current().prices.vision.unwrap_or(false);
            let mut request_parts = request_messages(
                system_prompt,
                pairing,
                &self.tool_ctx,
                memory_context,
                session,
                vision,
            );

            // Never ask for more output than the window can hold. The server
            // adds prompt and max_tokens and rejects the sum, so a request can
            // fail by a single token: 24577 prompt + 8192 output against a
            // 32768 model. Compaction is the real defence, but it gates on a
            // *configured* limit that can be wrong, and this cannot be.
            let room = active
                .context_limit
                .saturating_sub(self.working_tokens(session))
                .saturating_sub(CONTEXT_RESERVE);
            let max_tokens = self
                .max_tokens
                .map(|m| (m as usize).min(room).max(MIN_OUTPUT_TOKENS) as u32);

            // Ask, and if the server says the request cannot fit, believe *its*
            // numbers rather than our estimate and try once more. Our estimate
            // counts message characters; it cannot see the system prompt, the
            // tool schemas or loaded skills, so on a resumed session it reads
            // far under the truth and the clamp lets a doomed request through.
            let mut attempt_tokens = max_tokens;
            // Shrinking output answers "you asked for too much output". It
            // answers nothing about a prompt that is itself too big, and this
            // server reports a *lower bound* ("at least N input tokens") that
            // grows by exactly as much as we give back — so shrinking in a loop
            // chases its own tail. One shrink, then compact, then stop.
            let mut shrunk = false;
            let mut compacted_here = false;
            let completion = loop {
                request_parts.breakdown.tool_schema_tokens =
                    tokens_u32(estimate_tool_schema_tokens(&tools));
                let req = ChatRequest {
                    model: active.model.clone(),
                    messages: request_parts.messages.clone(),
                    tools: tools.clone(),
                    context_breakdown: Some(request_parts.breakdown),
                    temperature: active.temperature,
                    top_p: active.top_p,
                    top_k: active.top_k,
                    max_tokens: attempt_tokens,
                    thinking: self.thinking.get(),
                    sort: self.route.lock().unwrap().clone(),
                };
                let result = self.call_model(session, req, cancel, active).await;
                let Err(e) = result else {
                    break result;
                };
                let Some((limit, prompt)) = parse_context_error(&e.to_string()) else {
                    break Err(e);
                };
                // The server just told us the real prompt size. Remember it, so
                // compaction and the clamp stop guessing for the rest of the run.
                self.last_prompt_tokens
                    .store(prompt as u32, Ordering::Relaxed);
                // Leave the same slack the clamp uses, not a token-thin fit.
                // A 64-token margin against a prompt that grows by ~65 per step
                // re-tripped on the very next request, forever: every step paid
                // for a failed call to buy one step of progress.
                let room = limit.saturating_sub(prompt).saturating_sub(CONTEXT_RESERVE);
                let can_shrink = !shrunk
                    && room >= MIN_OUTPUT_TOKENS
                    && attempt_tokens.is_none_or(|t| (t as usize) > room);
                if !can_shrink {
                    // The prompt is the problem. Compaction is the only lever
                    // left, so pull it here rather than failing the turn and
                    // making the user hit continue.
                    if compacted_here {
                        break Err(e);
                    }
                    compacted_here = true;
                    if let Err(ce) = self.compact(session).await {
                        self.emit(
                            session,
                            Event::Error {
                                message: format!("compaction failed: {ce}"),
                            },
                        );
                        break Err(e);
                    }
                    request_parts = request_messages(
                        system_prompt,
                        pairing,
                        &self.tool_ctx,
                        memory_context,
                        session,
                        vision,
                    );
                    let room = active
                        .context_limit
                        .saturating_sub(self.working_tokens(session))
                        .saturating_sub(CONTEXT_RESERVE);
                    attempt_tokens = self
                        .max_tokens
                        .map(|m| (m as usize).min(room).max(MIN_OUTPUT_TOKENS) as u32);
                    shrunk = false;
                    continue;
                }
                shrunk = true;
                // Say it once per turn. It is a self-healing adjustment, and
                // sixteen near-identical lines pushed the actual work off the
                // screen. Every occurrence still goes to the session, so
                // `/history` has the full picture.
                let notice = Event::Warning {
                    message: format!(
                        "request would not fit ({prompt} prompt + {} output > {limit}); \
                         retrying with {room} output tokens",
                        attempt_tokens.unwrap_or(0)
                    ),
                };
                if fit_warned {
                    let _ = session.append_event(&notice);
                } else {
                    fit_warned = true;
                    self.emit(session, notice);
                }
                attempt_tokens = Some(room as u32);
            };

            let completion = match completion {
                Ok(c) => c,
                Err(e) => {
                    self.emit(
                        session,
                        Event::Error {
                            message: e.to_string(),
                        },
                    );
                    return Err(e);
                }
            };

            self.last_prompt_tokens
                .store(completion.usage.prompt_tokens, Ordering::Relaxed);
            *spent = spent.saturating_add(completion.usage.completion_tokens);
            self.emit(
                session,
                Event::Usage {
                    prompt_tokens: completion.usage.prompt_tokens,
                    completion_tokens: completion.usage.completion_tokens,
                    total_tokens: completion.usage.total_tokens,
                    reasoning_tokens: completion.usage.reasoning_tokens,
                    finish_reason: completion.finish_reason.clone(),
                },
            );
            // Checked after the reply is banked, not before the call: stopping
            // with the tokens spent and the answer thrown away would be the
            // worst of both. The turn ends at the next step boundary instead.
            if let Some(budget) = self.token_budget
                && *spent >= budget
            {
                return Ok(IdleReason::Budget(*spent));
            }

            // A tool call whose arguments were cut off (hit the output-token
            // limit) is invalid JSON. It must NOT be stored verbatim: re-sending
            // that history makes the provider reject the whole request (HTTP
            // 400). Store a sanitized copy and feed a clear error back so the
            // model retries with a smaller call.
            let truncated = completion.finish_reason.as_deref() == Some("length");
            let mut stored_calls = completion.tool_calls.clone();
            for c in &mut stored_calls {
                if serde_json::from_str::<serde_json::Value>(&c.arguments).is_err() {
                    c.arguments = "{}".to_string();
                }
            }
            let assistant = Message::assistant(completion.content.clone(), stored_calls)
                .with_trace(
                    completion.reasoning.clone(),
                    completion.finish_reason.clone(),
                    Some(active.model.clone()),
                );
            session.append_message(assistant)?;

            if let Some(text) = &completion.content
                && !text.is_empty()
            {
                self.bus
                    .emit(Event::AssistantMessage { text: text.clone() });
                *final_text = text.clone();
            }

            if completion.tool_calls.is_empty() {
                // Nothing at all came back: no text, no calls. A thinking model
                // can spend its entire output budget deliberating and never
                // reach an answer, which arrives here looking exactly like a
                // finished turn. Scoring that as ModelDone ends the turn with an
                // empty reply and no clue why — the failure that made a chapter
                // review report "done" after 60 seconds of visible thinking.
                let said_nothing = completion
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty();
                if said_nothing {
                    empty_completions += 1;
                    if empty_completions > MAX_EMPTY_COMPLETIONS {
                        return Ok(IdleReason::Stuck(if truncated {
                            "the model spent its whole output budget reasoning and never \
                             answered — raise max-tokens, or run with --fast / /fast"
                                .to_string()
                        } else {
                            "the model returned an empty response".to_string()
                        }));
                    }
                    let nudge = if truncated {
                        "Your last response hit the output-token limit while still reasoning, \
                         so nothing came back. Skip further deliberation: make the next tool \
                         call, or give your answer directly, right now."
                    } else {
                        "Your last response was empty. Make a tool call or give your answer."
                    };
                    self.emit(
                        session,
                        Event::Nudge {
                            reason: nudge.to_string(),
                        },
                    );
                    session.append_message(Message::user(nudge))?;
                    continue;
                }
                return Ok(IdleReason::ModelDone);
            }

            // Stuck detection: escalate if the model repeats an identical call.
            for call in &completion.tool_calls {
                let sig = format!("{}::{}", call.name, call.arguments);
                let count = call_counts.entry(sig).or_insert(0);
                *count += 1;
                if *count >= self.stuck_threshold + 2 {
                    return Ok(IdleReason::Stuck(format!(
                        "repeated `{}` {} times with identical arguments",
                        call.name, count
                    )));
                }
            }

            // Execute tool calls and feed results back.
            let mut blocked: Option<String> = None;
            // Images a tool returned (`read` on a photo). A tool result is text
            // on the wire, so they follow the step's results as one message.
            let mut step_images: Vec<crate::image::Image> = Vec::new();
            let mut checkpoint_intervened = false;
            for call in &completion.tool_calls {
                self.emit(
                    session,
                    Event::ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    },
                );
                if checkpoint_intervened || cancel.is_cancelled() {
                    let output = if cancel.is_cancelled() {
                        "Not executed: the turn was cancelled."
                    } else {
                        "Not executed: a pairing checkpoint intervened. Reconsider this \
                         operation using the user's answer before requesting it again."
                    };
                    self.emit(
                        session,
                        Event::ToolResult {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            ok: false,
                            elapsed_ms: None,
                            output: output.to_string(),
                        },
                    );
                    session.append_message(Message::tool_result(&call.id, &call.name, output))?;
                    continue;
                }
                // A checkpoint is addressed to the *user*, not to the model, so
                // it gets its own event rather than living inside a tool result
                // the front end renders as machinery. Emitted here rather than
                // from the tool because the session write needs the lock the
                // agent is holding.
                if call.name == "checkpoint"
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                {
                    let field = |k: &str| {
                        v.get(k)
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    // Blocking asks are emitted by the dialogue after tool validation.
                    checkpoint_intervened = field("kind") == "ask";
                    if !checkpoint_intervened {
                        self.emit(
                            session,
                            Event::Checkpoint {
                                kind: field("kind"),
                                subject: field("subject"),
                                detail: field("detail"),
                            },
                        );
                    }
                }

                let (ok, fatal, raw, elapsed_ms) =
                    match serde_json::from_str::<serde_json::Value>(&call.arguments) {
                        Ok(v) => {
                            let started = std::time::Instant::now();
                            let o = self
                                .run_tool_recorded(
                                    session,
                                    &call.name,
                                    v,
                                    &tool_ctx,
                                    tools.iter().find(|def| def.name == call.name),
                                )
                                .await;
                            step_images.extend(o.images);
                            (
                                !o.is_error,
                                o.fatal,
                                o.content,
                                Some(started.elapsed().as_millis() as u64),
                            )
                        }
                        Err(e) => {
                            let hint = if truncated {
                                " — the response was cut off by the output-token limit; make the \
                             call smaller (e.g. write the file in parts)"
                            } else {
                                ""
                            };
                            (
                                false,
                                false,
                                format!("invalid JSON arguments for `{}`: {e}{hint}", call.name),
                                None,
                            )
                        }
                    };
                if ok && counts_as_progress(&call.name, &call.arguments, &tool_ctx) {
                    edits.fetch_add(1, Ordering::Relaxed);
                }
                let content = cap_tool_output(raw);

                self.emit(
                    session,
                    Event::ToolResult {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        ok,
                        output: content.clone(),
                        elapsed_ms,
                    },
                );
                session.append_message(Message::tool_result(
                    &call.id,
                    &call.name,
                    content.clone(),
                ))?;

                // A refused destructive command hard-stops the turn immediately.
                if fatal {
                    blocked = Some(content);
                    break;
                }
            }
            if !step_images.is_empty() && blocked.is_none() {
                let names: Vec<&str> = step_images.iter().map(|i| i.name.as_str()).collect();
                session.append_message(
                    Message::user(format!("The image(s) you opened: {}.", names.join(", ")))
                        .with_images(step_images),
                )?;
            }
            if cancel.is_cancelled() {
                return Ok(IdleReason::Aborted);
            }
            if let Some(reason) = blocked {
                self.emit(
                    session,
                    Event::Error {
                        message: reason.clone(),
                    },
                );
                return Ok(IdleReason::Blocked(reason));
            }

            // Nudge once when a call first hits the stuck threshold.
            for call in &completion.tool_calls {
                let sig = format!("{}::{}", call.name, call.arguments);
                if call_counts.get(&sig).copied().unwrap_or(0) >= self.stuck_threshold
                    && !nudged.contains(&sig)
                {
                    nudged.insert(sig);
                    let reason = format!(
                        "You've made the same `{}` call repeatedly without new information. \
                         Step back and try a different approach.",
                        call.name
                    );
                    self.emit(
                        session,
                        Event::Nudge {
                            reason: reason.clone(),
                        },
                    );
                    session.append_message(Message::user(reason))?;
                }
            }
        }

        Ok(IdleReason::MaxSteps)
    }

    /// What the next request will actually cost in prompt tokens: the provider's
    /// count for the last one, falling back to a rough estimate before any
    /// completion has landed.
    fn working_tokens(&self, session: &Session) -> usize {
        let reported = self.last_prompt_tokens.load(Ordering::Relaxed) as usize;
        reported.max(estimate_tokens(session.messages()))
    }

    /// Put a question to the user *from the harness*, and feed their answer back
    /// to the model as a directive.
    ///
    /// The model deciding when to checkpoint does not work: given the tool and
    /// told plainly when to use it, a 27B made twenty edits across fifty steps
    /// and never called it once. Judging "was that worth interrupting a human
    /// for" competes with the task, and the task wins.
    ///
    /// So the harness raises it, at the two points where it *already knows*
    /// something is wrong and needs no judgement to see it. The model cannot
    /// decline, forget, or be too busy.
    ///
    /// Returns the answer, or `None` when nobody is there or they skipped —
    /// which must carry on exactly as before. A checkpoint is pedagogy; an eval
    /// run has nobody to teach and still has to do the work.
    async fn harness_checkpoint(
        &self,
        session: &mut Session,
        cancel: &CancellationToken,
        subject: &str,
        question: &str,
    ) -> Option<String> {
        if !self.pairing_on() {
            return None;
        }

        // Show the work, not a summary of it. The first checkpoint to fire in
        // anger offered exactly `the model returned an empty response` and
        // nothing else, so the user had to go read the transcript before they
        // could say anything useful — and the thing they needed was a
        // `<tool_call>` block sitting in the model's reasoning. A checkpoint
        // that asks for help while withholding the evidence is asking the user
        // to do the harness's work.
        //
        // Evidence first, question last. The TUI shows the bottom of the
        // transcript above the input box, and with the question on top a long
        // tool dump pushed it off screen: the user saw only `bash` output and
        // answered "what is the question you are asking?".
        let evidence = recent_evidence(session);
        let detail = if evidence.is_empty() {
            question.to_string()
        } else {
            format!("What just happened:\n\n{evidence}\n\n{question}")
        };

        self.checkpoint_dialogue(session, cancel, subject, detail)
            .await
    }

    /// Both model and harness checkpoints wait through questions before proceeding.
    async fn checkpoint_dialogue(
        &self,
        session: &mut Session,
        cancel: &CancellationToken,
        subject: &str,
        mut detail: String,
    ) -> Option<String> {
        for _ in 0..MAX_CHECKPOINT_ROUNDS {
            self.emit(
                session,
                Event::Checkpoint {
                    kind: "ask".to_string(),
                    subject: subject.to_string(),
                    detail: detail.clone(),
                },
            );
            // Follow-up questions belong to this checkpoint, not new tool calls.
            // The dialogue has its own bound; notes cannot crowd it out.
            let answer = tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                answer = self.tool_ctx.asker.ask_text(subject, &detail) => answer,
            };
            let answer = answer.filter(|a| !a.trim().is_empty())?;
            self.emit(
                session,
                Event::Checkpoint {
                    kind: "answered".to_string(),
                    subject: subject.to_string(),
                    detail: answer.clone(),
                },
            );

            // A directive is what the caller wants: it gets appended to the
            // conversation as something to follow.
            if !is_question(&answer) {
                return Some(answer);
            }

            // A question is not. Every caller wraps this answer in "the user
            // says … follow that", so "what seems to be the issue?" used to be
            // handed to the model as an order — and it spent the single
            // intervention the turn allows doing it. Answer it here instead,
            // out of band, and come back round. Nothing is appended to the
            // conversation and `offered_a_way_in` is untouched, because nothing
            // was decided yet.
            let prompt = format!("{detail}\n\nThe user asks: {answer}");
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                response = self.ask(
                    "You are a coding agent that has stopped mid-task to ask the user for \
                     help. The user has asked you a question instead of giving you an \
                     instruction. Answer it directly from the evidence, in at most four \
                     sentences. Do not propose a plan and do not start working — the user \
                     is deciding what you should do next.",
                    &prompt,
                    400,
                ) => response,
            };
            let reply = match response {
                Ok(t) => t.trim().to_string(),
                // A failed side call must not eat the checkpoint. Say so and
                // ask again; the user can still give an instruction.
                Err(e) => format!("(could not answer that: {e})"),
            };
            self.emit(
                session,
                Event::Checkpoint {
                    kind: "note".to_string(),
                    subject: subject.to_string(),
                    detail: reply.clone(),
                },
            );
            detail = format!(
                "{reply}\n\nSo — what should it do differently? \
                 (Enter to answer; an empty answer or Esc skips this checkpoint.)"
            );
        }
        self.emit(
            session,
            Event::Warning {
                message: "Pairing discussion limit reached without a decision; stopping the turn."
                    .to_string(),
            },
        );
        cancel.cancel();
        None
    }

    /// Tool schemas for a request. `checkpoint` is dropped unless pairing is
    /// on — not advertising it is what makes `/pair off` free rather than
    /// merely polite.
    pub fn advertised_tools(&self) -> Vec<crate::llm::ToolDef> {
        self.tools_for_pairing(self.pairing_on())
    }

    fn tools_for_pairing(&self, pairing: bool) -> Vec<crate::llm::ToolDef> {
        let ctx = self.current_tool_context();
        let mut defs = self.registry.defs_for(&ctx);
        if !pairing {
            defs.retain(|d| d.name != "checkpoint");
        }
        defs
    }

    fn current_tool_context(&self) -> ToolContext {
        let mut ctx = self.tool_ctx.clone();
        if let Some(path) = self.accounting_path.lock().unwrap().as_ref()
            && let Some(id) = Session::id_from_path(path)
        {
            ctx.session_id = id.to_string();
            ctx.mcp_session_path = Some(path.clone());
        }
        ctx
    }

    /// Inspect cached MCP state without activating tools or contacting servers.
    pub fn mcp_browser(&self) -> Vec<crate::mcp::BrowserItem> {
        self.registry.mcp_browser(&self.current_tool_context())
    }

    /// End session-owned MCP processes while recording their shutdown.
    pub async fn close_mcp(&self, session: &mut Session) {
        let _ = self
            .mcp_command(
                session,
                serde_json::json!({"action":"disconnect"}),
                CancellationToken::new(),
            )
            .await;
    }

    /// Frontend controls use the same approval and recorded execution path.
    pub async fn mcp_command(
        &self,
        session: &mut Session,
        args: serde_json::Value,
        cancel: CancellationToken,
    ) -> crate::tools::ToolOutput {
        let mut ctx = self.current_tool_context();
        ctx.session_id = session.id.clone();
        ctx.mcp_session_path = Some(session.path().to_path_buf());
        ctx.cancel = cancel;
        self.run_tool_recorded(session, "mcp", args, &ctx, None)
            .await
    }

    async fn run_tool_recorded(
        &self,
        session: &mut Session,
        name: &str,
        args: serde_json::Value,
        ctx: &ToolContext,
        advertised: Option<&crate::llm::ToolDef>,
    ) -> crate::tools::ToolOutput {
        if name == "checkpoint" && advertised.is_none() {
            return crate::tools::ToolOutput::error(
                "Pairing was off for this request; checkpoint is unavailable.",
            );
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut ctx = ctx.clone();
        ctx.mcp_events = Some(tx);
        let (asker, mut questions) = crate::tools::approval::ChannelAsker::new();
        if name == "checkpoint" {
            ctx.asker = Arc::new(asker);
        }
        let run = self.registry.run_snapshot(name, args, &ctx, advertised);
        tokio::pin!(run);
        let out = loop {
            tokio::select! {
                event = rx.recv() => if let Some(event) = event { self.emit(session, event); },
                Some(question) = questions.recv(), if name == "checkpoint" => {
                    let answer = self.checkpoint_dialogue(
                        session, &ctx.cancel, &question.subject, question.question.clone(),
                    ).await;
                    if ctx.cancel.is_cancelled() {
                        break crate::tools::ToolOutput::error("Pairing discussion stopped without a decision.");
                    }
                    question.answer(answer);
                }
                out = &mut run => break out,
            }
        };
        while let Ok(event) = rx.try_recv() {
            self.emit(session, event);
        }
        out
    }

    /// One model call: forwards stream events to the bus and brackets it with
    /// the in-flight markers the supervisor reads.
    async fn call_model(
        &self,
        session: &mut Session,
        req: ChatRequest,
        cancel: &CancellationToken,
        active: &ActiveModel,
    ) -> Result<crate::llm::Completion> {
        for attempt in 0..TRANSPORT_ATTEMPTS {
            let (tx, mut rx) = mpsc::channel::<StreamEvent>(256);
            let bus = self.bus.clone();
            // Whether anything reached the screen. A retry after that has to
            // take it back down first (`StreamDiscarded`).
            let streamed = Arc::new(AtomicBool::new(false));
            let saw_output = streamed.clone();
            let first_output_ms = Arc::new(AtomicU64::new(0));
            let first_output_seen = first_output_ms.clone();
            let started = Instant::now();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    match ev {
                        StreamEvent::TextDelta(t) => {
                            saw_output.store(true, Ordering::Relaxed);
                            record_first_output(&first_output_seen, started);
                            bus.emit(Event::MessageDelta { text: t });
                        }
                        StreamEvent::ReasoningDelta(t) => {
                            saw_output.store(true, Ordering::Relaxed);
                            record_first_output(&first_output_seen, started);
                            bus.emit(Event::Thinking { text: t });
                        }
                        StreamEvent::ToolCallStarted { .. }
                        | StreamEvent::ToolCallArgsDelta { .. } => {
                            saw_output.store(true, Ordering::Relaxed);
                            record_first_output(&first_output_seen, started);
                        }
                        StreamEvent::Warning(message) => bus.emit(Event::Warning { message }),
                        _ => {}
                    }
                }
            });

            self.emit(session, Event::ModelCallStarted);
            let completion = active.client.stream(req.clone(), tx, cancel.clone()).await;
            let _ = forwarder.await;
            let total_ms = (started.elapsed().as_millis() as u64).max(1);
            self.emit(session, Event::ModelCallFinished);

            let err = match completion {
                Ok(c) => {
                    let metrics = model_metrics(
                        active,
                        &c.usage,
                        req.context_breakdown,
                        total_ms,
                        first_output_ms.load(Ordering::Relaxed),
                    );
                    self.emit(session, metrics);
                    // Said here, through `emit`, so it reaches the session file
                    // as well as the screen. The client cannot do this: the
                    // stream sink goes to the display and nothing else, so the
                    // first fan-out to lean on the rescue left no record of any
                    // of it.
                    if let Some(note) = &c.rescued {
                        let n = self
                            .rescued_calls
                            .fetch_add(c.tool_calls.len(), Ordering::Relaxed)
                            + c.tool_calls.len();
                        // The first one explains itself; after that the running
                        // count is the useful part, and twenty paragraphs is
                        // not.
                        let message = if n == c.tool_calls.len() {
                            note.clone()
                        } else {
                            // Says "recovered" and "ran normally" on purpose. This
                            // rides the warning channel, so it renders behind a `⚠`
                            // immediately above the call it rescued — which read as
                            // "something is wrong with this call" when it is the
                            // opposite. The call succeeded; the model's formatting
                            // is what slipped.
                            let k = c.tool_calls.len();
                            format!(
                                "recovered {k} more tool call{} the model wrote as text \
                                 — {} ran normally ({n} this turn)",
                                if k == 1 { "" } else { "s" },
                                if k == 1 { "it" } else { "they" },
                            )
                        };
                        self.emit(session, Event::Warning { message });
                    }
                    return Ok(c);
                }
                Err(e) => e,
            };

            let last = attempt + 1 >= TRANSPORT_ATTEMPTS;
            if last || cancel.is_cancelled() || !crate::llm::is_transient(&err) {
                return Err(err);
            }
            // A drop mid-reply used to be final, so the answer would not print
            // twice — and a laptop that slept mid-stream ended the turn. The
            // partial reply was never saved, so asking again is safe; only the
            // screen needs taking back.
            if streamed.load(Ordering::Relaxed) {
                self.emit(session, Event::StreamDiscarded);
            }

            // An ssh tunnel that drops after an idle stretch, a server still
            // loading, a 429, a laptop waking up: none of these mean the turn
            // is over. Backing off and asking again is what a person would do.
            let wait = Duration::from_secs(2u64.pow(attempt as u32 + 1));
            self.emit(
                session,
                Event::Warning {
                    message: format!(
                        "model call failed ({}); retrying in {}s",
                        truncate_error(&err),
                        wait.as_secs()
                    ),
                },
            );
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = cancel.cancelled() => return Err(err),
            }
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// One-shot helper completion: no tools or streamed text. Usage is recorded
    /// in the originating session and broadcast for accounting. Used for the harness's own side calls
    /// (compaction, fan-out planning, memory extraction), not for user turns.
    ///
    /// Thinking is forced OFF regardless of the session's setting. These calls
    /// are format-following, not reasoning, and they run on budgets of 512-2048
    /// tokens — a session-level reasoning budget larger than that ceiling makes
    /// the call structurally impossible to satisfy, and it comes back empty
    /// every time. That is how memory extraction silently produced nothing.
    pub async fn ask(&self, system: &str, user: &str, max_tokens: u32) -> Result<String> {
        self.ask_on(self.current(), system, user, max_tokens, Thinking::Off)
            .await
    }

    /// `ask`, on a model other than the session's: the reviewer runs on the
    /// worker model when one is configured.
    async fn ask_on(
        &self,
        active: ActiveModel,
        system: &str,
        user: &str,
        max_tokens: u32,
        thinking: Thinking,
    ) -> Result<String> {
        let req = ChatRequest {
            model: active.model.clone(),
            messages: vec![Message::system(system), Message::user(user)],
            tools: vec![],
            context_breakdown: None,
            temperature: Some(0.2),
            top_p: active.top_p,
            top_k: active.top_k,
            max_tokens: Some(max_tokens),
            thinking: Some(thinking),
            sort: self.route.lock().unwrap().clone(),
        };
        let path = self.accounting_path.lock().unwrap().clone();
        let started = Instant::now();
        let first_output = Arc::new(AtomicU64::new(0));
        let seen = first_output.clone();
        // Helpers contribute spend without streaming their text into the UI.
        let (tx, mut rx) = mpsc::channel::<StreamEvent>(64);
        let drain = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if matches!(
                    event,
                    StreamEvent::TextDelta(_) | StreamEvent::ReasoningDelta(_)
                ) {
                    record_first_output(&seen, started);
                }
            }
        });
        let completion = active
            .client
            .stream(req, tx, CancellationToken::new())
            .await;
        let _ = drain.await;
        let completion = completion?;
        let mut event = model_metrics(
            &active,
            &completion.usage,
            None,
            (started.elapsed().as_millis() as u64).max(1),
            first_output.load(Ordering::Relaxed),
        );
        if let Event::ModelMetrics { purpose, .. } = &mut event {
            *purpose = "helper".into();
        }
        if let Some(path) = path {
            // No conversation lock: helpers can run while the agent owns it.
            if let Ok(mut writer) = Session::event_writer(&path) {
                self.emit(&mut writer, event);
            }
        }
        let text = completion.content.unwrap_or_default();
        if text.trim().is_empty() {
            // Empty is never a useful answer to a helper call, and silently
            // returning it makes the caller blame its own parsing. The usual
            // cause is a thinking model spending the whole budget before it
            // starts answering.
            anyhow::bail!(
                "model returned no content (max_tokens may have been consumed by reasoning \
                 — try --fast or a larger budget)"
            );
        }
        Ok(text)
    }

    /// Summarize old turns into a single note and keep the recent turns
    /// verbatim, shrinking the working context. The full transcript stays in the
    /// session JSONL. Public so `/compact` can force it.
    pub async fn compact(&self, session: &mut Session) -> Result<()> {
        self.set_session_path(session.path().to_path_buf());
        let active = self.current();
        // Gather what we need, then drop the borrow before the await.
        let (before, tokens_before, split, transcript) = {
            let msgs = session.messages();
            // Keep roughly a third of the window verbatim: enough to continue
            // from, little enough that the next few steps fit.
            // The keep budget must be in the same units as what compaction_split
            // measures: estimated message tokens. The trigger runs on the
            // provider's count, which also covers the system prompt, tool
            // schemas, pinned skills, and everything the ~4-chars/token guess
            // undercounts. On a real session that overhead was 13k of a 25k
            // prompt — so "keep a third of the window" in estimate units kept
            // nearly the whole real prompt, and compaction fired every step
            // freeing ~9% each time. Subtract the measured overhead first.
            let overhead = self
                .working_tokens(session)
                .saturating_sub(estimate_tokens(session.messages()));
            let keep = (active.context_limit / 3)
                .saturating_sub(overhead)
                .max(1_024);
            let split = compaction_split(msgs, self.keep_recent_turns, keep);
            if split == 0 {
                return Ok(()); // nothing old enough to summarize
            }
            (
                msgs.len(),
                estimate_tokens(msgs),
                split,
                render_transcript(&msgs[..split]),
            )
        };

        // Ask for a *document*, with required headings, not for a summary.
        //
        // The old prompt asked politely for "concise notes" and named the right
        // contents. A 27B answered it conversationally: measured summaries of
        // 101 and 99 characters, both of the form "Let me look at the REPL's
        // handle_command next" — its next intention, not what it had learned.
        // Every file and line number it had gathered was traded for a sentence
        // about what it planned to do, and then it re-read all of it. That is
        // the whole re-reading problem, and it was compaction causing it.
        //
        // `plan_fanout` learned this already: "'No preamble' is a request a
        // weak model ignores... A required prefix makes the shape checkable
        // instead of hoped for." Same trick, applied here at last.
        //
        // Headings in order of what is hardest to rebuild. Locations came
        // second and was told to list every file, so it ate the budget: all ten
        // summaries in two long POS sessions were cut off mid-sentence, none
        // reached Unfinished and four never reached Established. The agent lost
        // what was left to do after every compaction. Locations can be re-read
        // from disk; it goes last and is bounded, so a cut costs the cheapest part.
        let sys = COMPACTION_PROMPT;
        let summary = self
            .ask(sys, &transcript, summary_budget(active.context_limit))
            .await?;

        // A summary that is not one is worse than not compacting. Trading the
        // whole working context for a sentence loses every location the model
        // was working from, and it re-reads the files to get them back — which
        // costs more than the compaction saved. Keeping the history and meeting
        // the real context wall is the better failure: the wall is loud.
        if let Some(why) = unusable_summary(&summary) {
            self.emit(
                session,
                Event::Warning {
                    message: format!(
                        "skipped compaction: the summarizer {why}. Keeping the history instead \
                     — a bad summary costs more than it saves."
                    ),
                },
            );
            return Ok(());
        }

        session.compact(&summary, split)?;
        // The provider's last prompt count described a context that no longer
        // exists. Keeping it made the clamp reserve room for messages we just
        // deleted, and kept re-triggering compaction on a session already cut.
        self.last_prompt_tokens.store(0, Ordering::Relaxed);
        let after = session.messages().len();
        let tokens_after = estimate_tokens(session.messages());
        self.emit(
            session,
            Event::Compaction {
                messages_before: before,
                messages_after: after,
                tokens_before,
                tokens_after,
            },
        );
        // A compaction that frees nothing is a failure wearing a success
        // message. Say so, rather than letting the next request hit a 400 with
        // "compacted" the last thing on screen.
        if tokens_after * 10 > tokens_before * 9 {
            self.emit(
                session,
                Event::Warning {
                    message: format!(
                        "compaction freed almost nothing (~{tokens_before} → ~{tokens_after} \
                     tokens); a single message may be larger than the window"
                    ),
                },
            );
        }
        Ok(())
    }
}

/// Room for the reviewer's reasoning on top of its answer. An unbounded level
/// gets a generous fixed room rather than the whole window.
fn review_budget(thinking: Thinking) -> u32 {
    match thinking {
        Thinking::Off => 0,
        Thinking::Budget(n) => n,
        Thinking::Effort(e) => e.budget_tokens().unwrap_or(16_384),
        Thinking::On => 8_192,
    }
}

fn model_metrics(
    active: &ActiveModel,
    usage: &crate::llm::Usage,
    context_breakdown: Option<ContextBreakdown>,
    total_ms: u64,
    first_output_ms: u64,
) -> Event {
    let first_output = (first_output_ms > 0).then_some(first_output_ms);
    let prompt_tokens_per_second = first_output
        .map(|ms| tokens_per_second(usage.prompt_tokens, ms))
        .unwrap_or(0.0);
    let completion_ms = first_output
        .map(|ms| total_ms.saturating_sub(ms).max(1))
        .unwrap_or(total_ms.max(1));
    let completion_tokens_per_second = tokens_per_second(usage.completion_tokens, completion_ms);
    Event::ModelMetrics {
        session_id: None,
        model: active.model_key.clone(),
        purpose: "agent".into(),
        cached_tokens: usage.cached_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        cost_usd: usage
            .reported
            .then(|| {
                active
                    .prices
                    .cost(usage.prompt_tokens as u64, usage.completion_tokens as u64)
            })
            .flatten(),
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        context_breakdown,
        total_ms,
        first_output_ms: first_output,
        prompt_tokens_per_second,
        completion_tokens_per_second,
    }
}

fn record_first_output(first_output_ms: &AtomicU64, started: Instant) {
    first_output_ms
        .compare_exchange(
            0,
            (started.elapsed().as_millis() as u64).max(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        )
        .ok();
}

fn tokens_per_second(tokens: u32, ms: u64) -> f64 {
    if tokens == 0 || ms == 0 {
        return 0.0;
    }
    tokens as f64 / (ms as f64 / 1000.0)
}

/// The system prompt plus any skills loaded this session.
///
/// Request assembly never silently evicts or reorders active skills.
struct RequestParts {
    messages: Vec<Message>,
    breakdown: ContextBreakdown,
}

struct SystemPromptParts {
    text: String,
    system_tokens: u32,
    loaded_skill_tokens: u32,
}

fn with_loaded_skills(system_prompt: &str, ctx: &ToolContext) -> SystemPromptParts {
    let loaded = ctx.loaded_skills.lock().unwrap();
    if loaded.is_empty() {
        return SystemPromptParts {
            text: system_prompt.to_string(),
            system_tokens: text_tokens(system_prompt),
            loaded_skill_tokens: 0,
        };
    }
    let used: usize = loaded.iter().map(|(_, text)| text.len()).sum();

    let mut skills = String::with_capacity(used + 48);
    skills.push_str("<SKILLS-LOADED>\n");
    for (_, text) in loaded.iter() {
        skills.push_str(text);
        skills.push_str("\n\n");
    }
    skills.push_str("</SKILLS-LOADED>\n");

    let mut out = String::with_capacity(system_prompt.len() + skills.len() + 2);
    out.push_str(system_prompt);
    out.push_str("\n\n");
    out.push_str(&skills);
    SystemPromptParts {
        text: out,
        system_tokens: text_tokens(system_prompt),
        loaded_skill_tokens: text_tokens(&skills),
    }
}

/// Images sent per request. Older ones become a one-line note: a photo costs
/// about a thousand tokens and would otherwise ride every request for the rest
/// of the session.
const IMAGES_PER_REQUEST: usize = 3;

/// Decide, per request, which images actually go out. Session history keeps
/// them all; this only shapes what the model is sent.
fn prepare_images(messages: &mut [Message], vision: bool) {
    let mut kept = 0usize;
    for m in messages.iter_mut().rev() {
        if m.images.is_empty() {
            continue;
        }
        let mut notes = Vec::new();
        m.images.retain(|img| {
            if !vision {
                notes.push(img.placeholder(
                    "not shown: this model is not set up for images (vision = true in its \
                     [models] block if it can see them)",
                ));
                false
            } else if kept < IMAGES_PER_REQUEST {
                kept += 1;
                true
            } else {
                notes.push(img.placeholder("shown earlier; `read` it again to look"));
                false
            }
        });
        if !notes.is_empty() {
            let text = m.content.get_or_insert_with(String::new);
            for note in notes {
                text.push('\n');
                text.push_str(&note);
            }
        }
    }
}

fn request_messages(
    system_prompt: &str,
    pairing: bool,
    ctx: &ToolContext,
    memory_context: Option<&MemoryContext>,
    session: &Session,
    vision: bool,
) -> RequestParts {
    let mut messages = Vec::with_capacity(session.messages().len() + 2);
    let mut breakdown = ContextBreakdown::default();
    // Skills are pinned above the compaction line. Their text is standing
    // instruction — the conventions the work has to follow — and treating it
    // as ordinary conversation meant compaction ate it and the model reloaded
    // the same pack again and again.
    let mut system = with_loaded_skills(system_prompt, ctx);
    if pairing {
        let guidance = format!("\n\n{}", crate::prompt::PAIRING_PREAMBLE);
        system.text.push_str(&guidance);
        system.system_tokens = system.system_tokens.saturating_add(text_tokens(&guidance));
    }
    breakdown.system_tokens = system.system_tokens;
    breakdown.loaded_skill_tokens = system.loaded_skill_tokens;
    messages.push(Message::system(system.text));
    // Turn memory is deliberately a separate dynamic prefix. Keep it out of
    // the system role: some chat templates, including Qwen under vLLM, require
    // any system message to be the first message.
    if let Some(memory) = memory_context
        && !memory.text.trim().is_empty()
    {
        breakdown.memory_tokens = text_tokens(&memory.text);
        messages.push(Message::user(memory.text.clone()));
    }
    let mut history = session.messages().to_vec();
    prepare_images(&mut history, vision);
    let latest_user = history
        .iter()
        .rposition(|m| matches!(m.role, crate::llm::Role::User));
    for (idx, message) in history.into_iter().enumerate() {
        let tokens = tokens_u32(message_tokens(&message));
        if Some(idx) == latest_user {
            breakdown.latest_user_tokens = breakdown.latest_user_tokens.saturating_add(tokens);
        } else {
            breakdown.history_tokens = breakdown.history_tokens.saturating_add(tokens);
        }
        messages.push(message);
    }
    RequestParts {
        messages,
        breakdown,
    }
}

/// The first line of an error chain, short enough for one notice.
fn truncate_error(err: &anyhow::Error) -> String {
    let text = err.to_string();
    let line = text.lines().next().unwrap_or("").trim().to_string();
    if line.chars().count() > 90 {
        format!("{}…", line.chars().take(89).collect::<String>())
    } else {
        line
    }
}

/// Compact at 75% of the context limit, leaving headroom for the reply.
/// Why a compaction summary should be thrown away, or `None` if it looks like
/// handover notes.
///
/// Deliberately crude. It is not judging quality — it is catching the one
/// observed failure, a model continuing the conversation instead of writing a
/// document, which is cheap to spot and expensive to accept.
fn unusable_summary(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        return Some("returned nothing".to_string());
    }
    // A weak backstop only. The headings below are the actual contract — a
    // conversational reply fails those regardless of length — and an absolute
    // character floor cannot know how much there was to summarize. This just
    // catches a truncated or one-word answer.
    const MIN_CHARS: usize = 120;
    if t.chars().count() < MIN_CHARS {
        return Some(format!(
            "returned {} characters, too little to be notes",
            t.chars().count()
        ));
    }
    // The observed shape: "Let me look at the REPL's handle_command next."
    let head = t.chars().take(40).collect::<String>().to_ascii_lowercase();
    for opener in [
        "let me",
        "i'll ",
        "i will",
        "now i",
        "sure",
        "okay",
        "here's what i",
    ] {
        if head.starts_with(opener) {
            return Some("answered conversationally instead of writing notes".to_string());
        }
    }
    // The headings are the checkable part of the contract. Goal and Unfinished
    // are required: they are what the agent cannot rebuild by reading files. The
    // old check accepted any one heading, which is exactly the shape of the ten
    // truncated POS summaries.
    for heading in ["## Goal", "## Unfinished"] {
        if !t.contains(heading) {
            return Some(format!("left out {heading}"));
        }
    }
    None
}

/// The handover-notes prompt; see `compact` for why the headings run in this order.
const COMPACTION_PROMPT: &str = "You are writing handover notes for an agent that is about to lose \
     this conversation. It keeps only what you write. The work may be code, writing or anything \
     else; describe it in its own terms.\n\n\
     Output ONLY the notes, under these four headings, exactly, in this order:\n\
     ## Goal\n## Unfinished\n## Established\n## Locations\n\n\
     Under Goal, the task in the user's terms and the working directory. Under Unfinished, the \
     next concrete steps, and anything tried that failed and why. Under Established, what is \
     already settled: facts verified, decisions made, the user's stated preferences, so nobody \
     revisits them. Under Locations, at most 15 lines, the files and the parts of them that \
     matter most, as `path:line — what is there` or `path § section — what is there`.\n\n\
     Write no preamble, no reasoning, and nothing about what you intend to do next. Do not \
     address the reader. This is a document, not a reply.";

/// Room for the handover notes: a tenth of the window or so, between 1,024 and
/// 3,072 tokens. A flat 1,024 cut all ten POS summaries off at ~830 tokens of
/// notes, mid-sentence; a 131k window can easily afford three times that, and
/// a 12k one keeps the old floor.
fn summary_budget(context_limit: usize) -> u32 {
    (context_limit / 12).clamp(1_024, 3_072) as u32
}

/// Keep a checkpoint question readable. The full failure output is already in
/// the directive the model gets; the person only needs enough to recognise it.
fn truncate_reason(r: &str) -> String {
    const MAX: usize = 600;
    if r.chars().count() <= MAX {
        return r.to_string();
    }
    let head: String = r.chars().take(MAX).collect();
    format!("{head}\n[…]")
}

#[derive(Default)]
struct ValidationFailureTracker {
    last_key: Option<String>,
    same_count: usize,
}

impl ValidationFailureTracker {
    fn record(&mut self, reason: &str) -> usize {
        let key = validation_failure_key(reason);
        if self.last_key.as_deref() == Some(key.as_str()) {
            self.same_count += 1;
        } else {
            self.last_key = Some(key);
            self.same_count = 1;
        }
        self.same_count
    }
}

/// Compare validation failures by their useful shape, not by volatile trivia.
/// Compiler and shell output often includes temp paths, line numbers, and
/// timing. Those are exactly the fields that change while the model edits near
/// the bug, so they make "same failure again" invisible if compared raw.
fn validation_failure_key(reason: &str) -> String {
    let mut key = String::new();
    for line in reason
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let normalized = normalize_validation_line(line);
        if normalized.starts_with("finished ") && normalized.contains(" in ") {
            continue;
        }
        if !key.is_empty() {
            key.push('\n');
        }
        key.push_str(&normalized);
    }
    if key.is_empty() {
        "<empty>".to_string()
    } else {
        key
    }
}

fn normalize_validation_line(line: &str) -> String {
    let chars: Vec<char> = line.to_ascii_lowercase().chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    let mut space = false;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            space = !out.is_empty();
            i += 1;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if c == '/' {
            out.push_str("<path>");
            i += 1;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            continue;
        }
        if c == ':' && chars.get(i + 1).is_some_and(|next| next.is_ascii_digit()) {
            out.push_str(":<n>");
            i += 2;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }
        if c.is_ascii_digit() && (out.ends_with("line ") || out.ends_with("line:")) {
            out.push_str("<n>");
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_string()
}

fn compaction_trigger(context_limit: usize) -> usize {
    context_limit * 3 / 4
}

/// Rough token estimate (~4 chars/token) over messages: content + tool-call
/// arguments. Good enough to decide when to compact.
fn estimate_tokens(messages: &[Message]) -> usize {
    messages.iter().map(message_tokens).sum()
}

fn estimate_tool_schema_tokens(tools: &[ToolDef]) -> usize {
    let mut chars = 0usize;
    for tool in tools {
        chars += tool.name.len();
        chars += tool.description.len();
        chars += tool.parameters.to_string().len();
    }
    chars / 4
}

fn text_tokens(text: &str) -> u32 {
    tokens_u32(text.len() / 4)
}

fn tokens_u32(tokens: usize) -> u32 {
    tokens.try_into().unwrap_or(u32::MAX)
}

/// Choose a split index so that everything from it onward is the last
/// `keep_turns` user-turns (a turn starts at a `User` message). Returns 0 when
/// there aren't more turns than we keep (nothing to compact). Splitting on turn
/// boundaries keeps assistant/tool-call/tool-result groups intact.
fn compaction_split(messages: &[Message], keep_turns: usize, keep_tokens: usize) -> usize {
    // Prefer a turn boundary, but only if cutting there actually helps. Keeping
    // the last N *turns* says nothing about size: with user messages clustered
    // early (nudges are user messages too), "keep 6 turns" chose index 1 and
    // compaction reported 33 -> 33 messages while the prompt stayed at 32k.
    if keep_turns > 0 {
        let user_indices: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m.role, crate::llm::Role::User))
            .map(|(i, _)| i)
            .collect();
        if user_indices.len() > keep_turns {
            let candidate = user_indices[user_indices.len() - keep_turns];
            let kept: usize = messages[candidate..].iter().map(message_tokens).sum();
            if keep_tokens == 0 || kept <= keep_tokens {
                return candidate;
            }
            // Otherwise fall through: the boundary is real but useless.
        }
    }

    // No turn boundary is available, which is the normal case for real work: one
    // instruction followed by a hundred tool results. Keeping the last N *user*
    // messages then means keeping everything, so compaction never fired and the
    // context grew until the server refused the request. Fall back to a token
    // budget and cut mid-turn.
    if keep_tokens == 0 {
        return 0;
    }
    let mut used = 0usize;
    let mut cut = messages.len();
    for (i, m) in messages.iter().enumerate().rev() {
        used += message_tokens(m);
        if used > keep_tokens {
            cut = i;
            break;
        }
    }
    if cut >= messages.len() {
        return 0; // everything fits; nothing to do
    }
    // Never start the kept slice at a tool result: it would be a `tool` message
    // with no assistant `tool_calls` before it, which providers reject outright.
    while cut < messages.len() && matches!(messages[cut].role, crate::llm::Role::Tool) {
        cut += 1;
    }
    // Keep at least one message, or there is nothing to continue from.
    if cut >= messages.len() { 0 } else { cut }
}

/// Rough token cost of one message, matching `estimate_tokens`.
fn message_tokens(m: &Message) -> usize {
    let mut chars = m.content.as_ref().map(|c| c.len()).unwrap_or(0);
    for tc in &m.tool_calls {
        chars += tc.name.len() + tc.arguments.len();
    }
    chars / 4 + m.images.iter().map(|i| i.est_tokens()).sum::<usize>()
}

/// Pull the real numbers out of a context-length rejection.
///
/// Returns `(context_limit, prompt_tokens)`. The server is the only party that
/// knows both — our own estimate counts message characters and cannot see the
/// system prompt, the tool schemas or loaded skills, so it reads well under the
/// truth on a resumed session.
fn parse_context_error(text: &str) -> Option<(usize, usize)> {
    let t = text.to_ascii_lowercase();
    if !t.contains("context length") && !t.contains("context_length") {
        return None;
    }
    // Anchor to the phrases rather than picking the biggest numbers: the message
    // also states "a total of at least 32769", which is larger than the window
    // and was being read as the window.
    let limit = number_after(&t, "context length is")?;
    let prompt = number_after(&t, "prompt contains at least")
        .or_else(|| number_after(&t, "prompt contains"))?;
    (prompt < limit).then_some((limit, prompt))
}

/// The first integer following `marker`.
fn number_after(text: &str, marker: &str) -> Option<usize> {
    let rest = &text[text.find(marker)? + marker.len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// Render messages as a plain transcript for the summarizer.
fn render_transcript(messages: &[Message]) -> String {
    use crate::llm::Role;
    let mut out = String::new();
    for m in messages {
        let role = match m.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        if let Some(c) = &m.content
            && !c.is_empty()
        {
            out.push_str(&format!("[{role}] {c}\n"));
        }
        for tc in &m.tool_calls {
            out.push_str(&format!("[{role} calls {}] {}\n", tc.name, tc.arguments));
        }
    }
    out
}

/// Truncate a tool result to the byte cap on a char boundary, with a notice.
fn cap_tool_output(s: String) -> String {
    if s.len() <= MAX_TOOL_RESULT_BYTES {
        return s;
    }
    let mut end = MAX_TOOL_RESULT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let shown = &s[..end];
    format!(
        "{shown}\n\n[output truncated: showed {end} of {} bytes — narrow the query or read a specific range]",
        s.len()
    )
}

/// Does this tool call move the work forward, for the step-limit check? A
/// successful write or edit inside the project. Scratch files in `/tmp` and
/// failed edits are not progress: a turn that extended itself on
/// `/tmp/filtertest` and `/tmp/run_test.sh` ran to 200 steps going in circles.
fn counts_as_progress(name: &str, arguments: &str, ctx: &ToolContext) -> bool {
    if !matches!(name, "write" | "edit") {
        return false;
    }
    let Some(path) = serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|v| v.get("path").and_then(|p| p.as_str()).map(str::to_string))
    else {
        return false;
    };
    let full = crate::tools::resolve_path(ctx, &path);
    !crate::tools::policy::path_escapes_cwd(&full, &ctx.cwd)
}

/// What the model was just doing, rendered for a human to read.
///
/// Six messages back is enough to cover an assistant reply, the calls it
/// made and what those returned, without pasting the turn back at the user.
fn recent_evidence(session: &Session) -> String {
    use crate::llm::Role;

    let msgs = session.messages();
    let start = msgs.len().saturating_sub(6);
    let mut lines: Vec<String> = Vec::new();
    for m in &msgs[start..] {
        match m.role {
            Role::Assistant => {
                match m.content.as_deref().filter(|t| !t.trim().is_empty()) {
                    Some(t) => lines.push(format!("it said: {}", excerpt(t, 600))),
                    // On the failure that prompted all this, `content` is
                    // empty and the words — including a tool call written
                    // in the wrong channel — are in `reasoning`. That is
                    // exactly the evidence, so it cannot be skipped just
                    // because reasoning is display-only.
                    None => {
                        if let Some(r) = m.reasoning.as_deref().filter(|r| !r.trim().is_empty()) {
                            lines.push(format!("it was thinking: {}", excerpt(r, 600)));
                        }
                    }
                }
                for c in &m.tool_calls {
                    lines.push(format!(
                        "it called `{}` with {}",
                        c.name,
                        excerpt(&c.arguments, 200)
                    ));
                }
            }
            Role::Tool => lines.push(format!(
                "`{}` returned: {}",
                m.name.as_deref().unwrap_or("that"),
                excerpt(m.content.as_deref().unwrap_or("(nothing)"), 300)
            )),
            // User messages here are mostly the harness's own nudges, and
            // repeating them tells the user only what the harness already
            // told them.
            Role::User | Role::System => {}
        }
    }
    lines.join("\n")
}

/// Is this answer a question rather than an instruction?
///
/// Deliberately the crudest possible test. Anything cleverer would
/// occasionally read a directive as a question and refuse to act on it,
/// which is a worse failure than answering a rhetorical one.
fn is_question(answer: &str) -> bool {
    answer.trim().ends_with('?')
}

/// Trim to `max` characters and say how much was left off, so the number is
/// visible rather than the cut being silent.
fn excerpt(s: &str, max: usize) -> String {
    let s = s.trim();
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}… ({n} characters in all)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Message;

    #[test]
    fn evidence_shows_the_reasoning_when_the_message_is_empty() {
        // The exact shape of the failure this was built for: `content` is
        // empty, the words are in `reasoning`, and the checkpoint used to
        // offer nothing but "the model returned an empty response" — sending
        // the user off to read the transcript to find the tool call sitting
        // right here.
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create_at(&dir.path().join("s.jsonl"), dir.path()).unwrap();
        session
            .append_message(Message::user("run the tests"))
            .unwrap();
        session
            .append_message(Message::assistant(None, vec![]).with_trace(
                Some("<tool_call><function=bash>…</function></tool_call>".to_string()),
                Some("stop".to_string()),
                Some("m".to_string()),
            ))
            .unwrap();

        let e = recent_evidence(&session);
        assert!(e.contains("it was thinking:"), "{e}");
        assert!(
            e.contains("<function=bash>"),
            "the block itself is shown: {e}"
        );
        assert!(
            !e.contains("run the tests"),
            "the user's own words are not evidence: {e}"
        );
    }

    #[test]
    fn evidence_shows_calls_and_what_they_returned() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create_at(&dir.path().join("s.jsonl"), dir.path()).unwrap();
        session
            .append_message(Message::assistant(
                Some("checking".into()),
                vec![crate::llm::ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"pytest"}"#.into(),
                }],
            ))
            .unwrap();
        session
            .append_message(Message::tool_result("c1", "bash", "pytest: not found"))
            .unwrap();

        let e = recent_evidence(&session);
        assert!(e.contains("it said: checking"), "{e}");
        assert!(
            e.contains("it called `bash`") && e.contains("pytest"),
            "{e}"
        );
        assert!(e.contains("`bash` returned: pytest: not found"), "{e}");
    }

    #[test]
    fn a_long_excerpt_says_how_much_was_cut() {
        let long = "x".repeat(900);
        let out = excerpt(&long, 600);
        assert!(out.ends_with("(900 characters in all)"), "{out}");
        assert!(out.starts_with(&"x".repeat(600)));
        // Short text is left exactly alone.
        assert_eq!(excerpt("  hi  ", 600), "hi");
    }

    #[test]
    fn a_trailing_question_mark_is_the_whole_test_for_a_question() {
        assert!(is_question("what seems to be the issue?"));
        assert!(is_question("why did that fail?\n"));
        assert!(!is_question("use a regex instead"));
        // A directive that happens to contain a question mark is still a
        // directive: reading it as a question would refuse to act on it,
        // which is the worse mistake of the two.
        assert!(!is_question(
            "is it the regex? if so, replace it with split()"
        ));
    }

    #[test]
    fn split_keeps_recent_turns_on_user_boundaries() {
        // 3 turns: user/assistant pairs.
        let msgs = vec![
            Message::user("t1"),
            Message::assistant(Some("a1".into()), vec![]),
            Message::user("t2"),
            Message::assistant(Some("a2".into()), vec![]),
            Message::user("t3"),
            Message::assistant(Some("a3".into()), vec![]),
        ];
        // A turn boundary is preferred when one exists: whole exchanges
        // summarise better than half of one. (0 token budget = boundaries only.)
        assert_eq!(compaction_split(&msgs, 1, 0), 4);
        assert_eq!(compaction_split(&msgs, 2, 0), 2);
        // More turns kept than exist, and no token budget → nothing to compact.
        assert_eq!(compaction_split(&msgs, 3, 0), 0);
        assert_eq!(compaction_split(&msgs, 9, 0), 0);
        // Tiny messages, generous budget → still nothing to do.
        assert_eq!(compaction_split(&msgs, 9, 10_000), 0);
    }

    #[test]
    fn a_useless_turn_boundary_falls_through_to_the_token_budget() {
        use crate::llm::{Role, ToolCall};
        // Nudges are user messages, so a long tool-driven run can hold plenty of
        // "turns" that all sit near the front. Keeping the last six of them
        // chose index 1: compaction reported 33 -> 33 messages, freed nothing,
        // and the next request hit the same 400.
        let mut msgs = vec![Message::user("write chapter 10")];
        for i in 0..7 {
            msgs.push(Message::user(format!("nudge {i}")));
        }
        for i in 0..10 {
            msgs.push(Message::assistant(
                None,
                vec![ToolCall {
                    id: format!("c{i}"),
                    name: "read".into(),
                    arguments: "{}".into(),
                }],
            ));
            msgs.push(Message::tool_result(
                format!("c{i}"),
                "read",
                "x".repeat(4_000),
            ));
        }

        let split = compaction_split(&msgs, 6, 2_000);
        let kept: usize = msgs[split..].iter().map(message_tokens).sum();
        assert!(
            kept <= 2_000,
            "a cut that keeps 10k tokens is not a compaction"
        );
        assert!(
            split > 2,
            "the early nudge boundary was taken anyway: {split}"
        );
        assert!(split < msgs.len(), "and something is left to continue from");
        assert!(
            !matches!(msgs[split].role, Role::Tool),
            "never resume on an orphaned tool result"
        );
    }

    #[test]
    fn a_token_budget_cuts_where_no_turn_boundary_exists() {
        use crate::llm::{Role, ToolCall};
        // One instruction, then tool traffic: the shape of real work, and the
        // shape that used to be uncompactable because keeping the last N user
        // messages kept everything.
        let mut msgs = vec![Message::user("write chapter 10")];
        for i in 0..10 {
            msgs.push(Message::assistant(
                None,
                vec![ToolCall {
                    id: format!("c{i}"),
                    name: "read".into(),
                    arguments: "{}".into(),
                }],
            ));
            msgs.push(Message::tool_result(
                format!("c{i}"),
                "read",
                "x".repeat(4_000),
            ));
        }

        assert_eq!(
            compaction_split(&msgs, 6, 0),
            0,
            "no boundary, no budget: nothing"
        );

        let split = compaction_split(&msgs, 6, 2_000);
        assert!(split > 0, "a token budget finds a cut where turns cannot");
        assert!(split < msgs.len(), "and keeps something to continue from");
        assert!(
            !matches!(msgs[split].role, Role::Tool),
            "never starts the kept slice at an orphaned tool result"
        );
    }
}

/// Drive the loop without a model.
///
/// The three checkpoint triggers are the harness's own judgement calls — fifty
/// steps with nothing written, going in circles, a check that failed twice —
/// and until now the only way to see one fire was to point a real model at a
/// task hard enough to provoke it. That cost 900-second runs to answer
/// questions about control flow, and answered them badly: the same afternoon
/// produced three confident diagnoses about which loop something fired in, all
/// wrong, each corrected by evidence that a test could have supplied in
/// milliseconds.
///
/// So: a client that returns a script, and an asker that records what it was
/// asked. Neither is a mock of a model's *judgement*, which would be worthless.
/// They pin down what the loop does with a given sequence of replies.
#[cfg(test)]
pub(crate) mod scripted {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use crate::llm::{ChatRequest, Completion, LlmClient, StreamEvent, ToolCall, Usage};
    use crate::tools::approval::Asker;

    /// Replies in order. The last one repeats once the script runs out, so a
    /// test that wants "the model keeps doing this" does not have to say it
    /// fifty times.
    pub struct ScriptedClient {
        replies: Mutex<Vec<Completion>>,
        pub calls: Arc<Mutex<usize>>,
    }

    impl ScriptedClient {
        pub fn new(replies: Vec<Completion>) -> Self {
            Self {
                replies: Mutex::new(replies),
                calls: Arc::new(Mutex::new(0)),
            }
        }

        /// Completion tokens each scripted reply claims to have cost. Non-zero
        /// so a budget can be reached: with zero, a turn spends nothing forever
        /// and the stuck detector fires first, which is a test of the wrong
        /// thing.
        pub const REPLY_TOKENS: u32 = 100;

        /// A reply that calls one tool.
        pub fn calling(name: &str, args: &str) -> Completion {
            Completion {
                content: None,
                reasoning: None,
                tool_calls: vec![ToolCall {
                    id: format!("c{name}"),
                    name: name.to_string(),
                    arguments: args.to_string(),
                }],
                usage: Usage {
                    reported: true,
                    completion_tokens: Self::REPLY_TOKENS,
                    ..Usage::default()
                },
                finish_reason: Some("tool_calls".to_string()),
                rescued: None,
            }
        }

        /// A reply that says it is finished.
        pub fn done(text: &str) -> Completion {
            Completion {
                content: Some(text.to_string()),
                reasoning: None,
                tool_calls: Vec::new(),
                usage: Usage {
                    reported: true,
                    completion_tokens: Self::REPLY_TOKENS,
                    ..Usage::default()
                },
                finish_reason: Some("stop".to_string()),
                rescued: None,
            }
        }
    }

    #[async_trait]
    impl LlmClient for ScriptedClient {
        async fn stream(
            &self,
            _req: ChatRequest,
            _sink: mpsc::Sender<StreamEvent>,
            _cancel: CancellationToken,
        ) -> anyhow::Result<Completion> {
            *self.calls.lock().unwrap() += 1;
            let mut r = self.replies.lock().unwrap();
            Ok(if r.len() > 1 {
                r.remove(0)
            } else {
                r[0].clone()
            })
        }
    }

    /// Records every checkpoint put to it and answers from a script. An empty
    /// script means nobody answered, which is the `--print` and eval case.
    pub struct RecordingAsker {
        pub asked: Arc<Mutex<Vec<(String, String)>>>,
        answers: Mutex<Vec<Option<String>>>,
    }

    impl RecordingAsker {
        pub fn new(answers: Vec<Option<String>>) -> Self {
            Self {
                asked: Arc::new(Mutex::new(Vec::new())),
                answers: Mutex::new(answers),
            }
        }
    }

    #[async_trait]
    impl Asker for RecordingAsker {
        async fn ask_text(&self, subject: &str, question: &str) -> Option<String> {
            self.asked
                .lock()
                .unwrap()
                .push((subject.to_string(), question.to_string()));
            let mut a = self.answers.lock().unwrap();
            if a.is_empty() { None } else { a.remove(0) }
        }
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    use super::scripted::{RecordingAsker, ScriptedClient};
    use super::*;
    use crate::event::EventBus;
    use crate::tools::{ToolContext, ToolRegistry};
    use crate::validation::Validator;

    /// A check that fails with the same reason forever. The two-failures
    /// checkpoint is the one worth pinning down, and it needs the check to
    /// keep failing rather than to be interesting.
    struct AlwaysFails(&'static str);

    #[async_trait]
    impl Validator for AlwaysFails {
        async fn validate(&self) -> Result<crate::validation::CheckOutput, String> {
            Err(self.0.to_string())
        }
        fn describe(&self) -> String {
            "check".to_string()
        }
    }

    struct FailsInOrder(Mutex<Vec<&'static str>>);

    #[async_trait]
    impl Validator for FailsInOrder {
        async fn validate(&self) -> Result<crate::validation::CheckOutput, String> {
            let mut failures = self.0.lock().unwrap();
            if failures.len() > 1 {
                Err(failures.remove(0).to_string())
            } else {
                Err(failures[0].to_string())
            }
        }
        fn describe(&self) -> String {
            "check".to_string()
        }
    }

    type AgentTestResult = (
        Agent,
        Arc<Mutex<Vec<(String, String)>>>,
        Session,
        tempfile::TempDir,
    );

    fn agent_with(
        replies: Vec<crate::llm::Completion>,
        answers: Vec<Option<String>>,
        max_steps: usize,
    ) -> AgentTestResult {
        let asker = Arc::new(RecordingAsker::new(answers));
        let asked = asker.asked.clone();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext {
            cwd: dir.path().to_path_buf(),
            asker,
            ..Default::default()
        };
        let session = Session::create_at(&dir.path().join("s.jsonl"), dir.path()).unwrap();
        let agent = Agent::new(
            Arc::new(ScriptedClient::new(replies)),
            Arc::new(ToolRegistry::new()),
            EventBus::new(),
            "test/model".to_string(),
            None,
            None,
            max_steps,
            2,
            3,
            128_000,
            8,
            ctx,
        )
        .with_pairing(true);
        (agent, asked, session, dir)
    }

    /// The trigger that matters most for pairing, and the one a real run hit at
    /// step 41 of a 49-step task: the check has failed twice, re-planning is
    /// not moving it, and a sentence from the user is worth more than another
    /// re-plan directive.
    #[tokio::test]
    async fn a_check_failing_twice_asks_the_user() {
        let (agent, asked, mut session, _d) = agent_with(
            vec![ScriptedClient::done("finished")],
            vec![Some("try a regex instead".to_string())],
            50,
        );
        let v = AlwaysFails("AssertionError: nope");
        let _ = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let asked = asked.lock().unwrap();
        assert_eq!(
            asked.len(),
            1,
            "exactly once, not once per retry: {asked:?}"
        );
        assert!(asked[0].0.contains("failed twice"), "{:?}", asked[0].0);
        assert!(
            asked[0].1.contains("AssertionError: nope"),
            "the question carries the failure"
        );
    }

    #[tokio::test]
    async fn a_check_failing_differently_does_not_ask_the_user() {
        let (agent, asked, mut session, _d) =
            agent_with(vec![ScriptedClient::done("finished")], vec![], 50);
        let v = FailsInOrder(Mutex::new(vec![
            "exit code 1\nassertion failed: wrote bad",
            "exit code 1\nassertion failed: file missing",
            "exit code 1\nassertion failed: wrong permissions",
        ]));
        let out = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(
            asked.lock().unwrap().is_empty(),
            "different failures are still progress"
        );
        assert!(
            matches!(out.outcome, TurnOutcome::ValidationFailed(_)),
            "the retry budget still bounds the turn: {:?}",
            out.outcome
        );
    }

    #[tokio::test]
    async fn a_check_failing_with_only_volatile_changes_counts_as_the_same_failure() {
        let (agent, asked, mut session, _d) =
            agent_with(vec![ScriptedClient::done("finished")], vec![], 50);
        let v = FailsInOrder(Mutex::new(vec![
            "exit code 1\n/tmp/a/test.rs:12:9: assertion failed: value was false\nline 44",
            "exit code 1\n/private/tmp/b/test.rs:88:2: assertion failed: value was false\nline 91",
            "exit code 1\n/private/tmp/c/test.rs:90:2: assertion failed: value was false\nline 92",
        ]));
        let _ = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let asked = asked.lock().unwrap();
        assert_eq!(
            asked.len(),
            1,
            "volatile paths and line numbers should not hide a repeat"
        );
        assert!(asked[0].0.contains("same way"), "{:?}", asked[0].0);
    }

    #[test]
    fn validation_failure_keys_ignore_paths_and_line_numbers() {
        let first = validation_failure_key(
            "exit code 1\n/tmp/a/test.rs:12:9: assertion failed: value was false\nline 44",
        );
        let second = validation_failure_key(
            "exit code 1\n/private/tmp/b/test.rs:88:2: assertion failed: value was false\nline 91",
        );
        let different = validation_failure_key(
            "exit code 1\n/private/tmp/b/test.rs:88:2: assertion failed: value was true\nline 91",
        );

        assert_eq!(first, second);
        assert_ne!(first, different);
    }

    /// A rescued tool call is recorded, not just displayed.
    ///
    /// It shipped going down the stream sink, which reaches the screen and
    /// stops there — the forwarder holds the bus, not the session. The first
    /// fan-out to lean on the rescue read 24 of its 39 tool calls out of the
    /// model's text and left no record of a single one, so the rate was only
    /// recoverable by grepping session files for the synthetic `text_call_`
    /// ids. The rate is the whole signal.
    #[tokio::test]
    async fn a_rescued_tool_call_is_written_to_the_session() {
        let mut rescued = ScriptedClient::calling("ls", "{}");
        rescued.rescued = Some("the model wrote its `ls` call as text".to_string());
        let (agent, _asked, mut session, _d) = agent_with(vec![rescued], vec![], 2);
        let _ = agent
            .run_turn(&mut session, "do it", "sys", None, CancellationToken::new())
            .await
            .unwrap();

        let log = std::fs::read_to_string(session.path()).unwrap();
        assert!(
            log.contains("wrote its `ls` call as text"),
            "the note has to survive in the session file, not only on screen"
        );
        // And repeats report the running count rather than the paragraph again.
        assert!(log.contains("this turn"), "later ones carry the count");
        // Never phrased so it reads as a fault in the call it rescued: it rides
        // the warning channel, so it renders behind a `⚠` directly above that
        // call, and "read a tool call out of the model's text" was taken to mean
        // the call had failed. It had not — it ran normally.
        assert!(
            log.contains("recovered"),
            "it says the call was recovered, not that it broke"
        );
    }

    /// The shape of all ten POS summaries: cut off mid-sentence by the old
    /// 1,024-token cap, Unfinished never reached. It must not be accepted.
    #[test]
    fn a_summary_cut_off_before_unfinished_is_not_accepted() {
        let truncated = "## Goal\nAdd Stripe Tax to WellnessPOS.\n\n## Locations\n\
                         - `src/payments.rs:126-172` — calculate_tax\n\n## Established\n\
                         - The Stripe account is DEN Blends. The dashboard \"Simulate a reader\" UI is hard to find;";
        assert_eq!(
            unusable_summary(truncated).as_deref(),
            Some("left out ## Unfinished")
        );
        let whole = "## Goal\nAdd Stripe Tax.\n\n## Unfinished\nMake the sandbox tap succeed.\n\n\
                     ## Established\nThe account is DEN Blends.\n\n## Locations\n- src/payments.rs:126";
        assert_eq!(unusable_summary(whole), None);
    }

    #[test]
    fn the_prompt_puts_what_cannot_be_reread_first() {
        let at = |h: &str| {
            COMPACTION_PROMPT
                .find(h)
                .unwrap_or_else(|| panic!("{h} missing"))
        };
        assert!(at("## Goal") < at("## Unfinished"));
        assert!(at("## Unfinished") < at("## Established"));
        assert!(
            at("## Established") < at("## Locations"),
            "Locations is rebuildable; it goes last"
        );
        assert!(COMPACTION_PROMPT.contains("at most 15 lines"));
    }

    #[test]
    fn the_summary_budget_scales_with_the_window() {
        assert_eq!(
            summary_budget(12_000),
            1_024,
            "a small window keeps the old floor"
        );
        assert_eq!(summary_budget(32_768), 2_730);
        assert_eq!(summary_budget(131_072), 3_072, "capped");
    }

    /// The checkpoint carries the evidence, not a summary of it. The first one
    /// to fire in anger offered `the model returned an empty response` and
    /// nothing else, so the user had to go read the transcript before they
    /// could answer.
    #[tokio::test]
    async fn the_checkpoint_shows_what_the_model_was_doing() {
        let (agent, asked, mut session, _d) = agent_with(
            vec![ScriptedClient::done("I rewrote the regex")],
            vec![Some("try split() instead".to_string())],
            50,
        );
        let v = AlwaysFails("AssertionError: nope");
        let _ = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let asked = asked.lock().unwrap();
        assert!(
            asked[0].1.starts_with("What just happened:"),
            "{}",
            asked[0].1
        );
        assert!(
            asked[0].1.contains("it said: I rewrote the regex"),
            "{}",
            asked[0].1
        );
        // The question closes it, so it sits just above the input box.
        assert!(
            asked[0]
                .1
                .trim_end()
                .ends_with("Esc to let it keep trying.)"),
            "{}",
            asked[0].1
        );
    }

    /// A question is answered, not obeyed. Every caller wraps the answer in
    /// "the user says … follow that", so "what seems to be the issue?" used to
    /// be handed to the model as an order — and it spent the single
    /// intervention the turn allows doing it.
    #[tokio::test]
    async fn a_question_is_answered_and_the_checkpoint_asks_again() {
        let (agent, asked, mut session, _d) = agent_with(
            vec![ScriptedClient::done(
                "the regex never matches an empty line",
            )],
            vec![
                Some("what seems to be the issue?".to_string()),
                Some("use split() instead".to_string()),
            ],
            50,
        );
        let v = AlwaysFails("AssertionError: nope");
        let _ = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2, "asked, answered, asked again: {asked:?}");
        assert!(
            asked[1].1.contains("the regex never matches an empty line"),
            "the second ask carries the answer to the first: {}",
            asked[1].1
        );
        assert!(
            asked[1].1.contains("what should it do differently"),
            "{}",
            asked[1].1
        );

        // And the question never became an instruction.
        let said: Vec<&str> = session
            .messages()
            .iter()
            .filter(|m| m.role == crate::llm::Role::User)
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert!(
            said.iter().any(|t| t.contains("use split() instead")),
            "the directive is what reaches the model: {said:?}"
        );
        assert!(
            !said
                .iter()
                .any(|t| t.contains("what seems to be the issue?")),
            "the question is not: {said:?}"
        );
    }

    /// A conversation that never reaches an instruction is still a turn that
    /// never ends. Bounded, and the bound is a normal ending rather than an
    /// error.
    #[tokio::test]
    async fn questions_forever_still_end_the_turn() {
        let (agent, asked, mut session, _d) = agent_with(
            vec![ScriptedClient::done("because the check fails")],
            vec![
                Some("why?".to_string()),
                Some("but why?".to_string()),
                Some("really, why?".to_string()),
                Some("no, why?".to_string()),
                Some("this one is never reached?".to_string()),
            ],
            50,
        );
        let v = AlwaysFails("AssertionError: nope");
        let out = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(
            asked.lock().unwrap().len(),
            MAX_CHECKPOINT_ROUNDS,
            "it stops asking"
        );
        assert!(
            matches!(out.outcome, TurnOutcome::Aborted),
            "unanswered discussion stops before another attempt: {:?}",
            out.outcome
        );
    }

    /// Nobody to ask is a skip, not a failure. Every eval and `--print` run
    /// depends on this, and it is why the whole harness measured all day never
    /// saw a checkpoint.
    #[tokio::test]
    async fn with_nobody_to_ask_the_turn_carries_on() {
        let (agent, asked, mut session, _d) =
            agent_with(vec![ScriptedClient::done("finished")], vec![], 50);
        let v = AlwaysFails("AssertionError: nope");
        let out = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(asked.lock().unwrap().len(), 1, "it still asks");
        assert!(
            matches!(out.outcome, TurnOutcome::ValidationFailed(_)),
            "and carries on to the normal ending, not an error: {:?}",
            out.outcome
        );
    }

    /// A turn that spends its budget stops and says how much it spent, rather
    /// than running to the step cap. The main session had no such guard while a
    /// worker has had one since M7, which is the protection backwards: the
    /// attended path was the unbounded one.
    #[tokio::test]
    async fn a_turn_that_spends_its_budget_stops_and_says_so() {
        let (agent, _asked, mut session, _d) =
            agent_with(vec![ScriptedClient::calling("ls", "{}")], vec![], 100);
        let agent = agent.with_token_budget(Some(10));
        let out = agent
            .run_turn(&mut session, "do it", "sys", None, CancellationToken::new())
            .await
            .unwrap();
        match out.outcome {
            TurnOutcome::Stuck(r) => {
                assert!(r.contains("tokens on this turn"), "{r}");
            }
            other => panic!("wanted a budget stop, got {other:?}"),
        }
    }

    /// No budget set behaves exactly as before: the step cap is the only bound.
    #[tokio::test]
    async fn no_budget_is_unbounded_as_it_always_was() {
        let (agent, _asked, mut session, _d) =
            agent_with(vec![ScriptedClient::calling("ls", "{}")], vec![], 2);
        let out = agent
            .run_turn(&mut session, "do it", "sys", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(
            matches!(out.outcome, TurnOutcome::MaxSteps(2)),
            "{:?}",
            out.outcome
        );
    }

    /// `/pair off` must cost nothing: no checkpoint, and the tool is not even
    /// advertised.
    #[tokio::test]
    async fn pairing_off_asks_nothing() {
        let (agent, asked, mut session, _d) = agent_with(
            vec![ScriptedClient::done("finished")],
            vec![Some("hello".to_string())],
            50,
        );
        agent.set_pairing(false);
        let v = AlwaysFails("nope");
        let _ = agent
            .run_turn(
                &mut session,
                "do it",
                "sys",
                Some(&v),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(asked.lock().unwrap().is_empty());
    }

    /// Steps spent with nothing written. The subject line is checked because
    /// LOOSE_ENDS records it hardcoding "Fifty" while interpolating the real
    /// limit into the body, so with `max-steps = 100` it contradicts itself.
    #[tokio::test]
    async fn running_out_of_steps_with_no_edits_asks_the_user() {
        let (agent, asked, mut session, _d) =
            agent_with(vec![ScriptedClient::calling("ls", "{}")], vec![None], 3);
        let _ = agent
            .run_turn(&mut session, "do it", "sys", None, CancellationToken::new())
            .await
            .unwrap();
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(
            asked[0].1.contains('3'),
            "the body names the real limit: {}",
            asked[0].1
        );
        assert!(
            asked[0].0.starts_with("3 steps"),
            "and so does the subject, which used to be hardcoded to \"Fifty\" \
             and contradicted the body at any other limit: {}",
            asked[0].0
        );
    }
}
