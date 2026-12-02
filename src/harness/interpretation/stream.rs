//! Claude and Grok share stream framing, with private dialect rules.
//!
//! A result ends a turn, not necessarily the session: background sub-agents
//! can resume it. Only the first init sets shared session fields, and only
//! completion supplies the last reply holding a completion line (otherwise
//! the last result) and any work killed since the latest result.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use super::{
    Decoder, Ended, Evidence, Facts, ModelScope, Report, SafeguardRefusal, StreamUpdate,
    TurnOutcome,
};
use crate::plan_usage::observation as plan_usage;
use crate::progress::{bash, shorten};
use crate::prompt;
mod events;

pub struct Stream {
    events: events::Events,
    init: Option<Init>,
    /// Cumulative totals survive later results without a complete pair.
    turns_and_cost: Option<(u64, f64)>,
    final_message: Option<String>,
    completion_message: Option<String>,
    completed: bool,
    execution_error: bool,
    dialect: Dialect,
}

struct Init {
    cwd: Option<String>,
    session_id: Option<String>,
    subscription: bool,
}

enum Dialect {
    Claude(Claude),
    Grok(Grok),
}

#[derive(Default)]
struct Claude {
    failed: bool,
    diagnostic: Option<String>,
    /// The latest root API error, only until this turn's result.
    api_error: Option<ClaudeApiError>,
    tasks: HashMap<String, String>,
    /// Task id and description, in order of the first kill since the result.
    killed: Vec<(String, String)>,
    /// Tasks whose kill a result already followed: their late stop
    /// notification reports nothing new.
    settled: HashSet<String>,
}

#[derive(Default)]
struct ClaudeApiError {
    message: Option<String>,
    /// Only diagnostic fields, never unrelated raw event content.
    facts: BTreeMap<&'static str, String>,
}

#[derive(Default)]
struct Grok {
    failed: bool,
    diagnostic: Option<String>,
    fallback_id: Option<String>,
    usage: Option<String>,
    cost_known: bool,
}

/// Claude Code delivers a background task's notification as a result with
/// no model turn, as when it stops the session's remaining background work
/// at its wait ceiling. Such a result ends no turn: it neither replaces the
/// last reply nor clears the work it reports killed.
fn notification_only(event: &Value) -> bool {
    event["origin"]["kind"] == "task-notification" && event["num_turns"].as_u64() == Some(0)
}

fn result_failed(event: &Value) -> bool {
    event["subtype"] != "success" || event["is_error"] == true
}

fn assistant_error(event: &Value) -> bool {
    event["is_api_error_message"] == true
        || nonempty_text(&event["error"]).is_some()
        || nonempty_text(&event["api_error"]).is_some()
}

fn grok_cost(event: &Value) -> Option<f64> {
    // Grok uses zero as a placeholder for unknown cost.
    event["total_cost_usd"].as_f64().filter(|cost| *cost > 0.0)
}

