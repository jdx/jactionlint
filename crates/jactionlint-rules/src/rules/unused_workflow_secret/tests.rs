use super::*;
use crate::rules::triggers_test::{lint, rule_config};

#[test]
fn unused_workflow_secret() {
    let on = "on:\n  workflow_call:\n    secrets:\n      token:\n        required: true\n      other:\n";
    let job =
        |body: &str| [on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", body].concat();
    let tests: &[(&str, &str, &[usize])] = &[
        ("none used", &job(""), &[4, 6]),
        ("one used", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          T: ${{ secrets.token }}\n"].concat(), &[6]),
        ("case", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          T: ${{ secrets.TOKEN }}\n          O: ${{ secrets.Other }}\n"].concat(), &[]),
        ("index access", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          T: ${{ secrets['token'] }}\n          O: ${{ secrets['other'] }}\n"].concat(), &[]),
        ("all of them", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo '${{ toJSON(secrets) }}'\n"].concat(), &[]),
        ("passed to another workflow", &[on, "jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n    secrets:\n      t: ${{ secrets.token }}\n      o: ${{ secrets.other }}\n"].concat(), &[]),
        ("inherited by another workflow", &[on, "jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n    secrets: inherit\n"].concat(), &[]),
        ("read in a condition", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: ${{ secrets.token != '' && secrets.other != '' }}\n"].concat(), &[]),
        ("no secrets", "on:\n  workflow_call:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", &[]),
        ("not a reusable workflow", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", &[]),
        ("the same name in the inputs is not a read", &[on, "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          T: ${{ inputs.token }} ${{ vars.other }}\n"].concat(), &[4, 6]),
    ];
    for (what, src, want) in tests {
        let got: Vec<usize> = lint(&[&FACTORY], Some(rule_config(&[ID])), src).iter().map(|e| e.line).collect();
        assert_eq!(got, *want, "{what}");
    }
}
