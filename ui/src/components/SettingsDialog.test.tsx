import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { AiProviderRecord, ProviderView } from "../lib/types";
import { useStore } from "../store";
import { PROVIDER_KINDS, ProviderForm, splitRoute } from "./SettingsDialog";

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

  it("Databricks through Unity Gateway: the gateway's path goes with the workspace, and model services are the models", async () => {
    useStore.setState({ toasts: [] });
    const save = vi
      .spyOn(api, "aiSaveProvider")
      .mockImplementation(async (r: AiProviderRecord) => ({ ...r, id: "p3", created_at: 1, updated_at: 1 }));
    vi.spyOn(api, "aiListModels").mockResolvedValue([]);
    const onSaved = vi.fn(async () => {});
    render(<ProviderForm initial={null} onSaved={onSaved} onDeleted={async () => {}} />);

    fireEvent.click(screen.getByRole("button", { name: "Databricks" }));
    fireEvent.change(screen.getByLabelText("Route"), { target: { value: "1" } });
    expect(screen.getByText(/EXECUTE on the model service/)).toBeInTheDocument();
    expect(screen.getByText("Default model (model service)")).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Workspace URL (required)"), { target: { value: "https://dbc-1.cloud.databricks.com/" } });
    fireEvent.change(screen.getByLabelText("Personal access token"), { target: { value: "dapi-secret" } });
    fireEvent.click(screen.getByRole("button", { name: /Add provider/ }));

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith("p3"));
    const [rec] = save.mock.calls[0];
    expect(rec.config.base_url).toBe("https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1");
    expect(rec.config.default_model).toBe("system.ai.claude-sonnet-4-5");
  });

  it("a pasted gateway URL picks Unity Gateway, and a saved one opens on it", () => {
    render(<ProviderForm initial={null} onSaved={async () => {}} onDeleted={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Databricks" }));
    const address = screen.getByLabelText("Workspace URL (required)") as HTMLInputElement;
    fireEvent.change(address, { target: { value: "https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1" } });
    expect(address.value).toBe("https://dbc-1.cloud.databricks.com");
    expect((screen.getByLabelText("Route") as HTMLSelectElement).value).toBe("1");
    expect(screen.getByPlaceholderText("system.ai.claude-sonnet-4-5")).toBeInTheDocument();
    cleanup();

    const saved: ProviderView = {
      id: "p4",
      kind: "databricks",
      name: "Gateway",
      has_key: true,
      created_at: 1,
      updated_at: 1,
      config: {
        base_url: "https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1",
        auth: "api_key",
        default_model: "main.ai.bot",
        fast_model: null,
        api_version: null,
        extra_headers: {},
        max_output_tokens: null,
      },
    };
    vi.spyOn(api, "aiListModels").mockResolvedValue([]);
    render(<ProviderForm initial={saved} onSaved={async () => {}} onDeleted={async () => {}} />);
    expect((screen.getByLabelText("Workspace URL (required)") as HTMLInputElement).value).toBe("https://dbc-1.cloud.databricks.com");
    expect((screen.getByLabelText("Route") as HTMLSelectElement).value).toBe("1");
  });

  it("Snowflake through Cortex AI Gateway: the gateway's path goes with the account", async () => {
    useStore.setState({ toasts: [] });
    const save = vi
      .spyOn(api, "aiSaveProvider")
      .mockImplementation(async (r: AiProviderRecord) => ({ ...r, id: "p5", created_at: 1, updated_at: 1 }));
    vi.spyOn(api, "aiListModels").mockResolvedValue([]);
    const onSaved = vi.fn(async () => {});
    render(<ProviderForm initial={null} onSaved={onSaved} onDeleted={async () => {}} />);

    fireEvent.click(screen.getByRole("button", { name: "Snowflake Cortex" }));
    fireEvent.change(screen.getByLabelText("Route"), { target: { value: "1" } });
    expect(screen.getByText(/USAGE on the gateway/)).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Account (required)"), { target: { value: "myorg-myaccount" } });
    fireEvent.change(screen.getByLabelText("Programmatic access token"), { target: { value: "pat" } });
    fireEvent.click(screen.getByRole("button", { name: /Add provider/ }));

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith("p5"));
    expect(save.mock.calls[0][0].config.base_url).toBe("myorg-myaccount/api/v2/aigateways/SNOWFLAKE/v1");
    const sf = PROVIDER_KINDS.find((k) => k.kind === "snowflake_cortex")!;
    expect(splitRoute(sf, "https://a.snowflakecomputing.com/api/v2/aigateways/snowflake/v1")).toEqual({ address: "https://a.snowflakecomputing.com", route: 1 });
  });

  it("splits a route's path off the address", () => {
    const dbx = PROVIDER_KINDS.find((k) => k.kind === "databricks")!;
    expect(splitRoute(dbx, "https://h.cloud.databricks.com")).toEqual({ address: "https://h.cloud.databricks.com", route: 0 });
    expect(splitRoute(dbx, "https://h.cloud.databricks.com/AI-Gateway/mlflow/v1/")).toEqual({ address: "https://h.cloud.databricks.com", route: 1 });
    const openai = PROVIDER_KINDS.find((k) => k.kind === "openai")!;
    expect(splitRoute(openai, "https://x/ai-gateway/mlflow/v1")).toEqual({ address: "https://x/ai-gateway/mlflow/v1", route: 0 });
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
