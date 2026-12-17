//! "Make a bot with AI" (Settings → Editor → Session bot): one model call
//! that writes a bot pack (docs/BOT_PACKS.md) from the user's description,
//! or changes the bot it is given as the user asks ("bigger ears").
//! Only the user's words and that bot go to the provider (and, to fix an
//! answer the UI refused, that answer and why): no connection, schema or
//! data. Kiro gets it as one tool-less prompt. What comes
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
    /// What the user wants ("a cat that wags its tail"), or, with `base`,
    /// what to change ("make the ears bigger").
    pub description: String,
    /// The bot to change (its pack as JSON): a follow-up in the chat, or a
    /// bot the user has. None: a new one.
    #[serde(default)]
    pub base: Option<String>,
    /// What the user asked before in this chat, oldest first (the first says
    /// what the bot is): the model keeps to it.
    #[serde(default)]
    pub earlier: Vec<String>,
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
/// The bot to change, at most this long (bytes): a bigger one is refused,
/// as it couldn't come back whole within the answer's tokens (the UI says
/// so before asking).
pub const MAX_BASE: usize = 45_000;
/// Earlier asks sent along, at most: the first (what the bot is) and the latest.
const MAX_EARLIER: usize = 10;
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
         When you are given a bot to change, change what the user asks and keep the rest as it is \
         (its id, name, drawing and animations), and reply with the whole changed pack.\n\n\
         # The format\n\n{SPEC}\n\n# An example pack\n\n{EXAMPLE}"
    )
}

/// What is asked: the description (or the bot and what to change in it),
/// and the refused answer to fix.
pub fn user_prompt(req: &BotRequest) -> Result<String> {
    let description: String = req.description.trim().chars().take(MAX_DESCRIPTION).collect();
    let base = req.base.as_deref().map(str::trim).filter(|b| !b.is_empty());
    if description.is_empty() {
        let what = if base.is_some() { "say what to change first" } else { "describe the bot you want first" };
        return Err(AiError::Config(what.into()));
    }
    let mut ask = match base {
        None => format!("Make this bot: {description}"),
        Some(base) => {
            if base.len() > MAX_BASE {
                return Err(AiError::Config(format!(
                    "this bot is too big for the AI to change ({} KB, at most {} KB): change it in the editor instead",
                    base.len().div_ceil(1000),
                    MAX_BASE / 1000
                )));
            }
            let mut earlier: Vec<String> = req
                .earlier
                .iter()
                .map(|e| e.trim())
                .filter(|e| !e.is_empty())
                .map(|e| format!("- {}", e.chars().take(MAX_DESCRIPTION).collect::<String>()))
                .collect();
            // The first ask says what the bot is: it stays, with the latest after it.
            if earlier.len() > MAX_EARLIER {
                earlier.drain(1..earlier.len() + 1 - MAX_EARLIER);
            }
            let earlier = if earlier.is_empty() { String::new() } else { format!("What the user asked for before:\n{}\n\n", earlier.join("\n")) };
            format!("The bot now:\n{base}\n\n{earlier}Change it: {description}\nKeep everything the user didn't ask to change, and reply with the whole pack.")
        }
    };
    if let Some(r) = &req.retry {
        ask.push_str(&format!(
            "\n\nYour last answer was refused: {}\nFix it and reply with the whole pack again.\n\nYour last answer:\n{}",
            cut(r.problem.trim(), 2_000),
            cut(&r.answer, MAX_RETRY)
        ));
    }
    Ok(ask)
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
        return answer(&r?, None, false);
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
        reasoning: ReasoningEffort::Default,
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
                // Billed as output, not part of the pack.
                ChatEvent::Reasoning(t) => meter.text(&t),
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
    answer(&text, stopped.as_deref(), cfg.max_output_tokens.is_some_and(|m| m < MAX_TOKENS))
}

