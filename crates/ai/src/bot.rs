//! "Make a bot with AI" (Settings → Editor → Session bot): one model call
//! that writes a bot pack (docs/BOT_PACKS.md) from the user's description.
//! Only the description goes to the provider (and, to fix an answer the UI
//! refused, that answer and why): no connection, schema or data. Kiro gets
//! it as one tool-less prompt. What comes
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

/// The JSON object in the model's answer (models wrap it in a fence or a
/// sentence now and then): a fenced ```json block's object if there is one,
/// else the first complete `{…}` (strings skipped, so a brace in the SVG
/// doesn't end it), else the text as it came. The UI checks it.
pub fn extract(raw: &str) -> String {
    let fenced = raw.find("```").and_then(|a| {
        let body = &raw[a + 3..];
        let body = body.split_once('\n').map(|(_, b)| b).unwrap_or(body);
        body.find("```").map(|b| &body[..b])
    });
    for text in fenced.into_iter().chain([raw]) {
        if let Some(obj) = first_object(text) {
            return obj.to_string();
        }
    }
    raw.trim().to_string()
}

/// The first balanced `{…}` in `s`, skipping over JSON strings.
fn first_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    for (i, c) in s[start..].char_indices() {
        if in_str {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..=start + i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Writes a bot pack for `req.description`. Returns the JSON text (checked by the UI).
pub async fn make(ws: &Workspace, secrets: Arc<dyn SecretStore>, req: &BotRequest, cancel: &CancellationToken) -> Result<String> {
    let user = user_prompt(req)?;
    let rec = match &req.provider_id {
        Some(id) => ws.get_ai_provider(id)?,
        None => ws.list_ai_providers()?.into_iter().next().ok_or_else(|| AiError::Config("add an AI provider first (AI panel → Providers)".into()))?,
    };
    let (provider, cfg, _) = provider_for(&rec, secrets)?;
    let some = |m: Option<&str>| m.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    let model = some(req.model.as_deref()).or(some(cfg.default_model.as_deref()));
    let meter = crate::meter::Meter::default();
    // Kiro has no model API: one tool-less prompt through kiro-cli (as test
    // data asks it), billed in credits that go to `meter`.
    if let Some(kiro) = provider.as_kiro() {
        let prompt = format!("{}\n\n{user}", system_prompt());
        let r = tokio::select! {
            r = tokio::time::timeout(TIMEOUT, kiro.complete(prompt, model.as_deref(), &meter)) => r.map_err(|_| AiError::Network("Kiro took too long".into())).and_then(|r| r),
            _ = cancel.cancelled() => Err(AiError::Cancelled),
        };
        let (i, o) = meter.tokens();
        if let Err(e) = ws.record_ai_usage(&rec.id, "bot", i, o) {
            tracing::warn!("couldn't record AI usage: {e}");
        }
        return answer(&r?, None);
    }
    let model = model.ok_or_else(|| AiError::Config(format!("choose a model for \"{}\" in the AI panel", rec.name)))?;
    let chat = ChatRequest {
        model,
        system: system_prompt(),
        messages: vec![Message::user(user)],
        tools: vec![],
        temperature: Some(0.7),
        // Within what the provider is set to send back (Anthropic's default is 8,192).
        max_tokens: Some(cfg.max_output_tokens.map_or(MAX_TOKENS, |m| m.min(MAX_TOKENS))),
    };

    let run = async {
        let mut stream = provider.chat_stream(chat.clone()).await?;
        meter.sent(&chat);
        let mut text = String::new();
        let mut stopped = None;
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
                // The first reason given (a closing [DONE] may say "stop" after "length").
                ChatEvent::Done { stop_reason } if stopped.is_none() && !stop_reason.is_empty() => stopped = Some(stop_reason),
                _ => {}
            }
        }
        meter.finished();
        Ok::<_, AiError>((text, stopped))
    };
    let r = tokio::select! {
        r = tokio::time::timeout(TIMEOUT, run) => r.map_err(|_| AiError::Network("the model took too long".into())).and_then(|r| r),
        _ = cancel.cancelled() => Err(AiError::Cancelled),
    };
    let (i, o) = meter.tokens();
    if let Err(e) = ws.record_ai_usage(&rec.id, "bot", i, o) {
        tracing::warn!("couldn't record AI usage: {e}");
    }
    let (text, stopped) = r?;
    answer(&text, stopped.as_deref())
}

/// The pack out of the model's answer; an error for an empty one, or one cut
/// off at the output limit (it would only read as broken JSON).
fn answer(text: &str, stopped: Option<&str>) -> Result<String> {
    if matches!(stopped.map(str::to_ascii_lowercase).as_deref(), Some("length" | "max_tokens")) {
        return Err(AiError::Provider(
            "the model ran out of output tokens before the bot was finished: raise the provider's max output tokens (AI panel → Providers) or ask for a simpler bot"
                .into(),
        ));
    }
    if text.trim().is_empty() {
        return Err(AiError::Provider("the model sent no answer".into()));
    }
    Ok(extract(text))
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
        // A note with a brace after the pack, and braces inside its strings.
        assert_eq!(
            extract("{\"css\": \".a { opacity: 0 }\", \"q\": \"\\\"}\"} Note: use {braces} well."),
            "{\"css\": \".a { opacity: 0 }\", \"q\": \"\\\"}\"}"
        );
        // The fenced block wins over a brace in the sentence before it.
        assert_eq!(extract("Sure {here}:\n```json\n{\"a\": 1}\n```\nDone."), "{\"a\": 1}");
        // Not closed: the text as it came (the UI says it isn't JSON).
        assert_eq!(extract("{\"a\": "), "{\"a\":");
    }

    #[test]
    fn an_answer_cut_off_or_empty_is_an_error_that_says_so() {
        let cut = answer("{\"format\": \"datab", Some("length")).unwrap_err();
        assert!(matches!(&cut, AiError::Provider(m) if m.contains("ran out of output tokens")), "{cut:?}");
        assert!(matches!(answer("x", Some("max_tokens")), Err(AiError::Provider(_))));
        assert!(matches!(answer("  ", Some("stop")), Err(AiError::Provider(m)) if m.contains("no answer")));
        assert_eq!(answer("ok {\"a\": 1}", Some("stop")).unwrap(), "{\"a\": 1}");
        assert_eq!(answer("{\"a\": 1}", None).unwrap(), "{\"a\": 1}");
    }
}
