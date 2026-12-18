// Syntax highlighting for the code blocks of the home page (theme/HomePage.vue).
import type { MarkdownOptions } from "vitepress";

type Language = NonNullable<MarkdownOptions["languages"]>[number];
type Transformer = NonNullable<MarkdownOptions["codeTransformers"]>[number];

/**
 * The default text format of arbitre, colored the way a terminal shows it: the position and the rule ID of a
 * finding dimmed, the message bold and the ^~~~ marker green. Use it as ```arbitre-output.
 *
 *   test.yaml:3:5: unexpected key "branch" for "push" section. ... [workflow-syntax]
 *     |
 *   3 |     branch: main
 *     |     ^~~~~~~
 */
export const arbitreOutput: Language = {
  name: "arbitre-output",
  scopeName: "text.arbitre-output",
  patterns: [
    {
      match: "^(.+?)(:)(\\d+)(:)(\\d+)(:) (.*) (\\[[a-z0-9-]+\\])$",
      captures: {
        1: { name: "variable.path.arbitre-output" },
        2: { name: "comment.separator.arbitre-output" },
        3: { name: "constant.numeric.line.arbitre-output" },
        4: { name: "comment.separator.arbitre-output" },
        5: { name: "constant.numeric.column.arbitre-output" },
        6: { name: "comment.separator.arbitre-output" },
        7: { name: "markup.bold.message.arbitre-output" },
        8: { name: "comment.rule.arbitre-output" },
      },
    },
    {
      match: "^(\\s*\\|)(\\s*)(\\^~*)$",
      captures: {
        1: { name: "comment.gutter.arbitre-output" },
        3: { name: "entity.name.tag.marker.arbitre-output" },
      },
    },
    {
      match: "^(\\s*\\d+ \\|)",
      captures: { 1: { name: "comment.gutter.arbitre-output" } },
    },
    { match: "^\\s*\\|$", name: "comment.gutter.arbitre-output" },
  ],
};

/**
 * The transcript of `arbitre run`: the labels of the jobs and the steps dimmed, what a step runs bold, and the
 * result of a job or a step in the color of the result. The output of a step keeps the color of the text. Use it as
 * ```arbitre-run.
 *
 *   [job] test (ubuntu-latest)
 *     [step 3] Run npm test
 *       ✔ adds an item (0.559036ms)
 *     [step 3] success
 *   [job] test (macos-latest): skipped (runs-on macos-latest needs macOS, this machine is Linux)
 */
const runResult = (result: string, scope: string) => [
  {
    match: `^(\\[job\\]) (.+?)(:) (${result})( \\(.*\\))?$`,
    captures: {
      1: { name: "comment.label.arbitre-run" },
      2: { name: "markup.bold.job.arbitre-run" },
      3: { name: "comment.separator.arbitre-run" },
      4: { name: `${scope}.arbitre-run` },
      5: { name: "comment.reason.arbitre-run" },
    },
  },
  {
    match: `^(\\s+\\[(?:post )?step [0-9.]+\\]) (${result})( \\(.*\\))?$`,
    captures: {
      1: { name: "comment.label.arbitre-run" },
      2: { name: `${scope}.arbitre-run` },
      3: { name: "comment.reason.arbitre-run" },
    },
  },
  {
    // A line of the summary. Two spaces come before the reason, one before the cell of a matrix in the name of a job
    match: `^(\\s+)(${result})(\\s+)(.+?)(\\s{2,}\\(.*\\))?$`,
    captures: {
      2: { name: `${scope}.arbitre-run` },
      4: { name: "markup.bold.job.arbitre-run" },
      5: { name: "comment.reason.arbitre-run" },
    },
  },
];

export const arbitreRun: Language = {
  name: "arbitre-run",
  scopeName: "text.arbitre-run",
  patterns: [
    ...runResult("success", "entity.name.tag.success"),
    ...runResult("failure", "keyword.failure"),
    ...runResult("skipped", "variable.skipped"),
    {
      match: "^(\\[job\\]) (.+)$",
      captures: {
        1: { name: "comment.label.arbitre-run" },
        2: { name: "markup.bold.job.arbitre-run" },
      },
    },
    {
      match: "^(\\s+\\[(?:post )?step [0-9.]+\\]) (.+)$",
      captures: {
        1: { name: "comment.label.arbitre-run" },
        2: { name: "markup.bold.command.arbitre-run" },
      },
    },
    { match: "^Summary$", name: "markup.bold.summary.arbitre-run" },
  ],
};

/**
 * Marks the lines of a ```diff block as added, removed or a hunk header, so that CSS can give a whole line a
 * background: Shiki colors only the text of the line.
 */
export const diffLines: Transformer = {
  name: "arbitre:diff-lines",
  line(node, line) {
    if (this.options.lang !== "diff") return;
    const text = this.source.split("\n")[line - 1] ?? "";
    if (text.startsWith("+++") || text.startsWith("---")) this.addClassToHast(node, "diff-line-file");
    else if (text.startsWith("+")) this.addClassToHast(node, "diff-line-add");
    else if (text.startsWith("-")) this.addClassToHast(node, "diff-line-remove");
    else if (text.startsWith("@@")) this.addClassToHast(node, "diff-line-hunk");
  },
};
