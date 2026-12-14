package jactionlint

import (
	"runtime"
	"testing"

	"github.com/google/go-cmp/cmp"
)

func TestObfuscatedUsesPath(t *testing.T) {
	tests := []struct {
		uses  string
		clean string // empty: not obfuscated, "!": obfuscated without a plain form
	}{
		{"actions/checkout@v4", ""},
		{"actions/checkout/sub@v4", ""},
		{"actions/checkout/sub/@v4", ""},
		{"actions/checkout/./sub@v4", "actions/checkout/sub"},
		{"actions/checkout/a//b@v4", "actions/checkout/a/b"},
		{"actions/checkout/a/../b@v4", "actions/checkout/b"},
		{"actions/checkout/../b@v4", "!"},
		{"actions/checkout/a/./../b/.@v4", "actions/checkout/b"},
		{"./", ""},
		{"./.github/actions/x", ""},
		{"./.github/actions/x/", ""},
		{"./.github/./actions/x", "./.github/actions/x"},
		{"./a/../b", "./b"},
		{"./a//b", "./a/b"},
		{"./../other-checkout/x", ""},
		{"./../../x", ""},
		{"./a/../../x", "./../x"},
		{"$/x/./y", "$/x/y"},
		{"docker://alpine:3", ""},
		{"actions/${{ matrix.x }}/./y@v4", ""},
		{"actions//checkout@v4", ""}, // invalid: reported by the action rule
	}
	for _, tc := range tests {
		t.Run(tc.uses, func(t *testing.T) {
			path, clean, ok := obfuscatedUsesPath(tc.uses)
			switch {
			case tc.clean == "" && ok:
				t.Errorf("unexpectedly obfuscated: %q -> %q", path, clean)
			case tc.clean == "!" && (!ok || clean != ""):
				t.Errorf("want obfuscated without a plain form but got %q, %v", clean, ok)
			case tc.clean != "" && tc.clean != "!" && (!ok || clean != tc.clean):
				t.Errorf("want %q but got %q, %v", tc.clean, clean, ok)
			}
		})
	}
}

func TestObfuscationUsesFix(t *testing.T) {
	cfg := mustParseConfig(t, "rules:\n  obfuscation: warn\n")
	src := "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/a/../b@v4\n      - uses: \"./.github/./actions/x\"\n"
	errs := lintWithConfig(t, cfg, src)
	if len(errs) != 2 {
		t.Fatalf("want two errors but got %v", errs)
	}
	if out, n := applyFixes([]byte(src), errs, FixModeSafe); n != 0 || string(out) != src {
		t.Errorf("the fix is unsafe so it must not be applied by default")
	}
	got, rest := fixAll(t, cfg, src, FixModeUnsafe)
	want := "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/b@v4\n      - uses: \"./.github/actions/x\"\n"
	if diff := cmp.Diff(want, got); diff != "" {
		t.Errorf("(-want +got): %s", diff)
	}
	for _, e := range rest {
		if e.ID == "obfuscation" {
			t.Errorf("still reported: %v", e)
		}
	}
}

func TestFormatOfLiterals(t *testing.T) {
	tests := []struct {
		expr string
		want string
		ok   bool
	}{
		{"format('{0}/{1}', 'a', 'b')", "a/b", true},
		{"format('{1}{0}', 'a', 'b')", "ba", true},
		{"format('{{0}} {0}', 1)", "{0} 1", true},
		{"format('{0} {1} {2}', true, null, 'x')", "true  x", true},
		{"format('plain')", "plain", true},
		{"format('{0}', github.sha)", "", false},
		{"format('{2}', 'a')", "", false},
		{"format('{0', 'a')", "", false},
		{"format('}', 'a')", "", false},
		{"format('{0}', 1.5)", "", false},
	}
	for _, tc := range tests {
		t.Run(tc.expr, func(t *testing.T) {
			n, err := NewExprParser().Parse(NewExprLexer(tc.expr + "}}"))
			if err != nil {
				t.Fatal(err)
			}
			got, ok := formatOfLiterals(n.(*FuncCallNode).Args)
			if ok != tc.ok || got != tc.want {
				t.Errorf("want %q, %v but got %q, %v", tc.want, tc.ok, got, ok)
			}
		})
	}
}

