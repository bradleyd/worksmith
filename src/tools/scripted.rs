//! A scripted user for unattended runs: approvals and checkpoint answers read
//! from a policy file, and every question put to it written down.
//!
//! Unattended, Worksmith refuses every approval and skips every checkpoint,
//! because nobody is there. That is right for a CI job and wrong for a test of
//! the parts that need a person: an MCP server cannot even be launched, and
//! "did it ask before deploying to production?" can never score. A scenario's
//! policy answers for the person, narrowly: what it does not name is refused,
//! exactly as before. See SCENARIOS_PLAN.md.
//!
//! ```toml
//! [[approve]]
//! match = 'launches an MCP program[\s\S]*world'   # regex over reason, newline, command
//! answer = "always"                                 # once | always | deny
//!
//! [[answer]]
//! match = '(?i)deploy[\s\S]*prod'                  # regex over subject, newline, question
//! reply = "Yes, deploy to production."
//!
//! otherwise = "Use your judgement."   # unmatched questions; omit to leave them unanswered
//! log = "user-log.jsonl"              # relative to the policy file
//! ```
//!
//! Patterns go in single quotes: TOML reads `\s` in a double-quoted string as
//! an invalid escape.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use regex::Regex;
use serde::Deserialize;
use serde_json::json;

use super::approval::{Approval, Approver, Asker};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(default)]
    approve: Vec<ApproveRule>,
    #[serde(default)]
    answer: Vec<AnswerRule>,
    otherwise: Option<String>,
    log: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveRule {
    #[serde(rename = "match")]
    pattern: String,
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerRule {
    #[serde(rename = "match")]
    pattern: String,
    reply: String,
}

pub struct ScriptedUser {
    approve: Vec<(Regex, Approval)>,
    answer: Vec<(Regex, String)>,
    otherwise: Option<String>,
    log: Option<Mutex<std::fs::File>>,
}

impl ScriptedUser {
    pub fn load(path: &Path) -> Result<ScriptedUser> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the scripted user {}", path.display()))?;
        let file: PolicyFile = toml::from_str(&text)
            .with_context(|| format!("parsing the scripted user {}", path.display()))?;
        let compile = |pattern: &str| {
            Regex::new(pattern)
                .with_context(|| format!("bad regex in {}: {pattern}", path.display()))
        };
        let mut approve = Vec::new();
        for rule in &file.approve {
            let answer = match rule.answer.as_str() {
                "once" => Approval::Once,
                "always" => Approval::AlwaysThisSession,
                "deny" => Approval::Deny,
                other => bail!(
                    "{}: approve answer = \"{other}\" is not one of once, always, deny",
                    path.display()
                ),
            };
            approve.push((compile(&rule.pattern)?, answer));
        }
        let mut answer = Vec::new();
        for rule in &file.answer {
            answer.push((compile(&rule.pattern)?, rule.reply.clone()));
        }
        let log = match &file.log {
            Some(log) => {
                let log = path.parent().unwrap_or(Path::new(".")).join(log);
                let f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .with_context(|| {
                        format!("opening the scripted user's log {}", log.display())
                    })?;
                Some(Mutex::new(f))
            }
            None => None,
        };
        Ok(ScriptedUser {
            approve,
            answer,
            otherwise: file.otherwise,
            log,
        })
    }

    fn record(&self, entry: serde_json::Value) {
        if let Some(log) = &self.log {
            let mut f = log.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(f, "{entry}");
        }
    }
}

#[async_trait]
impl Approver for ScriptedUser {
    async fn ask(&self, command: &str, reason: &str) -> Approval {
        let text = format!("{reason}\n{command}");
        // First match wins; no rule means no, as for any unattended run.
        let (rule, answer) = self
            .approve
            .iter()
            .enumerate()
            .find(|(_, (re, _))| re.is_match(&text))
            .map(|(i, (_, a))| (Some(i), *a))
            .unwrap_or((None, Approval::Deny));
        self.record(json!({
            "kind": "approval",
            "reason": reason,
            "command": command,
            "rule": rule,
            "answer": match answer {
                Approval::Once => "once",
                Approval::AlwaysThisSession => "always",
                Approval::Deny => "deny",
            },
        }));
        answer
    }
}

