//! The tests of rule_use_trusted_publishing_pedantic_test.go and rule_use_trusted_publishing_scope_test.go.

use super::*;
use crate::rules::taint::tests::{count, lint, lint_in};

/// `TestUseTrustedPublishingPedantic`: the pedantic findings of use-trusted-publishing: what a job that publishes
/// with the OIDC token also does. The counts are of the findings about the build, the environment and the
/// attestations.
#[test]
fn use_trusted_publishing_pedantic() {
    let config = "profile: default\nrules:\n  use-trusted-publishing:\n    pedantic: true\n";
    let tests: &[(&str, &str, usize, usize, usize)] = &[
        (
            "checkout and build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: python -m build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "checkout and pip install",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install -r requirements.txt\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "checkout and npm ci",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "checkout and make",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: make dist\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "checkout and uv build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: uv build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "checkout and poetry build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: poetry build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "checkout and cargo build before publish",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: cargo build\n      - run: cargo publish\n",
            0,
            0,
            0,
        ),
        (
            "build in the script of the publish",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci && npm run build && npm publish\n",
            1,
            0,
            0,
        ),
        (
            "build action",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - uses: PyO3/maturin-action@v1\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "setup-ruby with a cache",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - uses: ruby/setup-ruby@v1\n        with:\n          bundler-cache: true\n      - run: gem build x.gemspec\n      - run: gem push x.gem\n",
            1,
            0,
            0,
        ),
        (
            "no checkout",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - run: python -m build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "checkout only",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "download and publish",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/download-artifact@fa0a91b85d4f404e444e00e005971372dc801d16 # v4.1.8\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "installing the publisher",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine\n      - run: twine upload dist/*\n",
            0,
            0,
            0,
        ),
        (
            "upgrading npm",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm install -g npm@latest\n      - run: npm publish ./pkg.tgz\n",
            0,
            0,
            0,
        ),
        (
            "build after the publish",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n      - run: npm ci\n",
            0,
            0,
            0,
        ),
        (
            "checking out after the build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - run: python -m build\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "npx",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npx semantic-release\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "rubygems release-gem builds itself",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: bundle install\n      - uses: rubygems/release-gem@v1\n",
            0,
            0,
            0,
        ),
        (
            "cargo publish builds itself",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: cargo test\n      - run: cargo publish\n",
            0,
            0,
            0,
        ),
        (
            "no id-token",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: python -m build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "a password",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: python -m build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n        with:\n          password: ${{ secrets.PYPI_TOKEN }}\n",
            0,
            0,
            0,
        ),
        (
            "a token",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}\n",
            0,
            0,
            0,
        ),
        (
            "a private registry",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish --registry https://npm.pkg.github.com\n",
            0,
            0,
            0,
        ),
        (
            "a dry run",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish --dry-run\n",
            0,
            0,
            0,
        ),
        (
            "checkout, build and publish in a parallel group",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - parallel:\n          - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n          - run: python -m build\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            1,
            0,
            0,
        ),
        (
            "publish in a parallel group",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - parallel:\n          - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            1,
            0,
        ),
        (
            "attestations off in a parallel group",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - parallel:\n          - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n            with:\n              attestations: false\n",
            0,
            0,
            1,
        ),
        (
            "twine -p",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: python -m build\n      - run: twine upload -p ${{ secrets.PYPI_TOKEN }} dist/*\n",
            0,
            0,
            0,
        ),
        (
            "twine --password",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: python -m build\n      - run: twine upload --password ${{ secrets.PYPI_TOKEN }} dist/*\n",
            0,
            0,
            0,
        ),
        (
            "cargo publish -p is a package",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: cargo publish -p mycrate\n",
            0,
            1,
            0,
        ),
        (
            "pwsh npm publish after a build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh dotnet nuget push without environment",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    permissions:\n      id-token: write\n    steps:\n      - run: dotnet nuget push pkg.nupkg\n",
            0,
            1,
            0,
        ),
        (
            "pwsh build and publish in one script",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: |\n          dotnet build -c Release\n          dotnet nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "pwsh a token",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish --token $env:T\n",
            0,
            0,
            0,
        ),
        (
            "pwsh a dry run",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish --dry-run\n",
            0,
            0,
            0,
        ),
        (
            "pwsh npm global install of npm is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm install -g npm@latest\n      - run: npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh pip install twine is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine\n      - run: twine upload dist/*\n",
            0,
            0,
            0,
        ),
        (
            "pwsh pip install of the project is a build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install -e .\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pwsh a variable is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: $env:CI = 1\n      - run: npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh build and publish on one line, ;",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci; npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh build and publish on one line, &&",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci && npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh build and publish on one line, ||",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci || npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh publish then build on one line",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm publish; npm ci\n",
            0,
            0,
            0,
        ),
        (
            "pwsh install of the tools and publish on one line",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm install -g npm@latest; npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh a token on a one-liner",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci; npm publish --token $env:T\n",
            0,
            0,
            0,
        ),
        (
            "pip install twine -r requirements.txt",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine -r requirements.txt\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pip install -r requirements.txt twine",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install --requirement requirements.txt twine\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pip install twine -e .",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine -e .\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pip install twine .",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine .\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pip install twine -c constraints.txt",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine -c constraints.txt\n      - run: twine upload dist/*\n",
            0,
            0,
            0,
        ),
        (
            "pip install twine build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine build\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pwsh pip install -r requirements.txt",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: pip install twine -r requirements.txt\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pwsh NuGet.exe restore then push",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: NuGet.exe restore\n      - run: NuGet.exe push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "pwsh MSBuild.exe then push",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: MSBuild.exe app.sln /t:Build\n      - run: dotnet nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "pwsh Dotnet.exe build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: Dotnet.exe build\n      - run: dotnet nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "pwsh msbuild.cmd",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: msbuild.cmd app.sln\n      - run: dotnet nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "pwsh npm.cmd ci",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm.cmd ci\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh npm.cmd i -g npm@11 is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm.cmd i -g npm@11\n      - run: npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh NPM install --global npm is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: NPM install --global npm\n      - run: npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh NPM.CMD install -g npm@latest; npm publish",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: NPM.CMD install -g npm@latest; npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh Npm.Cmd ci",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: Npm.Cmd ci\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh npm.cmd run build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm.cmd run build\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh Pip.exe install twine is no build",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: Pip.exe install twine\n      - run: twine upload dist/*\n",
            0,
            0,
            0,
        ),
        (
            "pwsh Pip.exe install -r requirements.txt",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: Pip.exe install -r requirements.txt\n      - run: twine upload dist/*\n",
            1,
            0,
            0,
        ),
        (
            "pwsh npm.cmd install lodash",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm.cmd install lodash\n      - run: npm publish\n",
            1,
            0,
            0,
        ),
        (
            "pwsh NuGet.exe push alone",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: NuGet.exe push pkg.nupkg\n",
            0,
            0,
            0,
        ),
        (
            "pwsh nuget restore then push",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: nuget restore\n      - run: nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "bash nuget restore then push",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: nuget restore\n      - run: nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "dotnet restore then nuget push",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: dotnet restore\n      - run: dotnet nuget push pkg.nupkg\n",
            1,
            0,
            0,
        ),
        (
            "nuget push only",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: nuget push pkg.nupkg\n",
            0,
            0,
            0,
        ),
        (
            "pwsh no checkout",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - run: npm ci\n      - run: npm publish\n",
            0,
            0,
            0,
        ),
        (
            "pwsh publish after the publish only",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: windows-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm publish\n      - run: npm ci\n",
            0,
            0,
            0,
        ),
        (
            "shell pwsh on linux",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n        shell: pwsh\n      - run: npm publish\n        shell: pwsh\n",
            1,
            0,
            0,
        ),
        (
            "no environment",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            1,
            0,
        ),
        (
            "an environment",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "an environment as an expression",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: ${{ inputs.env }}\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "environment with a name and a url",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment:\n      name: pypi\n      url: https://pypi.org/p/x\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            0,
            0,
        ),
        (
            "no environment, twine",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - run: twine upload dist/*\n",
            0,
            1,
            0,
        ),
        (
            "no environment, the build and the environment are two findings",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish\n",
            1,
            1,
            0,
        ),
        (
            "id-token from the workflow",
            "on: release\npermissions:\n  id-token: write\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n",
            0,
            1,
            0,
        ),
        (
            "a local reusable workflow call",
            "on: release\njobs:\n  publish:\n    uses: ./.github/workflows/publish.yaml\n",
            0,
            0,
            0,
        ),
        (
            "attestations off",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n        with:\n          attestations: false\n",
            0,
            0,
            1,
        ),
        (
            "attestations off, upper case",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n        with:\n          attestations: FALSE\n",
            0,
            0,
            1,
        ),
        (
            "attestations on",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n        with:\n          attestations: true\n",
            0,
            0,
            0,
        ),
        (
            "attestations as an expression",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: pypa/gh-action-pypi-publish@76f52bc884231f62b9a034ebfe128415bbaabdfc # v1.12.4\n        with:\n          attestations: ${{ inputs.attest }}\n",
            0,
            0,
            0,
        ),
        (
            "attestations off of release-gem",
            "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    environment: pypi\n    permissions:\n      id-token: write\n    steps:\n      - uses: rubygems/release-gem@v1\n        with:\n          attestations: false\n",
            0,
            0,
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, src, want_build, want_env, n) in tests {
        let errs = lint(&[&FACTORY], src, config);
        let count = |s: &str| errs.iter().filter(|e| e.message.contains(s)).count();
        let got = (
            count("also checks out the repository and runs"),
            count(r#"has no "environment:""#),
            count("not to publish attestations"),
        );
        if got != (*want_build, *want_env, *n) {
            failed.push(format!("{what}: got {got:?}, want {:?}\n{src}\n{errs:#?}", (want_build, want_env, n)));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));

    // not reported without the pedantic option
    let src = "on: release\npermissions: {}\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2\n      - run: npm ci\n      - run: npm publish\n";
    let errs = lint(&[&FACTORY], src, "profile: default\n");
    for s in ["also checks out", "no \"environment:\"", "attestations"] {
        assert!(!errs.iter().any(|e| e.message.contains(s)), "{s:?} reported under the default profile: {errs:#?}");
    }
}

/// `TestUseTrustedPublishingScopedRegistry`: a registry that is set for one scope hides a publish only when the
/// package is of that scope.
#[test]
fn use_trusted_publishing_scoped_registry() {
    const CONFIG: &str = "rules:\n  use-trusted-publishing: error\n";
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, usize);
    let tests: &[Case] = &[
        (
            "unscoped package goes to the public registry",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
        (
            "package of another scope goes to the public registry",
            &[("package.json", "{\"name\": \"@other/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
        (
            "package of the private scope",
            &[("package.json", "{\"name\": \"@acme/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "scope matches without case",
            &[("package.json", "{\"name\": \"@ACME/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "no package.json",
            &[],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "unreadable package.json",
            &[("package.json", "{")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "no name",
            &[("package.json", "{}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "folder argument",
            &[("pkg/package.json", "{\"name\": \"left-pad\"}"), ("package.json", "{\"name\": \"@acme/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish pkg\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
        (
            "tarball argument",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish x.tgz\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "workspace selection",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish -w a\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "working directory of the step",
            &[("sub/package.json", "{\"name\": \"left-pad\"}"), ("package.json", "{\"name\": \"@acme/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - working-directory: sub\n        run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
        (
            "working directory is an expression",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - working-directory: ${{ matrix.d }}\n        run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "cd before the publish",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          cd sub\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "manifest rewritten by an earlier step",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm pkg set name=@acme/x\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "unscoped registry stays private",
            &[("package.json", "{\"name\": \"left-pad\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set registry http://localhost:4873\n          npm config set @acme:registry http://localhost:4873\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            0,
        ),
        (
            "scope set to the public registry",
            &[("package.json", "{\"name\": \"@acme/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry https://registry.npmjs.org/\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
        (
            "scope reset to the public registry",
            &[("package.json", "{\"name\": \"@acme/x\"}")],
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          npm config set @acme:registry http://localhost:4873\n          npm config set @acme:registry https://registry.npmjs.org/\n          npm publish\n        env:\n          NODE_AUTH_TOKEN: ${{ secrets.T }}\n",
            1,
        ),
    ];
    let base = std::env::temp_dir().join(format!("jactionlint-utp-{}", std::process::id()));
    let mut failed = Vec::new();
    for (i, (name, pkg, src, want)) in tests.iter().enumerate() {
        let root = base.join(i.to_string());
        for (p, c) in pkg.iter() {
            let full = root.join(p);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, c).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let root = root.to_string_lossy().into_owned();
        let got = count(&lint_in("test.yaml", Some(&root), &[&FACTORY], src, CONFIG), "use-trusted-publishing");
        if got != *want {
            failed.push(format!("{name}: {got} findings, want {want}\n{src}"));
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    // no project
    let src = tests[0].2;
    assert_eq!(count(&lint_in("test.yaml", None, &[&FACTORY], src, CONFIG), "use-trusted-publishing"), 0, "no project");
}

/// The name of a package.json is read as `json.Unmarshal` into a struct reads it.
#[test]
fn package_name_like_go() {
    let cases: &[(&str, Option<&str>)] = &[
        (r#"{"name": "a"}"#, Some("a")),
        (r#"{"Name": "a"}"#, Some("a")),
        (r#"{"name": "a", "NAME": "b"}"#, Some("b")),
        (r#"{"NAME": "b", "name": "a"}"#, Some("a")),
        (r#"{"name": "a", "name": null}"#, Some("a")),
        (r#"{"name": 1}"#, None),
        (r#"{"name": 1, "name": "a"}"#, None),
        (r#"{"other": [1, {"name": 2}]}"#, Some("")),
        ("null", Some("")),
        ("[]", None),
        ("\"x\"", None),
        ("{", None),
        (r#"{"name": "a"} x"#, None),
    ];
    for (src, want) in cases {
        assert_eq!(super::package_name(src.as_bytes()).as_deref(), *want, "{src}");
    }
    assert_eq!(super::package_name(b"{\"name\": \"a\xffb\"}").as_deref(), Some("a\u{fffd}b"));
    // a `\u` escape of a lone surrogate becomes U+FFFD, as in Go's encoding/json
    let surrogates: &[(&str, Option<&str>)] = &[
        (r#"{"name": "@s/a\ud800"}"#, Some("@s/a\u{fffd}")),
        (r#"{"name": "a\uDC00b"}"#, Some("a\u{fffd}b")),
        (r#"{"name": "a\ud800\u0041"}"#, Some("a\u{fffd}A")),
        (r#"{"name": "a\ud800\ud83d\ude00"}"#, Some("a\u{fffd}\u{1f600}")),
        (r#"{"name": "\ud83d\ude00"}"#, Some("\u{1f600}")),
        (r#"{"x": "\\ud800", "name": "a"}"#, Some("a")),
        (r#"{"x": "\udc00\ud800", "name": "a"}"#, Some("a")),
        (r#"{"name": "a\ud80"}"#, None),
    ];
    for (src, want) in surrogates {
        assert_eq!(super::package_name(src.as_bytes()).as_deref(), *want, "{src}");
    }
}

#[test]
fn folders_outside_are_not_local() {
    assert!(is_local("pkg"));
    assert!(!is_local("../outside"));
    assert!(!is_local("/abs"));
    // filepath.IsLocal of the platform: on Windows `\` separates and a drive or a device name is not local
    assert_eq!(is_local(r"..\outside"), !cfg!(windows));
    assert_eq!(is_local(r"C:\pkg"), !cfg!(windows));
    assert_eq!(is_local("NUL"), !cfg!(windows));
}