func TestObfuscationOfExpressions(t *testing.T) {
	cfg := mustParseConfig(t, "rules:\n  obfuscation: warn\n")
	tests := []struct {
		expr string
		want int
	}{
		{"format('{0}', 'a')", 1},
		{"'literal'", 1},
		// the only way to write the characters that start an expression
		{"'${{'", 0},
		{"'${{ github.sha }}'", 0},
		{"format('{0}{1}', '$', '{{ github.sha }}')", 0},
		{"format('${{{{ {0} }}}}', 'github.sha')", 0},
		{"'x' && '${{'", 0},
		{"toJSON('${{ a }}')", 0},
		{"'$'", 0},
		{"'${'", 0},
		// the value of a constant decides, not the strings that are written in it
		{"true && '$'", 0},
		{"true && '${'", 0},
		{"'x' && '$'", 0},
		{"'' || '$'", 0},
		{"1 == 1 && '$'", 0},
		{"format('{0}{1}', format('{0}', '$'), '{{ a }}')", 0},
		{"format('{0}', true && '$')", 0},
		{"true && format('{0}{1}', '$', '{')", 0},
		{"join(fromJSON('[\"$\"]'))", 0},
		{"'$' && 'x'", 1},
		{"false && '${{'", 1},
		{"'a' || '$'", 1},
		{"1 == 1 && 'x'", 1},
		{"'$x'", 1},
		{"'{{'", 1},
		{"format('{0}', '$a')", 1},
		// a constant part is replaced by a literal inside the expression, where the characters are harmless
		{"github.x || toJSON('${{')", 1},
		{"1 == 1", 1},
		{"fromJSON(toJSON('[1]'))", 1},
		{"fromJSON(toJSON(github.event))", 0},
		{"vars[github.job]", 1},
		{"vars[format('X_{0}', github.job)]", 1},
		{"github['sha']", 0},
		{"github.event.commits[0]", 0},
		{"format('{0}', github.sha)", 0},
		{"github.sha", 0},
		// a constant part of an expression that is not constant as a whole
		{"fromJSON(format('{{\"group\":{0},\"labels\":{1}}}', toJSON(vars.GROUP), toJSON('ubuntu-24.04')))", 1},
		{"github.x || 'true' && 'false'", 1},
		{"github.ref == 'refs/heads/main' && startsWith('release/1', 'release/')", 1},
		{"vars.A || !true", 1},
		{"toJSON('a') == toJSON('b') && github.x", 1},
		{"fromJSON(toJSON('[1]')) && github.x", 1},
		{"github.ref == 'refs/heads/main' && 'a' || 'b'", 0},
		{"github.x || 'fallback'", 0},
		{"fromJSON('[\"a\",\"b\"]')", 0},
		{"fromJSON(vars.MATRIX || '[\"a\"]')", 0},
		{"toJSON(github.event)", 0},
		{"contains(github.ref, 'x') || contains(fromJSON('[\"a\"]'), 'a')", 0},
	}
	for _, tc := range tests {
		t.Run(tc.expr, func(t *testing.T) {
			src := "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    env:\n      X: ${{ " + tc.expr + " }}\n    steps:\n      - run: echo\n"
			n := 0
			for _, e := range lintWithConfig(t, cfg, src) {
				if e.ID == "obfuscation" {
					n++
				}
			}
			if n != tc.want {
				t.Errorf("want %d findings but got %d", tc.want, n)
			}
		})
	}
}

// The constant conditions of if: belong to constant-condition.
func TestObfuscationLeavesConstantIfToConstantCondition(t *testing.T) {
	cfg := mustParseConfig(t, "rules:\n  obfuscation: warn\n")
	for _, cond := range []string{"format('{0}', 'a')", "${{ format('{0}', 'a') }}"} {
		src := "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: " + cond + "\n"
		if got := errsWithID(lintWithConfig(t, cfg, src), "obfuscation"); len(got) != 0 {
			t.Errorf("%s: want no obfuscation finding but got %v", cond, got)
		}
	}
	// a constant part of a condition that is not constant as a whole is not reported by constant-condition
	for cond, want := range map[string]int{
		"'shadow' == 'execute' && github.event_name == 'push'":     1,
		"${{ 'shadow' == 'execute' && github.event_name != 'x' }}": 1,
		"github.event_name == 'push' || 'a' == 'b'":                1,
		"github.event_name == 'push' && !cancelled()":              0,
		"github.ref_name == 'main'":                                0,
	} {
		src := "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: \"" + cond + "\"\n"
		if got := errsWithID(lintWithConfig(t, cfg, src), "obfuscation"); len(got) != want {
			t.Errorf("%s: want %d obfuscation findings but got %v", cond, want, got)
		}
	}
}

// Each format('{0}{0}', ...) doubles its argument, so the values of nested calls are not computed past a size.
func TestObfuscationOfNestedFormatIsBounded(t *testing.T) {
	expr := "'x'"
	for range 24 {
		expr = "format('{0}{0}', " + expr + ")"
	}
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	e, err := NewExprParser().Parse(NewExprLexer(expr + "}}"))
	if err != nil {
		t.Fatal(err)
	}
	constantOpensExpression(e)
	runtime.ReadMemStats(&after)
	if n := after.TotalAlloc - before.TotalAlloc; n > 4<<20 {
		t.Errorf("allocated %d bytes for an expression of %d bytes", n, len(expr))
	}
}
