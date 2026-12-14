//! The port of completion.go: the completion scripts of `--completion=SHELL`.
//!
//! The options come from the table [`CLI_OPTIONS`] (so a new option is completed without touching this file), and the
//! values from the sets which the options accept: the profiles, the formats, the rule IDs of the registry and so on.
//! The script of a binary completes the rule IDs of that binary: generate it again after an upgrade.

use std::fmt::Write as _;

use jactionlint_config::online::OnlineMode;
use jactionlint_config::registry::{Profile, rules};
use jactionlint_core::gofmt::{go_quote, go_to_lower, quotes};

use crate::cli::options::CLI_OPTIONS;
use crate::format::NATIVE_FORMATS;
use crate::linter::LintError;

/// `completionShells`: the values of `--completion`.
pub const COMPLETION_SHELLS: &[&str] = &["bash", "zsh", "fish", "powershell"];

/// What the value of an option is when it is a rule ID.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompRules {
    None,
    /// A rule ID
    Id,
    /// A comma separated list of rule IDs
    List,
}

/// `compOption`: one option as the completion scripts see it.
struct CompOption {
    long: &'static str,
    short: &'static str,
    /// The name of the value, "" for a flag
    arg: &'static str,
    /// The value can only follow "="
    optional: bool,
    help: &'static str,
    /// The values the option accepts, if they are a fixed set
    choices: Vec<&'static str>,
    rules: CompRules,
    /// The value is a file
    file: bool,
}

impl CompOption {
    /// The words which a single option offers, as the scripts list them.
    fn values<'a>(&'a self, ids: &'a [&'static str]) -> &'a [&'static str] {
        if self.rules != CompRules::None { ids } else { &self.choices }
    }
}

/// `completionOptions`: the options with the values to complete.
fn completion_options() -> Vec<CompOption> {
    let choices = |long: &str| -> Vec<&'static str> {
        match long {
            "format" => NATIVE_FORMATS.to_vec(),
            "profile" => vec![Profile::Correctness.as_str(), Profile::Default.as_str(), Profile::Pedantic.as_str()],
            "min-severity" => vec!["info", "warn", "error"],
            "color" => vec!["always", "never", "auto"],
            "fix" => vec!["unsafe"],
            "online" => {
                vec![OnlineMode::Cache.as_str(), OnlineMode::Strict.as_str(), OnlineMode::CacheStrict.as_str()]
            }
            "completion" => COMPLETION_SHELLS.to_vec(),
            _ => Vec::new(),
        }
    };
    let rules = |long: &str| match long {
        "ignore" | "explain" => CompRules::Id,
        "fix-rules" | "select" => CompRules::List,
        _ => CompRules::None,
    };
    CLI_OPTIONS
        .iter()
        .map(|o| CompOption {
            long: o.long,
            short: o.short,
            arg: o.arg_name,
            optional: o.optional,
            help: o.help,
            choices: choices(o.long),
            rules: rules(o.long),
            file: o.arg_name == "FILE",
        })
        .collect()
}

/// `writeCompletion`: the completion script of the shell.
pub fn write_completion(shell: &str) -> Result<String, LintError> {
    let opts = completion_options();
    let ids: Vec<&'static str> = rules().iter().map(|r| r.id).collect();
    match shell {
        "bash" => Ok(bash_completion(&opts, &ids)),
        "zsh" => Ok(zsh_completion(&opts, &ids)),
        "fish" => Ok(fish_completion(&opts, &ids)),
        "powershell" | "pwsh" => Ok(powershell_completion(&opts, &ids)),
        _ => Err(LintError::usage(format!(
            "invalid value {} for --completion. available values are {}",
            go_quote(shell),
            quotes(COMPLETION_SHELLS)
        ))),
    }
}

