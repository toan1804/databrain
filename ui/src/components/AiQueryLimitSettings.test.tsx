import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

let saved: Record<string, unknown> = {};
const sets: [string, unknown][] = [];
vi.mock("../lib/api", async (orig) => ({
  ...(await orig<typeof import("../lib/api")>()),
  api: {
    getSettings: async () => ({ ...saved }),
    setSetting: async (key: string, value: unknown) => {
      sets.push([key, value]);
    },
  },
}));

const { AiQueryLimitSettings, AI_QUERY_TIME_LIMIT_SETTING, limitFromSetting, parseLimitMinutes } = await import("./AiQueryLimitSettings");

const field = () => screen.getByLabelText("Query time limit for the assistant and MCP clients (minutes)") as HTMLInputElement;
const box = () => screen.getByRole("checkbox") as HTMLInputElement;

beforeEach(() => {
  saved = {};
  sets.length = 0;
});

describe("the assistant's query time limit", () => {
  it("reads whole minutes from 1 to 24 h, nothing else", () => {
    expect(parseLimitMinutes("10")).toBe(10);
    expect(parseLimitMinutes(" 1440 ")).toBe(1440);
    for (const bad of ["", "0", "1441", "2.5", "-3", "ten", "1e2"]) expect(parseLimitMinutes(bad)).toBeNull();
  });

  it("shows the saved seconds as minutes, 0 as off, nothing saved as the default", () => {
    expect(limitFromSetting(undefined)).toEqual({ on: true, minutes: 10 });
    expect(limitFromSetting(0)).toEqual({ on: false, minutes: 10 });
    expect(limitFromSetting(1800)).toEqual({ on: true, minutes: 30 });
    expect(limitFromSetting(0.2)).toEqual({ on: true, minutes: 1 });
  });

  it("defaults to 10 minutes and saves a valid change in seconds", async () => {
    render(<AiQueryLimitSettings />);
    expect(field().value).toBe("10");
    expect(box().checked).toBe(true);
    fireEvent.change(field(), { target: { value: "30" } });
    await waitFor(() => expect(sets).toEqual([[AI_QUERY_TIME_LIMIT_SETTING, 1800]]));
    expect(field().getAttribute("aria-invalid")).toBe("false");
  });

  it("refuses an empty or out-of-range value without saving it", async () => {
    render(<AiQueryLimitSettings />);
    for (const bad of ["", "0", "2000", "abc"]) {
      fireEvent.change(field(), { target: { value: bad } });
      expect(field().getAttribute("aria-invalid")).toBe("true");
    }
    expect(sets).toEqual([]);
  });

  it("unchecked saves no limit (0); checked again saves the minutes shown", async () => {
    saved = { [AI_QUERY_TIME_LIMIT_SETTING]: 900 };
    render(<AiQueryLimitSettings />);
    await waitFor(() => expect(field().value).toBe("15"));
    fireEvent.click(box());
    expect(field().disabled).toBe(true);
    fireEvent.click(box());
    await waitFor(() => expect(sets).toEqual([
      [AI_QUERY_TIME_LIMIT_SETTING, 0],
      [AI_QUERY_TIME_LIMIT_SETTING, 900],
    ]));
  });

  it("shows a saved 0 as off", async () => {
    saved = { [AI_QUERY_TIME_LIMIT_SETTING]: 0 };
    render(<AiQueryLimitSettings />);
    await waitFor(() => expect(box().checked).toBe(false));
    expect(field().disabled).toBe(true);
  });
});
