// Glue between the page and the jactionlint wasm module built from crates/jactionlint-wasm (`mise run docs:wasm`
// writes it, with its wasm-bindgen glue, to docs/public/playground).
//
// loadLinter instantiates the module once and installs window.runActionlint(source, day?), which lints and reports
// through a swappable `hooks` object (getSource, onCheckCompleted, showError, dismissLoading), so the module is
// instantiated once even if the component is remounted. It is shared with the node tests, which load the same wasm.

export interface LintError {
  id: string;
  message: string;
  line: number;
  column: number;
  /** "error", "warn" or "info" */
  severity?: string;
}

export interface Hooks {
  getSource(): string;
  onCheckCompleted(errors: LintError[]): void;
  showError(message: string): void;
  dismissLoading(): void;
}

export const hooks: Hooks = {
  getSource: () => "",
  onCheckCompleted: () => {},
  showError: () => {},
  dismissLoading: () => {},
};

type Win = Record<string, any>;

let loading: Promise<void> | null = null;

/** The exports of the wasm-bindgen glue of crates/jactionlint-wasm (playground/jactionlint_wasm.js). */
export interface RustGlue {
  default(input: { module_or_path: BufferSource | Promise<Response> }): Promise<unknown>;
  /** The findings as a JSON array of LintError. Throws the text of an error. */
  lint(source: string, day: string): string;
}

/**
 * Instantiate the linter (once) and install window.runActionlint, which lints and reports to onCheckCompleted, or to
 * showError. It lints the source of the editor once it is ready. `module` is the wasm bytes or a promise of a fetch
 * Response.
 */
export function loadLinter(
  glue: RustGlue,
  module: BufferSource | Promise<Response>,
  win: Win = globalThis as Win,
): Promise<void> {
  if (loading) return loading;
  loading = (async () => {
    await glue.default({ module_or_path: module });
    win.runActionlint = (source: string, day?: string) => {
      let errs: LintError[];
      try {
        errs = JSON.parse(glue.lint(source, day ?? ""));
      } catch (e) {
        hooks.showError(e instanceof Error ? e.message : String(e));
        return;
      }
      hooks.onCheckCompleted(errs);
    };
    hooks.dismissLoading();
    win.runActionlint(hooks.getSource(), "");
  })().catch((e) => {
    loading = null;
    throw e;
  });
  return loading;
}

// runLint lints the source as of the day (YYYY-MM-DD), or as of now without one.
export function runLint(source: string, win: Win = globalThis as Win, day?: string): void {
  if (typeof win.runActionlint !== "function") {
    throw new Error("jactionlint wasm is not loaded yet");
  }
  win.runActionlint(source, day ?? "");
}
