//! `shellwords.Parse` of github.com/mattn/go-shellwords v1.0.12, with its defaults: no expansion of environment
//! variables and no command substitution. It splits a line into words as a shell would, and stops at the first
//! unquoted `;`, `&`, `|`, `<` or `>`, dropping the rest of the line (and a word of digits before `>`).

const INVALID: &str = "invalid command line string";

/// `isSpace`.
fn is_space(r: char) -> bool {
    matches!(r, ' ' | '\t' | '\r' | '\n')
}

#[derive(PartialEq, Clone, Copy)]
enum Got {
    No,
    Single,
    Quoted,
}

/// `Parse`.
pub fn parse(line: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut buf = String::new();
    let (mut escaped, mut double_quoted, mut single_quoted, mut back_quote, mut dollar_quote) =
        (false, false, false, false, false);
    let mut got = Got::No;
    for r in line.chars() {
        if escaped {
            buf.push(r);
            escaped = false;
            got = Got::Single;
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
            } else if got != Got::No {
                args.push(std::mem::take(&mut buf));
                got = Got::No;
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
                    return Err(INVALID.to_string());
                }
            }
            '"' => {
                if !single_quoted && !dollar_quote {
                    if double_quoted {
                        got = Got::Quoted;
                    }
                    double_quoted = !double_quoted;
                    continue;
                }
            }
            '\'' => {
                if !double_quoted && !dollar_quote {
                    if single_quoted {
                        got = Got::Quoted;
                    }
                    single_quoted = !single_quoted;
                    continue;
                }
            }
            ';' | '&' | '|' | '<' | '>' if !(single_quoted || double_quoted || back_quote || dollar_quote) => {
                if r == '>' && buf.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    got = Got::No;
                }
                break;
            }
            _ => {}
        }
        got = Got::Single;
        buf.push(r);
    }
    if got != Got::No {
        args.push(buf);
    }
    if escaped || single_quoted || double_quoted || back_quote || dollar_quote {
        return Err(INVALID.to_string());
    }
    Ok(args)
}
