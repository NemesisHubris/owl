//! `user__ask`: multiple-choice questions for the user, with options the model proposes and
//! always a way to answer in their own words. The engine handles the call itself, sending
//! [`crate::Event::Question`] and waiting for [`crate::Control::Answer`]; the tool is only
//! offered where someone can answer.

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use lumo_tools::{Effect, Tool, ToolContext, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const NAME: &str = "user__ask";
const MAX_QUESTIONS: usize = 4;
const MAX_OPTIONS: usize = 9;
/// Characters of a question's header.
const MAX_HEADER: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    /// A short label above the question ("Engine", "Scope"), to tell several apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub prompt: String,
    pub options: Vec<Choice>,
    /// Whether more than one option can be picked.
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// What picking it means or implies, shown under the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The answer to one question: the options picked, and what the user typed under "Other".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    #[serde(default)]
    pub picked: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
}

pub struct AskUser;

impl Tool for AskUser {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Ask the user one to four multiple-choice questions and wait for the \
                answers. If your reply would end by asking the user to choose between options (a \
                color, an approach, which of several files or projects), don't write the options \
                out; ask with this. Use it only for a decision that's the user's and changes what \
                you do next. Don't use it to present lists, plans, findings or results (write \
                those out), to ask whether to proceed, or for a choice with a sensible default \
                (take the default and say so). Give 2-4 concrete options where you can, at most \
                9, each with a short `label` and a `description` of what picking it means (the \
                trade-off, what happens next). Put the one you recommend first and end its label \
                with \" (Recommended)\". The user can always pick \"Other\" and type something \
                else, so don't add an \"Other\" option. Give each question a short `header` (a \
                word or two) when you ask several. Set `multiple` when several can apply."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_QUESTIONS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string"},
                                "header": {"type": "string", "description": "A word or two shown above the question, e.g. \"Scope\"."},
                                "prompt": {"type": "string", "description": "The question, in one sentence."},
                                "options": {
                                    "type": "array",
                                    "minItems": 2,
                                    "maxItems": MAX_OPTIONS,
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "id": {"type": "string"},
                                            "label": {"type": "string", "description": "What the user sees: short, with what tells options apart (a key, a count)."},
                                            "description": {"type": "string", "description": "What picking it means: the trade-off, what happens next. One sentence."}
                                        },
                                        "required": ["label"]
                                    }
                                },
                                "multiple": {"type": "boolean", "description": "Whether several options can be picked."}
                            },
                            "required": ["prompt", "options"]
                        }
                    }
                },
                "required": ["questions"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn title(&self, args: &Value) -> String {
        match parse(args) {
            Ok(q) if q.len() > 1 => format!("{} (+{} more)", q[0].prompt, q.len() - 1),
            Ok(q) => q[0].prompt.clone(),
            Err(_) => "a question".into(),
        }
    }

    /// Only reached where nobody can answer: the engine answers calls itself otherwise.
    fn run<'a>(&'a self, _args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async {
            ToolOutput::error(
                "Nobody can answer questions here. Choose what seems most likely, say what you \
                 assumed, and go on.",
            )
        }
        .boxed()
    }
}

/// The questions in a call, checked, with missing ids filled in.
pub fn parse(args: &Value) -> Result<Vec<Question>, String> {
    #[derive(Deserialize)]
    struct Args {
        questions: Vec<RawQuestion>,
    }
    #[derive(Deserialize)]
    struct RawQuestion {
        id: Option<String>,
        header: Option<String>,
        prompt: String,
        options: Vec<RawChoice>,
        #[serde(default)]
        multiple: bool,
    }
    // Models leave out the label, name it something else, or send bare strings.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawChoice {
        Text(String),
        // Separate fields, not aliases: an option can have several (`label` and `value`).
        // Any JSON, so `"value": 5` doesn't fail the question.
        Full {
            id: Option<Value>,
            label: Option<Value>,
            title: Option<Value>,
            name: Option<Value>,
            text: Option<Value>,
            value: Option<Value>,
            description: Option<String>,
        },
    }
    impl RawChoice {
        fn into_parts(self) -> (Option<String>, String, Option<String>) {
            let words = |v: Option<Value>| match v? {
                Value::String(s) if !s.trim().is_empty() => Some(s),
                Value::Number(n) => Some(n.to_string()),
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            };
            match self {
                RawChoice::Text(label) => (None, label, None),
                RawChoice::Full {
                    id,
                    label,
                    title,
                    name,
                    text,
                    value,
                    description,
                } => {
                    let id = words(id);
                    let label = ([label, title, name, text, value].into_iter())
                        .find_map(words)
                        .or_else(|| id.clone())
                        .unwrap_or_default();
                    (id, label, description)
                }
            }
        }
    }
    let text = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let a: Args = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    if a.questions.is_empty() || a.questions.len() > MAX_QUESTIONS {
        return Err(format!("ask 1 to {MAX_QUESTIONS} questions at a time"));
    }
    let mut out = Vec::new();
    for (i, q) in a.questions.into_iter().enumerate() {
        let options: Vec<Choice> = (q.options.into_iter())
            .map(RawChoice::into_parts)
            .filter(|(_, label, _)| !label.trim().is_empty())
            .filter(|(_, label, _)| {
                !matches!(label.trim().to_lowercase().as_str(), "other" | "other…")
            })
            .enumerate()
            .map(|(j, (id, label, description))| Choice {
                id: id
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| (j + 1).to_string()),
                label: label.trim().to_string(),
                description: text(description),
            })
            .collect();
        if q.prompt.trim().is_empty() {
            return Err(format!("question {} has no prompt", i + 1));
        }
        if options.len() < 2 || options.len() > MAX_OPTIONS {
            return Err(format!(
                "question {} needs 2 to {MAX_OPTIONS} options (\"Other\" is added for you)",
                i + 1
            ));
        }
        let mut ids: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        if ids.len() != options.len() {
            return Err(format!("question {} has options with the same id", i + 1));
        }
        out.push(Question {
            id: q
                .id
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| (i + 1).to_string()),
            header: text(q.header).map(|h| h.chars().take(MAX_HEADER).collect()),
            prompt: q.prompt.trim().to_string(),
            options,
            multiple: q.multiple,
        });
    }
    Ok(out)
}

