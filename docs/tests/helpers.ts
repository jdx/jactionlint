import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { hooks, loadLinter, runLint, type LintError, type RustGlue } from "../.vitepress/theme/playground/wasm";

const docsDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
/** The build of crates/jactionlint-wasm and its wasm-bindgen glue, written by `mise run docs:wasm`. */
export const wasmDir = resolve(docsDir, "public/playground");
export const wasmGlue = resolve(wasmDir, "jactionlint_wasm.js");
export const wasmFile = resolve(wasmDir, "jactionlint_wasm_bg.wasm");
export const checksMd = resolve(docsDir, "checks.md");

const checkChecksRs = "crates/xtask/src/check_checks.rs";

// exampleDay is the day `cargo xtask check-checks` lints the examples of docs/checks.md on (`example_day` in
// crates/xtask/src/check_checks.rs, a number of days since the Unix epoch), as YYYY-MM-DD. A permalink is linted on
// the same day, so that a date-dependent check gives the documented output.
export function exampleDay(): string {
  const src = readFileSync(resolve(docsDir, "..", checkChecksRs), "utf8");
  const m = src.match(/fn example_day\(\) -> SystemTime \{\s*UNIX_EPOCH \+ Duration::from_secs\(([\d_]+) \* 86_400\)/);
  if (!m) throw new Error(`example_day is not found in ${checkChecksRs}`);
  const days = Number(m[1].replaceAll("_", ""));
  return new Date(days * 86_400_000).toISOString().slice(0, 10);
}

/** Load the real linter (crates/jactionlint-wasm, built by `mise run docs:wasm`) the way the browser page does. */
export async function loadRealLinter(): Promise<(source: string, day?: string) => LintError[]> {
  if (!existsSync(wasmFile) || !existsSync(wasmGlue)) {
    throw new Error(`${wasmFile} and jactionlint_wasm.js are missing. Build them first: mise run docs:wasm`);
  }
  const glue = (await import(pathToFileURL(wasmGlue).href)) as RustGlue;
  const win: Record<string, unknown> = {};
  let current: LintError[] | null = null;
  hooks.onCheckCompleted = (errs) => (current = errs);
  hooks.showError = (msg) => {
    throw new Error(`wasm reported: ${msg}`);
  };
  // The linter lints the source of getSource() once on startup
  hooks.getSource = () => "on: push\njobs: {}\n";
  await loadLinter(glue, readFileSync(wasmFile), win);
  if (current === null) throw new Error("wasm did not lint on startup");

  return (source, day) => {
    current = null;
    runLint(source, win, day);
    if (current === null) throw new Error("runActionlint did not report a result");
    return current;
  };
}
