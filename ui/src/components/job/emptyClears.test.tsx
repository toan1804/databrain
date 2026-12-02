import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Job, JobNode } from "../../lib/types";
import { useStore } from "../../store";
import { LoadFields } from "./LoadFields";

const node = (patch: Partial<JobNode>): JobNode => ({ id: "n1", name: "load", kind: "load", sql: "", x: 0, y: 0, load_mode: "append", ...patch }) as JobNode;
const job = { id: "j1", name: "job", nodes: [], edges: [] } as unknown as Job;

describe("load step: no rows empties the table", () => {
  afterEach(() => useStore.setState({ connections: [] }));

  it("is offered off for the modes that would empty the table, and saved when turned on", () => {
    useStore.setState({ connections: [] } as never);
    for (const mode of ["truncate", "replace", "sync"] as const) {
      const onChange = vi.fn();
      const { unmount } = render(<LoadFields job={job} node={node({ load_mode: mode })} onChange={onChange} />);
      const box = screen.getByRole("checkbox", { name: "No rows empties the table" }) as HTMLInputElement;
      expect(box.checked, mode).toBe(false);
      fireEvent.click(box);
      expect(onChange, mode).toHaveBeenCalledWith({ load_empty_clears: true });
      unmount();
    }
    const onChange = vi.fn();
    const { unmount } = render(<LoadFields job={job} node={node({ load_mode: "truncate", load_empty_clears: true })} onChange={onChange} />);
    const box = screen.getByRole("checkbox", { name: "No rows empties the table" }) as HTMLInputElement;
    expect(box.checked).toBe(true);
    fireEvent.click(box);
    expect(onChange).toHaveBeenCalledWith({ load_empty_clears: false });
    unmount();
    for (const mode of ["append", "update", "merge"] as const) {
      const { unmount } = render(<LoadFields job={job} node={node({ load_mode: mode })} onChange={() => {}} />);
      expect(screen.queryByRole("checkbox", { name: "No rows empties the table" }), mode).toBeNull();
      unmount();
    }
  });
});
