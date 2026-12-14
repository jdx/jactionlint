package jactionlint

import (
	"errors"
	"fmt"
	"hash/fnv"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"testing"

	"go.yaml.in/yaml/v4"
	"mvdan.cc/sh/v3/syntax"
)

// The shell parser of the Rust port (crates/jactionlint-shell, docs/rust-port.md) is a port of the syntax package of
// mvdan.cc/sh, and must make the same trees, positions and errors. TestRustShellAST writes the scripts of a corpus,
// each with a dump of what mvdan's parser makes of it, into the fixtures of the crate when
// JACTIONLINT_UPDATE_RUST_SHELL=1, and checks the fixtures otherwise. The Rust test tests/syntax_differential.rs
// parses the same scripts and compares its own dump.
//
// The committed fixtures are every hand-written case of rustShellEdgeCases and a sample of the run: scripts of
// testdata and internal/runscript/testdata. To compare every script, write the full corpus to a file and point the
// Rust test to it:
//
//	JACTIONLINT_RUST_SHELL_FULL=/tmp/shell-full.txt go test -run TestRustShellAST
//	JACTIONLINT_RUST_SHELL_FULL=/tmp/shell-full.txt cargo test -p jactionlint-shell --test syntax_differential
var (
	rustShellEdgePath   = filepath.Join("crates", "jactionlint-shell", "tests", "data", "edge_cases.txt")
	rustShellCorpusPath = filepath.Join("crates", "jactionlint-shell", "tests", "data", "corpus.txt")
)

// rustShellCorpusSample is how many scripts of the corpus are committed, picked by a hash of their text.
const rustShellCorpusSample = 200

func TestRustShellAST(t *testing.T) {
	edge := rustShellFixture(rustShellEdgeCases())
	corpus := rustShellCorpus(t)
	sample := corpus
	if len(sample) > rustShellCorpusSample {
		sample = sample[:rustShellCorpusSample]
	}
	if full := os.Getenv("JACTIONLINT_RUST_SHELL_FULL"); full != "" {
		if err := os.WriteFile(full, []byte(rustShellFixture(corpus)), 0o644); err != nil {
			t.Fatal(err)
		}
		t.Logf("wrote %d scripts to %s", len(corpus), full)
	}
	files := []struct{ path, want string }{{rustShellEdgePath, edge}, {rustShellCorpusPath, rustShellFixture(sample)}}
	for _, f := range files {
		if os.Getenv("JACTIONLINT_UPDATE_RUST_SHELL") == "1" {
			if err := os.WriteFile(f.path, []byte(f.want), 0o644); err != nil {
				t.Fatal(err)
			}
			continue
		}
		have, err := os.ReadFile(f.path)
		if err != nil {
			t.Fatal(err)
		}
		if string(have) != f.want {
			t.Errorf("%s is not what mvdan.cc/sh makes of its scripts; run JACTIONLINT_UPDATE_RUST_SHELL=1 go test -run TestRustShellAST", f.path)
		}
	}
}

type rustShellCase struct {
	name, script string
}

// rustShellFixture renders the cases: "=== <name> <length in bytes>", the script, "---" and the dump of the parse.
func rustShellFixture(cases []rustShellCase) string {
	var b strings.Builder
	for _, c := range cases {
		fmt.Fprintf(&b, "=== %s %d\n%s\n---\n", c.name, len(c.script), c.script)
		b.WriteString(rustShellDump(c.script))
	}
	return b.String()
}

