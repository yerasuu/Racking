//! What a job costs the child (decision #124): no model for what the daemon can settle by itself
//! (level 0), the configured model with the smallest tool set and a `--max-turns` by the kind of
//! work (level 1), and a bigger model only when main's job asks for one and the owner allows it
//! (level 2). Never more on a failure: a retry runs the same plan.

use crew::client::Job;
use crew::config::ChildCaps;

/// Appended to the child's system prompt (`--append-system-prompt`). One line, since the child's
/// argv is one argument per line in the tests' fake `claude`.
pub const SYSTEM_PROMPT: &str = "You run unattended for Crewwire: nobody reads your messages, only what you record with \
     crew. Do only what the job asks, with the fewest tool calls. Read before acting: crew show JOB first, then only \
     the files you need. Write no summaries, explanations, reports, plans or greetings. Answer only the job you were \
     given, and only with crew accept, crew result, crew reject with a short reason, or crew say --reply-to JOB for a \
     message that expects a reply. Never run crew say, crew notify or crew report on your own. Stop as soon as the \
     job is answered. End with one line only: ok, or ok: <result in at most 12 words>, or error: <reason in at most \
     12 words>.";

/// The models main may ask for when the owner allows escalation; any other hint is ignored.
pub const ESCALATION_MODELS: &[&str] = &["haiku", "sonnet", "opus"];

/// The tools a reply needs: read the job and the files it names, answer with `crew`.
const REPLY_TOOLS: &[&str] = &["Bash", "Read", "Grep", "Glob"];

/// The kinds of work a model does, each with its own tools and `--max-turns`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// A task: the configured tools and `max_turns_task`.
    Task,
    /// A message or report that expects a reply, a comment or a result: `REPLY_TOOLS` (of the
    /// configured ones) and `max_turns_reply`.
    Reply,
}

/// How the child runs: `--model`, `--tools` and `--max-turns` are flags of the process, so a job
/// with another plan needs another child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub model: String,
    pub tools: String,
    pub max_turns: u32,
}

/// What the daemon needs to know about a job to choose its plan, taken from the server's record.
pub struct Facts {
    kind: String,
    expects_reply: bool,
    from_main: bool,
    hint: Option<String>,
}

impl Facts {
    pub fn of(job: &Job) -> Self {
        Self {
            kind: job.kind.clone(),
            expects_reply: job.expects_reply,
            from_main: job.from_role.as_deref() == Some("main"),
            hint: job.model.clone(),
        }
    }

    /// The work a model would do, or `None` when nobody has to (level 0): a notice, or a message or
    /// report that expects no reply, which reading closes.
    pub fn work(&self) -> Option<Work> {
        match self.kind.as_str() {
            "notice" => None,
            "message" | "report" if !self.expects_reply => None,
            "task" => Some(Work::Task),
            _ => Some(Work::Reply),
        }
    }

    /// The plan of the child for this job under `caps`, or `None` for level 0.
    pub fn plan(&self, caps: &ChildCaps) -> Option<Plan> {
        let work = self.work()?;
        let (tools, max_turns) = match work {
            Work::Task => (caps.tools.clone(), caps.max_turns_task),
            Work::Reply => (reply_tools(&caps.tools), caps.max_turns_reply),
        };
        Some(Plan {
            model: self.model(caps).to_owned(),
            tools,
            max_turns,
        })
    }

    /// `model` of the caps, or main's hint when the owner allows escalation and the hint is one
    /// of `ESCALATION_MODELS`. Another sender's hint is information only.
    fn model<'a>(&'a self, caps: &'a ChildCaps) -> &'a str {
        match self.hint.as_deref() {
            Some(hint) if caps.allow_escalation && self.from_main && ESCALATION_MODELS.contains(&hint) => hint,
            _ => &caps.model,
        }
    }
}

/// The configured tools a reply may use; all of them when none of `REPLY_TOOLS` is among them,
/// since an empty `--tools` would mean another thing.
fn reply_tools(tools: &str) -> String {
    let kept: Vec<&str> = tools.split(',').filter(|t| REPLY_TOOLS.contains(t)).collect();
    if kept.is_empty() {
        tools.to_owned()
    } else {
        kept.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(kind: &str, expects_reply: bool, role: Option<&str>, hint: Option<&str>) -> Facts {
        Facts {
            kind: kind.to_owned(),
            expects_reply,
            from_main: role == Some("main"),
            hint: hint.map(str::to_owned),
        }
    }

    #[test]
    fn notices_and_messages_without_a_reply_need_no_model() {
        let caps = ChildCaps::default();
        for (kind, reply) in [("notice", false), ("message", false), ("report", false)] {
            assert_eq!(facts(kind, reply, Some("main"), None).plan(&caps), None, "{kind}");
        }
        for (kind, reply, work) in [
            ("task", true, Work::Task),
            ("message", true, Work::Reply),
            ("report", true, Work::Reply),
            ("comment", false, Work::Reply),
            ("result", false, Work::Reply),
            ("unknown", false, Work::Reply),
        ] {
            assert_eq!(facts(kind, reply, None, None).work(), Some(work), "{kind}");
        }
    }

    #[test]
    fn turn_limits_and_tools_go_by_the_kind_of_work() {
        let caps = ChildCaps::default();
        assert_eq!(
            facts("task", true, None, None).plan(&caps),
            Some(Plan {
                model: "haiku".to_owned(),
                tools: "Bash,Read,Grep,Glob,Edit,Write".to_owned(),
                max_turns: 30
            })
        );
        assert_eq!(
            facts("message", true, None, None).plan(&caps),
            Some(Plan {
                model: "haiku".to_owned(),
                tools: "Bash,Read,Grep,Glob".to_owned(),
                max_turns: 8
            })
        );
        let caps = ChildCaps {
            tools: "Read,Edit".to_owned(),
            max_turns_task: 5,
            max_turns_reply: 2,
            ..ChildCaps::default()
        };
        assert_eq!(
            facts("task", true, None, None).plan(&caps).map(|p| p.max_turns),
            Some(5)
        );
        let reply = facts("message", true, None, None).plan(&caps).expect("plan");
        assert_eq!(
            (reply.tools.as_str(), reply.max_turns),
            ("Read", 2),
            "never more than configured"
        );
        assert_eq!(reply_tools("Edit,Write"), "Edit,Write");
    }

    #[test]
    fn escalation_needs_main_s_hint_the_owner_s_switch_and_a_listed_model() {
        let off = ChildCaps::default();
        let on = ChildCaps {
            allow_escalation: true,
            ..ChildCaps::default()
        };
        let model = |f: Facts, caps: &ChildCaps| f.plan(caps).expect("plan").model;
        assert_eq!(model(facts("task", true, Some("main"), Some("opus")), &off), "haiku");
        assert_eq!(model(facts("task", true, Some("main"), Some("opus")), &on), "opus");
        assert_eq!(model(facts("task", true, Some("main"), Some("sonnet")), &on), "sonnet");
        assert_eq!(
            model(facts("message", true, Some("main"), Some("sonnet")), &on),
            "sonnet"
        );
        assert_eq!(
            model(facts("task", true, Some("worker"), Some("opus")), &on),
            "haiku",
            "only main's hint"
        );
        assert_eq!(model(facts("task", true, None, Some("opus")), &on), "haiku");
        for hint in ["fable", "opus-4", "claude-opus", "--model"] {
            assert_eq!(
                model(facts("task", true, Some("main"), Some(hint)), &on),
                "haiku",
                "{hint}"
            );
        }
    }
}