/// The tool's result: each question with what was chosen, in words the model can't misread.
pub fn reply(questions: &[Question], answers: &[Answer]) -> String {
    if answers.is_empty() {
        return "The user skipped these questions. Don't ask them again right away: go on with \
                what seems most likely and say what you assumed, or ask in plain words if you \
                can't."
            .into();
    }
    let mut out = String::new();
    for q in questions {
        let a = answers.iter().find(|a| a.id == q.id);
        let mut said: Vec<String> = (q.options.iter())
            .filter(|o| a.is_some_and(|a| a.picked.contains(&o.id)))
            .map(|o| format!("\"{}\"", o.label))
            .collect();
        if let Some(t) = a
            .and_then(|a| a.other.as_deref())
            .filter(|t| !t.trim().is_empty())
        {
            said.push(format!("in their own words: \"{}\"", t.trim()));
        }
        let said = if said.is_empty() {
            "(no answer)".to_string()
        } else {
            said.join(", ")
        };
        out.push_str(&format!("Q: {}\nA: {said}\n", q.prompt));
    }
    out
}

/// One line per answer, for the transcript.
pub fn summary(questions: &[Question], answers: &[Answer]) -> String {
    if answers.is_empty() {
        return "skipped".into();
    }
    let parts: Vec<String> = (questions.iter())
        .filter_map(|q| {
            let a = answers.iter().find(|a| a.id == q.id)?;
            let mut said: Vec<String> = (q.options.iter())
                .filter(|o| a.picked.contains(&o.id))
                .map(|o| o.label.clone())
                .collect();
            // A typed answer can have more lines; the summary stays on one.
            if let Some(t) = a.other.as_deref() {
                said.push(t.trim().lines().collect::<Vec<_>>().join(" ↵ "));
            }
            Some(said.join(", "))
        })
        .collect();
    parts.join(" · ")
}

/// `plan__exit`: in plan mode, the model says the plan is ready and the user decides whether to
/// start (an Owl addition). Like `user__ask`, the engine handles the call itself.
pub const PLAN_EXIT: &str = "plan__exit";

pub struct ExitPlan;

impl Tool for ExitPlan {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: PLAN_EXIT.into(),
            description: "Only in plan mode: call this once the plan is written out in your \
                reply and ready to be carried out. The user chooses to start (with or without \
                being asked before each change) or to keep planning. Don't call it to ask a \
                question, and don't call it outside plan mode."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "The plan in one sentence."}
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn title(&self, args: &Value) -> String {
        args.get("summary")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| "the plan is ready".into(), |s| s.trim().to_string())
    }

    /// Only reached where nobody can answer: the engine answers calls itself otherwise.
    fn run<'a>(&'a self, _args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async {
            ToolOutput::error("Nobody is here to approve a plan. Go on with what you were asked.")
        }
        .boxed()
    }
}

/// The question the user is asked when the plan is ready.
pub fn plan_question(args: &Value) -> Question {
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let choice = |id: &str, label: &str, description: &str| Choice {
        id: id.into(),
        label: label.into(),
        description: Some(description.into()),
    };
    Question {
        id: "plan".into(),
        header: Some("Plan".into()),
        prompt: match summary {
            Some(s) => format!("Start on this plan? {s}"),
            None => "Start on the plan above?".into(),
        },
        options: vec![
            choice(
                "auto",
                "Yes, and edit files without asking",
                "Switches to auto-edit: file edits go ahead, commands still ask",
            ),
            choice(
                "ask",
                "Yes, but ask before each change",
                "Switches to ask: every edit and command asks first",
            ),
            choice(
                "no",
                "No, keep planning",
                "Stays in plan mode; say what to change",
            ),
        ],
        multiple: false,
    }
}

