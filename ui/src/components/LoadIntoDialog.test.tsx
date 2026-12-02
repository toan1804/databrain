import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { LoadResultArgs, ResultInfo } from "../lib/types";
import { useStore } from "../store";
import { LoadIntoDialog } from "./LoadIntoDialog";

const conn = (id: string, name: string, kind: string) => ({ id, name, env: "dev", config: { kind, read_only: false } });
const info = (truncated: boolean): ResultInfo =>
  ({
    id: "res1",
    columns: [{ name: "id" }, { name: "name" }],
    total_rows: 100,
    complete: !truncated,
    truncated,
    bytes: 0,
    on_disk: false,
    disk_bytes: 0,
  }) as unknown as ResultInfo;

let dry: ReturnType<typeof vi.fn>;

beforeEach(() => {
  useStore.setState({ connections: [conn("pg", "Warehouse", "postgres"), conn("ch", "Events", "clickhouse")] } as never);
  const a = api as unknown as Record<string, unknown>;
  a.checkLoadTarget = vi.fn(async (_c: string, table: string) => ({
    resolved: table,
    table,
    catalog_exists: null,
    schema_exists: null,
    table_exists: true,
    problems: [],
    notes: [],
    respelled: false,
  }));
  dry = vi.fn(async () => ({ ok: true, method: "transaction", connection: "Warehouse", table: "people", table_exists: true, creates_table: false, checks: [], notices: [] }));
  a.dryRunResultLoad = dry;
});

const modeSelect = () => screen.getByRole("combobox", { name: "Mode" }) as HTMLSelectElement;
const targetSelect = () => screen.getByRole("combobox", { name: "Into connection" }) as HTMLSelectElement;

/** Dry run (once the table is checked): the arguments the load would send. */
async function sent(): Promise<LoadResultArgs> {
  const button = screen.getByRole("button", { name: /Dry run/ });
  await waitFor(() => expect(button).toBeEnabled());
  dry.mockClear();
  fireEvent.click(button);
  await waitFor(() => expect(dry).toHaveBeenCalledTimes(1));
  return dry.mock.calls[0][1] as LoadResultArgs;
}

describe("load into dialog", () => {
  it("sends key columns only for a mode that matches by key", async () => {
    render(<LoadIntoDialog info={info(false)} sql="select * from people" onClose={() => {}} />);
    fireEvent.change(targetSelect(), { target: { value: "pg" } });
    fireEvent.change(modeSelect(), { target: { value: "merge" } });
    expect(screen.getByRole("button", { name: /Dry run/ })).toBeDisabled();
    fireEvent.click(screen.getByRole("checkbox", { name: "id" }));
    expect(await sent()).toMatchObject({ target_connection_id: "pg", table: "people", mode: "merge", key_columns: ["id"] });
    // Back to Insert: the keys ticked for Merge aren't sent.
    fireEvent.change(modeSelect(), { target: { value: "append" } });
    expect(await sent()).toMatchObject({ mode: "append", key_columns: [] });
  });

  it("puts a ClickHouse target back on Insert", async () => {
    render(<LoadIntoDialog info={info(false)} sql="select * from people" onClose={() => {}} />);
    fireEvent.change(targetSelect(), { target: { value: "pg" } });
    fireEvent.change(modeSelect(), { target: { value: "merge" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "id" }));
    fireEvent.change(targetSelect(), { target: { value: "ch" } });
    await waitFor(() => expect(modeSelect().value).toBe("append"));
    expect([...modeSelect().options].map((o) => o.value)).not.toContain("merge");
    expect(await sent()).toMatchObject({ target_connection_id: "ch", mode: "append", key_columns: [] });
  });

  it("sends \"No rows empties the table\" only for the modes it applies to", async () => {
    render(<LoadIntoDialog info={info(false)} sql="select * from people" onClose={() => {}} />);
    fireEvent.change(targetSelect(), { target: { value: "pg" } });
    expect(screen.queryByRole("checkbox", { name: "No rows empties the table" })).toBeNull();
    expect(await sent()).toMatchObject({ mode: "append", empty_clears: false });
    for (const mode of ["truncate", "replace"]) {
      fireEvent.change(modeSelect(), { target: { value: mode } });
      const box = screen.getByRole("checkbox", { name: "No rows empties the table" }) as HTMLInputElement;
      expect(box.checked).toBe(false);
      expect(await sent()).toMatchObject({ mode, empty_clears: false });
      fireEvent.click(box);
      expect(await sent()).toMatchObject({ mode, empty_clears: true });
      fireEvent.click(box);
    }
    fireEvent.change(modeSelect(), { target: { value: "sync" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "id" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "No rows empties the table" }));
    expect(await sent()).toMatchObject({ mode: "sync", key_columns: ["id"], empty_clears: true });
    // Back to Insert: not sent as on.
    fireEvent.change(modeSelect(), { target: { value: "append" } });
    expect(await sent()).toMatchObject({ mode: "append", empty_clears: false });
  });

  it("loads every row of a cut result unless told otherwise", async () => {
    const { unmount } = render(<LoadIntoDialog info={info(true)} sql="select * from people" onClose={() => {}} />);
    fireEvent.change(targetSelect(), { target: { value: "pg" } });
    expect(await sent()).toMatchObject({ every_row: true });
    fireEvent.click(screen.getByRole("radio", { name: /Only the 100 rows/ }));
    expect(await sent()).toMatchObject({ every_row: false });
    unmount();
    render(<LoadIntoDialog info={info(false)} sql="select * from people" onClose={() => {}} />);
    fireEvent.change(targetSelect(), { target: { value: "pg" } });
    expect(await sent()).toMatchObject({ every_row: false });
    expect(screen.queryByRole("radio")).toBeNull();
  });
});