// rustShellCorpus collects the run: scripts of testdata (and the version of each with its ${{ }} expressions replaced
// as the shell rules do) and the scripts of internal/runscript/testdata, without duplicates, ordered by a hash of
// their text so that a prefix of the list is a sample of it.
func rustShellCorpus(t *testing.T) []rustShellCase {
	seen := map[string]bool{}
	var cases []rustShellCase
	add := func(name, script string) {
		if seen[script] {
			return
		}
		seen[script] = true
		cases = append(cases, rustShellCase{name, script})
	}
	err := filepath.WalkDir("testdata", func(path string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		if ext := filepath.Ext(path); ext != ".yaml" && ext != ".yml" {
			return nil
		}
		src, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		var root yaml.Node
		if yaml.Unmarshal(src, &root) != nil {
			return nil
		}
		var visit func(n *yaml.Node)
		visit = func(n *yaml.Node) {
			if n.Kind == yaml.MappingNode {
				for i := 0; i+1 < len(n.Content); i += 2 {
					k, v := n.Content[i], n.Content[i+1]
					if k.Value == "run" && v.Kind == yaml.ScalarNode && v.Value != "" {
						name := fmt.Sprintf("%s:%d", filepath.ToSlash(path), v.Line)
						add(name, v.Value)
						if strings.Contains(v.Value, "${{") {
							add(name+":sanitized", sanitizeExpressionsInScript(v.Value))
						}
					}
				}
			}
			for _, c := range n.Content {
				visit(c)
			}
		}
		visit(&root)
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	scripts, err := filepath.Glob(filepath.Join("internal", "runscript", "testdata", "scripts", "*.sh"))
	if err != nil {
		t.Fatal(err)
	}
	for _, path := range scripts {
		src, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		add(filepath.ToSlash(path), string(src))
	}
	hash := func(s string) uint64 {
		h := fnv.New64a()
		h.Write([]byte(s))
		return h.Sum64()
	}
	sort.Slice(cases, func(i, j int) bool {
		hi, hj := hash(cases[i].script), hash(cases[j].script)
		if hi != hj {
			return hi < hj
		}
		return cases[i].script < cases[j].script
	})
	return cases
}

// rustShellDump parses the script as jactionlint does and renders the tree (or the error) with every field that is
// not zero, the result of Pos and End of each node, and the order in which syntax.Walk visits the nodes.
func rustShellDump(script string) (out string) {
	defer func() {
		if r := recover(); r != nil {
			out = "panic\n"
		}
	}()
	f, err := syntax.NewParser(syntax.Variant(syntax.LangBash)).Parse(strings.NewReader(script), "")
	var b strings.Builder
	if err != nil {
		var pe syntax.ParseError
		var le syntax.LangError
		switch {
		case errors.As(err, &pe):
			fmt.Fprintf(&b, "error ParseError %s incomplete=%t %q\n", rustShellPos(pe.Pos), pe.Incomplete, pe.Text)
		case errors.As(err, &le):
			fmt.Fprintf(&b, "error LangError %s %q\n", rustShellPos(le.Pos), le.Error())
		default:
			fmt.Fprintf(&b, "error %q\n", err.Error())
		}
		return b.String()
	}
	rustShellDumpNode(&b, "", reflect.ValueOf(f), 0)
	b.WriteString("walk:")
	syntax.Walk(f, func(n syntax.Node) bool {
		if n == nil {
			b.WriteString(" .")
		} else {
			b.WriteString(" " + reflect.TypeOf(n).Elem().Name())
		}
		return true
	})
	b.WriteString("\n")
	return b.String()
}

func rustShellPos(p syntax.Pos) string {
	return fmt.Sprintf("%d:%d:%d", p.Offset(), p.Line(), p.Col())
}

var rustShellPosType = reflect.TypeOf(syntax.Pos{})

// rustShellDumpNode writes a line with the type of the node, its Pos and End and its fields of scalar types which are
// not zero, then a line for each child, labelled with the name of the field.
func rustShellDumpNode(b *strings.Builder, label string, v reflect.Value, depth int) {
	if v.Kind() == reflect.Interface {
		v = v.Elem()
	}
	b.WriteString(strings.Repeat("  ", depth))
	if label != "" {
		b.WriteString(label + ": ")
	}
	s := v
	if s.Kind() == reflect.Pointer {
		s = s.Elem()
	}
	b.WriteString(s.Type().Name())
	if n, ok := v.Interface().(syntax.Node); ok {
		fmt.Fprintf(b, " @%s-%s", rustShellPos(n.Pos()), rustShellPos(n.End()))
	}
	type child struct {
		label string
		v     reflect.Value
	}
	var children []child
	for i := 0; i < s.NumField(); i++ {
		name, fv := s.Type().Field(i).Name, s.Field(i)
		switch {
		case fv.Type() == rustShellPosType:
			if p := fv.Interface().(syntax.Pos); p != (syntax.Pos{}) {
				fmt.Fprintf(b, " %s=%s", name, rustShellPos(p))
			}
		case fv.Kind() == reflect.Bool:
			if fv.Bool() {
				b.WriteString(" " + name)
			}
		case fv.Kind() == reflect.String:
			if fv.String() != "" {
				fmt.Fprintf(b, " %s=%q", name, fv.String())
			}
		case fv.Kind() == reflect.Uint8 || fv.Kind() == reflect.Uint32:
			if !fv.IsZero() {
				fmt.Fprintf(b, " %s=%v", name, fv.Interface())
			}
		case fv.Kind() == reflect.Pointer || fv.Kind() == reflect.Interface:
			if !fv.IsNil() {
				children = append(children, child{name, fv})
			}
		case fv.Kind() == reflect.Slice:
			for j := 0; j < fv.Len(); j++ {
				e := fv.Index(j)
				if e.Kind() == reflect.Struct {
					e = e.Addr()
				}
				children = append(children, child{fmt.Sprintf("%s[%d]", name, j), e})
			}
		default:
			panic(fmt.Sprintf("field %s.%s of kind %s", s.Type().Name(), name, fv.Kind()))
		}
	}
	b.WriteString("\n")
	for _, c := range children {
		rustShellDumpNode(b, c.label, c.v, depth+1)
	}
}

// rustShellEdgeCases are scripts for the parts of the parser which the run: scripts of testdata rarely reach.
func rustShellEdgeCases() []rustShellCase {
	scripts := []string{
		// empty and trivial
		"",
		"\n",
		"   \n\t\n",
		"echo",
		"echo hi",
		"echo hi\n",
		"echo hi; echo there\n",
		"a=b",
		"a=b c=d cmd arg",
		"a+=b",
		"a[1]=x",
		"a[i+1]+=x",
		"a=(1 2 3)",
		"a=([k]=v [x]=y)",
		"a=(\n  one # comment\n  two\n)",
		"declare -A m=([a]=1)",
		"local x y=2 \"$z\"",
		"export A=1 B",
		"readonly -a arr",
		"declare -f",
		"# only a comment",
		"echo a # trailing\n# next\necho b",
		// quoting
		"echo 'single' \"double $x ${y} $(z)\" $'ansi\\n' $\"locale\"",
		"echo \"a\\\"b\" 'c\\d'",
		"echo \"$\" \"a$\" $ foo$",
		"echo \"${a:-\"nested\"}\"",
		"echo \\$x \\\\ \\\n  continued",
		"echo 'unclosed",
		"echo \"unclosed",
		"echo `unclosed",
		"echo $'a\\'b'",
		"echo \"`echo \\\"hi\\\"`\"",
		"echo é ü 日本",
		"echo \"é$x日\"",
		// parameter expansions
		"echo $a ${a} ${#a} ${!a} ${a[1]} ${a[@]} ${a[*]} ${#a[@]}",
		"echo ${a:-b} ${a-b} ${a:=b} ${a=b} ${a:?b} ${a?b} ${a:+b} ${a+b}",
		"echo ${a%b} ${a%%b} ${a#b} ${a##b} ${a^} ${a^^} ${a,} ${a,,}",
		"echo ${a/b/c} ${a//b/c} ${a/#b/c} ${a/%b/c} ${a/b}",
		"echo ${a:1} ${a:1:2} ${a: -1} ${a:(-1):2} ${a::2}",
		"echo ${!prefix*} ${!prefix@} ${a@Q} ${a@E} ${a@x}",
		"echo $1 $10 ${10} $@ $* $# $? $$ $! $- $0",
		"echo ${#} ${#-} ${#-x} ${#?} ${?}",
		"echo ${a",
		"echo ${}",
		"echo ${1a}",
		"echo ${a b}",
		"echo ${@[1]}",
		"echo ${a[}",
		"echo ${(f)a}",
		"echo ${%a}",
		"echo ${+a}",
		"echo ${a:h}",
		"echo ${\"$x\"}",
		"echo ${\"x\"}",
		"echo ${$x}",
		"echo ${*}",
		"echo ${a*}",
		"echo ${a;}",
		"echo ${ echo hi;}",
		"echo ${|echo hi;}",
		"echo ${ echo hi;}x",
		"echo ${ echo hi",
		"echo ${a@}",
		"echo ${#a:1}",
		"echo ${#a-1}",
		"echo ${a:#x}",
		// command substitution
		"echo $(echo $(echo $(echo deep)))",
		"echo `echo \\`echo inner\\``",
		"x=$(\n  cat <<EOF\nbody\nEOF\n)",
		"echo $(",
		"echo $(echo)",
		"echo $( )",
		"echo $(case x in x) echo;; esac)",
		"echo `",
		"echo `a` `b`",
		// arithmetic
		"echo $((1 + 2 * 3 - 4 / 5 % 6 ** 7))",
		"echo $((a = b += c -= 1, d ? e : f))",
		"echo $((x++ + ++y - z-- - --w))",
		"echo $((!a && ~b || c ^ d & e | f << 1 >> 2))",
		"echo $((a < b <= c > d >= e == f != g))",
		"echo $((a *= 1, b /= 2, c %= 3, d &= 4, e |= 5, f ^= 6, g <<= 7, h >>= 8))",
		"echo $((a ^^ b))",
		"echo $((a[1] + ${b} + $c + \"3\"))",
		"echo $(( (1 + 2) * 3 ))",
		"echo $[1 + 2]",
		"echo $[1 + 2",
		"echo $[1 + 2)",
		"((x++))",
		"((x = 1, y = 2))",
		"(( a ? b : c ))",
		"((\n a +\n b\n))",
		"for ((i = 0; i < 10; i++)); do echo $i; done",
		"for ((;;)); do break; done",
		"for ((i = 0; i < 10; i++)) { echo; }",
		"for ((i = 0; i < 10; i++))\ndo echo; done",
		"let x=1 y++ 'z = 3'",
		"let x = 1",
		"let a b",
		"echo $((1 +))",
		"echo $((1 2))",
		"echo $((a ? b))",
		"echo $((a ? : b))",
		"echo $((:))",
		"echo $((1.5))",
		"echo $((#1))",
		"echo $((",
		"((",
		"let",
		"echo $(( x[ ))",
		"echo $(( [1] ))",
		"echo $((1 = 2))",
		"echo $((++1))",
		"echo $((a +=))",
		"echo $((a ** b ** c))",
		"echo $((1 **))",
		"echo $((** 1))",
		"echo $((a ? b : c ? d : e))",
		"echo $((-a + +b))",
		"echo $((a,))",
		"echo $((1 ; 2))",
		"echo $((x)",
		// tests
		"[[ -f file && ! -d dir || $a == b* ]]",
		"[[ $a =~ ^[0-9]+$ ]]",
		"[[ $a =~ (a|b)c ]]",
		"[[ $a =~ a\\ b ]]",
		"[[ $a =~ \"x\"y$z ]]",
		"[[ $a =~ (a b) ]]",
		"[[ $a =~ ( ]]",
		"[[ ( a == b ) ]]",
		"[[ a < b && c > d ]]",
		"[[ -n $x ]] && [[ -z \"$y\" ]]",
		"[[ a -eq 1 || b -ne 2 || c -lt 3 || d -le 4 || e -gt 5 || f -ge 6 ]]",
		"[[ a -nt b ]]; [[ a -ot b ]]; [[ a -ef b ]]",
		"[[ -v name ]]; [[ -R ref ]]; [[ -N file ]]; [[ -o opt ]]; [[ -t 0 ]]",
		"[[ -e a ]]; [[ -a a ]]; [[ -h a ]]; [[ -L a ]]",
		"[[ -b a ]]; [[ -c a ]]; [[ -p a ]]; [[ -S a ]]; [[ -k a ]]; [[ -g a ]]; [[ -u a ]]; [[ -G a ]]; [[ -O a ]]",
		"[[ -r a ]]; [[ -w a ]]; [[ -x a ]]; [[ -s a ]]",
		"[[ a = b ]]; [[ a != b ]]",
		"[[ ]]",
		"[[ a",
		"[[ a b ]]",
		"[[ a == ]]",
		"[[ a =~ ]]",
		"[[ -f ]]",
		"[[ (a ]]",
		"[[ a$b c ]]",
		"[[ ! ]]",
		"[[ a && ]]",
		"[[ ( ) ]]",
		"[[ (a) == b ]]",
		"[[ a ; ]]",
		"[[ a # b ]]",
		"]]",
		"[ -f file ]",
		"test -n \"$x\"",
		"[[ a\n&& b ]]",
		"[[\na\n]]",
		// control flow
		"if a; then b; elif c; then d; else e; fi",
		"if a\nthen\n  b\nfi",
		"if a; then b; fi; if c; then d; fi",
		"if a; then b; elif c; then d; elif e; then f; fi",
		"while true; do echo; done",
		"until false; do :; done",
		"for x in a b c; do echo $x; done",
		"for x; do echo; done",
		"for x\ndo echo; done",
		"for x in; do echo; done",
		"for x in a b; { echo; }",
		"select x in a b; do break; done",
		"select x; do break; done",
		"select",
		"case $x in a) echo a;; b|c) echo b;& d) echo d;;& *) ;; esac",
		"case $x in\n  (a) echo;;\n  *)\n    echo\n    ;;\nesac",
		"case x in esac",
		"case x in a) echo",
		"case x in a echo;; esac",
		"case x in a) b;| esac",
		"case x in a) b;; c) d esac",
		"case x { a) b;; }",
		"case",
		"case x",
		"case x in a|) ;; esac",
		"case x in ) ;; esac",
		"case x in a) ;; esac b",
		"if",
		"if a",
		"if a; then",
		"if a; then b",
		"if a; then fi",
		"if; then b; fi",
		"if a; b; fi",
		"if a; then b; else fi",
		"if a; then b; elif; fi",
		"while",
		"while a; do",
		"while a; done",
		"while a; do b; done c",
		"until",
		"for",
		"for x in a",
		"for x y",
		"for 1 in a; do :; done",
		"for x in a b; do",
		"then",
		"fi",
		"do",
		"done",
		"esac",
		"elif",
		"else",
		"}",
		"{",
		"{ }",
		"{ a; }",
		"{ a }",
		"{ a; } > out",
		"{ a; }; }",
		"(a; b)",
		"( )",
		"(",
		")",
		"a )",
		"a; ;",
		"; a",
		"a &&",
		"a ||",
		"a |",
		"a && b || c | d |& e",
		"! a | b",
		"! ! a",
		"!",
		"! ;",
		"a & b &",
		"a &; b",
		"a b c\nd e f",
		"a; b\n\n\nc",
		"&& a",
		"|| a",
		"| a",
		"& a",
		";; a",
		"a ;; b",
		"a ;& b",
		"a b; c d &",
		"a | ! b",
		// functions
		"f() { echo; }",
		"f () { echo; }",
		"function f { echo; }",
		"function f() { echo; }",
		"function f()\n{\n  echo\n}",
		"f() ( echo )",
		"f() if a; then b; fi",
		"f() { echo; } > out",
		"function",
		"function { a; }",
		"function a b { c; }",
		"function f ( { a; }",
		"function () { a; }",
		"f(",
		"f() ",
		"\"f\"() { a; }",
		"() { a; }",
		"echo a(",
		"echo ((",
		"echo (",
		"f() a",
		"function f",
		"function {",
		"f\n() { a; }",
		// redirects
		"echo > out < in >> app 2> err 2>&1 &> all &>> allapp >| clob <> rw",
		"echo 3>&- 4<&0 {fd}>out {a[1]}>x",
		"echo {a}x>y {}>z {1}>w",
		"cat <<< \"here string\"",
		"cat <<<",
		"cat <<EOF\nline $x\n  $(cmd)\nEOF",
		"cat <<'EOF'\nline $x\nEOF",
		"cat <<\"EOF\"\nline $x\nEOF",
		"cat <<-EOF\n\tindented\n\tEOF",
		"cat <<-'EOF'\n\tindented\n\tEOF",
		"cat <<-EOF\n\t$x\n\tEOF",
		"cat <<A <<B\na\nA\nb\nB",
		"cat <<'A' <<B\na\nA\nb\nB",
		"cat <<EOF | grep x\nbody\nEOF\necho after",
		"cat <<EOF\nunclosed",
		"cat <<'EOF'\nunclosed",
		"cat <<EOF",
		"cat <<EOF\n",
		"cat <<",
		"cat <<$(x)\nbody\n$(x)",
		"cat <<${x}\nbody\n${x}",
		"cat <<E\"O\"F\nbody\nEOF",
		"cat <<\\EOF\nbody $x\nEOF",
		"cat <<EOF\nbody \\\nmore\nEOF",
		"cat <<EOF\n\\\nEOF\nEOF",
		"cat <<EOF\nx\\\nEOF\nEOF",
		"cat <<EOF\n`echo`\nEOF",
		"cat <<EOF; echo after\nbody\nEOF",
		"cat <<EOF\nEOF",
		"cat <<EOF\n\nEOF",
		"cat <<EOF\n${x}\nEOF",
		"cat <<EOF\n$((1+2))\nEOF",
		"cat <<EOF\n\"quoted\" 'single'\nEOF",
		"cat <<EOF\nEOFX\nEOF",
		"cat <<EOF\n EOF\nEOF",
		"$(cat <<EOF\nbody\nEOF\n)",
		"$(cat <<EOF\nbody\nEOF)",
		"`cat <<EOF\nbody\nEOF`",
		"cat <<EOF\n$(cat <<IN\ninner\nIN\n)\nEOF",
		"cat <<EOF && echo $(cat <<IN\ninner\nIN\n)\nouter\nEOF",
		"cat <<EOF\nbody\nEOF\n\n",
		"if a; then cat <<EOF\nbody\nEOF\nfi",
		"echo >",
		"echo 2>",
		"echo &>",
		"echo <",
		"> out",
		"> out echo",
		"< in cat > out",
		"{ a; } 2>&1 | b",
		"echo &>|x",
		"echo >>|x",
		"> out { a; }",
		"> out if a; then b; fi",
		"echo 2>>x 2<x 2<>x 2>|x",
		"echo a>b",
		"echo 12345>x",
		// process substitution and globs
		"diff <(sort a) >(sort b)",
		"echo <(",
		"echo <(a",
		"echo @(a|b) ?(c) *(d) +(e) !(f)",
		"echo @(a",
		"echo a@(b)c",
		"echo @(a(b)c)",
		"echo @()",
		"echo * ? [abc] [!a] {a,b} {1..3}",
		"echo =(cmd)",
		"echo a=(b)",
		"echo !(x) a!(y)",
		"function @(x) { a; }",
		// coproc, time
		"coproc cat",
		"coproc name { cat; }",
		"coproc { cat; }",
		"coproc",
		"coproc a b",
		"coproc a",
		"coproc (a)",
		"coproc ((a))",
		"coproc a if",
		"time ls",
		"time -p ls",
		"time",
		"time | a",
		"time a | b",
		"time ! a",
		// assignments in odd places
		"a= b= c",
		"a=1 [ x ]",
		"a[1]=(x)",
		"a=(b=(c))",
		"x=([1]=(y))",
		"a=( $(cmd) \"q\" 'r' )",
		"a=(",
		"a=(\n",
		"a=( ; )",
		"a=([1])",
		"a=([1]=)",
		"a=([1]x)",
		"a=(x[1]=y)",
		"a=([k]=v\n [k2]=v2\n)",
		"declare a[1]",
		"declare a[1]=x",
		"declare 1=x",
		"declare ;",
		"declare a=(1 2)",
		"declare -- \"$@\"",
		"declare >x",
		"local a=b c+=d",
		"typeset -i n=1",
		"nameref r=x",
		"export a{b}=c",
		"export a{b=c",
		"a[1] b",
		"cmd a[1]=x",
		"a[1]",
		"a[1]+ b",
		"a[1]+=",
		"a[1]=",
		"a[1]x",
		"a=b=c",
		"a=b c=(d) e",
		"a+=(x y)",
		"a=$x$y\"z\"",
		"a=~/x",
		"_a1=b",
		"1a=b",
		"a.b=c",
		// line continuations and CRLF
		"echo a \\\n  b \\\n  c",
		"echo a\r\necho b\r\n",
		"echo \"a\r\nb\"",
		"echo a \\\r\n b",
		"ec\\\nho hi",
		"echo $\\\n{x}",
		"echo ${x\\\n}",
		"echo ${x\\\ny}",
		"echo $x\\\ny",
		"\\\n",
		"echo a\\",
		"echo a\r",
		"echo a\rb",
		"echo 'a\\\nb'",
		"echo \"a\\\nb\"",
		// keywords as words
		"echo if then else fi do done case esac for in while until",
		"echo { } [[ ]] !",
		"[[",
		"x=1 if",
		"a=b {",
		"echo {a",
		"echo }",
		"echo a}",
		"echo ]]",
		"echo function",
		"x function { a; }",
		"echo declare let time coproc",
		// odd tokens
		"echo a;b&c|d",
		"echo a||b&&c",
		"echo |& cat",
		"echo ;;& x",
		"a &| b",
		"a &! b",
		"echo #notcomment a#b",
		"echo $x#y ${x}#z 'q'#r \"d\"#e",
		"echo a #comment\n",
		"echo a#",
		"#!/bin/bash\necho hi",
		"`echo`",
		"$(echo)",
		"\"$x\"",
		"$'x'",
		"${x}",
		"$((1))",
		"<(a)",
		"@(a)",
		"echo `echo \"a\"`",
		"echo \"`echo 'a'`\"",
		"echo `echo \\$x`",
		"echo `echo \\\\`",
		"echo `echo \\\\\\``",
		"echo \"`echo \\\"a\\\"`\"",
		"echo `echo \\`echo \\\\\\`x\\\\\\`\\``",
		"echo `a`b`c`",
		"echo `# comment`",
		"echo `a\nb`",
		"echo \"$(echo \"$(echo \"a\")\")\"",
		"echo $(( $(echo 1) + `echo 2` ))",
		"echo ${a:-$(cmd)} ${b:-`cmd`} ${c:-\"$d\"} ${e:-'f'}",
		"echo ${a[$i]} ${a[\"k\"]} ${a[k]} ${a[1+2]} ${a[$((1))]}",
		"echo ${a[@]:1:2} ${a[@]/x/y} ${a[0]%x}",
		"echo ${a[#]}",
		"echo ${a[cmd,#]}",
		"echo ${a[k]x}",
		"a[$(cmd)]=1",
		"echo $((a[1]++))",
		"echo $(( a[b[1]] ))",
		"echo ${#a[@]} ${!a[@]}",
		"echo ${a[@]@Q}",
		"echo ${a/\\//x}",
		"echo ${a//\\}/x}",
		"echo ${a/'x'/\"y\"}",
		"echo ${a/x/y/z}",
		"echo ${a-}",
		"echo ${a:-}",
		"echo ${a:-b c}",
		"echo ${a:- b }",
		"echo \"${a}\"b",
		"echo ${a:-${b:-${c}}}",
		"echo $'\\''",
		"echo $\"a$b\"",
		"echo \"$'x'\"",
		"echo '$x'\"$y\"$z",
		// nested structures
		"if a; then while b; do for c in d; do case e in f) g;; esac; done; done; fi",
		"f() { g() { h; }; }",
		"(a; (b; (c)))",
		"((a); b)",
		"( (a) )",
		"{ { { a; }; }; }",
		"a | b | c | d",
		"a && b && c || d",
		"a | b && c | d",
		"! a && b",
		"a\n|| b",
		"a ||\n\n b",
		"a |\n b",
		"a &&\n# comment\n b",
		"for i in $(seq 1 3); do\n  if [[ $i -gt 1 ]]; then\n    echo \"$i\"\n  fi\ndone",
		"while read -r line; do echo \"$line\"; done < <(cat file)",
		"echo $(\n# comment\necho)",
		"case x in\n# comment\na) b;;\n# comment\nesac",
		// odd bytes
		"echo a\x00b",
		"echo \x01",
		"echo\ttab",
		"echo \u00a0x",
		"echo \ufeff",
		"echo '\n'",
		"echo $'\\x41\\u00e9'",
		"echo ${a\x00}",
		"echo `a\x00`",
		// long input crossing the 1024-byte reader buffer
		strings.Repeat("echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa \"$x\" $(y) '日本語'\n", 20),
		strings.Repeat("x", 1023) + "日本",
		strings.Repeat("x", 1022) + "日本",
		strings.Repeat("x", 1021) + "日本",
		strings.Repeat("a", 1023) + "\\\nb",
		strings.Repeat("a", 1022) + "\\\nb",
		strings.Repeat("a", 1023) + "\\\r\nb",
		strings.Repeat("a", 1022) + "\\\r\nb",
		"echo `" + strings.Repeat("a", 1016) + "\\`x\\``",
		"echo `" + strings.Repeat("a", 1017) + "\\`x\\``",
		"echo `" + strings.Repeat("a", 1018) + "\\`x\\``",
		"echo \"`" + strings.Repeat("a", 1016) + "\\\"x\\\"`\"",
		"echo \"`" + strings.Repeat("a", 1017) + "\\\"x\\\"`\"",
		strings.Repeat("a", 1023) + "\r\nb",
		strings.Repeat("a", 1022) + "\r\nb",
		strings.Repeat("a", 1023) + "@(x)",
		strings.Repeat("a", 1022) + " @(x)",
		strings.Repeat("a", 1021) + " @(x)",
		strings.Repeat("a", 1023) + " ${#x}",
		strings.Repeat("a", 1022) + " ${#x}",
		strings.Repeat("a", 1021) + " ${#x}",
		strings.Repeat("a", 1020) + " ${#x}",
		strings.Repeat("a", 1021) + " a>(x)",
		strings.Repeat("a", 1022) + " a>(x)",
		strings.Repeat("a", 1020) + " $((a))",
		strings.Repeat("a", 1021) + " $((a))",
		strings.Repeat("a", 1022) + " $((a))",
		strings.Repeat("a", 1023) + "\x00b",
		"cat <<EOF\n" + strings.Repeat("line of a heredoc body\n", 60) + "EOF\necho after",
		"cat <<-EOF\n" + strings.Repeat("\t\tline\n", 200) + "\tEOF",
		"cat <<'EOF'\n" + strings.Repeat("line $x of a quoted heredoc body\n", 40) + "EOF\necho after",
		"echo " + strings.Repeat("$(", 20) + "x" + strings.Repeat(")", 20),
		"echo " + strings.Repeat("\"$(", 12) + "x" + strings.Repeat(")\"", 12),
		"echo $((" + strings.Repeat("(", 20) + "1" + strings.Repeat(")", 20) + "))",
		strings.Repeat("\n", 300) + "echo far",
		strings.Repeat(" ", 20000) + "echo wide",
		"echo ${!prefix*x} ${!prefix@} ${!prefix*}",
		strings.Repeat("a", 20000) + " b",
	}
	cases := make([]rustShellCase, len(scripts))
	for i, s := range scripts {
		cases[i] = rustShellCase{fmt.Sprintf("edge-%03d", i), s}
	}
	return cases
}
