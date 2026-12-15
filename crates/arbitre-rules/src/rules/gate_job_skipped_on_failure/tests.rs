use super::*;
use crate::rules::triggers_test::{config, lint};

#[test]
fn gate_job_skipped_on_failure() {
    let head = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    outputs:\n      v: ${{ steps.s.outputs.v }}\n    steps:\n      - id: s\n        run: echo \"v=1\" >> $GITHUB_OUTPUT\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let gate = |job: &str| [head, "  final:\n    needs: [a, b]\n    runs-on: ubuntu-latest\n", job].concat();
    let tests: &[(&str, &str, &[&str])] = &[
        ("result in a step", &gate("    steps:\n      - run: test \"${{ contains(needs.*.result, 'failure') }}\" = false\n"), &["14"]),
        ("result in env", &gate("    steps:\n      - run: echo\n        env:\n          R: ${{ needs.a.result }}\n"), &["14"]),
        ("whole needs", &gate("    steps:\n      - run: echo\n        env:\n          R: ${{ toJSON(needs) }}\n"), &["14"]),
        ("index access", &gate("    steps:\n      - run: echo\n        env:\n          R: ${{ needs['a'].result }}\n"), &["14"]),
        ("outcome", &gate("    steps:\n      - run: echo\n        env:\n          R: ${{ needs.a.outcome }}\n"), &["14"]),
        ("not equal to success", &gate("    steps:\n      - run: echo\n        if: needs.a.result != 'success'\n"), &["14"]),
        ("negated equal to success", &gate("    steps:\n      - run: echo\n        if: ${{ !(needs.a.result == 'success') }}\n"), &["14"]),
        ("equal to failure in the job condition", &[head, "  final:\n    needs: a\n    if: needs.a.result == 'failure'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"].concat(), &["16"]),
        ("a condition that expects a failure and has success() in it", &gate("    if: success() && needs.a.result == 'failure'\n    steps:\n      - run: echo\n"), &["17"]),
        ("a condition that expects anything but success", &gate("    if: needs.a.result != 'success'\n    steps:\n      - run: echo\n"), &["17"]),
        ("a condition that expects a cancellation", &gate("    if: needs.a.result == 'cancelled'\n    steps:\n      - run: echo\n"), &["17"]),
        ("step always does not run the job", &gate("    steps:\n      - run: echo\n        if: always() && needs.a.result == 'failure'\n"), &["14"]),
        ("job output of a reusable workflow call", &[head, "  call:\n    needs: a\n    uses: ./.github/workflows/x.yml\n    with:\n      ok: ${{ needs.a.result }}\n"].concat(), &["14"]),
        ("publish after success or skipped", &gate("    if: needs.a.result == 'success' && (needs.b.result == 'success' || needs.b.result == 'skipped')\n    environment: npm\n    steps:\n      - run: npm publish\n"), &[]),
        ("cleanup after not skipped", &gate("    if: success() && needs.a.result != 'skipped'\n    steps:\n      - run: echo\n"), &[]),
        ("not failed", &gate("    if: needs.a.result != 'failure'\n    steps:\n      - run: echo\n"), &[]),
        ("reusable workflow call chosen by results", &[head, "  call:\n    needs: [a, b]\n    if: needs.a.result == 'success' && (needs.b.result == 'success' || needs.b.result == 'skipped')\n    uses: ./.github/workflows/x.yml\n"].concat(), &[]),
        ("not cancelled", &gate("    if: ${{ !cancelled() }}\n    steps:\n      - run: test \"${{ contains(needs.*.result, 'failure') }}\" = false\n"), &[]),
        ("always", &gate("    if: always()\n    steps:\n      - run: echo ${{ needs.a.result }}\n"), &[]),
        ("always in an expression", &gate("    if: ${{ always() && github.event_name == 'push' }}\n    steps:\n      - run: echo ${{ needs.a.result }}\n"), &[]),
        ("failure", &gate("    if: failure()\n    steps:\n      - run: echo ${{ needs.a.result }}\n"), &[]),
        ("cancelled", &gate("    if: cancelled()\n    steps:\n      - run: echo ${{ needs.a.result }}\n"), &[]),
        ("negated failure", &gate("    if: ${{ !failure() }}\n    steps:\n      - run: echo ${{ needs.a.result }}\n"), &[]),
        ("only success is compared", &gate("    steps:\n      - run: echo\n        if: needs.a.result == 'success'\n"), &[]),
        ("success in the job condition", &[head, "  final:\n    needs: a\n    if: needs.a.result == 'success' && github.ref == 'refs/heads/main'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"].concat(), &[]),
        ("outputs only", &gate("    steps:\n      - run: echo ${{ needs.a.outputs.v }}\n"), &[]),
        ("no needs", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ needs.a.result }}\n", &[]),
        ("needed job with continue-on-error", "on: push\njobs:\n  a:\n    continue-on-error: true\n    runs-on: ubuntu-latest\n    steps:\n      - run: exit 1\n  final:\n    needs: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ needs.a.result }}\n", &[]),
        ("unparsable expression", &gate("    steps:\n      - run: echo ${{ needs.a.result == }}\n"), &[]),
    ];
    for (what, src, want) in tests {
        let errs = lint(&[&FACTORY], Some(config("rules:\n  gate-job-skipped-on-failure: error\n")), src);
        let mut got: Vec<String> = errs.iter().map(|e| e.line.to_string()).collect();
        got.sort();
        assert_eq!(got, *want, "{what}");
    }
}
