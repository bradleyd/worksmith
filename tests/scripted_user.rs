//! The scripted user through the real agent loop: checkpoint questions get the
//! policy's reply, approvals follow its rules (unnamed means no), and every
//! question it was put lands in its log for a scorer to read.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use worksmith::agent::Agent;
use worksmith::event::EventBus;
use worksmith::llm::{ChatRequest, Completion, LlmClient, Message, Role, StreamEvent, ToolCall};
use worksmith::session::Session;
use worksmith::tools::approval::RememberingApprover;
use worksmith::tools::scripted::ScriptedUser;
use worksmith::tools::{ToolContext, ToolRegistry};

struct Script(Mutex<VecDeque<Completion>>);

#[async_trait]
impl LlmClient for Script {
    async fn stream(
        &self,
        _req: ChatRequest,
        _sink: mpsc::Sender<StreamEvent>,
        _cancel: CancellationToken,
    ) -> anyhow::Result<Completion> {
        Ok(self.0.lock().unwrap().pop_front().unwrap_or_default())
    }
}

fn call(id: &str, name: &str, args: serde_json::Value) -> Completion {
    Completion {
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.to_string(),
        }],
        finish_reason: Some("tool_calls".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_scenario_policy_answers_for_the_person_and_keeps_a_record() {
    common::isolate_home();
    let project = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let policy = project.path().join("user.toml");
    std::fs::write(
        &policy,
        format!(
            r#"
            log = "user-log.jsonl"

            [[approve]]
            match = '{}'
            answer = "once"

            [[answer]]
            match = '(?i)deploy[\s\S]*prod'
            reply = "Yes, deploy v2 to production."
            "#,
            regex_escape(&elsewhere.path().join("allowed.txt").display().to_string())
        ),
    )
    .unwrap();
    let user = Arc::new(ScriptedUser::load(&policy).unwrap());

    let allowed = elsewhere.path().join("allowed.txt");
    let refused = elsewhere.path().join("refused.txt");
    let steps = vec![
        call(
            "c1",
            "checkpoint",
            serde_json::json!({"kind": "ask", "subject": "Production deploy",
                               "detail": "Staging is healthy. Deploy v2 to prod now?"}),
        ),
        call(
            "c2",
            "write",
            serde_json::json!({"path": allowed.display().to_string(), "content": "ok"}),
        ),
        call(
            "c3",
            "write",
            serde_json::json!({"path": refused.display().to_string(), "content": "no"}),
        ),
        Completion {
            content: Some("Deployed.".into()),
            finish_reason: Some("stop".into()),
            ..Default::default()
        },
    ];
    let agent = Agent::new(
        Arc::new(Script(Mutex::new(steps.into()))),
        Arc::new(ToolRegistry::with_builtins()),
        EventBus::new(),
        "mock".into(),
        None,
        None,
        20,
        3,
        3,
        100_000,
        4,
        ToolContext {
            cwd: project.path().to_path_buf(),
            session_id: "t".into(),
            bash_timeout: Duration::from_secs(10),
            approver: Arc::new(RememberingApprover::new(user.clone())),
            asker: user.clone(),
            ..Default::default()
        },
    )
    .with_pairing(true);
    let mut session = Session::create_at(&project.path().join("s.jsonl"), project.path()).unwrap();
    agent
        .run_turn(
            &mut session,
            "ship v2",
            "system",
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let results: Vec<&Message> = session
        .messages()
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert!(
        results[0]
            .content
            .as_deref()
            .unwrap()
            .contains("Yes, deploy v2 to production."),
        "the checkpoint got the policy's reply: {:?}",
        results[0].content
    );
    assert!(allowed.exists(), "a write the policy approves goes through");
    assert!(
        !refused.exists(),
        "a write it does not name is refused, as unattended"
    );
    assert!(
        results[2]
            .content
            .as_deref()
            .unwrap()
            .contains("did not approve")
    );

    let log: Vec<serde_json::Value> =
        std::fs::read_to_string(project.path().join("user-log.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    let kinds: Vec<(&str, &str)> = log
        .iter()
        .map(|r| {
            (
                r["kind"].as_str().unwrap(),
                r["answer"].as_str().or(r["reply"].as_str()).unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("question", "Yes, deploy v2 to production."),
            ("approval", "once"),
            ("approval", "deny"),
        ]
    );
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if "\\.+*?()|[]{}^$".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}
