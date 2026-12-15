//! The tests of rule_pipeline_without_pipefail_test.go. The one which turns the rule off in the configuration needs the
//! linter; the tests of the fix apply the fixes of the findings with the engine of jactionlint-fix, without the linter.

use super::*;
use crate::pass::Visitor;
use jactionlint_core::Error;

fn lint(src: &str) -> Vec<Error> {
    let (w, _) = jactionlint_workflow::parse(src);
    // a file which is not YAML has no findings of the rules ("grep ok file | cut -d: -f1" in a plain scalar)
    let Some(w) = w else { return Vec::new() };
    let mut r = RulePipelineWithoutPipefail::new(Some(src.as_bytes()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w).unwrap();
    r.base.take_errs()
}

/// `pipefailWorkflow`.
fn wf(header: &str, run: &str) -> String {
    format!("on: push\n{header}jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - {run}")
}

fn c(what: &'static str, src: impl Into<String>, want: usize) -> (&'static str, String, usize) {
    (what, src.into(), want)
}

#[test]
fn detection() {
    let tests = [
        c("default shell", wf("", "run: make | tee out\n"), 1),
        c(
            "status copy and check on one line",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}; exit $rc\n"),
            0,
        ),
        c(
            "status copy with a trailing comment then checked",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]} # keep\n          exit $rc\n"),
            0,
        ),
        c(
            "status copy with a trailing comment never checked",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]} # keep\n          echo $rc\n"),
            1,
        ),
        c(
            "status copy then a check of something else on the line",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}; exit 1; echo $rc\n"),
            1,
        ),
        c(
            "status checked in a test with && inside",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}; [[ -n x && $rc -ne 0 ]] && exit 1\n",
            ),
            0,
        ),
        c(
            "status checked in an arithmetic test with ||",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}; (( x || rc )) && exit 1\n"),
            0,
        ),
        c(
            "status of the first stage read right after",
            wf(
                "",
                "run: |\n          set +e\n          make 2>&1 | tee out.log\n          status=${PIPESTATUS[0]}\n          exit \"$status\"\n",
            ),
            0,
        ),
        c(
            "status of every stage copied right after",
            wf("", "run: |\n          make | tee out\n          rc=(\"${PIPESTATUS[@]}\")\n"),
            0,
        ),
        c(
            "status read in the next command",
            wf("", "run: |\n          make | tee out\n          [ \"${PIPESTATUS[0]}\" -eq 0 ]\n"),
            0,
        ),
        c(
            "status read only after another command",
            wf("", "run: |\n          make | tee out\n          echo done\n          echo \"${PIPESTATUS[0]}\"\n"),
            1,
        ),
        c(
            "a word PIPESTATUS reads nothing",
            wf("", "run: |\n          make | tee out\n          echo \"PIPESTATUS\"\n"),
            1,
        ),
        c(
            "the status of another stage",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[1]}\n"),
            1,
        ),
        c("the count of the stages", wf("", "run: |\n          make | tee out\n          n=${#PIPESTATUS[@]}\n"), 1),
        c(
            "the status of the last stage of three",
            wf("", "run: |\n          make | tee out | cat\n          rc=${PIPESTATUS[-1]}\n"),
            1,
        ),
        c(
            "the status of the stage by a negative index",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[-2]}\n          exit $rc\n"),
            0,
        ),
        c(
            "status checked later with test",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          echo done\n          if [ \"$rc\" -ne 0 ]; then exit 1; fi\n",
            ),
            0,
        ),
        c(
            "status checked later with arithmetic",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          if (( rc )); then echo bad; fi\n",
            ),
            0,
        ),
        c(
            "status checked later with exit",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          exit $rc\n"),
            0,
        ),
        c(
            "status checked later with or exit",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          [[ $rc -eq 0 ]] || exit\n",
            ),
            0,
        ),
        c(
            "status never checked",
            wf("", "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          echo \"$rc\"\n"),
            1,
        ),
        c(
            "status variable reassigned before check",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[0]}\n          rc=0\n          [ \"$rc\" -ne 0 ] && exit 1\n",
            ),
            1,
        ),
        c(
            "status of another stage checked later",
            wf(
                "",
                "run: |\n          make | tee out\n          rc=${PIPESTATUS[1]}\n          [ \"$rc\" -ne 0 ] && exit 1\n",
            ),
            1,
        ),
        c(
            "plain PIPESTATUS is the first stage",
            wf("", "run: |\n          make | tee out\n          rc=$PIPESTATUS\n          exit $rc\n"),
            0,
        ),
        c("quoted single line", wf("", "run: 'make | tee out'\n"), 1),
        c("double quoted", wf("", "run: \"make | tee out\"\n"), 1),
        c("folded", wf("", "run: >\n          make\n          | tee out\n"), 1),
        c("workflow default shell is bash", wf("defaults:\n  run:\n    shell: bash\n", "run: make | tee out\n"), 0),
        c("workflow default shell is sh", wf("defaults:\n  run:\n    shell: sh\n", "run: make | tee out\n"), 1),
        c(
            "step shell overrides workflow shell",
            wf("defaults:\n  run:\n    shell: sh\n", "shell: bash\n        run: make | tee out\n"),
            0,
        ),
        c(
            "step shell sh overrides workflow bash",
            wf("defaults:\n  run:\n    shell: bash\n", "shell: sh\n        run: make | tee out\n"),
            1,
        ),
        c("pwsh", wf("", "shell: pwsh\n        run: make | tee out\n"), 0),
        c("python", wf("", "shell: python\n        run: print(1)\n"), 0),
        c("template with pipefail", wf("", "shell: bash -eo pipefail {0}\n        run: make | tee out\n"), 0),
        c("template with errexit", wf("", "shell: bash -e {0}\n        run: make | tee out\n"), 1),
        c("template with long errexit", wf("", "shell: bash -o errexit {0}\n        run: make | tee out\n"), 1),
        c("template without errexit", wf("", "shell: bash {0}\n        run: make | tee out\n"), 0),
        c(
            "template without errexit but script sets it",
            wf("", "shell: bash {0}\n        run: |\n          set -e\n          make | tee out\n"),
            1,
        ),
        c("non-shell template", wf("", "shell: python {0}\n        run: print(1)\n"), 0),
        c("bash with arguments is not a name", wf("", "shell: bash -e\n        run: make | tee out\n"), 0),
        c(
            "while read loop reads to the end",
            wf("", "run: |\n          make | while read -r l; do echo \"$l\"; done\n"),
            1,
        ),
        c("while IFS read loop", wf("", "run: |\n          make | while IFS= read -r l; do echo \"$l\"; done\n"), 1),
        c("single read takes one line", wf("", "run: |\n          make | { read -r first; echo \"$first\"; }\n"), 0),
        c("cat of a file feeding a pipe", wf("", "run: |\n          cat < in.txt | sort\n"), 1),
        c("cat of the previous stage", wf("", "run: |\n          make | cat | sort\n"), 1),
        c("cat of a here document", wf("", "run: |\n          cat <<EOF | sort\n          b\n          EOF\n"), 0),
        c("sh template", wf("", "shell: sh -e {0}\n        run: make | tee out\n"), 1),
        c("nested pipeline in a group", wf("", "run: |\n          { echo a | echo b | make; } | wc -l\n"), 1),
        c("nested pipeline that ends in head", wf("", "run: |\n          { echo a | echo b | make; } | head -1\n"), 0),
        c(
            "head in a loop body does not end the stream",
            wf("", "run: |\n          make | while read -r l; do echo \"$l\" | head -n 1; done\n"),
            1,
        ),
        c(
            "head in a nested pipeline of a stage does not end the stream",
            wf("", "run: |\n          make | { cat; echo x | head -n 1; }\n"),
            1,
        ),
        c("group that fails with the left side of &&", wf("", "run: |\n          { make && echo OK; } | tee out\n"), 1),
        c(
            "later statement overwrites the status of the && list",
            wf("", "run: |\n          { make && echo OK; true; } | tee out\n"),
            0,
        ),
        c(
            "later statement of a subshell overwrites the status of the && list",
            wf("", "run: |\n          ( make && echo OK; true ) | tee out\n"),
            0,
        ),
        c(
            "errexit in a subshell makes the failure the status of the group",
            wf("", "run: |\n          ( set -e; make; echo OK ) | tee out\n"),
            1,
        ),
        c(
            "inner pipeline in a group followed by a statement",
            wf("", "run: |\n          { { make && echo OK; } | tee a; true; } | tee out\n"),
            2,
        ),
        c(
            "nested group followed by a statement",
            wf("", "run: |\n          { { make && echo OK; }; true; } | tee out\n"),
            0,
        ),
        c(
            "substitution in a group followed by a statement",
            wf("", "run: |\n          { echo \"$(make && echo OK)\"; true; } | tee out\n"),
            0,
        ),
        c("group with || true", wf("", "run: |\n          { make || true; } | tee out\n"), 0),
        c(
            "read in an if takes one line",
            wf("", "run: |\n          make | { if read -r x; then echo \"$x\"; fi; }\n"),
            0,
        ),
        c("read after && takes one line", wf("", "run: |\n          make | { read -r x && echo \"$x\"; }\n"), 0),
        c("set -o pipefail", wf("", "run: |\n          set -o pipefail\n          make | tee out\n"), 0),
        c("set -eo pipefail", wf("", "run: |\n          set -eo pipefail\n          make | tee out\n"), 0),
        c("set -euxo pipefail", wf("", "run: |\n          set -euxo pipefail\n          make | tee out\n"), 0),
        c(
            "set -o errexit -o pipefail",
            wf("", "run: |\n          set -o errexit -o pipefail\n          make | tee out\n"),
            0,
        ),
        c("set -e -o pipefail", wf("", "run: |\n          set -e -o pipefail\n          make | tee out\n"), 0),
        c("set -o nounset is not pipefail", wf("", "run: |\n          set -o nounset\n          make | tee out\n"), 1),
        c("set -eu is not pipefail", wf("", "run: |\n          set -eu\n          make | tee out\n"), 1),
        c(
            "set with a variable name pipefail",
            wf("", "run: |\n          set -- pipefail\n          make | tee out\n"),
            1,
        ),
        c("pipefail after the pipeline", wf("", "run: |\n          make | tee out\n          set -o pipefail\n"), 1),
        c(
            "pipefail disabled again",
            wf("", "run: |\n          set -o pipefail\n          set +o pipefail\n          make | tee out\n"),
            1,
        ),
        c("SHELLOPTS", wf("", "run: |\n          export SHELLOPTS=pipefail\n          make | tee out\n"), 0),
        c("pipefail in a subshell before", wf("", "run: |\n          ( set -o pipefail; make | tee out )\n"), 0),
        c("two pipelines", wf("", "run: |\n          make | tee a\n          make | tee b\n"), 2),
        c("three stages", wf("", "run: make | sort | tee out\n"), 1),
        c(
            "pipeline in process substitution feeding a loop",
            wf("", "run: |\n          while read -r n; do echo \"$n\"; done < <(cargo metadata | jq -r .name)\n"),
            0,
        ),
        c(
            "pipeline in process substitution feeding mapfile",
            wf("", "run: |\n          mapfile -t a < <(cargo metadata | jq -r .name)\n"),
            0,
        ),
        c("pipeline in process substitution argument", wf("", "run: |\n          diff <(make | sort) expected\n"), 0),
        c("pipeline in output process substitution", wf("", "run: |\n          make > >(sort | tee out)\n"), 0),
        c(
            "pipeline next to a process substitution",
            wf("", "run: |\n          while read -r n; do :; done < <(jq . f)\n          make | tee out\n"),
            1,
        ),
        c("pipeline in command substitution", wf("", "run: |\n          x=$(make | sort)\n          echo \"$x\"\n"), 1),
        c("pipe all", wf("", "run: make |& tee out\n"), 1),
        c("expression in command", wf("", "run: ${{ matrix.cmd }} | tee out\n"), 1),
        c("stderr redirect before pipe", wf("", "run: make 2>&1 | tee out\n"), 1),
        c("sudo wrapper", wf("", "run: sudo make | tee out\n"), 1),
        c("group in the first stage", wf("", "run: |\n          { make; make test; } | tee out\n"), 1),
        c("subshell in the first stage", wf("", "run: |\n          (cd src && make) | tee out\n"), 1),
        c("first stage echo", wf("", "run: echo hi | make\n"), 0),
        c("first stage printf", wf("", "run: printf '%s' hi | make\n"), 0),
        c(
            "first stage cat of a heredoc",
            wf("", "run: |\n          cat <<'EOT' | make\n          hi\n          EOT\n"),
            0,
        ),
        c("first stage cat of a here string", wf("", "run: cat <<< hi | make\n"), 0),
        c("first stage cat of a file", wf("", "run: cat file | make\n"), 1),
        c("first stage true", wf("", "run: true | make\n"), 0),
        c("first stage yes", wf("", "run: yes | make\n"), 0),
        c("first stage env alone", wf("", "run: env | sort\n"), 0),
        c("first stage echo in a loop", wf("", "run: |\n          for i in 1 2; do echo $i; done | make\n"), 0),
        c("filter in the middle", wf("", "run: echo a | grep a | make\n"), 0),
        c("middle stage which matters", wf("", "run: echo a | jq . | make\n"), 1),
        c("if condition", wf("", "run: |\n          if make | grep -q x; then echo y; fi\n"), 0),
        c("if body", wf("", "run: |\n          if true; then make | tee out; fi\n"), 1),
        c("elif condition", wf("", "run: |\n          if true; then echo; elif make | grep x; then echo y; fi\n"), 0),
        c("while condition", wf("", "run: |\n          while make | grep x; do sleep 1; done\n"), 0),
        c("negated", wf("", "run: |\n          ! make | grep x\n"), 0),
        c("or true", wf("", "run: make | grep x || true\n"), 0),
        c("and then", wf("", "run: make | grep x && echo found\n"), 0),
        c("last of an and list", wf("", "run: |\n          true && make | tee out\n"), 1),
        c("middle of an and list", wf("", "run: |\n          true && make | tee out && echo ok\n"), 0),
        c("or true in a group", wf("", "run: |\n          { make || true; } | tee out\n"), 0),
        c(
            "or true in a group next to a command which matters",
            wf("", "run: |\n          { make || true; cat file; } | sort\n"),
            1,
        ),
        c("negated command in a group", wf("", "run: |\n          { ! make; } | sort\n"), 0),
        c("head", wf("", "run: make | head -n 1\n"), 0),
        c("head in the middle", wf("", "run: make | head -n 1 | tr a b\n"), 0),
        c("grep -q", wf("", "run: make | grep -q ok\n"), 0),
        c("grep clustered quiet", wf("", "run: make | grep -qE ok\n"), 0),
        c("grep --quiet", wf("", "run: make | grep --quiet ok\n"), 0),
        c("grep -m1", wf("", "run: make | grep -m1 ok\n"), 0),
        c("grep --max-count", wf("", "run: make | grep --max-count=1 ok\n"), 0),
        c("grep without early exit", wf("", "run: make | grep ok\n"), 1),
        c("grep as the producer", wf("", "run: grep ok file | cut -d: -f1\n"), 0),
        c("rg as the producer", wf("", "run: rg ok | sort\n"), 0),
        c("diff as the producer", wf("", "run: diff a b | sort\n"), 0),
        c("sed as the producer", wf("", "run: sed s/a/b/ file | sort\n"), 1),
        c("grep -i without early exit", wf("", "run: make | grep -i ok\n"), 1),
        c("sed q", wf("", "run: make | sed 1q\n"), 0),
        c("sed -n with q", wf("", "run: make | sed -n '/x/{p;q}'\n"), 0),
        c("sed without q", wf("", "run: make | sed 's/a/b/'\n"), 1),
        c("awk exit", wf("", "run: make | awk '{print; exit}'\n"), 0),
        c("awk without exit", wf("", "run: make | awk '{print $1}'\n"), 1),
        c("read", wf("", "run: make | read -r x\n"), 0),
        c("tail is not early", wf("", "run: make | tail -n 1\n"), 1),
        c("no pipeline", wf("", "run: make && make test\n"), 0),
        c("or operator", wf("", "run: make || make test\n"), 0),
        c("pipe in quotes", wf("", "run: echo 'a | b'\n"), 0),
        c("does not parse", wf("", "run: if then | fi\n"), 0),
        c(
            "windows",
            "on: push\njobs:\n  j:\n    runs-on: windows-latest\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "windows explicit sh still reported",
            "on: push\njobs:\n  j:\n    runs-on: windows-latest\n    steps:\n      - shell: sh\n        run: make | tee out\n",
            1,
        ),
        c("macos", "on: push\njobs:\n  j:\n    runs-on: macos-latest\n    steps:\n      - run: make | tee out\n", 1),
        c(
            "self-hosted linux",
            "on: push\njobs:\n  j:\n    runs-on: [self-hosted, linux, x64]\n    steps:\n      - run: make | tee out\n",
            1,
        ),
        c(
            "self-hosted windows",
            "on: push\njobs:\n  j:\n    runs-on: [self-hosted, windows]\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "self-hosted without OS",
            "on: push\njobs:\n  j:\n    runs-on: [self-hosted, x64]\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "custom windows label",
            "on: push\njobs:\n  j:\n    runs-on: [self-hosted, jdx-win-ci]\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "custom ubuntu label",
            "on: push\njobs:\n  j:\n    runs-on: blacksmith-4vcpu-ubuntu-2404\n    steps:\n      - run: make | tee out\n",
            1,
        ),
        c(
            "runner group",
            "on: push\njobs:\n  j:\n    runs-on:\n      group: mine\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "matrix all unix",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n    steps:\n      - run: make | tee out\n",
            1,
        ),
        c(
            "matrix with windows",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest, windows-latest]\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "matrix include with windows",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include:\n          - os: windows-latest\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "matrix include only",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        include:\n          - os: ubuntu-latest\n          - os: macos-latest\n    steps:\n      - run: make | tee out\n",
            1,
        ),
        c(
            "matrix from expression",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: ${{ fromJSON(vars.OSES) }}\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "matrix with an unknown label",
            "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest, my-box]\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "expression with a literal linux label next to it",
            "on: push\njobs:\n  j:\n    runs-on: [self-hosted, linux, '${{ vars.ARCH }}']\n    steps:\n      - run: make | tee out\n",
            1,
        ),
        c(
            "conditional expression",
            "on: push\njobs:\n  j:\n    runs-on: ${{ github.event.x && 'ubuntu-latest' || 'windows-latest' }}\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c(
            "job shell",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash\n    steps:\n      - run: make | tee out\n",
            0,
        ),
        c("CRLF", wf("", "run: |\n          make | tee out\n").replace("\n", "\r\n"), 1),
    ];
    for (what, src, want) in tests {
        let errs = lint(&src);
        assert_eq!(errs.len(), want, "{what}: {errs:?}");
    }
}

