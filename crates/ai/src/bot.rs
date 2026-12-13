//! "Make a bot with AI" (Settings → Editor → Session bot): one model call
//! that writes a bot pack (docs/BOT_PACKS.md) from the user's description.
//! Only the description goes to the provider (and, to fix an answer the UI
//! refused, that answer and why): no connection, schema or data. What comes
//! back is not trusted: the UI checks it like any imported pack
//! (ui/src/lib/botPack.ts) and shows it before it is added.

use std::sync::Arc;
use std::time::Duration;

use databrain_auth::SecretStore;
use databrain_workspace::Workspace;
use futures::StreamExt;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::agent::provider_for;
use crate::types::*;

/// What Settings sends.
#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct BotRequest {
    /// The AI panel's provider and model (none: the first provider, its default model).
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// What the user wants ("a cat that wags its tail").
    pub description: String,
    /// The last answer, when the UI refused it, and why: the model fixes it.
    #[serde(default)]
    pub retry: Option<BotRetry>,
}

#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct BotRetry {
    pub answer: String,
    pub problem: String,
}

/// The description, at most this long (characters).
pub const MAX_DESCRIPTION: usize = 1_000;
/// A refused answer sent back to be fixed, at most this long (bytes).
const MAX_RETRY: usize = 40_000;
/// The answer kept, at most (a pack is at most 100 KB).
const MAX_ANSWER: usize = 110_000;
const MAX_TOKENS: u32 = 12_000;
const TIMEOUT: Duration = Duration::from_secs(180);

/// The format, as the docs give it to people, and the example pack.
const SPEC: &str = include_str!("../../../docs/BOT_PACKS.md");
const EXAMPLE: &str = include_str!("../../../docs/examples/whiskers.databrain-bot.json");