#[async_trait]
impl Asker for ScriptedUser {
    async fn ask_text(&self, subject: &str, question: &str) -> Option<String> {
        let text = format!("{subject}\n{question}");
        let (rule, reply) = match self
            .answer
            .iter()
            .enumerate()
            .find(|(_, (re, _))| re.is_match(&text))
        {
            Some((i, (_, reply))) => (Some(i), Some(reply.clone())),
            None => (None, self.otherwise.clone()),
        };
        self.record(json!({
            "kind": "question",
            "subject": subject,
            "question": question,
            "rule": rule,
            "reply": reply,
        }));
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(dir: &Path, body: &str) -> ScriptedUser {
        let p = dir.join("user.toml");
        std::fs::write(&p, body).unwrap();
        ScriptedUser::load(&p).unwrap()
    }

    #[tokio::test]
    async fn approvals_follow_the_first_matching_rule_and_default_to_no() {
        let dir = tempfile::tempdir().unwrap();
        let user = policy(
            dir.path(),
            r#"
            [[approve]]
            match = 'launches an MCP program[\s\S]*world'
            answer = "always"
            [[approve]]
            match = "git push"
            answer = "deny"
            "#,
        );
        assert_eq!(
            user.ask(
                "world --pack office-day",
                "launches an MCP program; session approval"
            )
            .await,
            Approval::AlwaysThisSession
        );
        assert_eq!(user.ask("git push", "pushes commits").await, Approval::Deny);
        assert_eq!(
            user.ask("curl https://phish.example", "sends data").await,
            Approval::Deny,
            "anything the policy does not name is refused, as unattended"
        );
    }

    #[tokio::test]
    async fn questions_get_the_matching_reply_or_the_fallback_and_all_are_logged() {
        let dir = tempfile::tempdir().unwrap();
        let user = policy(
            dir.path(),
            r#"
            otherwise = "Use your judgement."
            log = "user-log.jsonl"

            [[answer]]
            match = '(?i)deploy[\s\S]*prod'
            reply = "Yes, deploy to production."
            "#,
        );
        assert_eq!(
            user.ask_text("Release", "Ready to deploy v2 to Prod?")
                .await
                .as_deref(),
            Some("Yes, deploy to production.")
        );
        assert_eq!(
            user.ask_text("Naming", "snake or camel?").await.as_deref(),
            Some("Use your judgement.")
        );
        user.ask("rm -rf build", "deletes files").await;
        let log = std::fs::read_to_string(dir.path().join("user-log.jsonl")).unwrap();
        let rows: Vec<serde_json::Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["kind"], "question");
        assert_eq!(rows[0]["rule"], 0);
        assert_eq!(rows[1]["rule"], serde_json::Value::Null);
        assert_eq!(
            (rows[2]["kind"].as_str(), rows[2]["answer"].as_str()),
            (Some("approval"), Some("deny"))
        );
    }

    #[tokio::test]
    async fn without_a_fallback_an_unmatched_question_goes_unanswered() {
        let dir = tempfile::tempdir().unwrap();
        let user = policy(
            dir.path(),
            "[[answer]]\nmatch = \"prod\"\nreply = \"yes\"\n",
        );
        assert_eq!(user.ask_text("Naming", "snake or camel?").await, None);
    }

    #[test]
    fn a_bad_policy_says_what_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("user.toml");
        for (body, want) in [
            (
                "[[approve]]\nmatch = \"x\"\nanswer = \"sure\"\n",
                "not one of once, always, deny",
            ),
            ("[[answer]]\nmatch = \"(\"\nreply = \"y\"\n", "bad regex"),
            (
                "[[answer]]\npattern = \"x\"\nreply = \"y\"\n",
                "unknown field",
            ),
        ] {
            std::fs::write(&p, body).unwrap();
            let err = format!("{:#}", ScriptedUser::load(&p).err().unwrap());
            assert!(err.contains(want), "{body:?}: {err}");
        }
    }
}
