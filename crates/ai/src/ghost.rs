//! Inline ("ghost") completion in the SQL editor: one short, non-agent
//! model call that continues the SQL at the cursor. Uses the provider's fast
//! model, the same per-connection AI policy as the assistant, and a few
//! relevant tables from the knowledge index as context.

use std::sync::Arc;
use std::time::Duration;

use databrain_auth::SecretStore;
use databrain_workspace::Workspace;
use futures::StreamExt;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::agent::provider_for;
use crate::types::*;
use crate::{access, knowledge};

/// What the editor sends: the text around the cursor.
#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct GhostRequest {
    pub connection_id: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// `model` was chosen for inline completion (Settings → Editor): used
    /// over the provider's fast model. Otherwise it is the AI panel's model,
    /// and the fast model comes first.
    #[serde(default)]
    pub exact_model: bool,
    /// Text before the cursor (the editor sends the last few thousand characters).
    pub prefix: String,
    /// Text after the cursor.
    #[serde(default)]
    pub suffix: String,
}

const MAX_PREFIX: usize = 4_000;
const MAX_SUFFIX: usize = 1_500;
const TIMEOUT: Duration = Duration::from_secs(15);
/// Output tokens for a suggestion (at most 6 lines of SQL).
const MAX_TOKENS: u32 = 160;
/// For a model that reasons before it answers: its reasoning counts toward
/// the output tokens, and 160 can go to reasoning alone.
const REASONING_MAX_TOKENS: u32 = 2_048;

