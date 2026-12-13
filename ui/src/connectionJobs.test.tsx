import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ConnectionJobStep } from "./lib/bindings/ConnectionJobStep";

const calls: [string, string, boolean][] = [];
let steps: ConnectionJobStep[] = [];
vi.mock("./lib/api", () => ({
  isTauri: () => true,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onOracleAgent: async () => () => {},
  api: new Proxy(
    {
      connectionJobSteps: async () => steps,
      renameJobPartRefs: async (id: string, old: string, apply: boolean) => (calls.push([id, old, apply]), steps),
    } as Record<string, unknown>,
    { get: (t, name) => t[name as string] ?? (async () => undefined) },
  ),
}));

const { useStore } = await import("./store");
const { jobStepsUsing, offerPartRename, stepList } = await import("./store/connectionJobs");

const step = (job: string, name: string): ConnectionJobStep => ({ job_id: job, job_name: job, step_id: name, step_name: name, by_part: true });

beforeEach(() => {
  calls.length = 0;
  steps = [];
  useStore.setState({ confirm: null, connections: [{ id: "c1", name: "Sales PG" }] as never });
});

describe("connections used by job steps", () => {
  it("names the steps a delete breaks, and nothing when none uses it", async () => {
    expect(await jobStepsUsing("c1")).toBeNull();
    steps = [step("Daily", "orders"), step("Daily", "fx")];
    expect(await jobStepsUsing("c1")).toBe("2 job steps use it and will fail until changed: Daily · orders, Daily · fx.");
    expect(stepList(Array.from({ length: 7 }, (_, i) => step("J", `s${i}`)))).toBe("J · s0, J · s1, J · s2, J · s3, J · s4 and 2 more");
  });

  it("offers a renamed connection's new name to the steps whose parts name the old one", async () => {
    await offerPartRename("c1", "sales");
    expect(useStore.getState().confirm).toBeNull();
    expect(calls).toEqual([["c1", "sales", false]]);
    steps = [step("Daily", "orders")];
    await offerPartRename("c1", "sales");
    const ask = useStore.getState().confirm!;
    expect(ask.title).toBe("Update the job steps that name @sales?");
    expect(ask.reasons.join(" ")).toContain('name it "Sales PG"');
    // Nothing changes until confirmed.
    expect(calls.map((c) => c[2])).toEqual([false, false]);
    const changed: string[] = [];
    const on = (e: Event) => changed.push((e as CustomEvent<{ id: string }>).detail.id);
    window.addEventListener("db:job-changed", on);
    ask.onConfirm();
    await vi.waitFor(() => expect(calls.at(-1)).toEqual(["c1", "sales", true]));
    await vi.waitFor(() => expect(changed).toEqual(["Daily"]));
    window.removeEventListener("db:job-changed", on);
  });
});
