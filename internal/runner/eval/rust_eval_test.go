package eval

import (
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

// The evaluator of the Rust port (crates/jactionlint-expr/src/eval, docs/rust-port.md) must give the values and the
// errors of this one. TestRustEvalCorpus evaluates a corpus in a fixed context and writes the results to the fixture
// of the crate when JACTIONLINT_UPDATE_RUST_EVAL=1, and checks the fixture otherwise. The Rust test
// tests/eval_differential.rs evaluates the same corpus and compares.
//
// The corpus is every ${{ }} of the workflows in testdata and internal/runner/testdata, evaluated as an expression
// and as a condition, and the hand-written cases of rustEvalEdgeCases and rustEvalTemplates.
var rustEvalFixture = filepath.Join("..", "..", "..", "crates", "jactionlint-expr", "tests", "data", "eval_corpus.txt")

// rustEvalContext is the context of every case: the contexts of testEnv and more, as JSON, which the fixture holds too.
const rustEvalContext = `{
  "github": {
    "event_name": "push", "ref": "refs/heads/Main", "actor": "Octocat", "sha": "0123abcd", "repository": "jdx/jactionlint",
    "ref_name": "Main", "head_ref": "", "base_ref": "", "run_number": "7", "run_attempt": 1, "token": "***",
    "workspace": "/work", "server_url": "https://github.com", "repository_owner": "jdx",
    "event": {
      "commits": [{"message": "first", "id": "a1"}, {"message": "second", "id": "b2"}, {"id": "c3"}],
      "labels": {"b": "bug", "a": "area"},
      "head_commit": {"message": "fix: <b> & \"quotes\"\nsecond line", "author": {"name": "Mona", "email": "m@x.y"}},
      "pull_request": {"number": 42, "title": "Add ${{ x }}", "draft": false, "head": {"ref": "feature", "sha": "f00"},
        "labels": [{"name": "bug"}, {"name": "Area/CI"}], "merged": null},
      "inputs": {"debug": "true", "level": 3, "list": "[\"a\",\"b\"]"},
      "issue": {"number": 7, "title": "It's broken", "body": ""},
      "release": {"tag_name": "v1.2.3", "prerelease": true},
      "forced": false, "size": 0, "ratio": 0.5, "big": 1e21, "tiny": 1e-7, "neg": -3
    }
  },
  "env": {"MODE": "fast", "EMPTY": "", "NUM": "12", "Mixed_Case": "yes", "SPACE": " 1 ", "HEX": "0x10"},
  "matrix": {"os": "ubuntu", "node": 20, "cfg": {"go": "1.23"}, "list": ["x", "y", 3], "empty": [], "obj": {},
    "include": [{"os": "linux", "arch": "amd64"}, {"os": "mac", "arch": "arm64"}], "flag": true, "zero": 0, "version": "3.10"},
  "needs": {
    "build": {"result": "success", "outputs": {"matrix": "{\"include\":[{\"os\":\"linux\"}]}", "list": "[1, 2, 3]", "flag": "true", "num": "1.50"}},
    "test": {"result": "failure", "outputs": {}}
  },
  "steps": {"meta": {"outputs": {"tags": "a,b", "json": "{\"a\": [1, 2]}", "version": "1.0"}, "outcome": "success", "conclusion": "success"},
    "skip": {"outputs": {}, "outcome": "skipped", "conclusion": "skipped"}},
  "inputs": {"name": "World", "count": 2, "enabled": true, "empty": "", "ref": "refs/tags/v1"},
  "vars": {"NAME": "value", "REGION": "eu"},
  "secrets": {"GITHUB_TOKEN": "***", "TOKEN": "s3cr3t"},
  "runner": {"os": "Linux", "arch": "X64", "temp": "/tmp/runner", "debug": "1"},
  "job": {"status": "success", "container": {"id": ""}, "services": {}},
  "strategy": {"fail-fast": true, "job-index": 0, "job-total": 2, "max-parallel": 2}
}`

func rustEvalEnv(t *testing.T) *Env {
	t.Helper()
	v, err := (&Env{}).Eval("fromJSON('" + strings.ReplaceAll(rustEvalContext, "'", "''") + "')")
	if err != nil {
		t.Fatal(err)
	}
	return &Env{
		Contexts: v.(map[string]any),
		HashFiles: func(p []string) (string, error) {
			for _, s := range p {
				if s == "missing" {
					return "", fmt.Errorf("no file matches %q", s)
				}
			}
			return "h:" + strings.Join(p, ","), nil
		},
	}
}

// rustEvalEdgeCases are expressions about coercion, number formatting, JSON and the functions.
var rustEvalEdgeCases = []string{
	// literals and number formatting
	`0`, `-0`, `1`, `-1`, `0.1`, `1.0`, `1.50`, `3.10`, `1e2`, `1E2`, `1e+2`, `1e-2`, `0x10`, `0xFF`, `0o17`, `0b1`,
	`9007199254740993`, `123456789012345678`, `18446744073709551616`, `1e15`, `1e14`, `999999999999999`,
	`1234567890123456.7`, `0.00001`, `0.000001`, `0.0000123`, `1e-5`, `9.999e-6`, `1e-7`, `1.5e-7`, `1e21`, `1e20`,
	`1.7976931348623157e308`, `5e-324`, `2.2250738585072014e-308`, `0.1e1`, `100000`, `1e6`, `123.456`,
	`1000000000000000.25`, `0.30000000000000004`, `1e400`, `.5`, `5.`, `1_000`, `- 1`, `--1`, `+1`,
	"format('{0}', 1e15)", "format('{0}', 1e14)", "format('{0}', 0.00001)", "format('{0}', 0.000001)",
	"format('{0}', 1e-7)", "format('{0}', 1.5e-7)", "format('{0}', 123456789012345678)", "format('{0}', -0)",
	"format('{0}', 5e-324)", "format('{0}', 1.7976931348623157e308)", "format('{0}', 1e100)", "format('{0}', 1e-100)",
	"format('{0}', 1234567890123456.7)", "format('{0}', 0.30000000000000004)", "format('{0}', fromJSON('1e400'))",
	"format('{0}', fromJSON('-1e400'))", "format('{0}', 'x' == 1)", "format('{0}', 1000000000000000.25)",
	"toJSON(1e15)", "toJSON(1e21)", "toJSON(1e20)", "toJSON(1e-6)", "toJSON(1e-7)", "toJSON(1.5e-7)", "toJSON(-0)",
	"toJSON(fromJSON('-0'))", "toJSON(5e-324)", "toJSON(1.7976931348623157e308)", "toJSON(1e100)", "toJSON(1e-100)",
	"toJSON(fromJSON('1e400'))", "toJSON(0.1)", "toJSON(123456789.125)", "toJSON(1000000000000000.25)",
	// strings to numbers
	"' 0x1F ' == 31", "'0o17' == 15", "'1e3' == 1000", "'.5' == 0.5", "'5.' == 5", "'+-1' == -1", "'-+1' == -1",
	"'Infinity' > 1e308", "'-Infinity' < -1e308", "'+Infinity' == fromJSON('1e400')", "'infinity' == 0", "'inf' == 0",
	"'1_000' == 1000", "'0b101' == 5", "'\t12\n' == 12", "'١' == 1", "' 12' == 12", "'\u00a012\u3000' == 12",
	"'0x' == 0", "'0X1f' == 31", "'-0x10' == -16", "'+0x10' == 16", "'0x-1' == -1", "'0x+1' == 1", "'0x_1' == 1",
	"'0xffffffffffffffff' == 18446744073709551615", "'0x10000000000000000' == 0", "'0o8' == 8", "'1e400' > 1",
	"'1e-400' == 0", "'.' == 0", "'' == 0", "'e' == 0", "'1e' == 1", "'NaN' == 'NaN'", "'1,5' == 1", "'1 2' == 1",
	"'0x1p3' == 8", "'1.5.5' == 1", "'+' == 0", "'-' == 0", "' ' == 0", "'0' == false", "'1' == true", "'2' == true",
	"'true' == true", "true == 'true'", "'false' == false", "'' == false", "'abc' == 'ABC'", "'ß' == 'SS'",
	"'ǅ' == 'ǆ'", "'K' == 'k'", "'ı' == 'I'", "'σ' == 'ς'", "'Σ' == 'ς'",
	// truthiness and logic
	"!'0'", "!'false'", "!fromJSON('[]')", "!fromJSON('{}')", "!fromJSON('0')", "!-0", "!fromJSON('-0')",
	"!(1 < 'x')", "!matrix.empty", "!matrix.obj", "!'x' == 1", "null && 1", "0 || null", "'' || fromJSON('[]')",
	"matrix.zero || 'default'", "matrix.flag && matrix.os", "1 && 2 && 3", "0 || '' || null", "!!matrix.list",
	"github.event.forced || github.event.size || 'none'",
	// comparison
	"'a' < 'b'", "'B' < 'a'", "'b' < 'A'", "'ß' < 'z'", "'é' > 'E'", "'é' > 'z'", "'a' <= 'A'", "'a' >= 'A'",
	"'10' < '9'", "'10' < 9", "10 < '9'", "null < 'a'", "null <= null", "null < null", "true < 2", "false < true",
	"'abc' < 'abd'", "'' < 'a'", "fromJSON('[]') < 1", "1 < fromJSON('1e400')", "'x' < 'x'", "'İ' < 'i'",
	"null == null", "null == false", "null != 0", "fromJSON('[]') == 0", "fromJSON('[]') == ''",
	"matrix.list == 'x'", "matrix.empty == matrix.empty", "matrix.empty == fromJSON('[]')", "matrix.obj == matrix.obj",
	"matrix.obj == fromJSON('{}')", "fromJSON('{}') == fromJSON('{}')", "fromJSON('[]') == fromJSON('[]')",
	"fromJSON('[1]') == fromJSON('[1]')", "matrix.list.* == matrix.list.*", "nothing.* == nothing.*",
	"fromJSON('[]').* == fromJSON('[]')", "fromJSON('[]').* == fromJSON('[]').*", "matrix.empty.* == matrix.obj.*",
	"matrix.obj.* == matrix.empty", "matrix.list[0] == 'X'", "matrix.node == 20.0", "matrix.node == '2e1'",
	"matrix.version == 3.1", "matrix.version == '3.1'", "1 == 1.0", "0.1 == '0.1'", "-0 == 0", "fromJSON('-0') == 0",
	"fromJSON('1e400') == fromJSON('1e400')", "'NaN' != 'nan'", "'x' != 1",
	// index access
	"matrix.list[1.5]", "matrix.list[-1]", "matrix.list[true]", "matrix.list['1.0']", "matrix.list[' 1 ']",
	"matrix.list[1e0]", "matrix.list[null]", "matrix.list['0x1']", "matrix.list[-0]", "matrix.list[3]",
	"matrix.list['']", "matrix.cfg['GO']", "matrix.cfg[0]", "'abc'[0]", "github['EVENT_NAME']", "matrix['include'][1]['ARCH']",
	"matrix.include[0].os", "matrix.include['0'].os", "env.mode", "env.MIXED_CASE", "env['mixed_case']",
	"MATRIX.OS", "Matrix['OS']", "github.event.inputs.level", "inputs.count", "fromJSON('[1,2,3]')[2]",
	"fromJSON('{\"a\":{\"b\":[1,{\"c\":true}]}}').a.b[1].c", "fromJSON('{\"A\":1,\"a\":2}').a",
	"fromJSON('{\"A\":1,\"a\":2}').A", "fromJSON('{\"B\":1}').b", "fromJSON('{\"a\":1}')['A']",
	// filters
	"github.event.commits.*.id", "github.event.commits.*", "github.event.commits.*.*", "github.event.labels.*.x",
	"github.event.commits.*[0]", "github.event.commits.*['id']", "matrix.*", "matrix.list.*", "matrix.empty.*",
	"matrix.obj.*", "fromJSON('[[1,2],[3]]').*[0]", "fromJSON('[[1,2],[3]]').*.*", "fromJSON('[[1,2],[3]]').*.*[1]",
	"x.*", "x.*.y", "toJSON(x.*)", "toJSON(github.event.commits.*.message)", "contains(github.event.commits.*.id, 'B2')",
	"github.event.pull_request.labels.*.name", "contains(github.event.pull_request.labels.*.name, 'area/ci')",
	"join(github.event.pull_request.labels.*.name)", "github.event.commits.*.message[0]", "matrix.include.*.os",
	"fromJSON('[{\"a\":null},{\"b\":1},{\"a\":2}]').*.a", "fromJSON('[[null],[1]]').*[0]", "'abc'.*",
	"github.event.labels.*[0]", "needs.*.result", "steps.*.outcome", "toJSON(needs.*.outputs)",
	"fromJSON('[1e400]').*", "fromJSON('[{\"a\":[1e400]}]').*", "fromJSON('{\"a\":1e400}').*", "toJSON(fromJSON('[1e400]').*)",
	"fromJSON('[1e400, 2]').*[0]", "fromJSON('[[1e400], 2]').*[0]", "fromJSON('[{\"a\":-1e400}]').*.a", "!fromJSON('[]').*",
	// functions
	"contains(1.5, '1.5')", "contains(true, 'RU')", "contains(null, '')", "contains('', '')", "contains('abc', null)",
	"contains(matrix.list, '3')", "contains(matrix.list, 'X')", "contains(matrix.list, matrix.list)",
	"contains(matrix.include, matrix.include[0])", "contains(matrix.cfg, 'go')", "contains('ŞEKER', 'şeker')",
	"contains('İstanbul', 'i̇st')", "contains(fromJSON('[null]'), null)", "contains(fromJSON('[null]'), 0)",
	"startsWith(1.50, 1.5)", "endsWith(true, 'UE')", "startsWith('', '')", "startsWith(null, null)",
	"endsWith(matrix.list, ']')", "startsWith(matrix.cfg, '{')", "startswith('Abc', 'a')", "ENDSWITH('Abc', 'C')",
	"join(fromJSON('[1,null,true,[1]]'), '-')", "join(matrix.cfg)", "join(null)", "join(1, 2)", "join(matrix.list, null)",
	"join(matrix.list, 1.0)", "join(matrix.empty, ',')", "join(fromJSON('[\"a\"]'), ', ')", "join('a', matrix.list)",
	"format('{0} {1} {2} {3} {4} {5} {6} {7} {8} {9} {10}', 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 'ten')",
	"format('{0')", "format('{-1}', 1)", "format('{+0}', 1)", "format('{00}', 1)", "format('{ 0}', 1)",
	"format('{0}}', 1)", "format('}}{{')", "format('')", "format(1)", "format(null)", "format('{0}', fromJSON('[1]'))",
	"format('{0}', matrix.cfg)", "format('{0}{1}', 'a')", "format('{1}', 'a', 'b')", "format('{99999999999999999999}', 1)",
	"format('{0}', 'é{1}', 'x')", "format('é{0}ü', 'ö')", "format('{{0}}', 1)", "format('{{{0}}}', 1)", "format('{}', 1)",
	"format('{0}{', 1)", "format('a}b')", "format(matrix.list)", "format('{0}', fromJSON('0.1'))", "FORMAT('{0}', 1)",
	"toJSON('<&>')", "toJSON('\u2028\u2029')", "toJSON('\b\f\n\r\t\x00\x1f\x7f')", "toJSON('é😀/\\\"')",
	"toJSON(matrix)", "toJSON(github.event)", "toJSON(true)", "toJSON(matrix.empty)", "toJSON(matrix.obj)",
	"toJSON(fromJSON('{\"b\":1,\"a\":{\"d\":[],\"c\":{}}}'))", "toJSON(fromJSON('{\"é\":1,\"Z\":2,\"a\":3,\"_\":4}'))",
	"toJSON(1, 2)", "tojson(null)", "fromJSON(toJSON(matrix)) == matrix", "fromJSON(toJSON(matrix)).cfg.go",
	"fromJSON('  1  ')", "fromJSON('1 ]')", "fromJSON('1 }')", "fromJSON('{\"a\":1}}')", "fromJSON('[1,]')",
	"fromJSON('01')", "fromJSON('-01')", "fromJSON('1.5.5')", "fromJSON('truex')", "fromJSON('nullx')", "fromJSON('1x')",
	"fromJSON('\"\\ud800\"')", "fromJSON('\"\\ud83d\\ude00\"')", "fromJSON('{\"a\":1,\"a\":2}')",
	"fromJSON('\"\\u00e9\"')", "fromJSON(' ')", "fromJSON('\u00a0')", "fromJSON('\u00a01')", "fromJSON('1e400')",
	"fromJSON('[1e400]')", "fromJSON('1e-400')", "fromJSON('{\"b\":1,\"a\":2}')", "fromJSON('nul')", "fromJSON('tx')",
	"fromJSON('[tx]')", "fromJSON('\"abc')", "fromJSON('[')", "fromJSON('{')", "fromJSON('{\"a\" 1}')", "fromJSON('{,}')",
	"fromJSON('[,]')", "fromJSON('\v1')", "fromJSON('\"a\x01\"')", "fromJSON('\"\\x\"')", "fromJSON('\"\\u12\"')",
	"fromJSON('\"\\u12g4\"')", "fromJSON('[-]')", "fromJSON('-')", "fromJSON('1.')", "fromJSON('1e')", "fromJSON(',')",
	"fromJSON(':')", "fromJSON('[1 2]')", "fromJSON('{\"a\":1 \"b\"}')", "fromJSON('{\"a\":}')", "fromJSON('{1:2}')",
	"fromJSON('[1}')", "fromJSON('é')", "fromJSON('nulx')", "fromJSON('-a')", "fromJSON('{\"X\":12x}')",
	"fromJSON('[] []')", "fromJSON('{}{')", "fromJSON('1 /')", "fromJSON('1,')", "fromJSON(' 1 , 2')",
	"fromJSON(null)", "fromJSON(1)", "fromJSON(true)", "fromJSON(matrix.list)", "fromJSON(1e21)", "fromJSON(0.000001)",
	"fromJSON(needs.build.outputs.list)[1]", "fromJSON(needs.build.outputs.flag)", "fromJSON(needs.build.outputs.num)",
	"fromJSON(steps.meta.outputs.json).a", "fromJSON(github.event.inputs.list)", "fromJSON(github.event.inputs.debug)",
	"fromJSON('[' + ']')", "fromJSON()", "fromJSON('1', '2')",
	"hashFiles('**/go.sum')", "hashFiles('a', 'b', 'c')", "hashFiles('missing')", "hashFiles(1, null, true)",
	"hashFiles()", "HASHFILES('x')",
	"success()", "failure()", "always()", "cancelled()", "Always()", "success(1)", "always(null)",
	"nope()", "Nope(1)", "contains('a')", "Contains('a')", "startsWith()", "endsWith('a', 'b', 'c')", "join()",
	"toJSON()", "format()", "nope(fromJSON('x'))", "contains(fromJSON('['), 'a')",
	// syntax errors
	"", " ", "1 +", "a.", "a[", "a[0", "'unterminated", "fromjson", "1 == == 2", "(1", "1)", "!", "a..b", "a.*b",
	"1 2", "a b", "[1]", "{}", "a.0", "a['b'", "f(,)", "f(1,)", "&&", "a & b", "a | b", "a = b", "a === b", "$x",
	"a.b-c", "a-b", "github.event.pull_request.head.ref == 'x' &&", "0x", "0xg", "1e", "1.e5", "'a' 'b'", "\"x\"",
}

// rustEvalTemplates are strings with ${{ }} placeholders for Interpolate, Value, Condition and the context functions.
var rustEvalTemplates = []string{
	"${{ 1 }}", "  ${{ 1 }}  ", "a ${{ 1 }} b", "${{ 'a' }}${{ 'b' }}", "${{", "${{ '}}' }}", "${{ 'a''}}' }}",
	"$${{ 1 }}", "${{ fromJSON('[1]') }}", " ${{ matrix.list }} ", "${{}}", "${{ x }} ${{ y", "plain", "", " ",
	"${{ github.event_name == 'push' }}", "${{ false }} x", "${{ false }}", "${{ 0 }}", "${{ '' }}", "${{ null }}",
	"${{ 'false' }}", "x ${{ '' }}", " ${{ false }} ", "${{ failure() }}", "${{ always() && false }}",
	"success() || failure()", "always()", "cancelled() || true", "'false'", "'0'", "0", "null", "!cancelled()",
	"${{ !cancelled() }}", "${{ matrix.os }}-${{ matrix.node }}-${{ matrix.cfg.go }}", "${{ matrix.cfg }}",
	"${{ 1 }} ${{ nope() }}", "${{ nope() }}", "${{ 1 + }}", "${{ secrets.TOKEN }} ${{ secrets['GITHUB_TOKEN'] }}",
	"${{ vars.name }}${{ VARS.Region }}", "${{ steps.meta.outputs.tags }}", "${{ inputs.name }}", "${{ unknown.x }}",
	"${{ env.NUM }}${{ env.SPACE }}", "${{ toJSON(github.event.inputs) }}", "\t${{ matrix.zero }}\n", "${{ '${{' }}",
	"${{ 'it''s' }} ${{ format('{0}', '}}') }}", "${{ github.event.pull_request.title }}", "${{ 1 }}}", "${{ 1 }}}}",
	"${{ matrix.flag }}", "${{matrix.flag}}", "${{ hashFiles('**/x') }}", "${{ hashFiles('missing') }}",
	"github.event_name == 'push' && ${{ true }}", "${{ github.event_name }} == 'push'",
}

// rustEvalCorpus is every ${{ }} expression of the workflows in testdata and internal/runner/testdata, without
// duplicates and in byte order.
func rustEvalCorpus(t *testing.T) []string {
	t.Helper()
	seen := map[string]bool{}
	for _, root := range []string{filepath.Join("..", "..", "..", "testdata"), filepath.Join("..", "testdata")} {
		err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
			if err != nil {
				return err
			}
			if d.IsDir() || (!strings.HasSuffix(path, ".yaml") && !strings.HasSuffix(path, ".yml")) {
				return nil
			}
			b, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			s := string(b)
			for {
				i := strings.Index(s, "${{")
				if i < 0 {
					break
				}
				segs, err := split(s[i:])
				if err != nil || len(segs) == 0 || !segs[0].expr {
					s = s[i+3:]
					continue
				}
				seen[segs[0].text] = true
				s = s[i+3+len(segs[0].text)+2:]
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	out := make([]string, 0, len(seen))
	for s := range seen {
		out = append(out, s)
	}
	sort.Strings(out)
	return out
}

// rustEvalResult renders a value and its string form, or an error, on one line.
func rustEvalResult(v any, err error) string {
	if err != nil {
		return "error " + strconv.Quote(err.Error())
	}
	return strconv.Quote(ToJSON(v)) + " " + strconv.Quote(ToString(v)) + " " + strconv.FormatBool(Truthy(v))
}

// rustEvalFixtureText renders the cases: the context, then "=== expr|template <length in bytes>", the text, and
// the results of the case.
func rustEvalFixtureText(t *testing.T) (string, int) {
	env := rustEvalEnv(t)
	var b strings.Builder
	fmt.Fprintf(&b, "context %d\n%s\n", len(rustEvalContext), rustEvalContext)
	cases := 0
	exprs := append(append([]string{}, rustEvalEdgeCases...), rustEvalCorpus(t)...)
	for _, e := range exprs {
		cases++
		fmt.Fprintf(&b, "=== expr %d\n%s\n", len(e), e)
		v, err := env.Eval(e)
		fmt.Fprintf(&b, "eval %s\n", rustEvalResult(v, err))
		c, err := env.Condition(e)
		fmt.Fprintf(&b, "cond %s\n", rustEvalResult(c, err))
	}
	for _, s := range rustEvalTemplates {
		cases++
		fmt.Fprintf(&b, "=== template %d\n%s\n", len(s), s)
		i, err := env.Interpolate(s)
		fmt.Fprintf(&b, "interpolate %s\n", rustEvalResult(i, err))
		v, err := env.Value(s)
		fmt.Fprintf(&b, "value %s\n", rustEvalResult(v, err))
		c, err := env.Condition(s)
		fmt.Fprintf(&b, "cond %s\n", rustEvalResult(c, err))
		names, err := StringContexts(s)
		if err != nil {
			fmt.Fprintf(&b, "contexts error %s\n", strconv.Quote(err.Error()))
		} else {
			fmt.Fprintf(&b, "contexts %s\n", strconv.Quote(strings.Join(names, ",")))
		}
		fmt.Fprintf(&b, "refs %s\n", strconv.Quote(strings.Join(Refs(s, "secrets"), ",")))
		fmt.Fprintf(&b, "caneval %v\n", env.CanEval(s))
	}
	return b.String(), cases
}

func TestRustEvalCorpus(t *testing.T) {
	want, cases := rustEvalFixtureText(t)
	if os.Getenv("JACTIONLINT_UPDATE_RUST_EVAL") == "1" {
		if err := os.WriteFile(rustEvalFixture, []byte(want), 0o644); err != nil {
			t.Fatal(err)
		}
		t.Logf("wrote %d cases to %s", cases, rustEvalFixture)
		return
	}
	have, err := os.ReadFile(rustEvalFixture)
	if err != nil {
		t.Fatal(err)
	}
	if string(have) != want {
		t.Errorf("%s is not what the evaluator makes of its cases; run JACTIONLINT_UPDATE_RUST_EVAL=1 go test -run TestRustEvalCorpus ./internal/runner/eval", rustEvalFixture)
	}
}