enum TaskState<'a> {
    Started,
    Updated(&'a str),
    Notified(&'a str),
    Other,
}

impl<'a> TaskState<'a> {
    fn read(event: &'a Value) -> Self {
        match event["subtype"].as_str() {
            Some("task_started") => Self::Started,
            Some("task_updated") => event["patch"]["status"]
                .as_str()
                .map_or(Self::Other, Self::Updated),
            Some("task_notification") => {
                event["status"].as_str().map_or(Self::Other, Self::Notified)
            }
            _ => Self::Other,
        }
    }

    fn status(&self) -> Option<&str> {
        match self {
            Self::Updated(status) | Self::Notified(status) => Some(status),
            Self::Started | Self::Other => None,
        }
    }
}

fn message_text(event: &Value) -> Option<String> {
    let text: Vec<_> = event["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| nonempty_text(&block["text"]))
        .collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

/// Recognize handoffs here, leaving their payload validation to each reader.
/// Keep the whole reply: Architecture reviews also carry a strength line.
fn has_completion_line(message: &str) -> bool {
    let line = message.trim_end().lines().last().unwrap_or("").trim();
    matches!(
        line,
        prompt::BUG_REPRODUCED_LINE
            | prompt::AUDIT_COMPLETE_LINE
            | prompt::AUDIT_INCOMPLETE_LINE
            | prompt::CLOSE_CHECK_PASSES_LINE
    ) || [
        prompt::BUG_NOT_REPRODUCED_LINE,
        prompt::PLAN_LINE,
        prompt::IDEA_LINE,
        prompt::ALREADY_FILED_LINE,
        prompt::CLOSE_CHECK_FAILS_PREFIX,
        prompt::SECURITY_FIX_LINE,
        prompt::SECURITY_FIX_SPEC_LINE,
        "Security review: ",
        "Security reproduction: ",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

impl Dialect {
    /// Extract live facts before root-result and initialization guards. Grok
    /// shares assistant framing without Claude's usage or safeguard rules.
    fn evidence(&self, event: &Value) -> Vec<Evidence> {
        let mut evidence = Vec::new();
        if event["num_turns"].as_u64().is_some_and(|turns| turns > 0) {
            evidence.push(Evidence::WorkStarted);
        }
        if event["type"] == "assistant"
            && event["is_api_error_message"] != true
            && let Some(name) = event["message"]["model"].as_str()
        {
            let scope = if event["parent_tool_use_id"].is_null() {
                ModelScope::MainLoop
            } else {
                ModelScope::AttributionOnly
            };
            evidence.push(Evidence::ObservedModel {
                name: name.into(),
                scope,
            });
        }
        // A failed turn's own error result, never an interrupted turn's
        // final message, may name a usage limit.
        if event["type"] == "result" && event["is_error"] == true {
            let harness = match self {
                Self::Claude(_) => crate::harness::Harness::Claude,
                Self::Grok(_) => crate::harness::Harness::Grok,
            };
            let reason = [&event["api_error"], &event["error"], &event["result"]]
                .into_iter()
                .filter_map(Value::as_str)
                .chain(
                    event["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .collect::<Vec<_>>()
                .join("\n");
            evidence
                .extend(plan_usage::terminal_failure(harness, &reason).map(Evidence::PlanUsage));
        }
        if matches!(self, Self::Claude(_)) {
            if let Some(limit) = super::limits::claude(event) {
                evidence.push(Evidence::PlanLimit(limit));
            }
            let api_error = match event["type"].as_str() {
                Some("assistant") => {
                    event["parent_tool_use_id"].is_null() && assistant_error(event)
                }
                Some("result") => result_failed(event),
                _ => false,
            };
            let usage = plan_usage::claude_rate_limit(event).or_else(|| {
                api_error
                    .then(|| plan_usage::claude_api_error(event))
                    .flatten()
            });
            evidence.extend(usage.map(Evidence::PlanUsage));
            if event["type"] == "result"
                && let Some(usage) = event["modelUsage"].as_object()
            {
                evidence.extend(usage.keys().map(|name| Evidence::ObservedModel {
                    name: name.clone(),
                    scope: ModelScope::AttributionOnly,
                }));
            }
            let refused = match event["type"].as_str() {
                Some("system") => {
                    event["subtype"] == "model_refusal_no_fallback"
                        && event["api_refusal_category"] == "cyber"
                }
                Some("result") => event["result"].as_str().is_some_and(|text| {
                    let text = text.trim_start();
                    text.starts_with("[cyber]")
                        || (text.starts_with("API Error:") && text.contains("[cyber]"))
                }),
                _ => false,
            };
            if refused {
                evidence.push(Evidence::SafeguardRefusal(SafeguardRefusal::ClaudeCyber));
            }
        }
        evidence
    }
}

impl Stream {
    pub fn claude() -> Self {
        Self::new(Dialect::Claude(Claude::default()))
    }

    pub fn grok() -> Self {
        Self::new(Dialect::Grok(Grok::default()))
    }

    fn new(dialect: Dialect) -> Self {
        Self {
            events: events::Events::default(),
            init: None,
            turns_and_cost: None,
            final_message: None,
            completion_message: None,
            completed: false,
            execution_error: false,
            dialect,
        }
    }

    fn summary(&self) -> Option<String> {
        let totals = || {
            self.turns_and_cost.map(|(turns, cost)| {
                let basis = if self.init.as_ref().is_some_and(|init| init.subscription) {
                    " at API prices"
                } else {
                    ""
                };
                format!("{turns} turns, ${cost:.2}{basis}")
            })
        };
        match &self.dialect {
            Dialect::Claude(_) => totals(),
            Dialect::Grok(grok) if grok.cost_known => totals().or_else(|| grok.usage.clone()),
            Dialect::Grok(grok) => grok.usage.clone(),
        }
    }

    fn remember_completion(&mut self, message: &str) {
        if has_completion_line(message) {
            self.completion_message = Some(message.to_string());
        }
    }

    fn tool_use(&self, name: &str, input: &Value) -> String {
        let grok = matches!(self.dialect, Dialect::Grok(_));
        let name = if grok && matches!(name, "bash" | "run_terminal_command") {
            "Bash"
        } else {
            name
        };
        match name {
            "Skill" => format!("skill {}", input["skill"].as_str().unwrap_or("?")),
            "Bash" => bash(input["command"].as_str().unwrap_or("")),
            _ => {
                let path = if grok { input["path"].as_str() } else { None };
                let detail = path.or_else(|| {
                    ["file_path", "pattern", "description", "url", "query"]
                        .iter()
                        .find_map(|key| input[key].as_str())
                });
                match detail {
                    Some(detail) => format!("{name} {}", shorten(self.relative(detail))),
                    None => name.to_string(),
                }
            }
        }
    }

    fn relative<'a>(&self, path: &'a str) -> &'a str {
        self.init
            .as_ref()
            .and_then(|init| init.cwd.as_deref())
            .and_then(|cwd| path.strip_prefix(cwd)?.strip_prefix('/'))
            .unwrap_or(path)
    }
}

impl Stream {
    fn progress(&mut self, event: &Value) -> Vec<String> {
        if let Dialect::Grok(grok) = &mut self.dialect
            && let Some(id) = event["session_id"].as_str()
        {
            grok.fallback_id.get_or_insert_with(|| id.to_string());
        }
        let mut lines = match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" && self.init.is_none() => {
                self.init = Some(Init {
                    cwd: event["cwd"].as_str().map(String::from),
                    session_id: event["session_id"].as_str().map(String::from),
                    subscription: event["apiKeySource"] == "none",
                });
                vec!["session started".to_string()]
            }
            Some("assistant") => {
                if event["parent_tool_use_id"].is_null() {
                    self.completed = false;
                    self.execution_error = false;
                    if !assistant_error(event)
                        && let Some(message) = message_text(event)
                    {
                        self.remember_completion(&message);
                    }
                }
                if let Dialect::Claude(claude) = &mut self.dialect {
                    claude.assistant(event);
                }
                event["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "tool_use")
                    .filter_map(|block| {
                        Some(self.tool_use(block["name"].as_str()?, &block["input"]))
                    })
                    .collect()
            }
            Some("system") => {
                if let Dialect::Claude(claude) = &mut self.dialect {
                    claude.track_task(event);
                }
                Vec::new()
            }
            Some("result") => {
                if matches!(self.dialect, Dialect::Claude(_))
                    && (!event["parent_tool_use_id"].is_null() || notification_only(event))
                {
                    return Vec::new();
                }
                // A child result may replace the latest text, but it is not a
                // root handoff. Remembering it would let that text outlive a
                // later root reply that carries no completion line.
                if event["parent_tool_use_id"].is_null() {
                    self.execution_error = event["subtype"] == "error_during_execution";
                    if let Some(message) = event["result"].as_str() {
                        self.remember_completion(message);
                    }
                }
                self.final_message = event["result"].as_str().map(String::from);
                self.completed = true;
                if let (Some(turns), Some(cost)) = (
                    event["num_turns"].as_u64(),
                    event["total_cost_usd"].as_f64(),
                ) {
                    self.turns_and_cost = Some((turns, cost));
                }
                let failed = result_failed(event);
                match &mut self.dialect {
                    Dialect::Claude(claude) => {
                        claude.result(event, failed);
                    }
                    Dialect::Grok(grok) => grok.result(event, failed),
                }
                Vec::new()
            }
            Some("error") => {
                if let Dialect::Grok(grok) = &mut self.dialect {
                    grok.failed = true;
                    grok.diagnostic = event["message"].as_str().map(String::from);
                }
                Vec::new()
            }
            _ => Vec::new(),
        };
        if let Dialect::Grok(grok) = &self.dialect
            && grok.failed
            && matches!(event["type"].as_str(), Some("error" | "result"))
        {
            lines.push(format!(
                "error: {}",
                shorten(grok.diagnostic.as_deref().unwrap_or("Grok's turn failed"))
            ));
        }
        lines
    }
}

impl Decoder for Stream {
    fn condense(&mut self, raw: &str) -> StreamUpdate {
        let Ok(event) = serde_json::from_str::<Value>(raw) else {
            return StreamUpdate::default();
        };
        let evidence = self.dialect.evidence(&event);
        StreamUpdate {
            events: self
                .events
                .decode(&event, matches!(self.dialect, Dialect::Grok(_))),
            progress: self.progress(&event),
            evidence,
        }
    }

    fn complete(self: Box<Self>) -> Facts {
        let summary = self.summary();
        let mut ended = Ended {
            session_id: self.init.and_then(|init| init.session_id),
            killed: Vec::new(),
            // A handoff can precede the sole result, but cannot supply a
            // missing terminal result itself.
            final_message: if self.completed {
                self.completion_message.or(self.final_message)
            } else {
                self.final_message
            },
            completed: self.completed,
        };
        let (failed, diagnostic) = match self.dialect {
            Dialect::Claude(claude) => {
                ended.killed = claude.killed.into_iter().map(|(_, text)| text).collect();
                let diagnostic = claude
                    .api_error
                    .and_then(|error| error.diagnostic(None))
                    .or(claude.diagnostic);
                (claude.failed, diagnostic)
            }
            Dialect::Grok(grok) => {
                ended.session_id = ended.session_id.or(grok.fallback_id);
                (grok.failed, grok.diagnostic)
            }
        };
        Facts {
            report: Report {
                warnings: Vec::new(),
                summary,
                ..Report::default()
            },
            ended,
            outcome: if self.execution_error {
                TurnOutcome::HarnessError
            } else if failed {
                TurnOutcome::Failed
            } else {
                TurnOutcome::NotFailed
            },
            diagnostic,
        }
    }
}

impl Claude {
    fn assistant(&mut self, event: &Value) {
        if !event["parent_tool_use_id"].is_null() {
            return;
        }
        self.api_error = assistant_error(event).then(|| ClaudeApiError::read(event));
    }

    fn result(&mut self, event: &Value, failed: bool) {
        self.failed = failed;
        self.settled.extend(self.killed.drain(..).map(|(id, _)| id));
        let mut api_error = self.api_error.take().unwrap_or_default();
        self.diagnostic = if failed {
            // Terminal facts replace only the fields they actually supply.
            api_error.facts.extend(ClaudeApiError::facts(event));
            let errors: Vec<_> = event["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(nonempty_text)
                .collect();
            let message = if errors.is_empty() {
                nonempty_text(&event["result"]).map(String::from)
            } else {
                Some(errors.join("\n"))
            };
            api_error.diagnostic(message)
        } else {
            None
        };
    }

    fn track_task(&mut self, event: &Value) {
        let Some(id) = event["task_id"].as_str() else {
            return;
        };
        let killed = match TaskState::read(event) {
            TaskState::Started => {
                if let Some(description) = event["description"].as_str() {
                    self.tasks.insert(id.to_string(), description.to_string());
                }
                false
            }
            TaskState::Updated("killed") => true,
            // A stop a result already followed reports no new kill.
            TaskState::Notified("stopped") => !self.settled.contains(id),
            TaskState::Updated(_) | TaskState::Notified(_) | TaskState::Other => false,
        };
        if killed && !self.killed.iter().any(|(killed_id, _)| killed_id == id) {
            let description = self
                .tasks
                .get(id)
                .map(String::as_str)
                .or(event["summary"].as_str())
                .unwrap_or(id)
                .to_string();
            self.killed.push((id.to_string(), description));
        }
    }
}

impl ClaudeApiError {
    fn read(event: &Value) -> Self {
        Self {
            message: message_text(event),
            facts: Self::facts(event),
        }
    }

    fn facts(event: &Value) -> BTreeMap<&'static str, String> {
        let mut facts = BTreeMap::new();
        if let Some(kind) = nonempty_text(&event["api_error"]) {
            facts.insert("api_error", kind.to_string());
        }
        if let Some(status) = event["api_error_status"].as_u64() {
            facts.insert("api_error_status", status.to_string());
        }
        let limit = &event["api_error_params"]["rate_limit_info"];
        for key in [
            "status",
            "rateLimitType",
            "overageStatus",
            "overageDisabledReason",
        ] {
            if let Some(text) = nonempty_text(&limit[key]) {
                facts.insert(key, text.to_string());
            }
        }
        for key in ["resetsAt", "overageResetsAt"] {
            if let Some(timestamp) = limit[key].as_u64() {
                facts.insert(key, timestamp.to_string());
            }
        }
        facts
    }

    fn diagnostic(self, message: Option<String>) -> Option<String> {
        let message = message.or(self.message);
        if self.facts.is_empty() {
            return message;
        }
        let facts = self
            .facts
            .into_iter()
            .map(|(key, value)| format!("{key}: {value}"))
            .collect::<Vec<_>>()
            .join("; ");
        Some(format!(
            "{}\n{facts}",
            message.as_deref().unwrap_or("Claude's turn failed")
        ))
    }
}

fn nonempty_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

impl Grok {
    fn result(&mut self, event: &Value, failed: bool) {
        self.failed = failed;
        // Zero is a placeholder for unknown cost in Messages streams.
        self.cost_known = grok_cost(event).is_some();
        let errors: Vec<_> = event["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !errors.is_empty() {
            self.diagnostic = Some(errors.join("\n"));
        } else if failed
            && let Some(text) = event["result"].as_str().filter(|text| !text.is_empty())
        {
            self.diagnostic = Some(text.to_string());
        }
        self.usage = match (
            event["usage"]["input_tokens"].as_u64(),
            event["usage"]["output_tokens"].as_u64(),
        ) {
            (Some(input), Some(output)) => {
                let cached = event["usage"]["cache_read_input_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                let created = event["usage"]["cache_creation_input_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                Some(format!(
                    "{input} input tokens, {cached} cache read tokens, {created} cache creation tokens, {output} output tokens"
                ))
            }
            _ => None,
        };
    }
}

#[cfg(test)]
mod tests;
