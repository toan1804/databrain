import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import { cronProblem, timeZoneProblem } from "../../lib/jobGraph";
import type { Job, JobSchedule } from "../../lib/types";
import { useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { applyPatch } from "./shared";
import { SettingsView, terminalCommand } from "./SettingsView";

const job = (schedule: Partial<JobSchedule> = {}, extra: Partial<Job> = {}): Job =>
  ({
    id: "j1",
    name: "Daily sales",
    nodes: [{ id: "n1", name: "sales", kind: "query", sql: "select 1", x: 0, y: 0, load_mode: "append", connection_id: null }],
    edges: [],
    schedule: { enabled: true, mode: "daily", minutes: 60, at: "10:00", weekdays: [], ...schedule },
    created_at: 0,
    updated_at: 0,
    ...extra,
  }) as Job;

function show(j: Job, names: string[] = []) {
  const onChange = vi.fn();
  render(<SettingsView job={j} nextRunAt={null} paramNames={names} onChange={onChange} onRunWith={() => {}} />);
  return onChange;
}

describe("job schedule & settings", () => {
  beforeEach(() => {
    vi.spyOn(api, "checkJobCron").mockImplementation(async (c) => cronProblem(c));
    vi.spyOn(api, "checkJobTimeZone").mockImplementation(async (z) => timeZoneProblem(z));
    vi.spyOn(api, "jobTimeZones").mockResolvedValue(["UTC"]);
    useStore.setState({ paramSets: [], loadParamSets: async () => {} } as never);
  });
  afterEach(() => {
    vi.restoreAllMocks();
    useJobs.setState({ jobs: [] });
  });

  it("says the schedule in one sentence; Change… opens the editor", () => {
    show(job());
    expect(screen.getByText("Every day at 10:00")).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Schedule kind" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Change…" }));
    expect(screen.getByRole("group", { name: "Schedule kind" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("group", { name: "Schedule kind" })).toBeNull();
  });

  it("the switch turns the schedule off and on; off, it offers to set one", () => {
    const j = job();
    let onChange = show(j);
    fireEvent.click(screen.getByRole("switch", { name: "Run on a schedule" }));
    expect(applyPatch(j, onChange.mock.lastCall![0]).schedule.enabled).toBe(false);
    document.body.innerHTML = "";
    const off = job({ enabled: false });
    onChange = show(off);
    expect(screen.getByText("Not scheduled")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Set a schedule…" }));
    expect(applyPatch(off, onChange.mock.calls[0][0]).schedule.enabled).toBe(true);
    expect(screen.getByRole("group", { name: "Schedule kind" })).toBeInTheDocument();
  });

  it("folds the rarely used options, each with what it holds", () => {
    useJobs.setState({ jobs: [{ id: "j0", name: "Extract", node_count: 1, step_names: [], schedule: job().schedule, updated_at: 0 }] as never });
    show(job({ after_jobs: ["j0"] }, { limits: { step_timeout_secs: 600, retries: 2 }, params: { region: { value: "APAC", raw: false } } }), ["region"]);
    expect(screen.getByRole("button", { name: /Run after/ })).toHaveTextContent("Extract");
    expect(screen.getByRole("button", { name: /Limits/ })).toHaveTextContent("Step 10m · 2 retries");
    expect(screen.getByRole("button", { name: /Parameters/ })).toHaveTextContent(":region = APAC");
    // Folded: the fields show once opened.
    expect(screen.queryByLabelText("Step time limit")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Limits/ }));
    expect(screen.getByLabelText("Step time limit")).toHaveValue("10m");
  });

  it("warns only when something is wrong: a browser sign-in on a scheduled job", () => {
    show(job());
    expect(screen.queryByRole("note")).toBeNull();
  });

  it("gives the command that runs it from a terminal", () => {
    expect(terminalCommand(job(), [])).toBe('dbr jobs run "Daily sales"');
    expect(terminalCommand({ ...job(), name: 'Say "hi" $HOME' }, [], "Prod")).toBe('dbr jobs run "Say \\"hi\\" \\$HOME" --set "Prod"');
    expect(terminalCommand(job(), ["run_date"])).toMatch(/ --param run_date=\d{4}-\d{2}-\d{2}$/);
  });
});