/// Models seen to reason first (`provider id` + `model`): a 160-token answer
/// ended at the limit with no text. They get the reasoning budget from then
/// on, without the wasted first call.
static REASONERS: std::sync::LazyLock<parking_lot::Mutex<std::collections::BTreeSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Models known to reason before answering (OpenAI's o-series and GPT-5,
/// also as Databricks' or Snowflake's names; Gemini 2.5 and later; DeepSeek
/// R1, QwQ, Qwen3, Magistral, `…thinking…`).
fn reasons_first(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let m = m.strip_prefix("system.ai.").unwrap_or(&m);
    let m = m.strip_prefix("databricks-").or_else(|| m.strip_prefix("openai-")).unwrap_or(m);
    crate::providers::openai_reasoning_model(m)
        || m.starts_with("gemini-2.5")
        || m.starts_with("gemini-3")
        || ["reasoner", "-r1", "qwq", "qwen3", "magistral", "thinking"].iter().any(|k| m.contains(k))
}

fn at_limit(stop: Option<&str>) -> bool {
    matches!(stop.map(str::to_ascii_lowercase).as_deref(), Some("length" | "max_tokens"))
}

/// Providers that refused to be told how much to reason (`provider id` +
/// `model`: a 400 for the effort it doesn't know): asked without it.
static NO_EFFORT: std::sync::LazyLock<parking_lot::Mutex<std::collections::BTreeSet<String>>> = std::sync::LazyLock::new(Default::default);

/// The least reasoning, unless this provider and model refused to be told.
fn least_effort(seen: &str) -> ReasoningEffort {
    if NO_EFFORT.lock().contains(seen) { ReasoningEffort::Default } else { ReasoningEffort::Least }
}

/// One call, with its own meter. A server that refuses the reasoning effort
/// (400: the field or its value unknown to it) is asked again without it,
/// and isn't told again.
async fn ask(
    provider: &dyn crate::providers::LlmProvider,
    chat: &ChatRequest,
    meters: &parking_lot::Mutex<Vec<crate::meter::Meter>>,
    seen: &str,
) -> Result<Answer> {
    let meter = || {
        let m = crate::meter::Meter::default();
        meters.lock().push(m.clone());
        m
    };
    match read_answer(provider, chat, &meter()).await {
        Err(AiError::Provider(m)) if chat.reasoning == ReasoningEffort::Least && m.contains("(400") => {
            tracing::info!(model = %chat.model, "inline completion: the provider refused the reasoning effort ({}); asking without it", crate::trace::scrub_keys(&m));
            NO_EFFORT.lock().insert(seen.to_string());
            read_answer(provider, &ChatRequest { reasoning: ReasoningEffort::Default, ..chat.clone() }, &meter()).await
        }
        other => other,
    }
}

/// What one call gave: the text, the first stop reason, whether the model reasoned.
#[derive(Debug, Default)]
struct Answer {
    text: String,
    stop: Option<String>,
    reasoned: bool,
}

/// Read one suggestion's stream to its end.
async fn read_answer(provider: &dyn crate::providers::LlmProvider, chat: &ChatRequest, meter: &crate::meter::Meter) -> Result<Answer> {
    let mut stream = provider.chat_stream(chat.clone()).await?;
    meter.sent(chat);
    let mut a = Answer::default();
    // Providers report usage after Done: read to the end.
    while let Some(ev) = stream.next().await {
        // An error the provider sends ends the call: what it reported
        // counts, no estimate. A broken connection keeps the estimate.
        let ev = ev.inspect_err(|e| {
            if !matches!(e, AiError::Network(_)) {
                meter.finished()
            }
        })?;
        match ev {
            ChatEvent::TextDelta(t) => {
                meter.text(&t);
                if a.text.len() <= 2_000 {
                    a.text.push_str(&t);
                }
            }
            // Billed as output, never inserted.
            ChatEvent::Reasoning(t) => {
                meter.text(&t);
                a.reasoned = true;
            }
            ChatEvent::Usage { input, output } => meter.reported(input, output),
            ChatEvent::Report(r) if r.reasoning_tokens.is_some_and(|n| n > 0) => a.reasoned = true,
            // The first reason given (a closing [DONE] may say "stop" after "length").
            ChatEvent::Done { stop_reason } if a.stop.is_none() && !stop_reason.is_empty() => a.stop = Some(stop_reason),
            _ => {}
        }
    }
    meter.finished();
    Ok(a)
}

/// No suggestion, and why, when the model gave none for a reason the user
/// can act on (it spent its output on reasoning; the provider stopped it).
fn no_answer(a: &Answer, model: &str, budget: u32) -> Option<AiError> {
    if !a.text.trim().is_empty() {
        return None;
    }
    let stop = a.stop.as_deref().map(str::to_ascii_lowercase);
    match stop.as_deref() {
        Some("length" | "max_tokens") => Some(AiError::Provider(format!(
            "{model} {} its {budget} output tokens before writing any SQL. Choose a faster model without reasoning for inline completion (Settings → Editor).",
            if a.reasoned { "spent" } else { "used up" }
        ))),
        Some(r @ ("content_filter" | "safety" | "refusal" | "recitation" | "blocklist" | "prohibited_content")) => {
            Some(AiError::Provider(format!("the provider stopped {model}'s answer ({r})")))
        }
        _ => None,
    }
}

fn tail(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut i = s.len() - n;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

fn head(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut i = n;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

/// A model chosen for inline completion (`exact`) first; otherwise the
/// provider's fast model before the AI panel's; then the default model.
fn pick_model(requested: Option<&str>, exact: bool, fast: Option<&str>, default: Option<&str>) -> Option<String> {
    let some = |m: Option<&str>| m.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    let (requested, fast) = (some(requested), some(fast));
    let first = if exact { requested.or(fast) } else { fast.or(requested) };
    first.or(some(default))
}

/// The model's answer without code fences or a leading "<CURSOR>" echo.
pub fn clean(raw: &str) -> String {
    let mut t = raw.trim_end().to_string();
    if let Some(rest) = t.trim_start().strip_prefix("```") {
        // ```sql\n…\n```
        let body = rest.split_once('\n').map(|(_, b)| b).unwrap_or("");
        t = body.trim_end().trim_end_matches("```").trim_end().to_string();
    }
    t.replace("<CURSOR>", "")
}

/// Complete the SQL at the cursor. Returns the text to insert (may be empty).
pub async fn complete(ws: &Workspace, secrets: Arc<dyn SecretStore>, req: &GhostRequest, cancel: &CancellationToken) -> Result<String> {
    let profile = ws.get_connection(&req.connection_id)?;
    if !profile.ai_policy.ai_enabled {
        return Err(AiError::Policy("AI is disabled for this connection (Connection → AI settings)".into()));
    }
    let rec = match &req.provider_id {
        Some(id) => ws.get_ai_provider(id)?,
        None => ws.list_ai_providers()?.into_iter().next().ok_or_else(|| AiError::Config("add an AI provider first (AI panel → Providers)".into()))?,
    };
    let allowed = &profile.ai_policy.allowed_providers;
    if !allowed.is_empty() && !allowed.contains(&rec.id) {
        return Err(AiError::Policy(format!("provider \"{}\" is not allowed for this connection", rec.name)));
    }
    let (provider, cfg, _) = provider_for(&rec, secrets)?;
    if provider.as_kiro().is_some() {
        return Err(AiError::Config(
            "inline completion needs a model provider, and Kiro runs as an agent: choose a provider for inline completion in Settings → Editor".into(),
        ));
    }
    let model = pick_model(req.model.as_deref(), req.exact_model, cfg.fast_model.as_deref(), cfg.default_model.as_deref())
        .ok_or_else(|| AiError::Config(format!("choose a model for \"{}\"", rec.name)))?;

    let prefix = tail(&req.prefix, MAX_PREFIX);
    let suffix = head(&req.suffix, MAX_SUFFIX);
    // A combined statement in the window names other connections: every
    // part's must allow the AI and this provider (the editor clips the
    // window to a part's body or leaves such statements out; this is the
    // check of what arrives).
    let window = format!("{prefix}{suffix}");
    if window.contains('@')
        && let Some(why) = crate::combined_text::refusal(&ws.list_connections()?, &window, profile.config.kind, Some(&rec.id))
    {
        return Err(AiError::Policy(format!("inline completion is off here: {why}")));
    }
    // A few relevant tables (names and columns only as the policy allows);
    // none when a table rule would hide one of them.
    let question = format!("{} {}", tail(prefix, 1_500), head(suffix, 300));
    let schema = match databrain_query_engine::blocking(|| knowledge::retrieve(ws, &profile.id, &question, 5, 4_000)) {
        Ok(r) if !r.tables.iter().any(|t| access::check_read_table(&profile, t).is_err()) => r.text,
        _ => String::new(),
    };
    let dialect = profile.config.kind.dialect_name();
    let system = format!(
        "You are an autocomplete engine inside a SQL editor. Continue the user's {dialect} at <CURSOR>. \
         Reply with ONLY the text to insert at the cursor: no explanation, no code fences, nothing the user already typed. \
         Finish the current clause or statement (at most 6 lines); stop at the end of the statement. \
         Use only tables and columns from the schema or the SQL itself. If no continuation is clear, reply with nothing."
    );
    let user =
        format!("{}SQL (cursor at <CURSOR>):\n{prefix}<CURSOR>{suffix}", if schema.is_empty() { String::new() } else { format!("Schema:\n{schema}\n\n") });
    let seen = format!("{}\n{model}", rec.id);
    let reasoner = reasons_first(&model) || REASONERS.lock().contains(&seen);
    let first = if reasoner { REASONING_MAX_TOKENS } else { MAX_TOKENS };
    let chat = ChatRequest {
        model,
        system,
        messages: vec![Message::user(user)],
        tools: vec![],
        temperature: Some(0.0),
        max_tokens: Some(first),
        reasoning: if reasoner { least_effort(&seen) } else { ReasoningEffort::Default },
    };

    // Tokens counted in the provider's usage, per call: as reported, or
    // estimated when typing cancels the call before the report comes.
    let meters = parking_lot::Mutex::new(Vec::<crate::meter::Meter>::new());
    let run = async {
        let mut a = ask(provider.as_ref(), &chat, &meters, &seen).await?;
        let mut budget = first;
        // Cut off before any text: a model that reasons first. Once more,
        // reasoning as little as it may, with room for that, and
        // remembered for the next time.
        if a.text.trim().is_empty() && at_limit(a.stop.as_deref()) && first < REASONING_MAX_TOKENS {
            tracing::info!(model = %chat.model, "inline completion: no text within {first} output tokens (a model that reasons first); asking again with {REASONING_MAX_TOKENS}");
            REASONERS.lock().insert(seen.clone());
            budget = REASONING_MAX_TOKENS;
            let again = ChatRequest { max_tokens: Some(budget), reasoning: least_effort(&seen), ..chat.clone() };
            a = ask(provider.as_ref(), &again, &meters, &seen).await?;
        }
        match no_answer(&a, &chat.model, budget) {
            Some(e) => Err(e),
            None => Ok(a.text),
        }
    };
    let r = tokio::select! {
        r = tokio::time::timeout(TIMEOUT, run) => r.map_err(|_| AiError::Network("the model took too long".into())).and_then(|r| r),
        _ = cancel.cancelled() => Err(AiError::Cancelled),
    };
    // A failed model call goes to the log (Settings → Updates and logs), as
    // the editor only toasts it once: the provider, the model and the
    // provider's message (keys scrubbed), not the SQL.
    match &r {
        Err(e @ (AiError::Provider(_) | AiError::Auth(_) | AiError::Network(_) | AiError::Internal(_))) => tracing::warn!(
            provider = %rec.name,
            kind = %rec.kind,
            model = %chat.model,
            max_tokens = chat.max_tokens.unwrap_or_default(),
            "inline completion failed: {}",
            crate::trace::scrub_keys(&e.to_string())
        ),
        Err(AiError::Cancelled) | Ok(_) => {}
        Err(e) => tracing::debug!(provider = %rec.name, model = %chat.model, "inline completion not asked: {e}"),
    }
    let (i, o) = meters.lock().iter().map(|m| m.tokens()).fold((0u32, 0u32), |(i, o), (a, b)| (i.saturating_add(a), o.saturating_add(b)));
    if let Err(e) = ws.record_ai_usage(&rec.id, "inline", i, o) {
        tracing::warn!("couldn't record AI usage: {e}");
    }
    Ok(clean(&r?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_chosen_for_inline_completion_wins_over_the_fast_model() {
        assert_eq!(pick_model(Some("gpt-big"), false, Some("gpt-mini"), Some("gpt-x")).as_deref(), Some("gpt-mini"));
        assert_eq!(pick_model(Some("gpt-big"), true, Some("gpt-mini"), Some("gpt-x")).as_deref(), Some("gpt-big"));
        assert_eq!(pick_model(None, true, Some("gpt-mini"), Some("gpt-x")).as_deref(), Some("gpt-mini"));
        assert_eq!(pick_model(Some(" "), true, None, Some("gpt-x")).as_deref(), Some("gpt-x"));
        assert_eq!(pick_model(None, false, None, None), None);
    }

    #[test]
    fn knows_models_that_reason_first() {
        for m in [
            "o4-mini",
            "gpt-5-mini",
            "openai/gpt-5",
            "databricks-gpt-5",
            "system.ai.gpt-5-6-sol",
            "openai-gpt-5",
            "gemini-2.5-flash",
            "deepseek-reasoner",
            "deepseek-r1:7b",
            "qwen3:8b",
            "magistral-small",
            "claude-3-7-sonnet-thinking",
        ] {
            assert!(reasons_first(m), "{m}");
        }
        for m in ["gpt-4.1-mini", "claude-haiku-4-5", "qwen2.5-coder:7b", "gemini-2.0-flash", "databricks-claude-sonnet-4-5", "llama3.1-70b"] {
            assert!(!reasons_first(m), "{m}");
        }
    }

    #[test]
    fn cleans_answers() {
        assert_eq!(clean("```sql\nFROM orders\n```"), "FROM orders");
        assert_eq!(clean(" FROM orders\n"), " FROM orders");
        assert_eq!(clean("<CURSOR>id = 1"), "id = 1");
        assert_eq!(tail("ééé", 3), "é");
        assert_eq!(head("ééé", 3), "é");
    }
}
