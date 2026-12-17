import { describe, expect, it } from "vitest";
import type { ProviderView } from "./types";
import { inlineCapable, inlineTarget, parseInlineAiProvider, reasonsFirst } from "./inlineAi";

const prov = (id: string, kind: string) => ({ id, kind, name: id, has_key: true, config: { auth: { type: "api_key" } }, created_at: 0, updated_at: 0 }) as unknown as ProviderView;
const PROVIDERS = [prov("kiro", "kiro"), prov("ollama", "ollama"), prov("openai", "openai")];
const PANEL = { providerId: "kiro", model: "auto" };

describe("inline completion provider", () => {
  it("reads the saved setting", () => {
    expect(parseInlineAiProvider({ provider_id: "ollama", model: "qwen2.5-coder" })).toEqual({ provider_id: "ollama", model: "qwen2.5-coder" });
    expect(parseInlineAiProvider({ provider_id: "ollama" })).toEqual({ provider_id: "ollama", model: "" });
    expect(parseInlineAiProvider(null)).toBeNull();
    expect(parseInlineAiProvider({ provider_id: "" })).toBeNull();
  });

  it("never offers Kiro", () => {
    expect(inlineCapable(PROVIDERS).map((p) => p.id)).toEqual(["ollama", "openai"]);
  });

  it("asks the chosen provider, its model winning over the fast model; else the AI panel's", () => {
    expect(inlineTarget({ provider_id: "ollama", model: " qwen2.5-coder " }, PROVIDERS, PANEL)).toEqual({ provider_id: "ollama", model: "qwen2.5-coder", exact_model: true });
    expect(inlineTarget({ provider_id: "openai", model: "" }, PROVIDERS, PANEL)).toEqual({ provider_id: "openai", model: null, exact_model: false });
    // None chosen, a removed one, or Kiro: the panel's (the backend says Kiro can't).
    expect(inlineTarget(null, PROVIDERS, PANEL)).toEqual({ provider_id: "kiro", model: "auto", exact_model: false });
    expect(inlineTarget({ provider_id: "gone", model: "x" }, PROVIDERS, PANEL)).toEqual({ provider_id: "kiro", model: "auto", exact_model: false });
    expect(inlineTarget({ provider_id: "kiro", model: "" }, PROVIDERS, PANEL).exact_model).toBe(false);
  });
});

describe("reasonsFirst", () => {
  it("knows the models that reason before answering, as the backend does", () => {
    for (const m of ["o4-mini", "gpt-5-mini", "openai/gpt-5", "databricks-gpt-5", "system.ai.gpt-5-6-sol", "openai-gpt-5", "gemini-2.5-flash", "deepseek-reasoner", "deepseek-r1:7b", "qwen3:8b", "magistral-small", "claude-3-7-sonnet-thinking"])
      expect(reasonsFirst(m), m).toBe(true);
    for (const m of ["gpt-4.1-mini", "claude-haiku-4-5", "qwen2.5-coder:7b", "gemini-2.0-flash", "databricks-claude-sonnet-4-5", "llama3.1-70b", ""]) expect(reasonsFirst(m), m).toBe(false);
  });
});
