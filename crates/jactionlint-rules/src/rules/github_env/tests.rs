//! The tests of rule_github_env_flow_test.go and rule_github_env_sanitize_test.go.

use super::*;
use crate::rules::taint::tests::{ALL_RULES, count, indent, lint};

/// `countGitHubEnv`.
fn count_github_env(src: &str) -> usize {
    count(&lint(&[&FACTORY], src, ALL_RULES), "github-env")
}

/// `TestGitHubEnvDataFlow`: the table of the data-flow of github-env, see the invariant of [`Flow`]. want is the
/// number of findings: 1 means the write is untrusted (reported), 0 trusted. why names the reason.
#[test]
fn github_env_data_flow() {
    const HEAD: &str = "on: pull_request_target\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          TITLE: ${{ github.event.pull_request.title }}\n          REF: ${{ github.head_ref }}\n          REPO: ${{ github.repository }}\n          CMD: ${{ github.event.comment.body }}\n        run: |\n";
    let tests: &[(&str, &str, usize, &str)] = &[
        ("plain value", "V=$TITLE\necho \"V=$V\" >> \"$GITHUB_ENV\"", 1, "an outsider's value, nothing done to it"),
        (
            "deletion of another character",
            "V=$(echo \"$TITLE\" | tr -d ' ')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the newline stays",
        ),
        (
            "sed replaces the first match only",
            "V=$(echo \"$TITLE\" | sed 's/[^a-z]/-/')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "no g flag, later characters stay",
        ),
        (
            "newline removed, written to the path",
            "V=$(echo \"$TITLE\" | tr -d '\\n')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "a directory like ./bin is still possible",
        ),
        (
            "tr keeps dot and slash for the path",
            "V=$(echo \"$REF\" | tr -cd 'a-z./')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the set holds . and /",
        ),
        (
            "tr keeps the colon for the path",
            "V=$(echo \"$REF\" | tr -cd 'a-z:')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the set holds :",
        ),
        (
            "sed whitelist with a dot for the path",
            "V=$(echo \"$REF\" | sed 's/[^a-z.]/-/g')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the set holds .",
        ),
        (
            "expansion with a dot for the path",
            "V=${TITLE//[^a-z.]/}\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the set holds .",
        ),
        (
            "sed whitelist that writes dots for the path",
            "V=$(echo \"$REF\" | sed 's/[^a-z]/./g')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the replacement is a dot",
        ),
        (
            "tr complement that writes dots for the path",
            "V=$(echo \"$REF\" | tr -c 'a-z' '.')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the replacement is a dot",
        ),
        (
            "expansion that writes dots for the path",
            "V=${REF//[^a-z]/.}\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "the replacement is a dot",
        ),
        (
            "tr complement that writes dashes for the path",
            "V=$(echo \"$REF\" | tr -c 'a-z' '-')\necho \"$V\" >> \"$GITHUB_PATH\"",
            0,
            "the replacement is a dash",
        ),
        (
            "expansion that writes dashes for the path",
            "V=${REF//[^a-z]/-}\necho \"$V\" >> \"$GITHUB_PATH\"",
            0,
            "the replacement is a dash",
        ),
        (
            "sed whitelist that writes = on each line",
            "V=$(echo \"$TITLE\" | sed 's/[^a-z]/=/g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "a second line NAME=value keeps its =",
        ),
        (
            "charset then sed that adds dots for the path",
            "V=$(echo \"$REF\" | tr -cd 'a-z' | sed 's/a/..\\//g')\necho \"$V\" >> \"$GITHUB_PATH\"",
            1,
            "a later stage can put . and / back",
        ),
        (
            "unanchored regex",
            "V=$TITLE\n[[ \"$V\" =~ [a-z]+ ]] || exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the regex does not pin the whole value",
        ),
        (
            "regex that lets everything through",
            "V=$TITLE\n[[ \"$V\" =~ ^.*$ ]] || exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            ". matches the newline",
        ),
        (
            "check after the write",
            "echo \"V=$V\" >> \"$GITHUB_ENV\"\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1",
            1,
            "the check comes too late",
        ),
        ("sanitized next to a raw one", "echo \"B=${TITLE//[^a-z]/} $REF\" >> \"$GITHUB_ENV\"", 1, "$REF is raw"),
        (
            "sanitized once, then the raw value",
            "S=$(echo \"$TITLE\" | tr -d '\\n')\necho \"B=$S $TITLE\" >> \"$GITHUB_ENV\"",
            1,
            "$TITLE is raw",
        ),
        (
            "read after the write",
            "echo \"TITLE=$TITLE\" >> \"$GITHUB_ENV\"\nIFS=/ read -r OWNER TITLE <<< \"$REPO\"",
            1,
            "the read has not happened at the write",
        ),
        (
            "read of an untrusted value",
            "IFS=/ read -r OWNER V <<< \"$TITLE\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the value read is untrusted",
        ),
        (
            "trusted read, then an untrusted one overwrites",
            "IFS=/ read -r OWNER V <<< \"$REPO\"\nIFS=/ read -r OWNER V <<< \"$TITLE\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the last read wins (Bugbot: first read wins over later overwrite)",
        ),
        ("read without a here string", "read -r V < file.txt\necho \"V=$V\" >> \"$GITHUB_ENV\"", 1, "unknown source"),
        (
            "tr then tr that turns a space into a newline",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | tr ' ' '\\n')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "a later stage restores the newline (Bugbot: preserving pipeline)",
        ),
        (
            "tr then sed that writes a newline",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | sed 's/x/\\n/')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "a later stage restores the newline",
        ),
        (
            "newline removal then awk",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | awk '{ gsub(/,/, \"\\n\"); print }')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "awk can print a newline",
        ),
        (
            "newline removal then xargs",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | xargs -n1)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "xargs splits into lines",
        ),
        (
            "newline removal then cut with a newline delimiter",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | cut -d, -f1- --output-delimiter=$'\\n')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "cut can print a newline",
        ),
        (
            "newline removal then printf",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | xargs printf '%s\\n')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "printf can print a newline",
        ),
        (
            "negated bare test",
            "V=$TITLE\n[[ ! \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "going on means the value did NOT match (Bugbot: test polarity)",
        ),
        (
            "test that exits on a match",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] && exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "going on means the value did not match",
        ),
        (
            "if that exits when the value is valid",
            "V=$TITLE\nif [[ \"$V\" =~ ^[a-z]+$ ]]; then exit 1; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "going on means the value did not match",
        ),
        (
            "test without a failing exit",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || echo bad\necho \"V=$V\" >> \"$GITHUB_ENV\"\nexit 0",
            1,
            "a later exit is not the exit of the test (Bugbot: any later exit)",
        ),
        (
            "test in a subshell exit",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || (exit 1)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "exit of a subshell does not end the script",
        ),
        (
            "bare test with set +e",
            "set +e\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the bare test does not stop the script",
        ),
        (
            "test inside an if",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nfi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the test may not run",
        ),
        (
            "validated, then overwritten",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nV=$REF\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the last assignment is after the check (Bugbot: validated vars ignore later assignments)",
        ),
        (
            "validated, then appended",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nV+=$REF\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the append adds a raw value",
        ),
        (
            "validated, then read",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nIFS=/ read -r V X <<< \"$REF\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the read replaces the value",
        ),
        (
            "safe value, then a branch with an untrusted one",
            "V=safe\nif [ -n \"$CI\" ]; then V=$TITLE; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the branch may have run",
        ),
        (
            "untrusted value assigned later in the loop",
            "for i in 1 2; do\necho \"V=$V\" >> \"$GITHUB_ENV\"\nV=$TITLE\ndone",
            1,
            "the next round writes the value of the last",
        ),
        (
            "case without a default that leaves",
            "V=$TITLE\ncase \"$V\" in\n  a|b) ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "other values go on",
        ),
        (
            "case with a glob pattern",
            "V=$TITLE\ncase \"$V\" in\n  a*) ;;\n  *) exit 1 ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "a* matches a newline",
        ),
        (
            "eval before the write",
            "V=safe\neval \"$CMD\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "eval can set anything",
        ),
        (
            "for loop over an untrusted list",
            "for V in $TITLE; do\necho \"V=$V\" >> \"$GITHUB_ENV\"\ndone",
            1,
            "the items come from the outsider",
        ),
        (
            "printf -v sets the variable",
            "V=safe\nprintf -v V '%s' \"$TITLE\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "printf -v assigns",
        ),
        (
            "guard in a branch, write after the branch",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nfi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
            "the guard only holds inside its branch",
        ),
        (
            "guard in one branch, write in the other",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nelse\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\nfi",
            1,
            "the else branch was not checked",
        ),
        (
            "guard in a branch, value replaced before the write",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\n  V=$TITLE\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\nfi",
            1,
            "the value is assigned again after the check",
        ),
        (
            "guard in a branch that does not leave",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  [[ \"$V\" =~ ^[a-z]+$ ]] || echo bad\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\nfi",
            1,
            "the failing test does not stop the script",
        ),
        (
            "guard in a branch, the write comes first",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\nfi",
            1,
            "the check comes too late",
        ),
        (
            "guard in a loop body",
            "V=$TITLE\nfor i in 1; do\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\ndone",
            1,
            "loops are not followed",
        ),
        (
            "guard in the same branch as the write",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\nfi",
            0,
            "the write is after the check in its own branch",
        ),
        (
            "guard in the else branch of the write",
            "V=$TITLE\nif [ -z \"$CI\" ]; then :; else\n  [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\n  echo \"V=$V\" >> \"$GITHUB_ENV\"\nfi",
            0,
            "the write is after the check in its own branch",
        ),
        (
            "guard in a nested branch",
            "V=$TITLE\nif [ -n \"$CI\" ]; then\n  if [ -n \"$X\" ]; then\n    [[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\n    echo \"V=$V\" >> \"$GITHUB_ENV\"\n  fi\nfi",
            0,
            "the write is after the check in the nested branch",
        ),
        (
            "newline deleted",
            "V=$(echo \"$TITLE\" | tr -d \"\\n\\r\")\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "no newline left",
        ),
        (
            "newlines turned into spaces",
            "V=$(printf %s \"$TITLE\" | tr '\\n' ' ')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "no newline left",
        ),
        (
            "first line only",
            "V=$(printf '%s\\n' \"$TITLE\" | head -n 1)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "one line",
        ),
        (
            "expansion removing everything else",
            "V=${TITLE//[^a-zA-Z0-9]/}\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "a whitelist",
        ),
        (
            "expansion removing the newline",
            "V=${TITLE//$'\\n'/}\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "no newline left",
        ),
        (
            "sed whitelist and cut",
            "V=$(echo \"$REF\" | sed -e 's/[^a-zA-Z0-9-]/-/g' | cut -c1-63)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "a whitelist, then a cut",
        ),
        (
            "sed whitelist for the path",
            "V=$(echo \"$REF\" | sed 's/[^a-zA-Z0-9-]/-/g')\necho \"$V\" >> \"$GITHUB_PATH\"",
            0,
            "no dot, slash or colon",
        ),
        (
            "sed that joins lines",
            "V=$(echo \"$TITLE\" | sed ':a;N;$!ba;s/\\n/ /g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "no newline left",
        ),
        (
            "tr keeps a character set",
            "V=$(echo \"$TITLE\" | tr -cd 'a-zA-Z0-9_-')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "a whitelist",
        ),
        (
            "tr that keeps the dot for the environment",
            "V=$(echo \"$TITLE\" | tr -cd 'a-z.')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "no newline in the set",
        ),
        (
            "newline removal, then head and sort",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | head -c 20 | sort)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "stages that only select",
        ),
        (
            "newline removal, then a translation without a newline",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | tr 'a-z' 'A-Z')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "tr to letters adds no newline",
        ),
        (
            "newline removal, then a plain sed substitution",
            "V=$(echo \"$TITLE\" | tr -d '\\n' | sed 's/ /-/g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the replacement has no newline",
        ),
        (
            "charset for the path, then head",
            "V=$(echo \"$REF\" | tr -cd 'a-z' | head -c 5)\necho \"$V\" >> \"$GITHUB_PATH\"",
            0,
            "head only selects",
        ),
        (
            "last assignment wins",
            "V=$TITLE\nV=safe\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the untrusted value is gone at the write",
        ),
        (
            "sanitized in place",
            "V=$TITLE\nV=${V//[^a-z]/}\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the last assignment is a whitelist",
        ),
        (
            "conditional assignments that are both trusted",
            "V=a\nif [ -n \"$CI\" ]; then V=b; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "every possible value is a literal",
        ),
        (
            "bare anchored test",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z0-9-]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the test holds or -e stops the script",
        ),
        (
            "anchored test or exit",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z0-9-]+$ ]] || { echo bad; exit 1; }\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the failing branch exits",
        ),
        (
            "negated test and exit",
            "V=$TITLE\n[[ ! \"$V\" =~ ^[a-z0-9-]+$ ]] && exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "exits when the value does not match",
        ),
        (
            "negated if with exit",
            "V=$TITLE\nif [[ ! \"$V\" =~ ^[0-9]+\\.[0-9]+$ ]]; then exit 1; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "exits when the value does not match",
        ),
        (
            "if with exit in the else",
            "V=$TITLE\nif [[ \"$V\" =~ ^[a-z]+$ ]]; then :; else exit 1; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "exits when the value does not match",
        ),
        (
            "literal comparison",
            "V=$TITLE\n[[ \"$V\" == \"stable\" ]] || exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "one constant value",
        ),
        (
            "case with a default that leaves",
            "V=$TITLE\ncase \"$V\" in\n  stable|beta) ;;\n  *) echo bad; exit 1 ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "only constants go on",
        ),
        (
            "owner and name split from the repository",
            "IFS=/ read -r OWNER V <<< \"$REPO\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "a trusted source",
        ),
        (
            "untrusted read, then a trusted one",
            "IFS=/ read -r OWNER V <<< \"$TITLE\"\nIFS=/ read -r OWNER V <<< \"$REPO\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
            "the last read wins",
        ),
        ("for loop over literals", "for V in a b; do\necho \"V=$V\" >> \"$GITHUB_ENV\"\ndone", 0, "constants"),
        (
            "date of the run",
            "echo \"D=$(date -d \"${{ github.event.workflow_run.run_started_at }}\" '+%b %d')\" >> \"$GITHUB_ENV\"",
            0,
            "a time",
        ),
    ];
    assert!(tests.len() >= 40, "the table needs at least 40 cases, has {}", tests.len());
    let mut failed = Vec::new();
    for (what, script, want, why) in tests {
        let src = format!("{HEAD}{}", indent(script));
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want} ({why})\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestGitHubEnvTotalBranches`.
#[test]
fn github_env_total_branches() {
    const HEAD: &str = "on: pull_request_target\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          TITLE: ${{ github.event.pull_request.title }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "case that sets it everywhere or leaves",
            "case \"$(uname -m)\" in\n  x86_64) V=a ;;\n  *) exit 1 ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "case without a default",
            "case \"$(uname -m)\" in\n  x86_64) V=a ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "case with an untrusted branch",
            "case \"$(uname -m)\" in\n  x86_64) V=a ;;\n  *) V=$TITLE ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "case with a branch that does not set it",
            "case \"$(uname -m)\" in\n  x86_64) V=a ;;\n  *) echo hi ;;\nesac\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        ("if with else", "if [ -n \"$CI\" ]; then V=a; else V=b; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"", 0),
        (
            "if with else and an untrusted branch",
            "if [ -n \"$CI\" ]; then V=a; else V=$TITLE; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        ("if without else", "if [ -n \"$CI\" ]; then V=a; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"", 1),
        (
            "if with elif and else",
            "if [ -n \"$CI\" ]; then V=a; elif [ -n \"$X\" ]; then V=b; else V=c; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "if with elif and no else",
            "if [ -n \"$CI\" ]; then V=a; elif [ -n \"$X\" ]; then V=b; fi\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let src = format!("{HEAD}{}", indent(script));
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestGitHubEnvReviewRound3`: cases where the untrusted value must be seen on a trigger that is not privileged
/// (only a known-untrusted write is reported there, so a value judged "unknown" hides the finding) and cases that
/// must stay quiet on pull_request_target.
#[test]
fn github_env_review_round3() {
    let mk = |trigger: &str, extra: &str, script: &str| {
        format!(
            "on: {trigger}\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          TITLE: ${{{{ github.event.pull_request.title }}}}\n          CMD: ${{{{ github.event.comment.body }}}}\n{extra}        run: |\n{}",
            indent(script)
        )
    };
    let tests: &[(&str, &str, &str, &str, usize)] = &[
        (
            "assignment in the branch of the write",
            "issue_comment",
            "",
            "if [ -n \"$X\" ]; then V=$TITLE; echo \"V=$V\" >> \"$GITHUB_ENV\"; else V=a; fi",
            1,
        ),
        (
            "assignment in the case branch of the write",
            "issue_comment",
            "",
            "case \"$X\" in\n  a) V=$TITLE; echo \"V=$V\" >> \"$GITHUB_ENV\" ;;\n  *) V=b ;;\nesac",
            1,
        ),
        (
            "trusted assignment in the branch of the write",
            "issue_comment",
            "",
            "if [ -n \"$X\" ]; then V=a; echo \"V=$V\" >> \"$GITHUB_ENV\"; else V=$TITLE; fi",
            0,
        ),
        (
            "assignment after the group write",
            "issue_comment",
            "",
            "{ echo \"T=$TITLE\"; TITLE=safe; } >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "function body sees the prefix assignment",
            "issue_comment",
            "",
            "w() { echo \"V=$V\" >> \"$GITHUB_ENV\"; }\nV=$TITLE w",
            1,
        ),
        (
            "function body sees a later assignment",
            "issue_comment",
            "",
            "w() { echo \"V=$V\" >> \"$GITHUB_ENV\"; }\nV=$TITLE\nw",
            1,
        ),
        (
            "sed whitelist that keeps = and the newline",
            "issue_comment",
            "",
            "V=$(echo \"$CMD\" | sed 's/[^A-Za-z0-9_=./-]/-/g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "sed whitelist without = is harmless",
            "issue_comment",
            "",
            "V=$(echo \"$CMD\" | sed 's/[^A-Za-z0-9_./-]/-/g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "sed -z whitelist with =",
            "issue_comment",
            "",
            "V=$(echo \"$CMD\" | sed -z 's/[^A-Za-z0-9_=./-]/-/g')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "bare test under a template without -e",
            "issue_comment",
            "        shell: bash {0}\n",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "bare test under a template with -e",
            "issue_comment",
            "        shell: bash -e {0}\n",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "bare test after set -e in a template",
            "issue_comment",
            "        shell: bash {0}\n",
            "set -e\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "bare test under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "V=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "bare test after set +e under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "set +e\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "bare test after set +xe under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "set +xe\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "bare test after set -x +e under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "set -x +e\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "bare test after set +xe and set -e under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "set +xe\nfoo\nset -e\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "bare test after set +o errexit under a template with -e",
            "issue_comment",
            "        shell: bash -e {0}\n",
            "set +o errexit\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "bare test after set +e in a branch under shell: bash",
            "issue_comment",
            "        shell: bash\n",
            "if [ -n \"$CI\" ]; then set +e; fi\nV=$TITLE\n[[ \"$V\" =~ ^[a-z]+$ ]]\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "benign substitution next to a sanitized one",
            "pull_request_target",
            "",
            "echo \"B=$(date +%s)-$(echo \"$TITLE\" | tr -d '\\n')\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "benign substitution next to a raw one",
            "pull_request_target",
            "",
            "echo \"B=$(date +%s)-$(echo \"$TITLE\" | sed s/a/b/)\" >> \"$GITHUB_ENV\"",
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, trigger, extra, script, want) in tests {
        let src = mk(trigger, extra, script);
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestGitHubEnvSanitizedValues`.
#[test]
fn github_env_sanitized_values() {
    const HEAD: &str = "on: pull_request_target\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          TITLE: ${{ github.event.pull_request.title }}\n          REF: ${{ github.head_ref }}\n          REPO: ${{ github.repository }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("plain value", "echo \"B=$TITLE\" >> \"$GITHUB_ENV\"", 1),
        ("a deletion that is not the newline", "echo \"B=$(echo \"$TITLE\" | tr -d ' ')\" >> \"$GITHUB_ENV\"", 1),
        (
            "sed that replaces the first character only",
            "echo \"B=$(echo \"$TITLE\" | sed 's/[^a-z]/-/')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "newline removal still lets a directory into the path",
            "echo \"$(echo \"$TITLE\" | tr -d '\\n')\" >> \"$GITHUB_PATH\"",
            1,
        ),
        (
            "a regex that is not anchored",
            "[[ \"$TITLE\" =~ [a-z]+ ]] || exit 1\n          echo \"B=$TITLE\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "a regex that lets any character through",
            "[[ \"$TITLE\" =~ ^.*$ ]] || exit 1\n          echo \"B=$TITLE\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "a check after the write",
            "echo \"B=$TITLE\" >> \"$GITHUB_ENV\"\n          [[ \"$TITLE\" =~ ^[a-z]+$ ]] || exit 1",
            1,
        ),
        ("a sanitized variable next to a raw one", "echo \"B=${TITLE//[^a-z]/} $REF\" >> \"$GITHUB_ENV\"", 1),
        (
            "sanitized once and then raw",
            "S=$(echo \"$TITLE\" | tr -d '\\n')\n          echo \"B=$S $TITLE\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "a read after the write does not make the value trusted",
            "echo \"TITLE=$TITLE\" >> \"$GITHUB_ENV\"\n          IFS=/ read -r OWNER TITLE <<< \"$REPO\"",
            1,
        ),
        (
            "a read of an untrusted value before the write",
            "IFS=/ read -r OWNER NAME <<< \"$TITLE\"\n          echo \"NAME=$NAME\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "tr that keeps the dot and slash for the path",
            "echo \"$(echo \"$REF\" | tr -cd 'a-z./')\" >> \"$GITHUB_PATH\"",
            1,
        ),
        ("tr that keeps the colon for the path", "echo \"$(echo \"$REF\" | tr -cd 'a-z:')\" >> \"$GITHUB_PATH\"", 1),
        (
            "sed whitelist with a slash for the path",
            "echo \"$(echo \"$REF\" | sed 's/[^a-z.]/-/g')\" >> \"$GITHUB_PATH\"",
            1,
        ),
        ("expansion keeping the dot and slash for the path", "echo \"${TITLE//[^a-z.]/}\" >> \"$GITHUB_PATH\"", 1),
        (
            "tr that keeps the dot for the environment is fine",
            "echo \"K=$(echo \"$TITLE\" | tr -cd 'a-z.')\" >> \"$GITHUB_ENV\"",
            0,
        ),
        ("newline deleted", "C=$(echo \"$TITLE\" | tr -d \"\\n\\r\")\n          echo \"C=$C\" >> \"$GITHUB_ENV\"", 0),
        ("newline deleted in place", "echo \"C=$(echo \"$TITLE\" | tr -d '\\n')\" >> \"$GITHUB_ENV\"", 0),
        ("newlines turned into spaces", "echo \"C=$(printf %s \"$TITLE\" | tr '\\n' ' ')\" >> \"$GITHUB_ENV\"", 0),
        ("first line only", "echo \"C=$(printf '%s\\n' \"$TITLE\" | head -n 1)\" >> \"$GITHUB_ENV\"", 0),
        ("expansion removing everything else", "echo \"F=${TITLE//[^a-zA-Z0-9]/}\" >> \"$GITHUB_ENV\"", 0),
        ("expansion removing the newline", "echo \"F=${TITLE//$'\\n'/}\" >> \"$GITHUB_ENV\"", 0),
        ("expansion removing newlines and returns", "echo \"F=${TITLE//[$'\\n\\r']/}\" >> \"$GITHUB_ENV\"", 0),
        ("expansion removing white space", "echo \"F=${TITLE//[[:space:]]/}\" >> \"$GITHUB_ENV\"", 0),
        ("expansion removing only returns", "echo \"F=${TITLE//$'\\r'/}\" >> \"$GITHUB_ENV\"", 1),
        ("expansion removing only return-newline pairs", "echo \"F=${TITLE//$'\\r\\n'/}\" >> \"$GITHUB_ENV\"", 1),
        ("expansion removing a newline after a letter", "echo \"F=${TITLE//x$'\\n'/}\" >> \"$GITHUB_ENV\"", 1),
        ("expansion removing the first newline", "echo \"F=${TITLE/$'\\n'/}\" >> \"$GITHUB_ENV\"", 1),
        ("expansion removing everything but newlines", "echo \"F=${TITLE//[^$'\\n']/}\" >> \"$GITHUB_ENV\"", 1),
        (
            "sed whitelist and cut",
            "SAFE=$(echo \"$REF\" | sed -e 's/[^a-zA-Z0-9-]/-/g' | cut -c1-63)\n          echo \"SUB=$SAFE\" >> \"$GITHUB_ENV\"",
            0,
        ),
        ("sed whitelist for a path", "echo \"$(echo \"$REF\" | sed 's/[^a-zA-Z0-9-]/-/g')\" >> \"$GITHUB_PATH\"", 0),
        ("sed that joins lines", "echo \"J=$(echo \"$TITLE\" | sed ':a;N;$!ba;s/\\n/ /g')\" >> \"$GITHUB_ENV\"", 0),
        ("tr keeping a character set", "echo \"K=$(echo \"$TITLE\" | tr -cd 'a-zA-Z0-9_-')\" >> \"$GITHUB_ENV\"", 0),
        (
            "validated by an anchored regex that exits",
            "if [[ ! \"$TITLE\" =~ ^[0-9]+\\.[0-9]+$ ]]; then exit 1; fi\n          echo \"VER=$TITLE\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "validated by a bare test",
            "[[ \"$TITLE\" =~ ^[a-z0-9-]+$ ]]\n          echo \"VER=$TITLE\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "validated or exit",
            "[[ \"$TITLE\" =~ ^[a-z0-9-]+$ ]] || { echo bad; exit 1; }\n          echo \"VER=$TITLE\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "owner and name split from the repository",
            "IFS=/ read -r OWNER NAME <<< \"$REPO\"\n          echo \"REPO_OWNER=$OWNER\" >> \"$GITHUB_ENV\"\n          echo \"REPO_NAME=$NAME\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "a date of the run",
            "echo \"D=$(date -d \"${{ github.event.workflow_run.run_started_at }}\" '+%b %d')\" >> \"$GITHUB_ENV\"",
            0,
        ),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {}\n", l.trim_start_matches(' '))).collect();
        let src = format!("{HEAD}{body}");
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestGitHubEnvMintedToken`.
/// A sed script takes the newlines out of a value only when it sees all of them (`-z`, or `:a;N;$!ba` first) and
/// replaces every one: `s/\n/ /` without `g` leaves the later ones, `N;s/\n/ /` joins only pairs of lines, and a
/// later command, or `&` in the replacement, may write one back.
#[test]
fn github_env_sed_joins_lines() {
    const HEAD: &str = "on: pull_request_target\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          TITLE: ${{ github.event.pull_request.title }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("-z and every newline", "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/ /g')\" >> \"$GITHUB_ENV\"", 0),
        ("-z and the first newline", "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/ /')\" >> \"$GITHUB_ENV\"", 1),
        (
            "-z and the second newline on",
            "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/ /2g')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "-z and a later newline",
            "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/ /g;s/x/\\n/g')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "-z and a newline after a return",
            "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\r\\n//g')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        ("-z and spaces", "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/[[:space:]]\\+/ /g')\" >> \"$GITHUB_ENV\"", 0),
        (
            "-z and the match written back",
            "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/&/g')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "-z and the match written back by number",
            "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/ \\0/g')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        ("-z and an ampersand", "echo \"J=$(printf %s \"$TITLE\" | sed -z 's/\\n/\\&/g')\" >> \"$GITHUB_ENV\"", 0),
        ("pairs of lines", "echo \"J=$(printf %s \"$TITLE\" | sed 'N;s/\\n/ /')\" >> \"$GITHUB_ENV\"", 1),
        (
            "all lines and the first newline",
            "echo \"J=$(printf %s \"$TITLE\" | sed ':a;N;$!ba;s/\\n/ /')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "all lines in -e parts",
            "echo \"J=$(printf %s \"$TITLE\" | sed -e :a -e N -e '$!ba' -e 's/\\n/ /g')\" >> \"$GITHUB_ENV\"",
            0,
        ),
        ("each line on its own", "echo \"J=$(printf %s \"$TITLE\" | sed 's/\\n/ /g')\" >> \"$GITHUB_ENV\"", 1),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// An expression inside a substitution that makes it safe is taken away once, by its place in the word: a nested
/// substitution lists it in the words of both commands, and the same expression read directly next to it stays.
#[test]
fn github_env_expression_next_to_nested_copy() {
    const HEAD: &str = "on: pull_request_target\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "only in a nested substitution",
            "echo \"X=$(echo \"$(echo '${{ github.event.pull_request.title }}')\" | tr -d '\\n')\" >> \"$GITHUB_ENV\"",
            0,
        ),
        (
            "read directly next to a nested substitution",
            "echo \"X=${{ github.event.pull_request.title }}$(echo \"$(echo '${{ github.event.pull_request.title }}')\" | tr -d '\\n')\" >> \"$GITHUB_ENV\"",
            1,
        ),
        (
            "read directly next to a substitution",
            "echo \"X=${{ github.event.pull_request.title }}$(echo '${{ github.event.pull_request.title }}' | tr -d '\\n')\" >> \"$GITHUB_ENV\"",
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let src = format!("{HEAD}          {script}\n");
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn github_env_minted_token() {
    let src = "on:\n  workflow_run:\n    workflows: [CI]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - id: app\n        uses: actions/create-github-app-token@v2\n      - run: echo \"GH_TOKEN=${{ steps.app.outputs.token }}\" >> \"$GITHUB_ENV\"\n      - id: other\n        run: echo \"x=1\" >> \"$GITHUB_OUTPUT\"\n      - run: echo \"X=${{ steps.other.outputs.x }}\" >> \"$GITHUB_ENV\"\n";
    assert_eq!(count_github_env(src), 1, "only the output of the step that is not a token");
}

/// A line of pwsh or cmd that writes a variable of the environment holding an outsider's input is reported whatever
/// the trigger, like a script of bash. A variable that the script sets or checks, or a reference that is not
/// expanded, stays unknown, which only pull_request_target and workflow_run report.
#[test]
fn github_env_windows_env_vars() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: windows-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n          REPO: ${{ github.repository }}\n";
    let tests: &[(&str, &str, &str, usize)] = &[
        ("pwsh redirection", "pwsh", "\"X=$env:BODY\" >> $env:GITHUB_ENV", 1),
        ("pwsh braces", "pwsh", "Add-Content -Path $env:GITHUB_ENV -Value \"X=${env:BODY}\"", 1),
        ("the default shell", "", "\"X=$env:BODY\" | Out-File -FilePath $env:GITHUB_ENV -Append", 1),
        ("cmd", "cmd", "echo X=%BODY%>>%GITHUB_ENV%", 1),
        ("pwsh path", "pwsh", "\"$env:BODY\" >> $env:GITHUB_PATH", 1),
        ("pwsh trusted value", "pwsh", "\"X=$env:REPO\" >> $env:GITHUB_ENV", 0),
        ("pwsh single quotes", "pwsh", "'X=$env:BODY' >> $env:GITHUB_ENV", 0),
        ("pwsh escaped", "pwsh", "\"X=`$env:BODY\" >> $env:GITHUB_ENV", 0),
        ("pwsh set before", "pwsh", "$env:BODY = 'x'\n\"X=$env:BODY\" >> $env:GITHUB_ENV", 0),
        (
            "pwsh checked before",
            "pwsh",
            "if ($env:BODY -notmatch '^[a-z]+$') { exit 1 }\n\"X=$env:BODY\" >> $env:GITHUB_ENV",
            0,
        ),
        ("pwsh compared", "pwsh", "if ($env:BODY -eq 'yes') { \"X=1\" >> $env:GITHUB_ENV }", 0),
        ("cmd escaped percent", "cmd", "echo X=%%BODY%%>>%GITHUB_ENV%", 0),
        ("cmd set before", "cmd", "set BODY=x\necho X=%BODY%>>%GITHUB_ENV%", 0),
        ("cmd compared", "cmd", "if \"%BODY%\"==\"yes\" echo X=1>>%GITHUB_ENV%", 0),
        ("pwsh set after", "pwsh", "\"X=$env:BODY\" >> $env:GITHUB_ENV\n$env:BODY = 'safe'", 1),
        (
            "pwsh checked after",
            "pwsh",
            "\"X=$env:BODY\" >> $env:GITHUB_ENV\nif ($env:BODY -notmatch '^[a-z]+$') { exit 1 }",
            1,
        ),
        ("pwsh set after on the same line", "pwsh", "\"X=$env:BODY\" >> $env:GITHUB_ENV; $env:BODY = 'safe'", 1),
        (
            "pwsh checked earlier on the same line",
            "pwsh",
            "if ($env:BODY -match '^[a-z]+$') { \"X=$env:BODY\" >> $env:GITHUB_ENV }",
            0,
        ),
        ("cmd set after", "cmd", "echo X=%BODY%>>%GITHUB_ENV%\nset BODY=x", 1),
    ];
    let mut failed = Vec::new();
    for (what, shell, script, want) in tests {
        let shell = if shell.is_empty() { String::new() } else { format!("        shell: {shell}\n") };
        let src = format!("{HEAD}{shell}        run: |\n{}", indent(script));
        let got = count_github_env(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