/// The pack out of the model's answer; an error for an empty one, or one cut
/// off at the output limit (it would only read as broken JSON). `capped`:
/// the provider is set to send back less than a bot may take, so raising
/// that helps.
fn answer(text: &str, stopped: Option<&str>, capped: bool) -> Result<String> {
    if matches!(stopped.map(str::to_ascii_lowercase).as_deref(), Some("length" | "max_tokens")) {
        let what = if capped { "raise the provider's max output tokens (AI panel → Providers) or ask for a simpler bot" } else { "ask for a simpler bot" };
        return Err(AiError::Provider(format!("the model ran out of output tokens before the bot was finished: {what}")));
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
        BotRequest { provider_id: None, model: None, description: description.into(), base: None, earlier: vec![], retry: None }
    }

    #[test]
    fn the_instructions_carry_the_format_and_the_example() {
        let s = system_prompt();
        assert!(s.contains("\"format\": \"databrain-bot\""), "the example pack");
        assert!(s.contains("## Moods") && s.contains(":scope"), "the format doc");
        assert!(s.contains("nothing else"));
        assert!(s.contains("given a bot to change"));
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
    fn a_change_sends_the_bot_what_to_change_and_what_was_asked_before() {
        let mut r = req("  bigger ears ");
        r.base = Some("{\"format\":\"databrain-bot\",\"id\":\"whiskers\"}".into());
        r.earlier = vec!["an orange cat".into(), "  ".into(), "a blue collar".into()];
        let p = user_prompt(&r).unwrap();
        assert!(p.starts_with("The bot now:\n{\"format\":\"databrain-bot\",\"id\":\"whiskers\"}"), "{p}");
        assert!(p.contains("asked for before:\n- an orange cat\n- a blue collar\n\nChange it: bigger ears\n"), "{p}");
        assert!(!p.contains("Make this bot"), "{p}");
        // The first ask (what the bot is) and the latest 9, each cut.
        r.earlier = (0..15).map(|i| format!("ask {i} {}", "x".repeat(MAX_DESCRIPTION))).collect();
        let p = user_prompt(&r).unwrap();
        assert!(p.contains("- ask 0 ") && !p.contains("- ask 1 ") && !p.contains("- ask 5 ") && p.contains("- ask 6 ") && p.contains("- ask 14 "), "{p}");
        assert_eq!(p.matches("\n- ask ").count(), MAX_EARLIER);
        assert!(!p.contains(&"x".repeat(MAX_DESCRIPTION)), "each ask cut");
        // A bot too big to come back whole is refused, not cut through its JSON.
        r.base = Some("y".repeat(MAX_BASE + 1));
        assert!(matches!(user_prompt(&r), Err(AiError::Config(m)) if m.contains("too big") && m.contains("46 KB")));
        r.base = Some("y".repeat(MAX_BASE));
        assert!(user_prompt(&r).is_ok());
        // Nothing asked before: no empty list.
        r.earlier.clear();
        r.base = Some("{}".into());
        assert_eq!(
            user_prompt(&r).unwrap(),
            "The bot now:\n{}\n\nChange it: bigger ears\nKeep everything the user didn't ask to change, and reply with the whole pack."
        );
        // A fix of a change keeps the bot and what to change.
        r.retry = Some(BotRetry { answer: "nope".into(), problem: "The file isn't JSON.".into() });
        let p = user_prompt(&r).unwrap();
        assert!(p.contains("Change it: bigger ears") && p.contains("refused: The file isn't JSON.") && p.ends_with("Your last answer:\nnope"), "{p}");
        // Nothing to change: refused, saying so.
        r.description = " ".into();
        assert!(matches!(user_prompt(&r), Err(AiError::Config(m)) if m.contains("what to change")));
        // An empty bot is no bot: a new one is made.
        let mut r = req("a cat");
        r.base = Some("  ".into());
        assert_eq!(user_prompt(&r).unwrap(), "Make this bot: a cat");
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
        let cut = answer("{\"format\": \"datab", Some("length"), true).unwrap_err();
        assert!(matches!(&cut, AiError::Provider(m) if m.contains("ran out of output tokens") && m.contains("raise the provider's")), "{cut:?}");
        // At the bot's own limit already: raising the provider's wouldn't help.
        let cut = answer("{\"format\": \"datab", Some("length"), false).unwrap_err();
        assert!(matches!(&cut, AiError::Provider(m) if m.ends_with("ask for a simpler bot") && !m.contains("raise")), "{cut:?}");
        assert!(matches!(answer("x", Some("max_tokens"), false), Err(AiError::Provider(_))));
        assert!(matches!(answer("  ", Some("stop"), false), Err(AiError::Provider(m)) if m.contains("no answer")));
        assert_eq!(answer("ok {\"a\": 1}", Some("stop"), false).unwrap(), "{\"a\": 1}");
        assert_eq!(answer("{\"a\": 1}", None, false).unwrap(), "{\"a\": 1}");
    }
}
