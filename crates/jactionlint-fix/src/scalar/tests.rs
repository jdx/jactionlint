//! The tests of fix_scalar_test.go and fix_scalar_crlf_test.go.

use jactionlint_yaml::{Kind, load_raw};

use super::*;

fn site(context: YamlContext) -> YamlSite {
    YamlSite::new(context)
}

/// `TestYAMLSiteInsert`. The Go case "invalid UTF-8" (`"\xff"` refused in a double quoted scalar) has no Rust
/// counterpart: [`YamlSite::insert`] takes a `&str`, which is always UTF-8. A block scalar has no negative indentation
/// either (`usize`).
#[test]
fn insert() {
    use YamlContext::*;
    let at_start = |c| YamlSite { at_start: true, ..site(c) };
    let block = YamlSite { indent: 4, ..site(BlockScalar) };
    let cases: &[(&str, YamlSite, &str, Option<&str>)] = &[
        ("plain", site(Plain), r#""${X}""#, Some(r#""${X}""#)),
        ("plain with a comment start", site(Plain), "a #b", None),
        ("plain with a mapping indicator", site(Plain), "a: b", None),
        ("plain ending with a colon", site(Plain), "a:", None),
        ("plain with a hash inside a word", site(Plain), "a#b", Some("a#b")),
        ("plain at the start with an indicator", at_start(Plain), r#""${X}""#, None),
        ("plain at the start with a dollar", at_start(Plain), "$X", Some("$X")),
        ("flow plain with a comma", site(FlowPlain), "a,b", None),
        ("flow plain", site(FlowPlain), "a b", Some("a b")),
        ("double quoted", site(DoubleQuoted), r#"say "hi" \o/"#, Some(r#"say \"hi\" \\o/"#)),
        ("double quoted control", site(DoubleQuoted), "a\nb\tc\x01", Some(r"a\nb\tc\x01")),
        ("single quoted", site(SingleQuoted), r#"it's "x""#, Some(r#"it''s "x""#)),
        ("single quoted newline", site(SingleQuoted), "a\nb", None),
        ("block scalar", block, "a\nb", Some("a\n    b")),
        ("block scalar one line", block, r#"echo "$X""#, Some(r#"echo "$X""#)),
    ];
    for (name, s, input, want) in cases {
        assert_eq!(s.insert(input).as_deref(), *want, "{name}");
    }
}

/// `TestYAMLSiteInsertRoundTrip`: whatever `insert` returns must read back as the inserted text when it is put into
/// a scalar of the context.
#[test]
fn insert_round_trip() {
    use YamlContext::*;
    let texts = [
        "x",
        "\"",
        "'",
        "\\",
        "a: b",
        " # c",
        r#"it's "q" \n"#,
        "tab\there",
        "${{ a == 'b: c' }}",
        "{a}",
        "[b]",
        "é日本",
        "%",
        "@",
    ];
    let frames: &[(YamlSite, &str, &str)] = &[
        (site(Plain), "k: pre ", " post\n"),
        (site(FlowPlain), "k: [pre ", " post]\n"),
        (site(SingleQuoted), "k: 'pre ", " post'\n"),
        (site(DoubleQuoted), "k: \"pre ", " post\"\n"),
        (YamlSite { indent: 2, ..site(BlockScalar) }, "k: |\n  pre ", " post\n"),
    ];
    for (s, before, after) in frames {
        for text in texts {
            let Some(ins) = s.insert(text) else { continue };
            let src = format!("{before}{ins}{after}");
            let doc = match load_raw(&src) {
                Ok(d) => d,
                Err(e) => panic!("{} {text:?}: {src:?} does not parse: {e:?}", s.context.as_str()),
            };
            let m = &doc.root.content[0];
            let v = &m.content[1];
            let got = match v.kind {
                Kind::Scalar if v.tag == "!!str" => v.value.clone(),
                Kind::Sequence if v.content[0].tag == "!!str" => v.content[0].value.clone(),
                _ => String::new(),
            };
            let mut want = format!("pre {text} post");
            if s.context == BlockScalar {
                want.push('\n');
            }
            assert_eq!(got, want, "{} {text:?}: {src:?}", s.context.as_str());
        }
    }
}

/// `TestRenderYAMLValue`.
#[test]
fn render_value() {
    let cases = [
        ("build", "build"),
        ("Build and test", "Build and test"),
        ("true", r#""true""#),
        ("On", r#""On""#),
        ("null", r#""null""#),
        ("~", r#""~""#),
        ("123", r#""123""#),
        ("1.0", r#""1.0""#),
        ("0x1f", r#""0x1f""#),
        ("", r#""""#),
        (" lead", r#"" lead""#),
        ("trail ", r#""trail ""#),
        ("a: b", r#""a: b""#),
        ("a #b", r#""a #b""#),
        ("# c", r##""# c""##),
        ("- x", r#""- x""#),
        ("*alias", r#""*alias""#),
        ("${{ github.ref }}", "${{ github.ref }}"),
        ("${{ f('a: b') }}", r#""${{ f('a: b') }}""#),
        ("say \"hi\"", r#"say "hi""#),
        ("line\nbreak", r#""line\nbreak""#),
        ("{x}", r#""{x}""#),
        ("é", "é"),
    ];
    for (input, want) in cases {
        let got = render_yaml_value(input);
        assert_eq!(got, want, "render_yaml_value({input:?})");
        // It reads back as the same string
        let doc = load_raw(&format!("k: {got}\n")).unwrap_or_else(|e| panic!("{got} does not parse: {e:?}"));
        let v = &doc.root.content[0].content[1];
        assert_eq!(v.value, input, "render_yaml_value({input:?}) = {got} reads back as {:?}", v.value);
    }
}

/// `TestYAMLSiteAt`.
#[test]
fn site_at() {
    use YamlContext::*;
    let src = "a: plain value\nb: 'single'\nc: \"double\"\nd: |\n    block\n    text\ne: [x, y]\nf:\n  - g: h\n";
    let at = |sub: &str| src.find(sub).unwrap_or_else(|| panic!("{sub:?} not found"));
    let cases: &[(&str, usize, YamlSite)] = &[
        ("plain", at("value"), site(Plain)),
        ("plain start", at("plain"), YamlSite { at_start: true, ..site(Plain) }),
        ("single", at("ingle"), site(SingleQuoted)),
        ("double", at("ouble"), site(DoubleQuoted)),
        ("block", at("text"), YamlSite { indent: 4, ..site(BlockScalar) }),
        ("flow", at("y]"), YamlSite { at_start: true, ..site(FlowPlain) }),
        ("nested", at("h\n"), YamlSite { at_start: true, ..site(Plain) }),
    ];
    for (name, off, want) in cases {
        assert_eq!(yaml_site_at(src.as_bytes(), *off), Some(*want), "{name}");
    }
    assert_eq!(yaml_site_at(b"a: [unclosed", 4), None, "a source which does not parse has no site");
    assert_eq!(yaml_site_at(src.as_bytes(), 1000), None, "an offset outside the source has no site");
}

/// `TestYAMLSiteInsertKeepsCRLF`: the lines of a text inserted into a block scalar of a CRLF file end with CRLF too.
#[test]
fn insert_keeps_crlf() {
    let src = "a: |\r\n  one\r\n  two\r\n";
    let s = yaml_site_at(src.as_bytes(), src.find("one").unwrap());
    let s = s.filter(|s| s.context == YamlContext::BlockScalar && s.crlf).unwrap_or_else(|| panic!("site: {s:?}"));
    assert_eq!(s.insert("x\ny").as_deref(), Some("x\r\n  y"));
    let lf = "a: |\n  one\n";
    let s = yaml_site_at(lf.as_bytes(), lf.find("one").unwrap()).unwrap();
    assert_eq!(s.insert("x\ny").as_deref(), Some("x\n  y"), "LF file");
}

/// `TestYAMLSiteInsertRefusesALeadingHash`: a text that starts with "#" can follow a space and then starts a comment.
#[test]
fn insert_refuses_a_leading_hash() {
    let src = "a: x y\n";
    let s = yaml_site_at(src.as_bytes(), src.find('y').unwrap());
    let s = s.filter(|s| s.context == YamlContext::Plain).unwrap_or_else(|| panic!("site: {s:?}"));
    assert_eq!(s.insert("#z"), None, "a leading # must be refused");
    assert_eq!(s.insert("z#").as_deref(), Some("z#"), "a # inside is fine");
}

/// `TestLineBreakIsCRLF`.
#[test]
fn line_break_crlf() {
    let cases = [
        ("crlf line", "a: |\r\n  x\r\n  y\r\n", 9, true),
        ("lf line", "a: |\n  x\n  y\n", 8, false),
        ("offset on the break", "a: |\r\n  x\r\n", 10, true),
        ("offset on the LF of an unterminated-CR file", "a: |\n  x\n", 8, false),
        ("last line without a break", "a: |\r\n  x\r\n  y", 14, true),
        ("last line without a break, lf", "a: |\n  x\n  y", 11, false),
        ("single unterminated line", "a: |", 3, false),
    ];
    for (name, src, off, want) in cases {
        assert_eq!(line_break_is_crlf(src.as_bytes(), off), want, "{name}");
    }
}

/// `TestYAMLSiteCRLFOnTheLastLineWithoutBreak`: a block scalar inserted into on its last line, which has no break,
/// keeps the CRLF of the document.
#[test]
fn crlf_on_the_last_line_without_break() {
    let src = b"run: |\r\n  echo a\r\n  echo b";
    let s = yaml_site_at(src, src.len() - 1);
    assert!(s.is_some_and(|s| s.context == YamlContext::BlockScalar && s.crlf), "site {s:?}");
}

/// [`SiteIndex::shared`]: the extent of a node with an anchor that an alias names, from its `&`, is shared; an anchor
/// which no alias names, and the places outside the node, are not.
#[test]
fn shared_nodes() {
    let src = "steps:\n  - env: &shared\n      A: 1\n    run: x\n  - env: *shared\n    run: &unused y\n";
    let x = SiteIndex::new(src.as_bytes());
    let at = |t: &str| src.find(t).unwrap();
    assert!(x.shared(at("&shared")));
    assert!(x.shared(at("      A: 1")), "the start of the line of the first key is inside the mapping");
    assert!(x.shared(at("A: 1")));
    assert!(!x.shared(at("run: x") + 5), "the value of another key is outside");
    assert!(!x.shared(at("*shared")), "the alias itself is not the shared node");
    assert!(!x.shared(at("y\n")), "an anchor which no alias names shares nothing");
    assert!(SiteIndex::new(b"a: [").shared(0), "a source which does not parse is shared");
}
