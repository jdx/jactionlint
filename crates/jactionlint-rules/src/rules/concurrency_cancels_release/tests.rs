use super::*;
use crate::rules::triggers_test::{apply, config, lint};

fn lint_rule(src: &str) -> Vec<jactionlint_core::Error> {
    lint(&[&FACTORY], Some(config("rules:\n  concurrency-cancels-release: error\n")), src)
}

#[test]
fn concurrency_cancels_release() {
    let steps = "    steps:\n      - run: echo\n";
    let job = &["jobs:\n  t:\n    runs-on: ubuntu-latest\n", steps].concat();
    let cancel = "concurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\n";
    let tests: &[(&str, &str, &[&str])] = &[
        ("tag push with a group that is the same for all tags", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("push group falls back to the run id", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci-${{ github.workflow }}-${{ github.head_ref || github.run_id }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("release group falls back to the run id after the number of a pull request", &["on:\n  release:\n    types: [published]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.event_name }}-${{ github.event.number || github.run_id }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("push group with the run id only", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci-${{ github.run_id }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("run id in format", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ${{ format('{0}-{1}', github.workflow, github.run_number) }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("run id is behind a ref that is set for a push", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci-${{ github.ref || github.run_id }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &["6"]),
        ("run id behind something unknown", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci-${{ inputs.x || github.run_id }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &["6"]),
        ("environment that only scopes secrets", &["on:\n  push:\n    branches: [main]\n", "concurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: ci\n", steps].concat(), &[]),
        ("environment chosen by the matrix", &["on:\n  push:\n    branches: [main]\n", "concurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        environment: [a, b]\n    environment: ${{ matrix.environment }}\n", steps].concat(), &[]),
        ("tag push with the tag in the group", &["on:\n  push:\n    tags: ['v*']\n", cancel, job].concat(), &[]),
        ("tag push with a test of the ref in the group", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ startsWith(github.ref, 'refs/tags/') }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("tag push with the ref as the test of &&", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ github.ref && 'publish' }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("tag push with the ref after a test of &&", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ github.ref_type == 'tag' && github.ref }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("tag push with the ref behind a false &&", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ false && github.ref }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("tag push with the ref behind a truthy ||", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ 'all' || github.ref }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("tag push with the ref behind an empty ||", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ '' || github.ref }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("tag push with the ref name in format", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ format('release-{0}', github.ref_name) }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("tag push with the ref after the number of a pull request", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.event.pull_request.number || github.ref }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("a test of an input does not scope a manual run", &["on:\n  workflow_dispatch:\n    inputs:\n      tag:\n        type: string\nconcurrency:\n  group: release-${{ inputs.tag != '' }}\n  cancel-in-progress: true\n", "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish\n"].concat(), &["8"]),
        ("tag push with the tag in the group and a publish", &["on:\n  push:\n    tags: ['v*']\n", cancel, "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish\n"].concat(), &[]),
        ("release event", &["on:\n  release:\n    types: [published]\nconcurrency:\n  group: ${{ github.workflow }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("push to a release branch of a test workflow", &["on:\n  push:\n    branches: [release/**]\n", cancel, job].concat(), &[]),
        ("push to main of a test workflow", &["on:\n  push:\n    branches: [main]\n", cancel, job].concat(), &[]),
        ("bare push of a test workflow", &["on: push\n", cancel, job].concat(), &[]),
        ("bare push that pushes an image for tags", "on: push\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &["4"]),
        ("bare push that pushes an image for tags with the ref in the group", "on: push\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &[]),
        ("push of branches only that pushes an image for tags", "on:\n  push:\n    branches-ignore: [wip]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &[]),
        ("push of ignored tags that pushes an image for tags", "on:\n  push:\n    tags-ignore: [wip]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &["6"]),
        ("push of a branch and of ignored tags that pushes an image for tags", "on:\n  push:\n    branches: [main]\n    tags-ignore: [wip]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &["7"]),
        ("push of ignored branches and of tags whose job pushes an image for branches", "on:\n  push:\n    branches-ignore: [wip]\n    tags: ['v*']\njobs:\n  t:\n    runs-on: ubuntu-latest\n    concurrency:\n      group: ci\n      cancel-in-progress: true\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'branch' }}\n", &["10"]),
        ("push of a branch that pushes an image for tags", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n", &[]),
        ("pull request only", &["on: pull_request\n", cancel, "jobs:\n  t:\n    runs-on: ubuntu-latest\n    environment: preview\n", steps].concat(), &[]),
        ("cancel false", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release\n  cancel-in-progress: false\n", job].concat(), &[]),
        ("no cancel", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release\n", job].concat(), &[]),
        ("mixed idiom on tags", &["on:\n  pull_request:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n", job].concat(), &[]),
        ("mixed idiom on main with an environment", &["on:\n  pull_request:\n  push:\n    branches: [main]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\njobs:\n  d:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("not on main", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}\njobs:\n  d:\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("not a tag", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ !startsWith(github.ref, 'refs/tags/') }}\n", job].concat(), &[]),
        ("not a tag by ref_type", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ github.ref_type != 'tag' }}\n", job].concat(), &[]),
        ("expression that depends on something unknown", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.workflow }}\n  cancel-in-progress: ${{ vars.CANCEL }}\n", job].concat(), &[]),
        ("expression that is true for tags", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.workflow }}\n  cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}\n", job].concat(), &["6"]),
        ("reusable workflow with a literal cancel", "on: workflow_call\nconcurrency:\n  group: x\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &["4"]),
        ("the event of the caller is not known", "on: workflow_call\nconcurrency:\n  group: x\n  cancel-in-progress: ${{ github.event_name != 'release' }}\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &[]),
        ("input decides", "on:\n  workflow_call:\n    inputs:\n      tag:\n        type: string\nconcurrency:\n  group: ${{ inputs.tag }}\n  cancel-in-progress: ${{ github.event_name != 'release' && inputs.tag == '' }}\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &[]),
        ("environment job on main", &["on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  d:\n    runs-on: ubuntu-latest\n    environment:\n      name: production\n", steps].concat(), &["6"]),
        ("job level environment", &["on:\n  push:\n    branches: [main]\njobs:\n  d:\n    runs-on: ubuntu-latest\n    environment: production\n    concurrency:\n      group: deploy\n      cancel-in-progress: true\n", steps].concat(), &["10"]),
        ("job level without a signal in a tag workflow", &["on:\n  push:\n    tags: ['v*']\njobs:\n  t:\n    runs-on: ubuntu-latest\n    concurrency:\n      group: test\n      cancel-in-progress: true\n", steps].concat(), &[]),
        ("goreleaser release with another skip", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip=validate\n", &["6"]),
        ("goreleaser release with skip-validate", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip-validate\n", &["6"]),
        ("goreleaser release skipping the changelog and the sign step", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip=changelog,sign\n", &["6"]),
        ("goreleaser release skipping publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip=publish\n", &[]),
        ("goreleaser release skipping publish among others", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip=validate,publish\n", &[]),
        ("goreleaser release --skip publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip publish\n", &[]),
        ("goreleaser release --skip-publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip-publish\n", &[]),
        ("goreleaser release snapshot", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --snapshot\n", &[]),
        ("goreleaser action with another skip", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: goreleaser/goreleaser-action@v6\n        with:\n          args: release --clean --skip=validate\n", &["6"]),
        ("goreleaser action skipping publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: goreleaser/goreleaser-action@v6\n        with:\n          args: release --clean --skip=publish\n", &[]),
        ("inputs do not scope a tag push", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ inputs.tag }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("event inputs do not scope a tag push", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release-${{ github.event.inputs.tag }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("inputs scope a manual run", &["on:\n  workflow_dispatch:\n    inputs:\n      tag:\n        type: string\nconcurrency:\n  group: release-${{ inputs.tag }}\n  cancel-in-progress: true\n", "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish\n"].concat(), &[]),
        ("inputs scope a reusable run", "on:\n  workflow_call:\n    inputs:\n      tag:\n        type: string\nconcurrency:\n  group: release-${{ inputs.tag }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &[]),
        ("the release of the event scopes a release event", &["on:\n  release:\n    types: [published]\nconcurrency:\n  group: ${{ github.event.release.tag_name }}\n  cancel-in-progress: true\n", job].concat(), &[]),
        ("the release of the event does not scope a tag push", &["on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: ${{ github.event.release.tag_name }}\n  cancel-in-progress: true\n", job].concat(), &["6"]),
        ("cargo publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish\n", &["6"]),
        ("cargo publish dry run", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish --dry-run\n", &[]),
        ("release action", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n", &["6"]),
        ("docker push", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: true\n", &["6"]),
        ("docker build without push", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n", &[]),
        ("docker registry output", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=registry\n", &["6"]),
        ("docker image output pushed", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,name=ghcr.io/o/app,push=true\n", &["6"]),
        ("docker registry output among others", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: |\n            type=local,dest=out\n            type=registry,\"annotation=a=1,b=2\"\n", &["6"]),
        ("docker image output pushed by an expression", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ github.event_name == 'push' }}\n", &["6"]),
        ("docker image output pushed by an expression with commas", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ startsWith(github.ref, 'refs/heads/') }}\n", &["6"]),
        ("docker image output pushed by an expression with a comma and a quote in a string", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ github.ref != 'refs/tags/a,\"}}' }},name=ghcr.io/o/app\n", &["6"]),
        ("docker image output not pushed by an expression with commas", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ startsWith(github.ref, 'refs/tags/') }}\n", &[]),
        ("docker image output pushed for tags", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ github.ref_type == 'tag' }}\n", &[]),
        ("docker image output not pushed", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,name=ghcr.io/o/app\n", &[]),
        ("docker local outputs", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: |\n            type=docker\n            type=local,dest=out\n            type=tar,dest=out.tar\n            ./out\n", &[]),
        ("docker output picked by an expression", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: ${{ inputs.out }}\n", &[]),
        ("names are not signals", &["name: Release\non:\n  workflow_dispatch:\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  deploy-docs:\n    runs-on: ubuntu-latest\n", steps].concat(), &[]),
        ("wrangler deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: bunx wrangler deploy\n", &["6"]),
        ("docker push", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: docker push ghcr.io/x/y\n", &["6"]),
        ("aubx wrangler deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aubx wrangler deploy\n", &["6"]),
        ("aube dlx wrangler deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube dlx wrangler@3.60.0 deploy\n", &["6"]),
        ("aube exec wrangler deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube exec wrangler deploy\n", &["6"]),
        ("aube publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube publish\n", &["6"]),
        ("aube recursive publish", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube recursive publish\n", &["6"]),
        ("aube publish dry run", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube publish --dry-run\n", &[]),
        ("aube exec of a script named deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: aube run deploy\n", &[]),
        ("a command that only mentions deploy", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo wrangler deploy\n", &[]),
        ("dispatch without a signal", &["on: workflow_dispatch\n", cancel, job].concat(), &[]),
        ("manual run with the ref in the group", "on: workflow_dispatch\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &[]),
        ("manual run with one group for all", "on: workflow_dispatch\nconcurrency:\n  group: deploy\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &["4"]),
        ("group of the release input", "on:\n  workflow_dispatch:\n    inputs:\n      tag:\n        type: string\nconcurrency:\n  group: release-${{ inputs.tag }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n", &[]),
        ("release step only for tags on a branch push", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n        if: startsWith(github.ref, 'refs/tags/')\n", &[]),
        ("release step for every push", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n", &["6"]),
        ("job only for pushes", &["on:\n  merge_group:\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.event_name == 'merge_group' }}\njobs:\n  d:\n    if: github.event_name == 'push'\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &[]),
        ("job for merge groups", &["on:\n  merge_group:\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.event_name == 'merge_group' }}\njobs:\n  d:\n    if: github.event_name == 'merge_group'\n    runs-on: ubuntu-latest\n    environment: production\n", steps].concat(), &["5"]),
        ("goreleaser snapshot", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: goreleaser/goreleaser-action@v6\n        with:\n          args: release --snapshot --clean\n", &[]),
        ("goreleaser check", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: goreleaser/goreleaser-action@v6\n        with:\n          args: check\n", &[]),
        ("goreleaser release command", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --clean\n", &["6"]),
        ("goreleaser dry run command", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: goreleaser release --skip=publish --snapshot --clean\n", &[]),
        ("goreleaser release", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: goreleaser/goreleaser-action@v6\n        with:\n          args: release --clean\n", &["6"]),
        ("docker push by an expression", "on:\n  push:\n    branches: [main]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.event_name != 'pull_request' }}\n", &["6"]),
    ];
    for (what, src, want) in tests {
        let got: Vec<String> = lint_rule(src).iter().map(|e| e.line.to_string()).collect();
        assert_eq!(got, *want, "{what}");
    }
}

#[test]
fn fix() {
    let tail = "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let head = "on:\n  push:\n    tags: ['v*']\nconcurrency:\n  group: release\n";
    for (what, cancel, want) in [
        ("literal", "cancel-in-progress: true", "cancel-in-progress: false"),
        ("upper case", "cancel-in-progress: True", "cancel-in-progress: false"),
        ("comment is kept", "cancel-in-progress: true # keep", "cancel-in-progress: false # keep"),
        ("expression has no fix", "cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", ""),
    ] {
        let src = format!("{head}  {cancel}\n{tail}");
        let errs = lint_rule(&src);
        assert_eq!(errs.len(), 1, "{what}: {errs:?}");
        let f = &errs[0].fix;
        if want.is_empty() {
            assert!(f.is_none(), "{what}");
            continue;
        }
        assert!(f.as_ref().is_some_and(|f| f.unsafe_), "{what}");
        let out = apply(&src, &errs);
        assert_eq!(out, format!("{head}  {want}\n{tail}"), "{what}");
        assert!(lint_rule(&out).is_empty(), "{what}");
    }
}

#[test]
fn fix_flow_and_crlf() {
    for nl in ["\n", "\r\n"] {
        let src = "on:\n  release:\nconcurrency: {group: release, cancel-in-progress: true}\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".replace('\n', nl);
        let errs = lint_rule(&src);
        assert!(errs.len() == 1 && errs[0].fix.is_some(), "{errs:?}");
        assert_eq!(apply(&src, &errs), src.replacen("cancel-in-progress: true", "cancel-in-progress: false", 1));
    }
}
