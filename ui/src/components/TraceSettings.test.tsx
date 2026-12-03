import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import { TRACE_SESSION_IDS_SETTING, TRACE_SETTING, TraceSettings, traceOn } from "./TraceSettings";

describe("the trace setting", () => {
  it("is on unless saved as off", () => {
    expect([traceOn(undefined), traceOn(true), traceOn("x"), traceOn(false)]).toEqual([true, true, true, false]);
  });

  it("shows the saved value and saves a change", async () => {
    vi.spyOn(api, "getSettings").mockResolvedValue({ [TRACE_SETTING]: false } as never);
    const saved: unknown[] = [];
    vi.spyOn(api, "setSetting").mockImplementation(async (k, v) => void saved.push([k, v]));
    render(<TraceSettings />);
    const box = screen.getByRole("checkbox", { name: "Trace queries" });
    await waitFor(() => expect(box).not.toBeChecked());
    await userEvent.setup().click(box);
    expect(saved).toEqual([[TRACE_SETTING, true]]);
  });

  it("finds runs again only when asked, and only while traces are on", async () => {
    vi.spyOn(api, "getSettings").mockResolvedValue({} as never);
    const saved: unknown[] = [];
    vi.spyOn(api, "setSetting").mockImplementation(async (k, v) => void saved.push([k, v]));
    render(<TraceSettings />);
    const user = userEvent.setup();
    const ids = screen.getByRole("checkbox", { name: "Find runs again on the server" });
    await waitFor(() => expect(ids).not.toBeChecked());
    await user.click(ids);
    expect(saved).toEqual([[TRACE_SESSION_IDS_SETTING, true]]);
    await user.click(screen.getByRole("checkbox", { name: "Trace queries" }));
    expect(ids).toBeDisabled();
  });
});
