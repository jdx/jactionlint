//! The tests of rule_command_injection_test.go and rule_command_injection_robust_test.go.

use std::time::{Duration, Instant};

use super::javascript::scan_js_command_sinks;
use super::*;
use crate::rules::taint::tests::{count, lint, lint_path};

const CONFIG: &str = "rules:\n  command-injection: error\n";

/// `countCommandInjection`.
fn count_command_injection(src: &str) -> usize {
    count(&lint(&[&FACTORY], src, CONFIG), "command-injection")
}

fn count_in_action(src: &str) -> usize {
    count(&lint_path(".github/actions/x/action.yml", &[&FACTORY], src, CONFIG), "command-injection")
}

/// `TestCommandInjectionShell`: the table of the shell sinks. want is the number of findings.
#[test]
fn command_injection_shell() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n          REF: ${{ github.head_ref }}\n          NUM: ${{ github.event.issue.number }}\n          REPO: ${{ github.repository }}\n          LIT: hello\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("eval of the variable", "eval \"$BODY\"", 1),
        ("eval with the variable in a longer string", "eval \"echo $BODY\"", 1),
        ("eval unquoted", "eval $BODY", 1),
        ("eval of a substitution that echoes it", "eval \"$(echo \"$BODY\" | tr a b)\"", 1),
        ("eval of a script variable", "V=$BODY\neval \"$V\"", 1),
        ("eval of a head ref", "eval \"git checkout $REF\"", 1),
        ("eval of a value read from it", "read -r CMD <<< \"$BODY\"\neval \"$CMD\"", 1),
        ("eval in a loop over its words", "for x in $BODY; do eval \"$x\"; done", 1),
        ("source of a process substitution", "source <(echo \"$BODY\")", 1),
        ("dot of a process substitution", ". <(echo \"$BODY\")", 1),
        ("source of stdin", "source /dev/stdin <<< \"$BODY\"", 1),
        ("bash -c with the variable in the string", "bash -c \"echo $BODY\"", 1),
        ("sh -c", "sh -c \"echo $BODY\"", 1),
        ("bash -ec", "bash -ec \"echo $BODY\"", 1),
        ("bash with options before -c", "bash --noprofile --norc -eo pipefail -c \"echo $BODY\"", 1),
        ("sudo bash -c", "sudo bash -c \"echo $BODY\"", 1),
        ("docker run sh -c", "docker run --rm alpine sh -c \"echo $BODY\"", 1),
        ("the whole string is the variable", "bash -c \"$BODY\"", 1),
        ("string made by a substitution", "bash -c \"$(echo \"$BODY\")\"", 1),
        ("the variable is the command", "$BODY", 1),
        ("the quoted variable is the command", "\"$BODY\" --version", 1),
        ("the braced variable is the command", "${BODY} --version", 1),
        ("sudo and the variable", "sudo $BODY", 1),
        ("a command made from the comment", "CMD=$(echo \"$BODY\" | sed -n 's#^/run ##p')\n$CMD", 1),
        ("pipe into bash", "echo \"$BODY\" | bash", 1),
        ("busybox sh -c", "busybox sh -c \"echo $BODY\"", 1),
        ("toybox sh -c", "toybox sh -c \"echo $BODY\"", 1),
        ("pipe into busybox sh", "echo \"$BODY\" | busybox sh", 1),
        ("pipe into toybox sh", "echo \"$BODY\" | toybox sh", 1),
        ("busybox ash with a here string", "busybox ash <<< \"$BODY\"", 1),
        ("busybox sh with the value as an argument", "busybox sh -c 'echo \"$1\"' _ \"$BODY\"", 0),
        ("cut down to a set, then decoded as base64", "echo \"$BODY\" | tr -dc 'a-zA-Z0-9=' | base64 -d | bash", 1),
        ("cut down to a set, then decoded as hexadecimal", "echo \"$BODY\" | tr -cd '0-9a-f' | xxd -r -p | bash", 1),
        (
            "cut down to a set, then decoded with openssl",
            "echo \"$BODY\" | tr -cd 'a-zA-Z0-9=' | openssl base64 -d | bash",
            1,
        ),
        (
            "cut down to a set, then rewritten by a program",
            "echo \"$BODY\" | tr -cd 'a-z0-9' | python3 -c 'import sys; print(bytes.fromhex(sys.stdin.read()).decode())' | bash",
            1,
        ),
        ("cut down to a set, then run through xargs", "echo \"$BODY\" | tr -cd 'a-z0-9' | xargs printf '%b' | bash", 1),
        ("cut down to a set, then decompressed", "echo \"$BODY\" | tr -cd 'a-z0-9' | gunzip | bash", 1),
        ("cut down to a set, then passed on by cat", "echo \"$BODY\" | tr -cd 'a-z0-9' | cat | bash", 0),
        ("cut down to a set, then the first line", "echo \"$BODY\" | tr -dc 'a-z0-9' | head -n 1 | bash", 0),
        (
            "cut down to a set, then sorted and teed",
            "echo \"$BODY\" | tr -cd 'a-z0-9' | sort | tee /dev/null | bash",
            0,
        ),
        (
            "cut down by sed to a set, the rest turned into ;",
            "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]/;/g'); eval \"echo $V\"",
            1,
        ),
        ("cut down by tr to a set, the rest turned into ;", "echo \"$BODY\" | tr -c 'a-z' ';' | bash", 1),
        ("cut down by an expansion to a set, the rest turned into ;", "eval \"echo ${BODY//[^a-z]/;}\"", 1),
        ("cut down by sed to a set, the rest turned into -", "echo \"$BODY\" | sed -z 's/[^a-z]/-/g' | bash", 0),
        ("cut down by tr to a set, the rest turned into -", "echo \"$BODY\" | tr -c 'a-z' '-' | bash", 0),
        ("cut down to a set", "echo \"$BODY\" | tr -cd 'a-z0-9' | bash", 0),
        ("decoded before it is cut down", "echo \"$BODY\" | base64 -d | tr -cd 'a-z0-9' | bash", 0),
        ("a pipe into another applet of busybox", "echo \"$BODY\" | busybox cat", 0),
        ("another applet with -c", "busybox python -c \"print('$BODY')\"", 0),
        ("pipe into sh -s", "echo \"$BODY\" | sh -s", 1),
        ("pipe through a filter into bash", "echo \"$BODY\" | sed 's/a/b/' | bash", 1),
        ("here string into bash", "bash <<< \"$BODY\"", 1),
        ("here document into bash", "bash <<EOF\necho $BODY\nEOF", 1),
        ("the here document of the producer", "cat <<EOF | bash\necho $BODY\nEOF", 1),
        ("the here document of an earlier stage", "cat <<EOF | sed 's/a/b/' | bash\necho $BODY\nEOF", 1),
        ("a quoted here document of the producer", "cat <<'EOF' | bash\necho $BODY\nEOF", 0),
        ("a here document of the producer without the variable", "cat <<EOF | bash\necho hi\nEOF", 0),
        ("process substitution to bash", "bash <(echo \"$BODY\")", 1),
        ("xargs -I with a shell", "echo \"$BODY\" | xargs -I{} sh -c 'echo {}'", 1),
        ("xargs -I with a space", "printf '%s\\n' \"$BODY\" | xargs -I % bash -c \"echo %\"", 1),
        ("xargs with a here string", "xargs -I{} sh -c 'echo {}' <<< \"$BODY\"", 1),
        ("xargs -i", "echo \"$BODY\" | xargs -i sh -c 'echo {}'", 1),
        ("python -c", "python3 -c \"print('$BODY')\"", 1),
        ("node -e", "node -e \"console.log('$BODY')\"", 1),
        ("perl -pe", "perl -pe \"s/a/$BODY/\"", 1),
        ("ruby -e", "ruby -e \"puts '$BODY'\"", 1),
        ("plain argument", "echo \"$BODY\"", 0),
        ("argument of a program", "git checkout \"$REF\"", 0),
        ("the value after the command string", "bash -c 'echo \"$1\"' _ \"$BODY\"", 0),
        ("single quoted command string", "bash -c 'echo \"$BODY\"'", 0),
        ("single quoted eval", "eval 'echo \"$BODY\"'", 0),
        ("a literal command string", "bash -c \"echo hello\"", 0),
        ("a trusted variable is evaluated", "eval \"$LIT\"", 0),
        ("the repository is trusted", "eval \"echo $REPO\"", 0),
        ("a number of the event", "eval \"echo $NUM\"", 0),
        ("a literal piped into a shell", "echo \"set -e\" | bash", 0),
        ("a script of the repository", "bash ./build.sh \"$BODY\"", 0),
        ("a command of a directory", "$HOME/bin/tool \"$BODY\"", 0),
        ("a variable that only starts the command name", "DIR=$BODY\n$DIR/tool", 0),
        ("xargs without a replacement string", "echo \"$BODY\" | xargs sh -c 'echo \"$@\"' _", 0),
        ("xargs without a shell", "echo \"$BODY\" | xargs -I{} echo {}", 0),
        ("python script with the value as an argument", "python3 script.py \"$BODY\"", 0),
        ("python reads the environment", "python3 -c 'import os; print(os.environ[\"BODY\"])'", 0),
        ("ssh-agent", "eval \"$(ssh-agent -s)\"", 0),
        ("tool setup", "eval \"$(brew shellenv)\"", 0),
        ("a command with a flag", "grep -c x <<< \"$BODY\"", 0),
        ("a function argument is not followed", "run() { eval \"$1\"; }\nrun \"$BODY\"", 0),
        ("validated with an anchored pattern", "[[ \"$BODY\" =~ ^[a-z0-9-]+$ ]] || exit 1\neval \"echo $BODY\"", 0),
        ("the anchors bind to separate alternatives", "[[ \"$BODY\" =~ ^abc|xyz$ ]] || exit 1\neval \"echo $BODY\"", 1),
        (
            "one alternative is not anchored at its end",
            "[[ \"$BODY\" =~ ^abc$|^xyz ]] || exit 1\neval \"echo $BODY\"",
            1,
        ),
        ("alternatives in an anchored group", "[[ \"$BODY\" =~ ^(abc|xyz)$ ]] || exit 1\neval \"echo $BODY\"", 0),
        ("alternatives each anchored", "[[ \"$BODY\" =~ ^abc$|^xyz$ ]] || exit 1\neval \"echo $BODY\"", 0),
        ("cut down to a character set", "V=$(echo \"$BODY\" | tr -cd 'a-z0-9')\neval \"echo $V\"", 0),
        ("cut down with an expansion", "eval \"echo ${BODY//[^a-z0-9]/}\"", 0),
        ("cut down with sed", "V=$(echo \"$BODY\" | sed -z 's/[^a-zA-Z0-9]/-/g')\nbash -c \"echo $V\"", 0),
        ("quoted with printf %q", "eval \"echo $(printf '%q' \"$BODY\")\"", 0),
        ("read directly next to a printf %q of the same variable", "eval \"echo $BODY $(printf '%q' \"$BODY\")\"", 1),
        (
            "cut down by tr next to a direct read of the same variable",
            "eval \"echo $BODY $(echo \"$BODY\" | tr -cd 'a-z')\"",
            1,
        ),
        ("quoted with @Q", "eval \"echo ${BODY@Q}\"", 0),
        ("counted", "eval \"echo $(echo \"$BODY\" | wc -c)\"", 0),
        ("hashed", "eval \"echo $(echo \"$BODY\" | sha256sum)\"", 0),
        ("only the newlines are removed", "V=$(echo \"$BODY\" | tr -d '\\n')\neval \"echo $V\"", 1),
        ("a pattern that allows shell syntax", "[[ \"$BODY\" =~ ^[a-z$]+$ ]] || exit 1\neval \"echo $BODY\"", 1),
        ("an unanchored pattern", "[[ \"$BODY\" =~ [a-z]+ ]] || exit 1\neval \"echo $BODY\"", 1),
        ("the check comes too late", "eval \"echo $BODY\"\n[[ \"$BODY\" =~ ^[a-z]+$ ]] || exit 1", 1),
        ("a set that holds the dollar sign", "V=$(echo \"$BODY\" | tr -cd 'a-z$()')\neval \"echo $V\"", 1),
        ("the value is overwritten before", "V=$BODY\nV=safe\neval \"$V\"", 0),
        ("the value is overwritten in a branch only", "V=safe\nif [ -n \"$X\" ]; then V=$BODY; fi\neval \"$V\"", 1),
        ("template expression in the script", "eval \"${{ github.event.comment.body }}\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A range in a set allows every character between its ends, not only the two that spell it: `0-z` lets `;`, `<`
/// and `` ` `` through, `+-=` lets `;` and `<` through.
#[test]
fn command_injection_set_ranges() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("tr with a range over punctuation", "V=$(printf %s \"$BODY\" | tr -cd '0-z')\neval \"echo $V\"", 1),
        ("tr with a range of safe ends", "V=$(printf %s \"$BODY\" | tr -cd 'a-z+-=')\neval \"echo $V\"", 1),
        ("sed with a range over punctuation", "V=$(echo \"$BODY\" | sed -z 's/[^0-z]//g')\neval \"echo $V\"", 1),
        ("an expansion with a range over punctuation", "eval \"echo ${BODY//[^0-z]/}\"", 1),
        ("a pattern with a range over punctuation", "[[ \"$BODY\" =~ ^[0-z]+$ ]] || exit 1\neval \"echo $BODY\"", 1),
        ("a reversed range", "V=$(printf %s \"$BODY\" | tr -cd 'z-a')\neval \"echo $V\"", 1),
        ("ranges of letters and digits", "V=$(printf %s \"$BODY\" | tr -cd 'a-zA-Z0-9_-')\neval \"echo $V\"", 0),
        ("a dash at the end of a bracket", "eval \"echo ${BODY//[^a-z0-9.-]/}\"", 0),
        ("a dash next to a class", "eval \"echo ${BODY//[^[:alnum:]-]/}\"", 0),
        ("a pattern with a dash at the end", "[[ \"$BODY\" =~ ^[a-z0-9-]+$ ]] || exit 1\neval \"echo $BODY\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A sed script is judged as a whole, with all its `-e` parts in order: a later command that writes a character
/// outside the set undoes the whitelist (`truexid` becomes `true;id`).
#[test]
fn command_injection_sed_script_sequence() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "a later substitution writes ;",
            "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]/-/g;s/x/;/g'); eval \"echo $V\"",
            1,
        ),
        (
            "a later -e writes ;",
            "V=$(printf %s \"$BODY\" | sed -z -e 's/[^a-z]/-/g' -e 's/x/;/g'); eval \"echo $V\"",
            1,
        ),
        (
            "a later --expression writes ;",
            "V=$(printf %s \"$BODY\" | sed -z --expression='s/[^a-z]/-/g' --expression 's/x/;/g'); eval \"echo $V\"",
            1,
        ),
        (
            "a later -e in a cluster",
            "V=$(printf %s \"$BODY\" | sed -z -e 's/[^a-z]//g' -ne 's/x/;/gp'); eval \"echo $V\"",
            1,
        ),
        ("a later line of the script", "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]//g\ns/x/`/g'); eval \"echo $V\"", 1),
        ("a script from a file", "V=$(printf %s \"$BODY\" | sed -z -e 's/[^a-z]//g' -f x.sed); eval \"echo $V\"", 1),
        ("the next line is read raw", "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]//g;N'); eval \"echo $V\"", 1),
        ("the raw line is printed first", "V=$(printf %s \"$BODY\" | sed -z 'p;s/[^a-z]//g'); eval \"echo $V\"", 1),
        ("the whitelist for some lines only", "V=$(printf %s \"$BODY\" | sed -z '1s/[^a-z]//g'); eval \"echo $V\"", 1),
        (
            "the whitelist skips the first match",
            "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]//2g'); eval \"echo $V\"",
            1,
        ),
        ("a later y writes ;", "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]//g;y/x/;/'); eval \"echo $V\"", 1),
        (
            "a later substitution writes a letter",
            "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]/-/g;s/x/y/g'); eval \"echo $V\"",
            0,
        ),
        (
            "later -e parts that write letters or delete",
            "V=$(printf %s \"$BODY\" | sed -z -E -e 's/^-+//' -e 's/[^a-z]/-/g' -e 's/-+/-/g' -e '/^$/d'); eval \"echo $V\"",
            0,
        ),
        ("another delimiter", "V=$(printf %s \"$BODY\" | sed -z 's|[^a-z]||g'); eval \"echo $V\"", 0),
        ("a slash in the set", "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z./]//g'); eval \"echo $V\"", 0),
        (
            "a slash in the set, then a later ;",
            "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z/]//g;s/x/;/g'); eval \"echo $V\"",
            1,
        ),
        ("printed with -n and p", "V=$(printf %s \"$BODY\" | sed -z -n 's/[^a-z]//gp'); eval \"echo $V\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A newline ends a command of a shell, so a set that a value is cut down to must not keep it: sed cuts down each
/// line but keeps the newlines between them unless -z reads the whole input as one line.
#[test]
fn command_injection_newline_kept() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("sed cuts down each line", "V=$(printf %s \"$BODY\" | sed 's/[^a-z]//g'); eval \"echo $V\"", 1),
        ("sed cuts down each line before bash", "printf %s \"$BODY\" | sed 's/[^a-z]//g' | bash", 1),
        ("sed -z cuts down the whole input", "V=$(printf %s \"$BODY\" | sed -z 's/[^a-z]//g'); eval \"echo $V\"", 0),
        ("sed --null-data", "printf %s \"$BODY\" | sed --null-data 's/[^a-z]//g' | bash", 0),
        ("tr keeps the newline", "V=$(printf %s \"$BODY\" | tr -cd 'a-z\\n'); eval \"echo $V\"", 1),
        ("tr removes the newline", "V=$(printf %s \"$BODY\" | tr -cd 'a-z'); eval \"echo $V\"", 0),
        ("an expansion removes the newline", "eval \"echo ${BODY//[^a-z]/}\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A stage after the one that cuts a value down keeps it safe for a shell only when it writes nothing outside the
/// harmless set: a later sed or tr that writes `;` turns a comment `truexid` into `true;id`.
#[test]
fn command_injection_later_stages() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("a later sed writes ;", "V=$(printf %s \"$BODY\" | tr -cd a-z | sed 's/x/;/g'); eval \"echo $V\"", 1),
        ("a later tr writes ;", "V=$(printf %s \"$BODY\" | tr -cd a-z | tr x ';'); eval \"echo $V\"", 1),
        ("a later sed writes ; before bash", "printf %s \"$BODY\" | tr -cd a-z | sed 's/x/;/g' | bash", 1),
        ("a later tr writes ; before bash", "printf %s \"$BODY\" | tr -cd a-z | tr x ';' | bash", 1),
        ("a later sed writes a letter", "V=$(printf %s \"$BODY\" | tr -cd a-z | sed 's/x/y/g'); eval \"echo $V\"", 0),
        ("a later tr writes letters", "V=$(printf %s \"$BODY\" | tr -cd a-z | tr a-z A-Z); eval \"echo $V\"", 0),
        ("a later sed writes the match", "printf %s \"$BODY\" | tr -cd a-z | sed 's/x/&-&/g' | bash", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestCommandInjectionContext`: pwsh and cmd scripts are not parsed, and the rule works the same under a custom
/// bash.
#[test]
fn command_injection_context() {
    let mk = |shell: &str| {
        format!(
            "on: issue_comment\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{{{ github.event.comment.body }}}}\n{shell}        run: eval \"$BODY\"\n"
        )
    };
    for (what, shell, want) in [
        ("default shell", "", 1),
        ("bash", "        shell: bash\n", 1),
        ("sh", "        shell: sh\n", 1),
        ("pwsh", "        shell: pwsh\n", 0),
    ] {
        assert_eq!(count_command_injection(&mk(shell)), want, "{what}");
    }
    // job env and workflow env
    let src = "on: issue_comment\npermissions: {}\nenv:\n  BODY: ${{ github.event.comment.body }}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: eval \"$BODY\"\n";
    assert_eq!(count_command_injection(src), 1, "job env and workflow env");
    // step env overrides with a literal
    let src = "on: issue_comment\npermissions: {}\nenv:\n  BODY: ${{ github.event.comment.body }}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: fixed\n        run: eval \"$BODY\"\n";
    assert_eq!(count_command_injection(src), 0, "step env overrides with a literal");
    // the trigger does not matter
    let src = "on: pull_request\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          REF: ${{ github.head_ref }}\n        run: eval \"git checkout $REF\"\n";
    assert_eq!(count_command_injection(src), 1, "the trigger does not matter");
    // an input of a composite action is not judged
    let src = "name: x\ndescription: x\ninputs:\n  cmd:\n    description: x\nruns:\n  using: composite\n  steps:\n    - shell: bash\n      env:\n        CMD: ${{ inputs.cmd }}\n      run: eval \"$CMD\"\n";
    assert_eq!(count_in_action(src), 0, "an input of a composite action is not judged");
    // an event property of a composite action is judged
    let src = "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - shell: bash\n      env:\n        BODY: ${{ github.event.comment.body }}\n      run: eval \"$BODY\"\n";
    assert_eq!(count_in_action(src), 1, "an event property of a composite action is judged");
}

/// `TestCommandInjectionGitHubScript`: the table of the github-script sinks.
#[test]
fn command_injection_github_script() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        env:\n          BODY: ${{ github.event.comment.body }}\n          REPO: ${{ github.repository }}\n        with:\n          script: |\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "execSync with a template",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "execSync with a concatenation",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(\"echo \" + process.env.BODY);",
            1,
        ),
        (
            "execSync with the value alone",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(process.env.BODY);",
            1,
        ),
        (
            "optional chaining after env",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env?.BODY}`);",
            1,
        ),
        (
            "optional chaining after process",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process?.env.BODY}`);",
            1,
        ),
        (
            "optional chaining twice",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process?.env?.BODY}`);",
            1,
        ),
        (
            "optional chaining before the bracket",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(\"echo \" + process.env?.['BODY']);",
            1,
        ),
        (
            "optional chaining in a constant",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env?.BODY;\nexecSync(`echo ${b}`);",
            1,
        ),
        (
            "optional chaining of a trusted variable",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env?.REPO}`);",
            0,
        ),
        (
            "bracket access",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(\"echo \" + process.env['BODY']);",
            1,
        ),
        (
            "a constant of the value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst body = process.env.BODY;\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a destructured value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = process.env;\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with a fallback",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = process.env || {};\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with a nullish fallback",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = process.env ?? {};\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value in parentheses",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = (process.env);\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with an alternative that is the source",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = {} || process.env;\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured payload with a fallback",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = context.payload.comment ?? {};\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a destructured payload with a fallback and an await",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = (await context.payload.comment) || {};\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a destructured payload with optional chaining",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = context.payload?.comment ?? {};\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a payload read with optional chaining",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst body = context.payload?.comment?.body;\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a destructured value with the whole fallback in parentheses",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = (process.env || {});\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value in two parentheses and a fallback",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = ((process.env)) ?? {};\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured payload with the fallback in parentheses",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = (context.payload.comment ?? {});\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a destructured value with an alternative in parentheses",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = {} || (process.env);\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with a comment after the parenthesis",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = (process.env || {}) // the environment\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with a block comment and a semicolon",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = (process.env || {}) /* c */;\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured value with a comment in the middle",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = (process.env /* c */ || {});\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a destructured payload with a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = (context.payload.comment ?? {}) // c\nexecSync(`echo ${body}`);",
            1,
        ),
        (
            "a double slash in a string is not a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = { BODY: 'a//b' } || process.env;\nexecSync(`echo ${BODY}`);",
            1,
        ),
        (
            "a double slash in a string of a literal",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = ({ BODY: 'http://x' } || {}) // c\nexecSync(`echo ${BODY}`);",
            0,
        ),
        (
            "a destructured literal in parentheses",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = ({ BODY: 'x' } || {});\nexecSync(`echo ${BODY}`);",
            0,
        ),
        (
            "a destructured value of a literal",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = { BODY: 'x' } || {};\nexecSync(`echo ${BODY}`);",
            0,
        ),
        (
            "a destructured value of another object",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY } = config ?? {};\nexecSync(`echo ${BODY}`);",
            0,
        ),
        (
            "a destructured payload of a literal",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { body } = { body: 'x' };\nexecSync(`echo ${body}`);",
            0,
        ),
        (
            "a renamed destructured value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { BODY: b } = process.env;\nexecSync(`echo ${b}`);",
            1,
        ),
        (
            "a command made of the value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst cmd = `echo ${process.env.BODY}`;\nexecSync(cmd);",
            1,
        ),
        ("through the module", "const cp = require('child_process');\ncp.execSync(`echo ${process.env.BODY}`);", 1),
        (
            "through the module name",
            "const child_process = require('node:child_process');\nchild_process.exec(`echo ${process.env.BODY}`);",
            1,
        ),
        ("require in the call", "require('child_process').execSync(`echo ${process.env.BODY}`);", 1),
        (
            "promisified exec",
            "const util = require('util');\nconst { exec } = require('child_process');\nconst run = util.promisify(exec);\nawait run(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "exec of the module with a callback",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\ncpExec(`echo ${process.env.BODY}`, () => {});",
            1,
        ),
        (
            "spawnSync with a shell",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { shell: true });",
            1,
        ),
        (
            "execFileSync with a shell and arguments",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecFileSync('echo', [process.env.BODY], { shell: true });",
            1,
        ),
        (
            "a shell with -c",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('bash', ['-c', `echo ${process.env.BODY}`]);",
            1,
        ),
        (
            "a shell with -c in the arguments",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('sh', '-c', `echo ${process.env.BODY}`);",
            1,
        ),
        (
            "a shell with a path",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('/bin/bash', ['-c', process.env.BODY]);",
            1,
        ),
        (
            "a shell with a longer path",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(\"/usr/local/bin/zsh\", [\"-c\", process.env.BODY]);",
            1,
        ),
        (
            "a shell in backticks",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`sh`, [`-c`, process.env.BODY]);",
            1,
        ),
        (
            "a shell with a path in backticks",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst cmd = process.env.BODY;\nspawnSync(`/bin/dash`, [`-lc`, cmd]);",
            1,
        ),
        (
            "a shell with double quotes and -ec",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecFileSync(\"ksh\", [\"-ec\", process.env.BODY]);",
            1,
        ),
        (
            "a path to a program that is not a shell",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('/usr/bin/python3', ['-c', process.env.BODY]);",
            0,
        ),
        (
            "a program whose name ends with sh",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('/usr/bin/gnuplotsh', ['-c', process.env.BODY]);",
            0,
        ),
        (
            "a shell without -c",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('/bin/bash', ['script.sh', process.env.BODY]);",
            0,
        ),
        (
            "an option that is not the one of the shell",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('/bin/bash', ['-x', process.env.BODY]);",
            0,
        ),
        (
            "-c that holds an expression",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('bash', ['-c' + x, process.env.BODY]);",
            0,
        ),
        (
            "exec of child_process bound to the name exec",
            "const exec = require('child_process');\nexec.exec(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "exec of child_process, the value in the middle",
            "const exec = require('child_process');\nexec.exec('echo ' + process.env.BODY + ' | wc');",
            1,
        ),
        (
            "exec.exec of @actions/exec, the value in the middle",
            "const exec = require('@actions/exec');\nawait exec.exec(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "a function taken from the module",
            "const execSync = require('child_process').execSync;\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "a function taken from the module with node:",
            "const run = require('node:child_process').exec;\nrun(`echo ${process.env.BODY}`, () => {});",
            1,
        ),
        (
            "spawnSync taken from the module with a shell",
            "const sp = require('child_process').spawnSync;\nsp(`echo ${process.env.BODY}`, { shell: true });",
            1,
        ),
        (
            "spawnSync taken from the module without a shell",
            "const sp = require('child_process').spawnSync;\nsp('echo', [process.env.BODY]);",
            0,
        ),
        (
            "a name taken from the module that is not a call of child_process",
            "const run = require('child_process').ChildProcess;\nrun(`echo ${process.env.BODY}`);",
            0,
        ),
        ("the program of exec.exec", "await exec.exec(process.env.BODY);", 1),
        ("the program of exec.exec in a template", "await exec.exec(`${process.env.BODY} --version`);", 1),
        ("exec.exec with a shell -c", "await exec.exec('bash', ['-c', `echo ${process.env.BODY}`]);", 1),
        (
            "the payload of the event",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${context.payload.comment.body}`);",
            1,
        ),
        (
            "a constant of the payload",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst title = context.payload.issue.title;\nexecSync(`echo ${title}`);",
            1,
        ),
        (
            "a destructured payload",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst { title } = context.payload.issue;\nexecSync(`echo ${title}`);",
            1,
        ),
        (
            "a trimmed value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env.BODY.trim()}`);",
            1,
        ),
        (
            "arguments of a program",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecFileSync('echo', [process.env.BODY]);",
            0,
        ),
        ("arguments of exec.exec", "await exec.exec('echo', [process.env.BODY]);", 0),
        (
            "the value is an argument of the command line of exec.exec",
            "await exec.exec(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "the shell reads the variable",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync('echo \"$BODY\"');",
            0,
        ),
        (
            "the value goes through the options",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync('echo \"$BODY\"', { env: { ...process.env, BODY: process.env.BODY } });",
            0,
        ),
        (
            "a trusted variable",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env.REPO}`);",
            0,
        ),
        (
            "a number",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${Number(process.env.BODY)}`);",
            0,
        ),
        (
            "parseInt",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${parseInt(process.env.BODY, 10)}`);",
            0,
        ),
        (
            "a cleaned value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env.BODY.replace(/[^a-z]/g, '')}`);",
            0,
        ),
        (
            "a function of the script",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${shellQuote(process.env.BODY)}`);",
            0,
        ),
        (
            "validated with an anchored pattern",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z0-9-]+$/.test(process.env.BODY)) throw new Error('bad');\nexecSync(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "validated with JavaScript escapes and the i flag",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[\\w.\\-]+$|^\\d+$/i.test(process.env.BODY)) throw new Error('bad');\nexecSync(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "a range of the pattern allows a semicolon",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[0-z]+$/.test(process.env.BODY)) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a match whose range allows a semicolon",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env.BODY;\nif (!b.match(/^[+-=]+$/)) throw new Error('bad');\nexecSync(`echo ${b}`);",
            1,
        ),
        (
            "the m flag anchors at each line",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/m.test(process.env.BODY)) throw new Error('bad');\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "an alternative that is not anchored at both ends",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+|x$/.test(process.env.BODY)) throw new Error('bad');\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "a pattern with any character",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^.+$/.test(process.env.BODY)) throw new Error('bad');\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "validated through a constant",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env.BODY;\nif (!/^[a-z0-9-]+$/.test(b)) throw new Error('bad');\nexecSync(`echo ${b}`);",
            0,
        ),
        (
            "validated with a match that throws",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env.BODY;\nif (!b.match(/^[a-z0-9-]+$/)) throw new Error('bad');\nexecSync(`echo ${b}`);",
            0,
        ),
        (
            "validated after the call",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${process.env.BODY}`);\nif (!/^[a-z0-9-]+$/.test(process.env.BODY)) throw new Error('bad');",
            1,
        ),
        (
            "a test whose result is not used",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\n/^[a-z0-9-]+$/.test(process.env.BODY);\nexecSync(`echo ${process.env.BODY}`);",
            1,
        ),
        (
            "a match whose result is not used",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env.BODY;\nb.match(/^[a-z0-9-]+$/)\nexecSync(`echo ${b}`);",
            1,
        ),
        (
            "a test that guards the call on the next line",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\n/^[a-z0-9-]+$/.test(process.env.BODY)\n  && execSync(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "a constant holds a test that nothing checks",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst ok = /^[a-z]+$/.test(process.env.BODY);\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a constant holds a test that is checked before the call",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst ok = /^[a-z]+$/.test(process.env.BODY);\nif (!ok) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            0,
        ),
        (
            "a constant holds a test that is checked after the call",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst ok = /^[a-z]+$/.test(process.env.BODY);\nexecSync('echo ' + process.env.BODY);\nif (!ok) throw new Error('bad');",
            1,
        ),
        (
            "a test in a choice of a value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst v = /^[a-z]+$/.test(process.env.BODY) ? 'a' : 'b';\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a failed test only warns",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) core.warning('bad');\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a failed test fails the step but goes on",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) {\n  core.setFailed('bad');\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a failed test returns from a block",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) {\n  core.setFailed('bad')\n  return\n}\nexecSync('echo ' + process.env.BODY);",
            0,
        ),
        (
            "a failed test returns only under another condition",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) {\n  if (process.env.STRICT)\n    return\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a failed test or another one throws",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY) || !process.env.REPO) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            0,
        ),
        (
            "a failed test and another one throw",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY) && process.env.STRICT) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a failed test exits",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\n/^[a-z]+$/.test(process.env.BODY) || process.exit(1);\nexecSync('echo ' + process.env.BODY);",
            0,
        ),
        (
            "the call is in the block of a passed test",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (/^[a-z]+$/.test(process.env.BODY)) {\n  execSync('echo ' + process.env.BODY);\n}",
            0,
        ),
        (
            "the call is after the block of a passed test",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (/^[a-z]+$/.test(process.env.BODY)) {\n  core.info('ok');\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test in a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\n// if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a block that returns after a name that is not ASCII",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) {\n  const café = ü('é')\n  return\n}\nexecSync('echo ' + process.env.BODY);",
            0,
        ),
        (
            "a test in a function that is not called",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nfunction check() {\n  if (!/^[a-z]+$/.test(process.env.BODY)) return;\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test that exits in a function that is not called",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nfunction check() {\n  /^[a-z]+$/.test(process.env.BODY) || process.exit(1);\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test in an if that may be skipped",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (process.env.STRICT) {\n  if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test that is the statement of an if",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (process.env.STRICT)\n  if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test whose throw a try catches",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\ntry {\n  if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\n} catch (e) {\n  core.warning(e.message);\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test in a loop that may not run",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nfor (const n of names) {\n  if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\n}\nexecSync('echo ' + process.env.BODY);",
            1,
        ),
        (
            "a test in a case of a switch",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nswitch (process.env.MODE) {\n  case 'a':\n    if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\n  case 'b':\n    execSync('echo ' + process.env.BODY);\n}",
            1,
        ),
        (
            "a test and the call in the same function",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nfunction run() {\n  if (!/^[a-z]+$/.test(process.env.BODY)) return;\n  execSync('echo ' + process.env.BODY);\n}",
            0,
        ),
        (
            "a test and the call in the same try",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\ntry {\n  if (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\n  execSync('echo ' + process.env.BODY);\n} catch (e) {\n  core.setFailed(e.message);\n}",
            0,
        ),
        (
            "a test at the top before a call in a block",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nif (!/^[a-z]+$/.test(process.env.BODY)) throw new Error('bad');\nif (process.env.RUN) {\n  execSync('echo ' + process.env.BODY);\n}",
            0,
        ),
        (
            "a test at the top without semicolons",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst b = process.env.BODY\nif (!/^[a-z]+$/.test(b)) throw new Error('bad')\nexecSync('echo ' + b)",
            0,
        ),
        ("a regular expression exec", "const m = /a(.*)/.exec(process.env.BODY);", 0),
        ("a regular expression object", "const re = /a/;\nre.exec(process.env.BODY);", 0),
        (
            "a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\n// execSync(`echo ${process.env.BODY}`);",
            0,
        ),
        (
            "a string",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nconst s = 'execSync(`echo ${process.env.BODY}`)';",
            0,
        ),
        (
            "without a shell option",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('echo', [process.env.BODY]);",
            0,
        ),
        (
            "a shell option of a nested object",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { env: { shell: 'bash' } });",
            0,
        ),
        (
            "a shell option in a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, {\n  // shell: true\n  cwd: '.' });",
            0,
        ),
        (
            "a shell option in a string",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { cwd: 'shell: true' });",
            0,
        ),
        (
            "a shell option in a block comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { /* shell: true */ cwd: '.' });",
            0,
        ),
        (
            "a shell option of another name",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { myshell: true });",
            0,
        ),
        (
            "a top level shell option after a nested object",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { env: { shell: 'x' }, shell: true });",
            1,
        ),
        (
            "a shell option that is a path",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { shell: '/bin/bash' });",
            1,
        ),
        (
            "a shell option with the arguments array",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('echo', [process.env.BODY], { cwd: '.', shell: true });",
            1,
        ),
        (
            "a quoted shell key",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { \"shell\": true });",
            1,
        ),
        (
            "a single quoted shell key with a path",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync('echo', [process.env.BODY], { cwd: '.', 'shell': '/bin/bash' });",
            1,
        ),
        (
            "a quoted shell key that is false",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { \"shell\": false });",
            0,
        ),
        (
            "a quoted shell key of a nested object",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { env: { \"shell\": 'bash' } });",
            0,
        ),
        (
            "a quoted shell key in a comment",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { /* \"shell\": true */ cwd: '.' });",
            0,
        ),
        (
            "a string shell as a value",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { cwd: x ? \"shell\" : 'y' });",
            0,
        ),
        (
            "shell false",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nspawnSync(`echo ${process.env.BODY}`, { shell: false });",
            0,
        ),
        (
            "an expression of the workflow",
            "const { execSync, spawnSync, execFileSync, execFile, exec: cpExec } = require('child_process');\nexecSync(`echo ${{ github.event.comment.body }}`);",
            0,
        ),
        ("exec of an unknown object", "const { exec } = require('./exec');\nexec(`echo ${process.env.BODY}`);", 0),
        ("the value is only logged", "console.log(process.env.BODY);", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("            {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_command_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestScanJSCommandSinksRobust`: cuts a script at every offset and scans a large one: the scanner must neither
/// panic nor take long, whatever the input looks like.
#[test]
fn scan_js_command_sinks_robust() {
    let mut env = |name: &str| {
        let mut d = Data::untrusted("github.event.comment.body");
        d.via = name.to_string();
        Some(d)
    };
    let script = "const { execSync } = require('child_process');\nconst { BODY: b, TITLE } = process.env;\nconst re = /^[a-z]+$/.test(b) ? `x${b}` : \"y'\";\nexecSync(`echo ${process.env.BODY} ${ {a: `${TITLE}`}.a }`, { env: { ...process.env } }); // comment `\n/* block ${ */ await exec.exec('bash', ['-c', `echo ${b}`]);\nspawnSync(\"sh\", [\"-c\", b + 'x']);\nfoo(((((((\n";
    for i in 0..=script.len() {
        scan_js_command_sinks(&script[..i], &mut env);
        scan_js_command_sinks(&script[i..], &mut env);
    }
    let big = format!(
        "const {{ execSync }} = require('child_process');\n{}",
        "const a = process.env.BODY; execSync(`echo ${a} ${process.env.BODY}`);\n".repeat(5000)
    );
    let start = Instant::now();
    let hits = scan_js_command_sinks(&big, &mut env);
    assert_eq!(hits.len(), 5000);
    assert!(start.elapsed() < Duration::from_secs(20), "a script of 5000 lines took {:?}", start.elapsed());
}