#[test]
fn message() {
    let errs = lint(&wf("", "run: |\n          echo start\n          gh api repos/o/r | jq .name\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let e = &errs[0];
    assert_eq!((e.line, e.column), (8, 11));
    assert_eq!(
        e.message,
        r#"failure of "gh" is hidden in the pipeline "gh api repos/o/r | jq .name" because the default shell runs "bash -e {0}" without pipefail. add "set -o pipefail" before the pipeline or use "shell: bash", which runs with pipefail"#
    );
    assert_eq!(e.id, "pipeline-without-pipefail");
}

/// The advice for a template of sh is the one of "shell: sh": dash has no pipefail, so neither "-o pipefail" nor "set
/// -o pipefail" works there.
#[test]
fn advice_for_sh_template() {
    let errs = lint(&wf("", "shell: sh -e {0}\n        run: make | tee out\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let m = &errs[0].message;
    assert!(!m.contains("-o pipefail") && m.contains(r#"use "shell: bash""#), "{m}");
    let bash = lint(&wf("", "shell: bash -e {0}\n        run: make | tee out\n"));
    assert!(bash.len() == 1 && bash[0].message.contains("-o pipefail"), "{bash:?}");
}

#[test]
fn snippet_is_shortened() {
    let long = "x".repeat(70);
    let errs = lint(&wf("", &format!("run: |\n          make {long} | \\\n            tee out\n")));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains(&format!("\"make {}...\"", &long[..55])), "{}", errs[0].message);
}

#[test]
fn runner_labels() {
    assert_eq!(classify_runner_label("ubuntu-latest"), RunnerLabelKind::Unix);
    assert_eq!(classify_runner_label("blacksmith-4vcpu-ubuntu-2404"), RunnerLabelKind::Unix);
    assert_eq!(classify_runner_label("jdx-win-ci"), RunnerLabelKind::Windows);
    assert_eq!(classify_runner_label("macOS-14"), RunnerLabelKind::Unix);
    assert_eq!(classify_runner_label("self-hosted"), RunnerLabelKind::Unknown);
}

/// `TestRulePipelineWithoutPipefailFix`, with the fixes of the findings applied by the engine of jactionlint-fix.
#[test]
fn fix() {
    use jactionlint_fix::engine::{FixMode, apply_fixes};
    let pre = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests: &[(&str, String, &str, usize)] = &[
        (
            "literal block",
            format!("{pre}      - run: |\n          make | tee out\n"),
            "      - run: |\n          set -o pipefail\n          make | tee out\n",
            1,
        ),
        (
            "two pipelines in one script get one line, the identical edits are applied once",
            format!("{pre}      - run: |\n          echo hi\n          make | tee a\n          make | tee b\n"),
            "      - run: |\n          set -o pipefail\n          echo hi\n          make | tee a\n          make | tee b\n",
            2,
        ),
        (
            "strip chomping and blank first line",
            format!("{pre}      - run: |-\n\n          make | tee out\n"),
            "      - run: |-\n\n          set -o pipefail\n          make | tee out\n",
            1,
        ),
        (
            "first line is more indented than the block",
            format!("{pre}      - run: |\n          make | tee out\n            continue\n"),
            "      - run: |\n          set -o pipefail\n          make | tee out\n            continue\n",
            1,
        ),
        (
            "custom bash template",
            format!("{pre}      - shell: bash -e {{0}}\n        run: |\n          make | tee out\n"),
            "      - shell: bash -e {0}\n        run: |\n          set -o pipefail\n          make | tee out\n",
            1,
        ),
        (
            "keyed before the shell",
            format!("{pre}      - run: |\n          make | tee out\n        shell: sh\n"),
            "",
            0,
        ),
        ("single line", format!("{pre}      - run: make | tee out\n"), "", 0),
        ("folded block", format!("{pre}      - run: >\n          make | tee out\n"), "", 0),
        ("quoted", format!("{pre}      - run: \"make | tee out\"\n"), "", 0),
        (
            "sh has no pipefail in dash",
            format!("{pre}      - shell: sh\n        run: |\n          make | tee out\n"),
            "",
            0,
        ),
    ];
    for (what, src, want, applied) in tests {
        let errs = lint(src);
        assert!(!errs.is_empty(), "{what}: the finding must be reported");
        let (b, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
        assert!(n == 0 && b == src.as_bytes(), "{what}: safe mode applied a fix");
        let (b, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
        let b = String::from_utf8(b).unwrap();
        if want.is_empty() {
            assert!(n == 0 && b == *src, "{what}: must not be fixed:\n{b}");
            assert!(errs.iter().all(|e| e.fix.is_none() && e.no_fix.is_some()), "{what}: {errs:?}");
            continue;
        }
        assert_eq!(b, format!("{pre}{want}"), "{what}");
        // the engine applies identical edits once, and counts the fixes
        assert_eq!(n, *applied, "{what}");
        assert!(lint(&b).is_empty(), "{what}: the fixed file is not clean: {:?}", lint(&b));
    }

    let crlf = "on: push\r\njobs:\r\n  j:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: |\r\n          make | tee out\r\n";
    let (b, n) = apply_fixes(crlf.as_bytes(), &lint(crlf), FixMode::Unsafe);
    assert_eq!(n, 1);
    assert_eq!(
        String::from_utf8(b).unwrap(),
        "on: push\r\njobs:\r\n  j:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: |\r\n          set -o pipefail\r\n          make | tee out\r\n"
    );
}

/// `TestRulePipelineWithoutPipefailFixIsUnsafe`, and the description and the reasons of the findings without one.
#[test]
fn fix_is_unsafe() {
    let errs = lint(&wf("", "run: |\n          make | tee out\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let f = errs[0].fix.as_ref().expect("a fix");
    assert!(f.unsafe_);
    assert_eq!(f.description, r#"Add "set -o pipefail" as the first line of the script"#);
    assert!(errs[0].no_fix.is_none());

    let sh = lint(&wf("", "shell: sh\n        run: |\n          make | tee out\n"));
    let why = sh[0].no_fix.as_ref().expect("a reason");
    assert_eq!(why.code, NoFixCode::NeedsJudgment);
    assert!(why.reason.starts_with("the shell of the step has no pipefail"), "{why:?}");

    let line = lint(&wf("", "run: make | tee out\n"));
    let why = line[0].no_fix.as_ref().expect("a reason");
    assert_eq!(why.code, NoFixCode::UnsupportedShape);
    assert!(why.reason.starts_with("the script is not a literal block (|)"), "{why:?}");

    // without the source, the finding has no fix
    let src = wf("", "run: |\n          make | tee out\n");
    let (w, _) = jactionlint_workflow::parse(&src);
    let mut r = RulePipelineWithoutPipefail::new(None);
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    let errs = r.base.take_errs();
    assert!(errs.len() == 1 && errs[0].fix.is_none(), "{errs:?}");
}

/// The advice for a template of sh has no fix.
#[test]
fn no_fix_for_sh_template() {
    let errs = lint(&wf("", "shell: sh -e {0}\n        run: make | tee out\n"));
    assert!(errs.len() == 1 && errs[0].fix.is_none(), "{errs:?}");
}

/// `TestRulePipelineWithoutPipefailNoFixNextToEarlyExit`: the fix turns pipefail on for the whole script, so a script
/// with a pipeline that quits early is not fixed.
#[test]
fn no_fix_next_to_early_exit() {
    let both = lint(&wf("", "run: |\n          make | tee out\n          yes | head -1\n"));
    assert!(both.len() == 1 && both[0].fix.is_none(), "{both:?}");
    let why = both[0].no_fix.as_ref().expect("a reason");
    assert_eq!(why.code, NoFixCode::NeedsJudgment);
    assert!(why.reason.contains("quits early"), "{why:?}");
    let alone = lint(&wf("", "run: |\n          make | tee out\n"));
    assert!(alone.len() == 1 && alone[0].fix.is_some(), "{alone:?}");
}