/// `flagsOf`: the spellings of the options, and those of the options which take the next word as their value.
fn flags_of(opts: &[CompOption]) -> (Vec<String>, Vec<String>) {
    let (mut long, mut with_value) = (Vec::new(), Vec::new());
    for o in opts {
        let mut l = format!("--{}", o.long);
        if !o.arg.is_empty() && !o.optional {
            with_value.push(l.clone());
        }
        if o.optional {
            l.push('=');
        }
        long.push(l);
        if !o.short.is_empty() {
            long.push(format!("-{}", o.short));
            if !o.arg.is_empty() && !o.optional {
                with_value.push(format!("-{}", o.short));
            }
        }
    }
    (long, with_value)
}

// --- bash --------------------------------------------------------------------------------------------------

fn bash_completion(opts: &[CompOption], ids: &[&str]) -> String {
    let (long, with_value) = flags_of(opts);
    let mut b = String::new();
    b.push_str("# bash completion for jactionlint. Load it with:  source <(jactionlint --completion=bash)\n");
    b.push_str("_jactionlint() {\n");
    b.push_str("    local cur=\"${COMP_WORDS[COMP_CWORD]}\" prev=\"\" opt=\"\" val=\"\" pre=\"\" i\n");
    b.push_str("    COMPREPLY=()\n");
    b.push_str("    # Bash splits --opt=value at the \"=\": rebuild the option and the value\n");
    b.push_str("    if [[ $cur == \"=\" ]]; then\n        opt=${COMP_WORDS[COMP_CWORD-1]}; val=\n");
    b.push_str("    elif [[ $COMP_CWORD -ge 2 && ${COMP_WORDS[COMP_CWORD-1]} == \"=\" ]]; then\n        opt=${COMP_WORDS[COMP_CWORD-2]}; val=$cur\n");
    b.push_str("    elif [[ $COMP_CWORD -ge 1 ]]; then\n        prev=${COMP_WORDS[COMP_CWORD-1]}; val=$cur\n    fi\n");
    let _ = writeln!(b, "    local flags={}", bash_quote(&long.join(" ")));
    let _ = writeln!(b, "    local withvalue=\" {} \"", with_value.join(" "));
    let _ = writeln!(b, "    local rules={}", bash_quote(&ids.join(" ")));
    b.push_str("    # The option whose value is being completed: after \"=\", or the previous word of an option which takes a value\n");
    b.push_str("    if [[ -z $opt && $withvalue == *\" $prev \"* ]]; then opt=$prev; fi\n");
    b.push_str("    if [[ -n $opt ]]; then\n");
    b.push_str("        case $opt in\n");
    for o in opts {
        let mut names = format!("--{}", o.long);
        if !o.short.is_empty() {
            names.push_str(&format!("|-{}", o.short));
        }
        if o.rules == CompRules::List {
            // The script has ${val%,*} (up to the last comma), which keeps all the elements before the one being
            // completed
            let _ = write!(
                b,
                "            {names})\n                pre=${{val%,*}}; [[ $val == *,* ]] && pre=${{val%,*}}, || pre=\n                COMPREPLY=($(compgen -P \"$pre\" -W \"$rules\" -- \"${{val##*,}}\"))\n                compopt -o nospace 2>/dev/null; return ;;\n"
            );
        } else if o.rules == CompRules::Id {
            let _ = writeln!(b, "            {names}) COMPREPLY=($(compgen -W \"$rules\" -- \"$val\")); return ;;");
        } else if !o.choices.is_empty() {
            let _ = writeln!(
                b,
                "            {names}) COMPREPLY=($(compgen -W {} -- \"$val\")); return ;;",
                bash_quote(&o.choices.join(" "))
            );
        } else if o.file {
            let _ = writeln!(b, "            {names}) COMPREPLY=($(compgen -f -- \"$val\")); return ;;");
        } else if !o.arg.is_empty() {
            let _ = writeln!(b, "            {names}) return ;;");
        }
    }
    b.push_str("        esac\n    fi\n");
    b.push_str("    if [[ $cur == -* ]]; then\n        COMPREPLY=($(compgen -W \"$flags\" -- \"$cur\"))\n        [[ ${COMPREPLY[0]} == *= ]] && compopt -o nospace 2>/dev/null\n        return\n    fi\n");
    b.push_str("    COMPREPLY=($(compgen -f -X '!*.@(yml|yaml)' -- \"$cur\") $(compgen -d -S / -- \"$cur\"))\n");
    b.push_str("}\n");
    b.push_str("complete -o filenames -F _jactionlint jactionlint\n");
    b
}

