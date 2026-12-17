import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { AiProviderRecord } from "../lib/types";
import { useStore } from "../store";
import { ProviderForm } from "./SettingsDialog";

afterEach(() => vi.restoreAllMocks());

describe("ProviderForm: data platforms", () => {
  it("asks for the workspace URL and a personal access token, and saves them", async () => {
    useStore.setState({ toasts: [] });
    const save = vi
      .spyOn(api, "aiSaveProvider")
      .mockImplementation(async (r: AiProviderRecord) => ({ ...r, id: "p1", created_at: 1, updated_at: 1 }));
    vi.spyOn(api, "aiListModels").mockResolvedValue([]);
    const onSaved = vi.fn(async () => {});
    render(<ProviderForm initial={null} onSaved={onSaved} onDeleted={async () => {}} />);

    fireEvent.click(screen.getByRole("button", { name: "Databricks" }));
    expect(screen.getByText(/prompts stay in your account/)).toBeInTheDocument();
    expect(screen.getByText("Default model (serving endpoint)")).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Workspace URL (required)"), { target: { value: "https://dbc-1234abcd-5678.cloud.databricks.com" } });
    fireEvent.change(screen.getByLabelText("Personal access token"), { target: { value: "dapi-secret" } });
    fireEvent.click(screen.getByRole("button", { name: /Add provider/ }));

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith("p1"));
    const [rec, key] = save.mock.calls[0];
    expect(rec.kind).toBe("databricks");
    expect(rec.name).toBe("Databricks");
    expect(rec.config.base_url).toBe("https://dbc-1234abcd-5678.cloud.databricks.com");
    expect(rec.config.auth).toBe("api_key");
    expect(rec.config.default_model).toBe("databricks-claude-sonnet-4-5");
    expect(key).toBe("dapi-secret");
  });

  it("asks Snowflake Cortex for the account and a programmatic access token", async () => {
    useStore.setState({ toasts: [] });
    const save = vi
      .spyOn(api, "aiSaveProvider")
      .mockImplementation(async (r: AiProviderRecord) => ({ ...r, id: "p2", created_at: 1, updated_at: 1 }));
    vi.spyOn(api, "aiListModels").mockResolvedValue([]);
    const onSaved = vi.fn(async () => {});
    render(<ProviderForm initial={null} onSaved={onSaved} onDeleted={async () => {}} />);

    fireEvent.click(screen.getByRole("button", { name: "Snowflake Cortex" }));
    expect(screen.getByText(/SNOWFLAKE\.CORTEX_USER/)).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Account (required)"), { target: { value: "myorg-myaccount" } });
    fireEvent.change(screen.getByLabelText("Programmatic access token"), { target: { value: "pat-secret" } });
    fireEvent.click(screen.getByRole("button", { name: /Add provider/ }));

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith("p2"));
    const [rec, key] = save.mock.calls[0];
    expect(rec.kind).toBe("snowflake_cortex");
    expect(rec.config.base_url).toBe("myorg-myaccount");
    expect(rec.config.default_model).toBe("claude-sonnet-4-5");
    expect(key).toBe("pat-secret");
  });

  it("keeps the base URL field for other providers", () => {
    render(<ProviderForm initial={null} onSaved={async () => {}} onDeleted={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "OpenAI-compatible" }));
    expect(screen.getByText(/Base URL \(required\)/)).toBeInTheDocument();
    expect(screen.queryByLabelText("Workspace URL (required)")).not.toBeInTheDocument();
    expect(screen.getByPlaceholderText("Paste key")).toBeInTheDocument();
    expect(screen.queryByLabelText("Personal access token")).not.toBeInTheDocument();
  });
});
