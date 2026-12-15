import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { AuditEntry } from "../lib/types";
import { AiAuditLog } from "./AiAuditLog";

const LONG = `SELECT ${Array.from({ length: 40 }, (_, i) => `col_${i}`).join(", ")} FROM orders WHERE created_at > now() - interval '7 days'`;
const entry = (id: number, summary: string | null, args: AuditEntry["args"]): AuditEntry => ({
  id,
  session_id: null,
  connection_id: null,
  tool: "run_query",
  args,
  decision: "approved",
  summary,
  created_at: Date.now(),
});

describe("the AI audit log", () => {
  it("shows a whole long summary and the arguments when a line is opened, and hides them again", async () => {
    vi.spyOn(api, "aiAudit").mockResolvedValue([entry(1, LONG, { sql: LONG, limit: 100 })]);
    render(<AiAuditLog />);
    const line = await screen.findByRole("button", { expanded: false });
    expect(screen.queryByLabelText("Arguments")).toBeNull();

    const user = userEvent.setup();
    await user.click(line);
    expect(line).toHaveAttribute("aria-expanded", "true");
    // The summary in full, not cut, and every argument.
    expect(screen.getAllByText(LONG).some((el) => !el.className.includes("truncate"))).toBe(true);
    const args = screen.getByLabelText("Arguments");
    expect(JSON.parse(args.textContent!)).toEqual({ sql: LONG, limit: 100 });

    await user.click(line);
    expect(line).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByLabelText("Arguments")).toBeNull();
  });

  it("opens a line without a summary on its arguments", async () => {
    vi.spyOn(api, "aiAudit").mockResolvedValue([entry(2, null, { table: "orders" })]);
    render(<AiAuditLog />);
    await userEvent.setup().click(await screen.findByRole("button", { expanded: false }));
    expect(JSON.parse(screen.getByLabelText("Arguments").textContent!)).toEqual({ table: "orders" });
  });
});