fn cut(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut i = n;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

/// The instructions: the format and an example.
pub fn system_prompt() -> String {
    format!(
        "You design small animated mascot characters for DataBrain, a database app. \
         The user describes a character; you reply with ONE bot pack: a JSON object in the format below, and nothing else \
         (no explanation, no code fences).\n\n\
         Make it cute and readable at 56 px: bold shapes, a clear face, gradients welcome. \
         Use every mood class (eyes-open with bot-blink, eyes-happy, eyes-closed, m-smile, m-o, m-worry, bot-tint, bot-look, bot-floaty, bot-shadow) \
         so it reacts like the built-in characters, and give it one or two idle animations of its own plus reactions with :scope \
         (for example :scope.is-think, :scope[data-move=\"run\"]). Draw it in a 0 0 100 100 viewBox, feet near y = 88, and set jetTop under the feet. \
         Keep the SVG under 300 elements. Follow the rules exactly: anything else is removed.\n\n\
         # The format\n\n{SPEC}\n\n# An example pack\n\n{EXAMPLE}"
    )
}

/// What is asked: the description, or the refused answer to fix.
pub fn user_prompt(req: &BotRequest) -> Result<String> {
    let description: String = req.description.trim().chars().take(MAX_DESCRIPTION).collect();
    if description.is_empty() {
        return Err(AiError::Config("describe the bot you want first".into()));
    }
    Ok(match &req.retry {
        None => format!("Make this bot: {description}"),
        Some(r) => format!(
            "Make this bot: {description}\n\nYour last answer was refused: {}\nFix it and reply with the whole pack again.\n\nYour last answer:\n{}",
            cut(r.problem.trim(), 2_000),
            cut(&r.answer, MAX_RETRY)
        ),
    })
}

/// The JSON object in the model's answer: from the first `{` to the last `}`
/// (models wrap it in fences or a sentence now and then). The UI checks it.
pub fn extract(raw: &str) -> String {
    match (raw.find('{'), raw.rfind('}')) {
        (Some(a), Some(b)) if b > a => raw[a..=b].to_string(),
        _ => raw.trim().to_string(),
    }
}

/// Writes a bot pack for `req.description`. Returns the JSON text (checked by the UI).
pub async fn make(ws: &Workspace, secrets: Arc<dyn SecretStore>, req: &BotRequest, cancel: &CancellationToken) -> Result<String> {
    let user = user_prompt(req)?;
    let rec = match &req.provider_id {
        Some(id) => ws.get_ai_provider(id)?,
        None => ws.list_ai_providers()?.into_iter().next().ok_or_else(|| AiError::Config("add an AI provider first (AI panel → Providers)".into()))?,
    };
    let (provider, cfg, _) = provider_for(&rec, secrets)?;
    if provider.as_kiro().is_some() {
        return Err(AiError::Config("making a bot needs a model provider, and Kiro runs as an agent: choose another provider in the AI panel".into()));
    }
    let some = |m: Option<&str>| m.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    let model = some(req.model.as_deref())
        .or(some(cfg.default_model.as_deref()))
        .ok_or_else(|| AiError::Config(format!("choose a model for \"{}\" in the AI panel", rec.name)))?;
    let chat = ChatRequest {
        model,
        system: system_prompt(),
        messages: vec![Message::user(user)],
        tools: vec![],
        temperature: Some(0.7),
        max_tokens: Some(MAX_TOKENS),
    };

    let meter = crate::meter::Meter::default();
    let run = async {
        let mut stream = provider.chat_stream(chat.clone()).await?;
        meter.sent(&chat);
        let mut text = String::new();
        while let Some(ev) = stream.next().await {
            let ev = ev.inspect_err(|e| {
                if !matches!(e, AiError::Network(_)) {
                    meter.finished()
                }
            })?;
            match ev {
                ChatEvent::TextDelta(t) => {
                    meter.text(&t);
                    if text.len() <= MAX_ANSWER {
                        text.push_str(&t);
                    }
                }
                ChatEvent::Usage { input, output } => meter.reported(input, output),
                _ => {}
            }
        }
        meter.finished();
        Ok::<_, AiError>(text)
    };
    let r = tokio::select! {
        r = tokio::time::timeout(TIMEOUT, run) => r.map_err(|_| AiError::Network("the model took too long".into())).and_then(|r| r),
        _ = cancel.cancelled() => Err(AiError::Cancelled),
    };
    let (i, o) = meter.tokens();
    if let Err(e) = ws.record_ai_usage(&rec.id, "bot", i, o) {
        tracing::warn!("couldn't record AI usage: {e}");
    }
    let text = r?;
    if text.trim().is_empty() {
        return Err(AiError::Network("the model sent no answer".into()));
    }
    Ok(extract(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(description: &str) -> BotRequest {
        BotRequest { provider_id: None, model: None, description: description.into(), retry: None }
    }

    #[test]
    fn the_instructions_carry_the_format_and_the_example() {
        let s = system_prompt();
        assert!(s.contains("\"format\": \"databrain-bot\""), "the example pack");
        assert!(s.contains("## Moods") && s.contains(":scope"), "the format doc");
        assert!(s.contains("nothing else"));
    }

    #[test]
    fn asks_for_the_description_only_and_refuses_an_empty_one() {
        assert_eq!(user_prompt(&req("  a cat  ")).unwrap(), "Make this bot: a cat");
        assert!(user_prompt(&req("   ")).is_err());
        let long = "é".repeat(MAX_DESCRIPTION + 50);
        assert_eq!(user_prompt(&req(&long)).unwrap().chars().count(), "Make this bot: ".len() + MAX_DESCRIPTION);
    }

    #[test]
    fn a_retry_sends_the_refused_answer_and_why() {
        let mut r = req("a cat");
        r.retry = Some(BotRetry { answer: "{\"format\":\"x\"}".into(), problem: "Not a DataBrain bot".into() });
        let p = user_prompt(&r).unwrap();
        assert!(p.contains("refused: Not a DataBrain bot") && p.contains("{\"format\":\"x\"}"), "{p}");
        r.retry = Some(BotRetry { answer: "x".repeat(MAX_RETRY * 2), problem: "too big".into() });
        assert!(user_prompt(&r).unwrap().len() < MAX_RETRY + 500);
    }

    #[test]
    fn takes_the_object_out_of_fences_and_sentences() {
        assert_eq!(extract("```json\n{\"a\": {\"b\": 1}}\n```"), "{\"a\": {\"b\": 1}}");
        assert_eq!(extract("Here it is: {\"a\": 1} Enjoy!"), "{\"a\": 1}");
        assert_eq!(extract("  no json  "), "no json");
    }
}
