//! A port of `shellwords.Parse` of github.com/mattn/go-shellwords v1.0.12 with its defaults (`ParseEnv` and
//! `ParseBacktick` off), which splits the command line of an external tool given as `--shellcheck="cmd args"`.
//!
//! As in go-shellwords, a `;`, `&`, `|`, `<` or `>` outside quotes ends the command line: the rest is ignored. A `)`
//! outside quotes opens or closes a `$(` group, and a `(` which does not follow `$` is an error.

/// The error of go-shellwords for a command line it cannot split.
pub const INVALID: &str = "invalid command line string";

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arg {
    No,
    Single,
    Quoted,
}

/// `shellwords.Parse`: the words of the command line.
pub fn parse(line: &str) -> Result<Vec<String>, &'static str> {
    let mut args = Vec::new();
    let mut buf = String::new();
    let (mut escaped, mut double_quoted, mut single_quoted, mut back_quote, mut dollar_quote) =
        (false, false, false, false, false);
    let mut got = Arg::No;

    for r in line.chars() {
        if escaped {
            buf.push(r);
            escaped = false;
            got = Arg::Single;
            continue;
        }
        if r == '\\' {
            if single_quoted {
                buf.push(r);
            } else {
                escaped = true;
            }
            continue;
        }
        if is_space(r) {
            if single_quoted || double_quoted || back_quote || dollar_quote {
                buf.push(r);
            } else if got != Arg::No {
                args.push(std::mem::take(&mut buf));
                got = Arg::No;
            }
            continue;
        }
        match r {
            '`' => {
                if !single_quoted && !double_quoted && !dollar_quote {
                    back_quote = !back_quote;
                }
            }
            ')' => {
                if !single_quoted && !double_quoted && !back_quote {
                    dollar_quote = !dollar_quote;
                }
            }
            '(' => {
                if !single_quoted && !double_quoted && !back_quote {
                    if !dollar_quote && buf.ends_with('$') {
                        dollar_quote = true;
                        buf.push('(');
                        continue;
                    }
                    return Err(INVALID);
                }
            }
            '"' => {
                if !single_quoted && !dollar_quote {
                    if double_quoted {
                        got = Arg::Quoted;
                    }
                    double_quoted = !double_quoted;
                    continue;
                }
            }
            '\'' => {
                if !double_quoted && !dollar_quote {
                    if single_quoted {
                        got = Arg::Quoted;
                    }
                    single_quoted = !single_quoted;
                    continue;
                }
            }
            ';' | '&' | '|' | '<' | '>' if !(single_quoted || double_quoted || back_quote || dollar_quote) => {
                if r == '>' && buf.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    got = Arg::No;
                }
                break;
            }
            _ => {}
        }
        got = Arg::Single;
        buf.push(r);
    }

    if got != Arg::No {
        args.push(buf);
    }
    if escaped || single_quoted || double_quoted || back_quote || dollar_quote {
        return Err(INVALID);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cases of shellwords_test.go which apply to the defaults.
    #[test]
    fn splits_like_go_shellwords() {
        let ok: &[(&str, &[&str])] = &[
            ("", &[]),
            ("'", &[]), // an error, below
            ("var --bar=baz", &["var", "--bar=baz"]),
            ("var --bar=\"baz\"", &["var", "--bar=baz"]),
            ("var \"--bar=baz\"", &["var", "--bar=baz"]),
            ("var \"--bar='baz'\"", &["var", "--bar='baz'"]),
            ("var --bar=`baz`", &["var", "--bar=`baz`"]),
            ("var \"--bar=\\\"baz'\"", &["var", "--bar=\"baz'"]),
            ("var \"--bar=\\'baz\\'\"", &["var", "--bar='baz'"]),
            ("var --bar='\\'", &["var", "--bar=\\"]),
            ("var \"--bar baz\"", &["var", "--bar baz"]),
            ("var --\"bar baz\"", &["var", "--bar baz"]),
            ("var  --\"bar baz\"", &["var", "--bar baz"]),
            ("a \"b\" \"\" c", &["a", "b", "", "c"]),
            ("shellcheck --norc", &["shellcheck", "--norc"]),
            ("a 'b c'", &["a", "b c"]),
            ("echo hello; rm -rf /", &["echo", "hello"]),
            ("echo $(date)", &["echo", "$(date)"]),
            ("foo 2>/dev/null", &["foo"]),
            // Checked against go-shellwords v1.0.12
            ("a\\ b", &["a b"]),
            ("a\tb\nc", &["a", "b", "c"]),
            ("x ''", &["x", ""]),
            ("$(a b) c", &["$(a b)", "c"]),
            ("a & b", &["a"]),
            ("a | b", &["a"]),
            ("a`b`c", &["a`b`c"]),
            ("\"$(x)\"", &["$(x)"]),
            ("a \\\"b", &["a", "\"b"]),
            ("${X} y", &["${X}", "y"]),
            ("a#b", &["a#b"]),
            ("x\\\ny", &["x\ny"]),
        ];
        for (line, want) in ok {
            if *line == "'" {
                assert_eq!(parse(line), Err(INVALID));
                continue;
            }
            let have = parse(line).unwrap_or_else(|e| panic!("{line:?}: {e}"));
            assert_eq!(have, *want, "{line:?}");
        }
        for bad in ["'broken' 'arg", "foo (bar)", "\"a", "a\\", "a)"] {
            assert_eq!(parse(bad), Err(INVALID), "{bad:?}");
        }
    }
}
