//! The tests of rule_output_clobbering_test.go.

use super::*;
use crate::rules::taint::flow::expr_may_have_newline;
use crate::rules::taint::tests::{count, lint_path};

const CONFIG: &str = "rules:\n  output-clobbering: error\n";

/// `countOutputClobbering`.
fn count_output_clobbering(name: &str, src: &str) -> usize {
    count(&lint_path(name, &[&FACTORY], src, CONFIG), "output-clobbering")
}

fn indent(script: &str) -> String {
    script.split('\n').map(|l| format!("          {l}\n")).collect()
}

/// `TestOutputClobbering`: the table of the rule. want is the number of findings.
#[test]
fn output_clobbering() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    outputs:\n      approved: ${{ steps.check.outputs.approved }}\n    steps:\n      - id: check\n        env:\n          BODY: ${{ github.event.comment.body }}\n          TITLE: ${{ github.event.issue.title }}\n          REF: ${{ github.head_ref }}\n          LIT: fixed\n          RUNID: ${{ github.run_id }}\n          SECRETDELIM: ${{ secrets.DELIM }}\n          COMPACTDELIM: ${{secrets.DELIM}}\n          TOKENDELIM: ${{github.token}}\n          MIXEDDELIM: ${{ github.run_id }}-${{ secrets.DELIM }}\n          LITDELIM: uuid-secrets\n        run: |\n";
    const TAIL: &str = "      - if: steps.check.outputs.approved == 'true'\n        run: echo approved\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "the record of a comment",
            "echo \"approved=false\" >> \"$GITHUB_OUTPUT\"\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("a record without another write", "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("printf", "printf 'body=%s\\n' \"$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("printf with a format that has the variable", "printf \"body=$BODY\\n\" >> \"$GITHUB_OUTPUT\"", 1),
        ("tee", "echo \"body=$BODY\" | tee -a \"$GITHUB_OUTPUT\"", 1),
        ("a group", "{ echo \"approved=false\"; echo \"body=$BODY\"; } >> \"$GITHUB_OUTPUT\"", 1),
        ("a here document", "cat <<EOF >> \"$GITHUB_OUTPUT\"\nbody=$BODY\nEOF", 1),
        ("a script variable", "V=$BODY\necho \"v=$V\" >> \"$GITHUB_OUTPUT\"", 1),
        ("a substitution", "echo \"v=$(echo \"$BODY\" | sed 's/a/b/')\" >> \"$GITHUB_OUTPUT\"", 1),
        ("the value alone", "echo \"$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("braces and the file in a variable", "F=$GITHUB_OUTPUT\necho \"body=${BODY}\" >> \"$F\"", 1),
        ("an expression in the script", "echo \"body=${{ github.event.comment.body }}\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "two writes of the comment",
            "echo \"a=$BODY\" >> \"$GITHUB_OUTPUT\"\necho \"b=$BODY\" >> \"$GITHUB_OUTPUT\"",
            2,
        ),
        ("through a filter", "echo \"body=$BODY\" | sed 's/a/b/' >> \"$GITHUB_OUTPUT\"", 1),
        ("through a filter and tee", "echo \"body=$BODY\" | grep -v x | tee -a \"$GITHUB_OUTPUT\"", 1),
        ("a program that parses it", "echo \"$BODY\" | python parse_args.py >> \"$GITHUB_OUTPUT\"", 0),
        ("a program in the middle", "echo \"$BODY\" | python parse_args.py | sed 's/a/b/' >> \"$GITHUB_OUTPUT\"", 0),
        (
            "the test of an if",
            "{\n  if printf '%s\n' \"$BODY\" | grep -Fqi -- '/deploy'; then echo \"clean=true\"; fi\n  echo \"approved=false\"\n} >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "output sent elsewhere",
            "{ echo \"approved=false\"; echo \"body=$BODY\" >&2; echo \"b=$BODY\" > /dev/null; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the output of grep -q",
            "{ echo \"approved=false\"; echo \"$BODY\" | grep -q x && echo \"found=true\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("base64", "echo \"body=$(echo \"$BODY\" | base64)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("base64 decoded", "echo \"body=$(echo \"$BODY\" | base64 -d)\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "a constant delimiter in a group",
            "{ echo \"body<<EOF\"; echo \"$BODY\"; echo \"EOF\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a constant delimiter in three writes",
            "echo \"body<<EOF\" >> \"$GITHUB_OUTPUT\"\necho \"$BODY\" >> \"$GITHUB_OUTPUT\"\necho \"EOF\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a constant delimiter in a here document",
            "cat <<EOF >> \"$GITHUB_OUTPUT\"\nbody<<DELIM\n$BODY\nDELIM\nEOF",
            1,
        ),
        (
            "a constant delimiter that looks random",
            "delimiter=ghadelimiter_1234\n{ echo \"body<<$delimiter\"; echo \"$BODY\"; echo \"$delimiter\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a delimiter from nanoseconds",
            "d=\"EOF_$(date +%s%N)\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a delimiter from the date",
            "d=$(date +%s)\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a delimiter from the environment",
            "d=$LIT\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a printf with the delimiter and the value",
            "printf 'body<<EOF\\n%s\\nEOF\\n' \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a printf with a random delimiter",
            "d=$(uuidgen)\nprintf 'body<<%s\\n%s\\n%s\\n' \"$d\" \"$BODY\" \"$d\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("an echo with the delimiter and the value", "echo -e \"body<<EOF\\n$BODY\\nEOF\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "the last assignment of the delimiter is a constant",
            "d=$(uuidgen)\nd=EOF\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the last assignment of the delimiter is random",
            "d=EOF\nd=$(uuidgen)\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a prefix assignment is not the delimiter",
            "d=EOF\nd=$(uuidgen) true\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a random assignment after the write",
            "d=EOF\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"\nd=$(uuidgen)",
            1,
        ),
        (
            "a delimiter copied from a variable nobody set here",
            "d=$NOBODYSET\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a variable whose name ends with RANDOM",
            "NONRANDOM=x\nd=$NONRANDOM\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("newlines removed after the record", "echo \"body=$BODY\" | tr -d '\\n' >> \"$GITHUB_OUTPUT\"", 0),
        ("the first line after the record", "echo \"body=$BODY\" | head -n 1 >> \"$GITHUB_OUTPUT\"", 0),
        (
            "newlines removed and written again after the record",
            "echo \"body=$BODY\" | tr -d '\\n' | sed 's/X/\\n/g' >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "newlines removed and put back by tr after the record",
            "echo \"body=$BODY\" | tr -d '\\n' | tr X '\\n' >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "newlines removed before a stage that keeps them out",
            "echo \"body=$BODY\" | tr -d '\\n' | sed 's/a/b/' | head -c 100 >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "newlines removed before a command not known to keep them out",
            "echo \"body=$BODY\" | tr -d '\\n' | cat >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "newlines removed again after a stage that writes them",
            "echo \"body=$BODY\" | tr -d '\\n' | sed 's/X/\\n/g' | tr -d '\\n' >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("a filter after the record that keeps lines", "echo \"body=$BODY\" | sed 's/a/b/' >> \"$GITHUB_OUTPUT\"", 1),
        (
            "RANDOM in arithmetic",
            "d=\"EOF_$((RANDOM))\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "RANDOM in arithmetic with spaces",
            "d=\"EOF_$(( RANDOM % 100000 ))\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "RANDOM in the old arithmetic",
            "d=\"EOF_$[RANDOM]\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "SRANDOM in the delimiter itself",
            "{ echo \"body<<EOF$(( SRANDOM ))\"; echo \"$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the word RANDOM in arithmetic of another variable",
            "d=\"EOF_$((NONRANDOM + 1))\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("the delimiter is the comment", "{ echo \"body<<$BODY\"; echo \"text\"; } >> \"$GITHUB_OUTPUT\"", 1),
        (
            "the delimiter is a script variable that holds the comment",
            "d=$BODY\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the delimiter is the id of the run",
            "{ echo \"body<<$RUNID\"; echo \"$BODY\"; echo \"$RUNID\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the delimiter is a secret",
            "{ echo \"body<<$SECRETDELIM\"; echo \"$BODY\"; echo \"$SECRETDELIM\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the delimiter is a secret written without spaces",
            "{ echo \"body<<$COMPACTDELIM\"; echo \"$BODY\"; echo \"$COMPACTDELIM\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the delimiter is the token",
            "{ echo \"body<<$TOKENDELIM\"; echo \"$BODY\"; echo \"$TOKENDELIM\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the delimiter is made of the run id and a secret",
            "{ echo \"body<<$MIXEDDELIM\"; echo \"$BODY\"; echo \"$MIXEDDELIM\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the delimiter is a literal that names a random source",
            "{ echo \"body<<$LITDELIM\"; echo \"$BODY\"; echo \"$LITDELIM\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "two records in one printf, the value in the second",
            "printf 'approved=false\\nbody=%s\\n' \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "two records in one echo, the value in the second",
            "echo -e \"approved=false\\nbody=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "two records in one printf, the value in the first",
            "printf 'body=%s\\napproved=false\\n' \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("two records in one string with a line break", "echo \"approved=false\nbody=$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("the first line is a whole record", "echo \"$BODY\" | head -n 1 >> \"$GITHUB_OUTPUT\"", 1),
        ("the text without newlines is a whole record", "echo \"$BODY\" | tr -d '\\n' >> \"$GITHUB_OUTPUT\"", 1),
        (
            "a substitution that keeps one line is a whole record",
            "echo \"$(echo \"$BODY\" | head -n 1)\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a variable that holds one line is a whole record",
            "V=$(echo \"$BODY\" | head -n 1)\necho \"$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("a whole line cut down to a set", "echo \"$BODY\" | tr -cd 'a-z0-9' >> \"$GITHUB_OUTPUT\"", 0),
        (
            "a whole line cut down in a substitution",
            "echo \"$(echo \"$BODY\" | tr -cd 'a-z0-9')\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("a whole line that is a hash", "echo \"$BODY\" | sha256sum >> \"$GITHUB_OUTPUT\"", 0),
        (
            "a whole line that was checked",
            "[[ \"$BODY\" =~ ^[0-9]+$ ]] || exit 1\necho \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("a whole line whose name is a variable", "echo \"$LIT=$BODY\" | head -n 1 >> \"$GITHUB_OUTPUT\"", 1),
        ("a value after a constant name is cut to one line", "echo \"x=$BODY\" | head -n 1 >> \"$GITHUB_OUTPUT\"", 0),
        (
            "a printf delimiter that is a constant",
            "printf 'body<<%s\\n%s\\n%s\\n' \"$LIT\" \"$BODY\" \"$LIT\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a printf delimiter that is random",
            "d=$(uuidgen)\nprintf 'body<<%s\\n%s\\n%s\\n' \"$d\" \"$BODY\" \"$d\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a printf delimiter that is a secret",
            "printf 'body<<%s\\n%s\\n%s\\n' \"$SECRETDELIM\" \"$BODY\" \"$SECRETDELIM\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a delimiter that is the date in seconds",
            "{ echo \"body<<$(date +%s)\"; echo \"$BODY\"; echo \"x\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a delimiter that is the date in nanoseconds",
            "{ echo \"body<<$(date +%s%N)\"; echo \"$BODY\"; echo \"x\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a script variable copied from a secret",
            "d=$SECRETDELIM\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a script variable copied from a secret in two steps",
            "a=$SECRETDELIM\nd=\"x-$a\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a script variable copied from the run id",
            "d=$RUNID\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a script variable copied from a literal",
            "d=$LIT\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a printf closer of a printf opener, random delimiter",
            "d=$(uuidgen)\n{ printf 'body<<%s\\n' \"$d\"; printf '%s\\n' \"$d\"; echo \"x=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "an echo closer of a printf opener, random delimiter",
            "d=$(uuidgen)\n{ printf 'body<<%s\\n' \"$d\"; echo \"$d\"; echo \"x=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a printf closer of an echo opener, random delimiter",
            "d=$(uuidgen)\n{ echo \"body<<$d\"; printf '%s\\n' \"$d\"; echo \"x=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a later record after a printf that opens and closes a random delimiter",
            "d=$(uuidgen)\n{ printf 'x<<%s\\nfixed\\n%s\\n' \"$d\" \"$d\"; echo \"body=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a later record after a printf that opens and closes a random delimiter around the value",
            "d=$(uuidgen)\n{ printf 'x<<%s\\n%s\\n%s\\n' \"$d\" \"$BODY\" \"$d\"; echo \"y=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "an untrusted record after the closer in the printf that opened it",
            "d=$(uuidgen)\nprintf 'x<<%s\\nfixed\\n%s\\nbody=%s\\n' \"$d\" \"$d\" \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a constant record after the closer in the printf that opened it around the value",
            "d=$(uuidgen)\nprintf 'x<<%s\\n%s\\n%s\\nok=1\\n' \"$d\" \"$BODY\" \"$d\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a printf that opens a random delimiter and does not close it",
            "d=$(uuidgen)\n{ printf 'x<<%s\\nfixed\\n' \"$d\"; echo \"$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a printf closer that does not match stays open",
            "d=$(uuidgen)\n{ printf 'body<<%s\\n' \"$d\"; printf '%s\\n' \"$LIT\"; echo \"x=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a printf closer that does not match, constant delimiter",
            "{ printf 'body<<%s\\n' \"$LIT\"; printf '%s\\n' \"$TITLE\"; echo \"$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a closer and an untrusted record in one printf",
            "d=$(uuidgen)\n{ printf 'x<<%s\\n' \"$d\"; echo y; printf '%s\\nbody=%s\\n' \"$d\" \"$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a closer and a constant record in one printf",
            "d=$(uuidgen)\n{ printf 'x<<%s\\n' \"$d\"; echo y; printf '%s\\nbody=%s\\n' \"$d\" \"$LIT\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a closer and an untrusted value that is only a title",
            "d=$(uuidgen)\n{ printf 'x<<%s\\n' \"$d\"; echo y; printf '%s\\nbody=%s\\n' \"$d\" \"$REF\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a closer with the untrusted value as the delimiter",
            "d=$(uuidgen)\n{ printf 'x<<%s\\n' \"$d\"; echo y; printf '%s\\n' \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a printf closer with a literal",
            "{ printf 'body<<%s\\n' EOF; printf 'EOF\\n'; echo \"x=$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a trusted conversion before the value",
            "printf 'approved=%s\\nbody=%s\\n' \"$LIT\" \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("a trusted variable before the value", "echo -e \"approved=$LIT\\nbody=$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("a trusted variable after the value", "echo -e \"body=$BODY\\napproved=$LIT\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "the value is in the record that the job reads",
            "printf 'approved=%s\\nbody=%s\\n' \"$BODY\" \"$LIT\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a title and a comment in two records",
            "printf 'approved=%s\\nbody=%s\\n' \"$TITLE\" \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "two records in one printf, both hold the value",
            "printf 'approved=%s\\nbody=%s\\n' \"$BODY\" \"$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("tee with a here string", "tee -a \"$GITHUB_OUTPUT\" <<< \"body=$BODY\"", 1),
        ("tee with a here string of a literal", "tee -a \"$GITHUB_OUTPUT\" <<< \"x=1\"", 0),
        ("tee with a here string of the title", "tee -a \"$GITHUB_OUTPUT\" <<< \"t=$TITLE\"", 0),
        ("cat with a here string", "cat <<< \"body=$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "a variable named uuid",
            "uuid=EOF\n{ echo \"body<<$uuid\"; echo \"$BODY\"; echo \"$uuid\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a variable named mktemp that holds a constant",
            "mktemp=EOF\nd=${mktemp}\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "a constant that is the word RANDOM",
            "d=RANDOM\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the uuid of the kernel",
            "d=$(cat /proc/sys/kernel/random/uuid)\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("mktemp", "d=$(mktemp -u)\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"", 0),
        (
            "a random value in backticks",
            "d=`uuidgen`\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "uuidgen",
            "delimiter=$(uuidgen)\n{ echo \"body<<$delimiter\"; echo \"$BODY\"; echo \"$delimiter\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "openssl",
            "EOF=$(openssl rand -hex 8)\n{ echo \"body<<$EOF\"; echo \"$BODY\"; echo \"$EOF\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "RANDOM",
            "d=\"ghadelimiter_$RANDOM$RANDOM\"\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "urandom",
            "d=$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \\n')\n{ echo \"body<<$d\"; echo \"$BODY\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "random in the delimiter itself",
            "{ echo \"body<<EOF$(uuidgen)\"; echo \"$BODY\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a delimiter that cannot be resolved",
            "{ echo \"body<<$D\"; echo \"$BODY\"; echo \"$D\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("a title is one line", "echo \"title=$TITLE\" >> \"$GITHUB_OUTPUT\"", 0),
        ("a branch name is one line", "echo \"ref=$REF\" >> \"$GITHUB_OUTPUT\"", 0),
        ("a literal", "echo \"x=$LIT\" >> \"$GITHUB_OUTPUT\"", 0),
        ("a literal and a substitution", "echo \"x=$(date +%s)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("the title and the branch", "echo \"t=$TITLE-$REF\" >> \"$GITHUB_OUTPUT\"", 0),
        ("a title and a comment", "echo \"t=$TITLE $BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        ("validated", "[[ \"$BODY\" =~ ^[0-9]+$ ]] || exit 1\necho \"n=$BODY\" >> \"$GITHUB_OUTPUT\"", 0),
        ("first line", "echo \"first=$(echo \"$BODY\" | head -n 1)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("newlines removed", "echo \"one=$(echo \"$BODY\" | tr -d '\\n')\" >> \"$GITHUB_OUTPUT\"", 0),
        ("newlines replaced", "echo \"one=$(echo \"$BODY\" | tr '\\n' ' ')\" >> \"$GITHUB_OUTPUT\"", 0),
        ("cut down to a set", "echo \"n=${BODY//[^0-9]/}\" >> \"$GITHUB_OUTPUT\"", 0),
        ("counted", "echo \"n=$(echo \"$BODY\" | wc -l)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("hashed", "echo \"h=$(echo \"$BODY\" | sha256sum | cut -c1-8)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("matches counted", "echo \"n=$(echo \"$BODY\" | grep -c foo)\" >> \"$GITHUB_OUTPUT\"", 0),
        ("overwritten", "V=$BODY\nV=fixed\necho \"v=$V\" >> \"$GITHUB_OUTPUT\"", 0),
        ("the environment file", "echo \"body=$BODY\" >> \"$GITHUB_ENV\"", 0),
        ("a file of the workspace", "echo \"body=$BODY\" >> out.txt", 0),
        ("a file written as a variable", "echo \"body=$BODY\" >> \"$GITHUB_STEP_SUMMARY\"", 0),
        ("the value is only printed", "echo \"body=$BODY\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let src = format!("{HEAD}{}{TAIL}", indent(script));
        let got = count_output_clobbering("test.yaml", &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestOutputClobberingGates`: a step that only trusted people reach is not reported. A condition or a script that
/// only reads or prints who the user is keeps nobody out.
#[test]
fn output_clobbering_gates() {
    let mk = |job_if: &str, step_if: &str, script: &str| {
        let mut src = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n".to_string();
        if !job_if.is_empty() {
            src += &format!("    if: {job_if}\n");
        }
        src += "    steps:\n      - id: check\n";
        if !step_if.is_empty() {
            src += &format!("        if: {step_if}\n");
        }
        src += "        env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n";
        src += &indent(script);
        src + "      - if: steps.check.outputs.approved == 'true'\n        run: echo x\n"
    };
    let tests: &[(&str, &str, &str, &str, usize)] = &[
        ("no gate", "github.event_name == 'issue_comment'", "", "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "the association in the job",
            "contains(fromJSON('[\"OWNER\",\"MEMBER\"]'), github.event.comment.author_association)",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the result of a needed job is no check of the user",
            "needs.build.result == 'success'",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "an output of an earlier step is no check of the user",
            "",
            "steps.build.outputs.ok == 'true'",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("the actor in the step", "", "github.actor == 'maintainer'", "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"", 0),
        (
            "the actor in a list",
            "contains(fromJSON('[\"alice\",\"bob\"]'), github.actor)",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "a label that a maintainer set",
            "contains(github.event.issue.labels.*.name, 'approved')",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the actor is only kept from one bot",
            "",
            "github.actor != 'dependabot[bot]'",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the actor only mentioned",
            "",
            "github.event_name == 'issue_comment' || github.actor == 'maintainer'",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the association is only kept from one value",
            "github.event.comment.author_association != 'NONE'",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the actor searched in a string",
            "",
            "contains('alice bob', github.actor)",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the permission is only printed",
            "",
            "",
            "gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the permission is checked and the script leaves",
            "",
            "",
            "PERM=$(gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission)\n[[ \"$PERM\" == admin ]] || exit 1\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the permission is checked with case",
            "",
            "",
            "PERM=$(gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission)\ncase \"$PERM\" in\n  admin|write) ;;\n  *) exit 1 ;;\nesac\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the association is checked in the script",
            "",
            "",
            "A=\"${{ github.event.comment.author_association }}\"\nif [[ \"$A\" != MEMBER ]]; then exit 1; fi\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the check lets anybody through",
            "",
            "",
            "PERM=$(gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission)\n[[ \"$PERM\" != none ]] || exit 1\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the permission is tested without leaving",
            "",
            "",
            "PERM=$(gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission)\n[[ \"$PERM\" == admin ]] || echo no\necho \"body=$BODY\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the write comes before the check",
            "",
            "",
            "echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"\nPERM=$(gh api \"repos/$R/collaborators/$USER/permission\" --jq .permission)\n[[ \"$PERM\" == admin ]] || exit 1",
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, job_if, step_if, script, want) in tests {
        let src = mk(job_if, step_if, script);
        let got = count_output_clobbering("test.yaml", &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestOutputClobberingNeedsAnOutputToClobber`: the attacker can only change what is read.
#[test]
fn output_clobbering_needs_an_output_to_clobber() {
    let mk = |id: &str, outputs: &str, reads: &str| {
        let mut src = format!(
            "on: issue_comment\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n{outputs}    steps:\n"
        );
        if !id.is_empty() {
            src += &format!("      - id: {id}\n");
        } else {
            src += "      -\n";
        }
        src += "        env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n          echo \"approved=false\" >> \"$GITHUB_OUTPUT\"\n          echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"\n";
        if !reads.is_empty() {
            src += &format!("      - if: {reads}\n        run: echo x\n");
        }
        src
    };
    let tests: &[(&str, &str, &str, &str, usize)] = &[
        ("another output is read", "check", "", "steps.check.outputs.approved == 'true'", 1),
        (
            "another output is a job output",
            "check",
            "    outputs:\n      ok: ${{ steps.check.outputs.approved }}\n",
            "",
            1,
        ),
        ("the whole object is read", "check", "", "contains(toJSON(steps.check.outputs), 'x')", 1),
        ("the id is written in other letters", "check", "", "steps.CHECK.outputs.approved == 'true'", 1),
        ("only the written output is read", "check", "", "steps.check.outputs.body == 'x'", 0),
        ("nothing is read", "check", "", "", 0),
        ("the output of another step is read", "check", "", "steps.other.outputs.approved == 'true'", 0),
        ("the step has no id", "", "", "steps.check.outputs.approved == 'true'", 0),
    ];
    let mut failed = Vec::new();
    for (what, id, outputs, reads, want) in tests {
        let src = mk(id, outputs, reads);
        let got = count_output_clobbering("test.yaml", &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestOutputClobberingShells`.
#[test]
fn output_clobbering_shells() {
    let mk = |shell: &str, run: &str| {
        format!(
            "on: issue_comment\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - id: check\n        env:\n          BODY: ${{{{ github.event.comment.body }}}}\n{shell}        run: {run}\n      - if: steps.check.outputs.approved == 'true'\n        run: echo x\n"
        )
    };
    let bash = r#"echo "body=$BODY" >> "$GITHUB_OUTPUT""#;
    assert_eq!(count_output_clobbering("test.yaml", &mk("", bash)), 1, "default shell");
    assert_eq!(count_output_clobbering("test.yaml", &mk("        shell: sh\n", bash)), 1, "sh");
    assert_eq!(
        count_output_clobbering("test.yaml", &mk("        shell: pwsh\n", r#""body=$env:BODY" >> $env:GITHUB_OUTPUT"#)),
        0,
        "pwsh"
    );
    // An action: the outputs are those of the action, an input is not judged
    let action = "name: x\ndescription: x\ninputs:\n  v:\n    description: v\noutputs:\n  approved:\n    description: a\n    value: ${{ steps.check.outputs.approved }}\nruns:\n  using: composite\n  steps:\n    - id: check\n      shell: bash\n      env:\n        BODY: ${{ github.event.comment.body }}\n        V: ${{ inputs.v }}\n      run: |\n        echo \"v=$V\" >> \"$GITHUB_OUTPUT\"\n        echo \"body=$BODY\" >> \"$GITHUB_OUTPUT\"\n";
    assert_eq!(count_output_clobbering(".github/actions/x/action.yml", action), 1, "action: only the comment");
}

/// `TestExprMayHaveNewline`.
#[test]
fn expr_may_have_newline_table() {
    for (expr, want) in [
        ("github.event.comment.body", true),
        ("github.event.issue.body", true),
        ("github.event.head_commit.message", true),
        ("github.event.commits.*.message", true),
        ("github.event.issue.title", false),
        ("github.event.pull_request.title", false),
        ("github.head_ref", false),
        ("github.event.pull_request.head.ref", false),
        ("github.event.head_commit.author.name", false),
        ("github.event.pull_request.title || 'x'", false),
        ("github.event.pull_request.title || github.event.pull_request.body", true),
        ("format('{0} {1}', github.event.issue.title, github.event.issue.body)", true),
        ("not an expression )", true),
    ] {
        assert_eq!(expr_may_have_newline(expr), want, "{expr}");
    }
}

/// `TestOutputClobberingNamesTheRecordOfTheValue`: the message names the record whose value an outsider writes, not
/// the first record of the command.
#[test]
fn output_clobbering_names_the_record_of_the_value() {
    let src = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - id: gate\n        env:\n          BODY: ${{ github.event.comment.body }}\n          LIT: x\n        run: |\n          printf 'approved=%s\\nbody=%s\\n' \"$LIT\" \"$BODY\" >> \"$GITHUB_OUTPUT\"\n      - if: steps.gate.outputs.approved == 'true'\n        run: echo x\n";
    let errs: Vec<_> =
        lint_path("test.yaml", &[&FACTORY], src, CONFIG).into_iter().filter(|e| e.id == "output-clobbering").collect();
    assert_eq!(errs.len(), 1);
    for e in &errs {
        assert!(
            e.message.contains(r#"the record "body=...""#) && !e.message.contains(r#""approved=..."#),
            "the message names the wrong record: {}",
            e.message
        );
    }
}

/// A whole line of $GITHUB_OUTPUT is a record of its own, so an input without line breaks forges one when nothing
/// constant comes before it: an issue titled `approved=true` sets the output `approved`.
#[test]
fn output_clobbering_one_line_input_as_a_whole_line() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    outputs:\n      approved: ${{ steps.check.outputs.approved }}\n    steps:\n      - id: check\n        env:\n          TITLE: ${{ github.event.issue.title }}\n          REF: ${{ github.head_ref }}\n          LIT: fixed\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("a title as a whole line", "echo \"$TITLE\" >> \"$GITHUB_OUTPUT\"", 1),
        ("a branch name as a whole line", "echo \"$REF\" >> \"$GITHUB_OUTPUT\"", 1),
        ("printf of a title as a whole line", "printf '%s\\n' \"$TITLE\" >> \"$GITHUB_OUTPUT\"", 1),
        (
            "an expression of the title as a whole line",
            "echo \"${{ github.event.issue.title }}\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("a title in a here document", "cat <<EOF >> \"$GITHUB_OUTPUT\"\n$TITLE\nEOF", 1),
        (
            "a title of gh as a whole line",
            "echo \"$(gh issue view 1 --json title -q .title)\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        ("a title after a constant name", "echo \"title=$TITLE\" >> \"$GITHUB_OUTPUT\"", 0),
        ("a title cut down to a set", "echo \"$TITLE\" | tr -cd 'a-zA-Z0-9_-' >> \"$GITHUB_OUTPUT\"", 0),
        (
            "a title inside a record with a delimiter",
            "d=$(uuidgen)\n{ echo \"t<<$d\"; echo \"$TITLE\"; echo \"$d\"; } >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        ("a literal as a whole line", "echo \"$LIT\" >> \"$GITHUB_OUTPUT\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let src = format!("{HEAD}{}", indent(script));
        let errs: Vec<_> = lint_path("test.yaml", &[&FACTORY], &src, CONFIG)
            .into_iter()
            .filter(|e| e.id == "output-clobbering")
            .collect();
        if errs.len() != *want {
            failed.push(format!("{what}: {} findings, want {want}\n{src}", errs.len()));
        }
        // the message does not claim a line break that the input cannot hold
        for e in &errs {
            if !e.message.contains("as a whole line") || e.message.contains("can hold a line break") {
                failed.push(format!("{what}: wrong message: {}", e.message));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
