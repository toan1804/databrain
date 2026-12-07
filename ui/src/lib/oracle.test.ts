import { describe, expect, it } from "vitest";
import { isInstantClient, usesGoOraHelper } from "./oracle";

describe("Oracle driver option", () => {
  it("reads thick as Instant Client, as the app does; anything else is thin", () => {
    expect(["instant_client", "thick", " thick "].map(isInstantClient)).toEqual([true, true, true]);
    expect(["", "thin", undefined, null, "oci"].map(isInstantClient)).toEqual([false, false, false, false, false]);
  });

  it("uses the go-ora helper when it is chosen or given go-ora's options, as the app does", () => {
    expect(usesGoOraHelper("thin_helper", "")).toBe(true);
    expect(usesGoOraHelper(" thin_helper ", null)).toBe(true);
    expect(usesGoOraHelper("", "SSL=true")).toBe(true);
    expect(usesGoOraHelper(undefined, "  ")).toBe(false);
    expect(usesGoOraHelper("thin", "")).toBe(false);
    // Instant Client doesn't read them.
    expect(usesGoOraHelper("instant_client", "SSL=true")).toBe(false);
  });
});
