---
layout: page
sidebar: false
title: Lint, fix and run GitHub Actions workflows
description: jactionlint checks GitHub Actions workflows, composite actions and dependabot.yml for bugs and security holes and fixes what it can. It also runs the jobs of a workflow on your machine, actions included, with every step in a sandbox, and updates the actions that the workflows use.
---

<!--
The page is drawn by theme/HomePage.vue, and the code blocks below fill its slots. docs_demo_is_current
(crates/jactionlint/tests/repo_guards.rs) runs jactionlint on the demo:input block and compares its output with the demo:* blocks here and in
README.md, and home.data.ts reads the findings of demo:output to mark them in the workflow. The release workflow
updates the pin of jdx/jactionlint in the CI workflow.

No test runs the run and update blocks, because a run needs the sandbox and the network and an update needs GitHub.
They are what `jactionlint run ci` and `jactionlint update --diff .github/workflows/ci.yml` printed for the workflow
that README.md shows under "Run a workflow locally", with lines of the step output left out of the run. Regenerate
both when the format of either command changes.
-->

<HomePage>
<template v-slot:workflow>

<!-- demo:input -->
```yaml
on:
  push:
    branch: main
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: echo "${{ github.event.head_commit.message }}"
      - run: echo "${{ matrix.os }}"
```

</template>
<template v-slot:output>

<!-- demo:output -->
```jactionlint-output
test.yaml:1:1: workflow has no "concurrency:", so every run of it executes at the same time even when a newer run supersedes the older ones. add a top-level "concurrency:" with a "group:" and "cancel-in-progress: true" [concurrency-limits]
  |
1 | on:
  | ^~~
test.yaml:3:5: unexpected key "branch" for "push" section. expected one of "branches", "branches-ignore", "paths", "paths-ignore", "tags", "tags-ignore", "types", "workflows" [workflow-syntax]
  |
3 |     branch: main
  |     ^~~~~~~
test.yaml:5:3: "timeout-minutes" is not set at this job. Set it to avoid wasting runner minutes when the job hangs. Set "default-minutes" in the "missing-timeout" rule options of the configuration to turn on the --fix fix [missing-timeout]
  |
5 |   test:
  |   ^~~~~
test.yaml:5:3: neither the workflow nor this job sets "permissions:" so the GITHUB_TOKEN gets the default permissions of the repository. set "permissions:" at workflow-level or job-level (use "permissions: {}" for no permissions) because the "missing-permissions" rule is enabled [missing-permissions]
  |
5 |   test:
  |   ^~~~~
test.yaml:8:15: action "actions/checkout@v4" must be pinned to a full-length commit SHA like "{owner}/{repo}@{sha}" because the "unpinned-uses" rule is enabled [unpinned-uses]
  |
8 |       - uses: actions/checkout@v4
  |               ^~~~~~~~~~~~~~~~~~~
test.yaml:8:15: actions/checkout leaves the GITHUB_TOKEN in the git config of the workspace, where a later step such as an artifact upload can publish it. set "persist-credentials: false" under "with:" unless a later step needs to push [artipacked]
  |
8 |       - uses: actions/checkout@v4
  |               ^~~~~~~~~~~~~~~~~~~
test.yaml:9:24: "github.event.head_commit.message" is potentially untrusted. avoid using it directly in inline scripts. instead, pass it through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details [template-injection]
  |
9 |       - run: echo "${{ github.event.head_commit.message }}"
  |                        ^~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
test.yaml:10:24: property "os" is not defined in object type {} [undefined-property]
   |
10 |       - run: echo "${{ matrix.os }}"
   |                        ^~~~~~~~~
```

</template>
<template v-slot:diff>

<!-- demo:diff -->
```diff
--- a/test.yaml
+++ b/test.yaml
@@ -1,10 +1,17 @@
 on:
   push:
     branch: main
+
+permissions:
+  contents: read
 jobs:
   test:
     runs-on: ubuntu-latest
     steps:
       - uses: actions/checkout@v4
-      - run: echo "${{ github.event.head_commit.message }}"
+        with:
+          persist-credentials: false
+      - run: echo "${HEAD_COMMIT_MESSAGE}"
+        env:
+          HEAD_COMMIT_MESSAGE: ${{ github.event.head_commit.message }}
       - run: echo "${{ matrix.os }}"
```

</template>
<template v-slot:run>

```jactionlint-run
[job] test (ubuntu-latest)
  [step 1] Run actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803
    actions/checkout is replaced by the workspace copy of your checkout (758275c0ee34); use --no-shim actions/checkout to run the real action
  [step 1] success
  [step 2] Run actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38
    Found in cache @ ~/.cache/jactionlint/toolcache/linux-amd64/node/24.22.3/x64
    node: v24.22.3
    npm: 11.19.1
  [step 2] success
  [step 3] Run npm test
    ✔ adds an item (0.559036ms)
    ✔ applies a coupon (0.114266ms)
    ℹ pass 2
    ℹ fail 0
  [step 3] success
  [post step 2] Post actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38
  [post step 2] success
[job] test (ubuntu-latest): success
[job] test (macos-latest): skipped (runs-on macos-latest needs macOS, this machine is Linux (jactionlint run --explain runs-on-other-os))

Summary
  success   test (ubuntu-latest)
  skipped   test (macos-latest)  (runs-on macos-latest needs macOS, this machine is Linux (jactionlint run --explain runs-on-other-os))
```

</template>
<template v-slot:update>

```diff
--- a/.github/workflows/ci.yml
+++ b/.github/workflows/ci.yml
@@ -13,10 +13,10 @@
     runs-on: ${{ matrix.os }}
     timeout-minutes: 10
     steps:
-      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
+      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
         with:
           persist-credentials: false
-      - uses: actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38 # v6.5.0
+      - uses: actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1 # v7.1.0
         with:
           node-version: 24
       - run: npm test
```

</template>
<template v-slot:ci>

```yaml
name: jactionlint
on:
  push:
    branches: [main]
  pull_request:
permissions: {}
concurrency:
  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: true
jobs:
  jactionlint:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with:
          persist-credentials: false
      - uses: jdx/jactionlint@a802612e0846e690cda57bfdd3113b53cf4683a2 # v2.7.2
```

</template>
</HomePage>
