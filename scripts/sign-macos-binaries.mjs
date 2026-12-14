#!/usr/bin/env node
// Tauri's beforeBundleCommand: on macOS, signs ad hoc every binary of the app
// crate that has no signature yet, before the bundler signs the app as a
// whole (bundle.macOS.signingIdentity "-"). The Apple Silicon linker signs
// what it links; on Intel nothing is signed, and the bundle's signature then
// fails on the helpers in Contents/MacOS ("code object is not signed at all,
// In subcomponent: …/dbr"). A binary already signed (by the linker, or with
// a Developer ID) is left as it is. Elsewhere it does nothing.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform !== "darwin") process.exit(0);

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const bins = [...readFileSync(join(root, "crates/app/Cargo.toml"), "utf8").matchAll(/\[\[bin\]\]\s*\nname\s*=\s*"([^"]+)"/g)].map((m) => m[1]);
const profile = process.env.TAURI_ENV_DEBUG === "true" ? "debug" : "release";
const triple = process.env.TAURI_ENV_TARGET_TRIPLE;
const dirs = [triple && join(root, "target", triple, profile), join(root, "target", profile)].filter((d) => d && existsSync(d));

const run = (args) => spawnSync("codesign", args, { encoding: "utf8" });
let signed = 0;
for (const dir of dirs.slice(0, 1)) {
  for (const name of bins) {
    const bin = join(dir, name);
    if (!existsSync(bin)) continue;
    if (run(["--verify", bin]).status === 0) continue;
    const r = run(["--force", "--sign", "-", bin]);
    if (r.status !== 0) {
      console.error(`couldn't sign ${bin}: ${r.stderr}`);
      process.exit(1);
    }
    signed++;
    console.log(`signed ad hoc: ${bin}`);
  }
}
if (!signed) console.log("macOS binaries: all signed already");