fn bash_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// --- zsh ---------------------------------------------------------------------------------------------------

fn zsh_escape(s: &str) -> String {
    let mut r = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => r.push_str(r"\\"),
            '\'' => r.push_str(r"'\''"),
            '[' => r.push_str(r"\["),
            ']' => r.push_str(r"\]"),
            ':' => r.push_str(r"\:"),
            _ => r.push(c),
        }
    }
    r
}

fn zsh_completion(opts: &[CompOption], ids: &[&str]) -> String {
    let mut b = String::new();
    b.push_str("#compdef jactionlint\n# zsh completion for jactionlint. Put it in a directory of $fpath as _jactionlint, or load it with:\n#   source <(jactionlint --completion=zsh)\n\n");
    b.push_str("_jactionlint() {\n");
    let _ = writeln!(b, "    local -a rules\n    rules=({})", ids.join(" "));
    b.push_str("    _arguments -s -S \\\n");
    for o in opts {
        b.push_str("        ");
        b.push_str(&zsh_option_spec(o));
        b.push_str(" \\\n");
    }
    b.push_str("        '*:workflow or action file:_files -g \"*.(yml|yaml)\"'\n");
    b.push_str("}\n\n");
    b.push_str("if [ \"$funcstack[1]\" = \"_jactionlint\" ]; then\n    _jactionlint \"$@\"\nelse\n    compdef _jactionlint jactionlint\nfi\n");
    b
}

fn zsh_option_spec(o: &CompOption) -> String {
    let help = zsh_escape(o.help);
    let mut names = vec![format!("--{}", o.long)];
    if !o.short.is_empty() {
        names.push(format!("-{}", o.short));
    }
    let arg = zsh_escape(&go_to_lower(o.arg));
    let action = if o.arg.is_empty() {
        String::new()
    } else if o.rules == CompRules::List {
        format!(":{arg}:{{_values -s , \"rule ID\" $rules}}")
    } else if o.rules == CompRules::Id {
        format!(":{arg}:{{compadd -a rules}}")
    } else if !o.choices.is_empty() {
        format!(":{arg}:({})", zsh_words(&o.choices).join(" "))
    } else if o.file {
        format!(":{arg}:_files")
    } else {
        format!(":{arg}:")
    };
    let exclusive = if matches!(o.long, "help" | "version" | "completion") { "(- *)" } else { "" };
    let parts: Vec<String> = if o.optional {
        // an optional value can only be given with "="
        names.iter().map(|n| format!("'{exclusive}{n}=-[{help}]{action}'")).collect()
    } else {
        names
            .iter()
            .map(|n| {
                // "--opt=" takes the value after "=" or as the next word, "-o+" attached or as the next word
                let s = if o.arg.is_empty() {
                    ""
                } else if !n.starts_with("--") {
                    "+"
                } else {
                    "="
                };
                format!("'{exclusive}{n}{s}[{help}]{action}'")
            })
            .collect()
    };
    parts.join(" \\\n        ")
}