/// What the user chose: the mode to switch to (if they said yes) and the text for the model.
pub fn plan_outcome(answers: &[Answer]) -> (Option<&'static str>, String) {
    let answer = answers.first();
    match answer.and_then(|a| a.picked.first()).map(String::as_str) {
        Some("auto") => (
            Some("auto-edit"),
            "The user approved the plan. The mode is now auto-edit: carry the plan out.".into(),
        ),
        Some("ask") => (
            Some("ask"),
            "The user approved the plan. The mode is now ask: carry the plan out; each edit and command asks first.".into(),
        ),
        _ => {
            let note = answer
                .and_then(|a| a.other.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            (
                None,
                match note {
                    Some(n) => format!(
                        "The user did not approve the plan yet and says: {n}. Stay in plan mode and revise the plan."
                    ),
                    None => "The user did not approve the plan yet. Stay in plan mode; ask what they want changed or revise it.".into(),
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_checked_and_get_ids() {
        let q = parse(&json!({"questions": [{
            "prompt": "Which Jira project?",
            "options": [{"label": "LUMO · Lumo web"}, {"id": "an", "label": "ANDR"}, {"label": "Other"}]
        }]}))
        .unwrap();
        assert_eq!(q[0].id, "1");
        let labels: Vec<_> = q[0].options.iter().map(|o| (&*o.id, &*o.label)).collect();
        assert_eq!(labels, [("1", "LUMO · Lumo web"), ("an", "ANDR")]);
        assert!(parse(&json!({"questions": []})).is_err());
        let one = json!({"questions": [{"prompt": "x", "options": [{"label": "a"}, {"label": "other"}]}]});
        assert!(parse(&one).unwrap_err().contains("2 to 9 options"));
    }

    #[test]
    fn options_without_a_label_still_ask() {
        let q = parse(&json!({"questions": [{
            "prompt": "Which systems should the hunt watch?",
            "multiple": true,
            "options": [
                {"id": "sentry", "description": "Error tracker."},
                {"id": "grafana", "title": "Grafana"},
                "Jira",
                {"name": "Slack"},
                {"label": "Linear", "value": "linear"},
                {"label": "", "value": 7},
            ],
        }]}))
        .unwrap();
        let got: Vec<_> = q[0].options.iter().map(|o| (&*o.id, &*o.label)).collect();
        assert_eq!(
            got,
            [
                ("sentry", "sentry"),
                ("grafana", "Grafana"),
                ("3", "Jira"),
                ("4", "Slack"),
                ("5", "Linear"),
                ("6", "7")
            ]
        );
        assert_eq!(
            q[0].options[0].description.as_deref(),
            Some("Error tracker.")
        );
    }

    #[test]
    fn options_can_explain_themselves_and_questions_have_headers() {
        let q = parse(&json!({"questions": [{
            "header": "  Engine choice for the search  ",
            "prompt": "Which engine?",
            "options": [
                {"label": "DuckDuckGo (Recommended)", "description": " No key; scraping. "},
                {"label": "Brave", "description": ""},
            ],
        }]}))
        .unwrap();
        assert_eq!(
            q[0].header.as_deref(),
            Some("Engine choice fo"),
            "cut to 16"
        );
        assert_eq!(
            q[0].options[0].description.as_deref(),
            Some("No key; scraping.")
        );
        assert_eq!(q[0].options[1].description, None, "blank is none");
        let plain = parse(
            &json!({"questions": [{"prompt": "x?", "options": [{"label": "a"}, {"label": "b"}]}]}),
        )
        .unwrap();
        assert_eq!(
            (
                plain[0].header.as_ref(),
                plain[0].options[0].description.as_ref()
            ),
            (None, None)
        );
    }

    #[test]
    fn replies_name_the_choices_and_free_text() {
        let q = parse(&json!({"questions": [
            {"id": "proj", "prompt": "Which projects?", "multiple": true,
             "options": [{"id": "a", "label": "LUMO"}, {"id": "b", "label": "ANDR"}, {"id": "c", "label": "IOS"}]},
            {"id": "sev", "prompt": "Alert from?", "options": [{"label": "warning"}, {"label": "critical"}]}
        ]}))
        .unwrap();
        let answers = [
            Answer {
                id: "proj".into(),
                picked: vec!["a".into(), "c".into()],
                other: Some(" also WEBAPP ".into()),
            },
            Answer {
                id: "sev".into(),
                picked: vec!["2".into()],
                other: None,
            },
        ];
        assert_eq!(
            reply(&q, &answers),
            "Q: Which projects?\nA: \"LUMO\", \"IOS\", in their own words: \"also WEBAPP\"\n\
             Q: Alert from?\nA: \"critical\"\n"
        );
        assert_eq!(summary(&q, &answers), "LUMO, IOS, also WEBAPP · critical");
        let mut lines = answers.clone();
        lines[0].other = Some("also\nWEBAPP".into());
        assert_eq!(summary(&q, &lines), "LUMO, IOS, also ↵ WEBAPP · critical");
        assert!(reply(&q, &[]).contains("skipped"));
    }
}