/// `zshWords`: the values of an _arguments list, quoted: a value with a comma or a space is written with quotes.
fn zsh_words(ss: &[&str]) -> Vec<String> {
    ss.iter().map(|s| if s.contains([' ', ',']) { format!(r#"\"{s}\""#) } else { s.to_string() }).collect()
}

// --- fish --------------------------------------------------------------------------------------------------

fn fish_escape(s: &str) -> String {
    let mut r = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => r.push_str(r"\\"),
            '\'' => r.push_str(r"\'"),
            _ => r.push(c),
        }
    }
    r
}

fn fish_completion(opts: &[CompOption], ids: &[&'static str]) -> String {
    let mut b = String::new();
    b.push_str("# fish completion for jactionlint. Load it with:  jactionlint --completion=fish | source\n");
    b.push_str("# or save it as ~/.config/fish/completions/jactionlint.fish\n");
    b.push_str("complete -c jactionlint -f -a '(__fish_complete_suffix .yml .yaml)'\n");
    for o in opts {
        let mut line = format!("complete -c jactionlint -l {}", o.long);
        if !o.short.is_empty() {
            line.push_str(&format!(" -s {}", o.short));
        }
        let vals = o.values(ids);
        if o.arg.is_empty() || o.optional {
            // an optional value follows "=": there is no -r, fish offers the values after "--opt="
        } else if !vals.is_empty() {
            line.push_str(" -x");
        } else if o.file {
            line.push_str(" -r -F");
        } else {
            line.push_str(" -x");
        }
        if !vals.is_empty() {
            line.push_str(&format!(" -a '{}'", fish_escape(&vals.join(" "))));
        }
        line.push_str(&format!(" -d '{}'", fish_escape(o.help)));
        b.push_str(&line);
        b.push('\n');
    }
    b
}

// --- PowerShell --------------------------------------------------------------------------------------------

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn ps_bool(b: bool) -> &'static str {
    if b { "$true" } else { "$false" }
}

fn short_name(o: &CompOption) -> String {
    if o.short.is_empty() { String::new() } else { format!("-{}", o.short) }
}

const POWERSHELL_BODY: &str = r#"    $words = @($commandAst.CommandElements | ForEach-Object { $_.ToString() })
    $prev = if ($wordToComplete -eq '') { $words[-1] } elseif ($words.Count -ge 2) { $words[-2] } else { '' }
    $o = $null; $prefix = ''; $word = $wordToComplete
    if ($word -match '^(--[^=]+)=(.*)$') {
        $o = $options | Where-Object { $_.Name -eq $Matches[1] -and $_.Arg -ne '' } | Select-Object -First 1
        if ($o) { $prefix = $Matches[1] + '='; $word = $Matches[2] }
    } elseif ($words.Count -ge 2 -and $commandAst.CommandElements[-1].Extent.EndOffset -eq $cursorPosition -and $words[-1] -match '^(--[^=]+)=.*,') {
        # --option=a,b,c: PowerShell reads a list and completes its last element only, which replaces just that element
        $o = $options | Where-Object { $_.Name -eq $Matches[1] -and $_.Arg -ne '' } | Select-Object -First 1
    } elseif ($prev -like '-*') {
        # A value which is optional follows only "=": after a space it is a file name, not "--color always"
        $o = $options | Where-Object { ($_.Name -eq $prev -or $_.Short -eq $prev) -and $_.Arg -ne '' -and -not $_.Optional } | Select-Object -First 1
    }
    if ($o) {
        # A comma separated list: complete its last element and keep the ones before it
        $head = ''
        if ($o.List -and $word.Contains(',')) { $i = $word.LastIndexOf(','); $head = $word.Substring(0, $i + 1); $word = $word.Substring($i + 1) }
        if ($values.ContainsKey($o.Name)) {
            $values[$o.Name] | Where-Object { $_ -like "$word*" } | ForEach-Object {
                [System.Management.Automation.CompletionResult]::new($prefix + $head + $_, $_, 'ParameterValue', $_)
            }
        } elseif ($o.File -and $prefix -ne '') {
            # After "--option=" PowerShell does not complete file names itself. Elsewhere returning nothing does
            [System.Management.Automation.CompletionCompleters]::CompleteFilename($word) | ForEach-Object {
                [System.Management.Automation.CompletionResult]::new($prefix + $_.CompletionText, $_.ListItemText, $_.ResultType, $_.ToolTip)
            }
        }
        return
    }
    if ($wordToComplete -like '-*') {
        $options | ForEach-Object {
            if ($_.Name -like "$wordToComplete*") { [System.Management.Automation.CompletionResult]::new($_.Name, $_.Name, 'ParameterName', $_.Help) }
            if ($_.Short -and $_.Short -like "$wordToComplete*") { [System.Management.Automation.CompletionResult]::new($_.Short, $_.Short, 'ParameterName', $_.Help) }
        }
    }
    # Anything else (the files to lint) falls back to the file name completion of PowerShell
}
"#;

fn powershell_completion(opts: &[CompOption], ids: &[&'static str]) -> String {
    let mut b = String::new();
    b.push_str("# PowerShell completion for jactionlint. Load it with:  jactionlint --completion=powershell | Out-String | Invoke-Expression\n");
    b.push_str("Register-ArgumentCompleter -Native -CommandName jactionlint -ScriptBlock {\n");
    b.push_str("    param($wordToComplete, $commandAst, $cursorPosition)\n");
    let ps_opts: Vec<String> = opts
        .iter()
        .map(|o| {
            format!(
                "@{{ Name = {}; Short = {}; Arg = {}; Optional = {}; File = {}; List = {}; Help = {} }}",
                ps_quote(&format!("--{}", o.long)),
                ps_quote(&short_name(o)),
                ps_quote(o.arg),
                ps_bool(o.optional),
                ps_bool(o.file),
                ps_bool(o.rules == CompRules::List),
                ps_quote(o.help)
            )
        })
        .collect();
    b.push_str("    $options = @(\n        ");
    b.push_str(&ps_opts.join(",\n        "));
    b.push_str("\n    )\n");
    b.push_str("    $values = @{\n");
    for o in opts {
        let vals = o.values(ids);
        if vals.is_empty() {
            continue;
        }
        let quoted: Vec<String> = vals.iter().map(|v| ps_quote(v)).collect();
        let _ = writeln!(b, "        {} = @({})", ps_quote(&format!("--{}", o.long)), quoted.join(", "));
    }
    b.push_str("    }\n");
    b.push_str(POWERSHELL_BODY);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_shell_is_a_usage_error() {
        let e = write_completion("tcsh").unwrap_err();
        assert!(e.usage);
        assert_eq!(
            e.message,
            "invalid value \"tcsh\" for --completion. available values are \"bash\", \"zsh\", \"fish\", \"powershell\""
        );
    }

    #[test]
    fn pwsh_is_powershell() {
        assert_eq!(write_completion("pwsh").unwrap(), write_completion("powershell").unwrap());
    }

    #[test]
    fn scripts_list_options_and_rules() {
        let ids: Vec<&str> = rules().iter().map(|r| r.id).collect();
        let bash = write_completion("bash").unwrap();
        assert!(bash.contains(&format!("    local rules='{}'\n", ids.join(" "))), "{bash}");
        assert!(bash.contains("            --explain) COMPREPLY=($(compgen -W \"$rules\" -- \"$val\")); return ;;\n"));
        assert!(bash.contains("pre=${val%,*}; [[ $val == *,* ]] && pre=${val%,*}, || pre=\n"));
        assert!(bash.ends_with("complete -o filenames -F _jactionlint jactionlint\n"));
        let zsh = write_completion("zsh").unwrap();
        assert!(zsh.contains(&format!("    rules=({})\n", ids.join(" "))));
        assert!(zsh.contains("'(- *)--help[") || zsh.contains("'(- *)--help="), "{zsh}");
        let fish = write_completion("fish").unwrap();
        assert!(fish.contains("complete -c jactionlint -l completion -x -a 'bash zsh fish powershell' -d '"), "{fish}");
        let ps = write_completion("powershell").unwrap();
        assert!(ps.contains("        '--completion' = @('bash', 'zsh', 'fish', 'powershell')\n"), "{ps}");
        assert!(ps.ends_with(
            "# Anything else (the files to lint) falls back to the file name completion of PowerShell\n}\n"
        ));
    }

    #[test]
    fn escapes() {
        assert_eq!(bash_quote("a'b"), r"'a'\''b'");
        assert_eq!(zsh_escape(r"a\b'c[d]:e"), r"a\\b'\''c\[d\]\:e");
        assert_eq!(fish_escape(r"a\b'c"), r"a\\b\'c");
        assert_eq!(ps_quote("a'b"), "'a''b'");
        assert_eq!(zsh_words(&["a b", "c,d", "e"]), vec![r#"\"a b\""#, r#"\"c,d\""#, "e"]);
    }
}
