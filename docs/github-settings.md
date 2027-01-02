# GitHub settings

This is the checklist of repository settings duscope depends on, from the "CI/CD"
section of the specification (package P0-CI-01). Agents never change repository
settings. Each unticked item carries the exact command that applies it: the author
runs the command and ticks the item. An item owned by another package names that
package instead.

The state below was read from the live repository on 2026-10-25. The commands
under [Auditing](#auditing) read it again.

## Branch protection on `main`

- [x] Pull requests are required before merging, with 0 approvals. There is one
  maintainer: agents open the pull requests, and the author's merge is the review.
- [x] Administrators are included (`enforce_admins`), so nobody bypasses the rules.
- [x] Linear history is required.
- [x] Force pushes and deletion of `main` are blocked.
- [x] Required status checks, with "Require branches to be up to date before
  merging" (`strict`). Every check a pull request into `main` runs is required
  but apt.yml's `repo-test`, which runs only on the pull requests that change
  the apt repository's files (below), so nothing merges until they all pass.
  The checks are the jobs of
  [ci.yml](../.github/workflows/ci.yml):
  - `fmt`
  - `clippy` and `test`, with its locale leg, on `ubuntu-24.04` and
    `ubuntu-24.04-arm`, and on `macos-15` in one job, `checks (macos-15)`,
    whose locale leg leaves out the fixture tree's timed rebuild
    (`just test-locale`) and which has 60 minutes
  - `platform` on the three runners, `platform (macos-15)` with 45 minutes
  - `bench-regression` on the three runners
  - `msrv (pinned)` and `msrv (stable)`
  - `sqlite-crates-io`: the tests of a hostile saved scan, against the SQLite a
    crates.io build compiles (`LIBSQLITE3_FLAGS` set empty), whose modules it
    checks first
  - `deny`
  - `fuzz-smoke` for each fuzz target (`sql`, `ncdu`, `gdu`, `gpscan`, `args`,
    `jsonrpc`, `index_rows`)
  - `mcp-conformance` on `ubuntu-24.04` and `macos-15`: rmcp's client, the
    conformance oracle, against `duscope mcp`
  - `docs`
  - `schemas`
  - `size` on `macos-15` and `ubuntu-24.04`, and `size-comment`
  - `build-time`
  - `repro`
  - `pixels` on `macos-15` and `ubuntu-24.04`
  - `changelog`

  and the jobs of [release.yml](../.github/workflows/release.yml) that run on
  pull requests:
  - `verify-tag` and `plan`
  - `deb-assets`, and `deb` for amd64 and arm64
  - `deb-install` in Debian 12 and Ubuntu 22.04, on each architecture

  release.yml's other jobs (`build-local-artifacts`, `build-global-artifacts`,
  `host`, `publish-crates`, `homebrew` and `announce`) run only for a tag, and
  pull requests report them skipped. `intel-mac` runs on pushes to `main`, the
  schedule and a dispatch, and on no pull request, where it would take one of
  the five macOS runners (DEV-73). It is not required: it builds on GitHub's
  best-effort Intel macOS runner, which
  would otherwise hold up every merge while it is unavailable, and once GitHub
  retires it. release.yml builds the x86_64 macOS archive again for a tag, so a
  broken Intel build still stops a release. `mcp-smoke`, which has Claude Code,
  Codex CLI and Gemini CLI call `duscope mcp` with the vendors' keys, runs on
  a dispatch alone, and on no pull request: it is not required, since each run
  pays the vendors and waits on their uptime. Its schedule comes back with the
  keys, before 1.0.
  The macOS checks run on `macos-15` (P5-CI-01; on `macos-26` before it).
  ci.yml's schedule adds a `macos-26` leg to `checks`, `platform`, `pixels`,
  `mcp-conformance` and `size`, reported as `checks (macos-26)` and so on,
  and none of them is required: GitHub's `macos-26` runners are short, and a
  required check that no runner takes would hold up every merge.
  `bench-regression` has no such leg, since its baselines are the results of
  pushes to `main` on its own runner, and no push runs on `macos-26`.
  [musl-loop.yml](../.github/workflows/musl-loop.yml) (P5-BENCH-02, the musl
  build's T2 loop) and
  [linux-crosscheck.yml](../.github/workflows/linux-crosscheck.yml)
  (P5-BENCH-01, the harness on a hosted runner, its ratios held to
  bench-linux's; DEV-157) run on a dispatch alone, never on a pull request, so
  none of their jobs is a check here; nor are those of
  [nightly-bench.yml](../.github/workflows/nightly-bench.yml) and
  [nightly-fuzz.yml](../.github/workflows/nightly-fuzz.yml), which run on their
  schedules and a dispatch alone: among them `coverage`, the nightly
  `cargo llvm-cov` report on `ubuntu-24.04` and `macos-26` (P5-TEST-01), which
  is reported and never enforced.
  [apt.yml](../.github/workflows/apt.yml) (P5-PKG-01) runs `repo-test` on the
  pull requests that change the apt repository's files alone, so it is not
  required either: a required check that most pull requests never run would
  hold them forever. Its other jobs run after a release and on a dispatch,
  never on a pull request. This PUT replaces the whole
  protection of `main`, so it restates the settings above unchanged. `app_id`
  15368 is GitHub Actions, so only a workflow run can report these checks.

  Applied with 20 checks, `schemas` included, on 2026-10-25. On 2026-10-27
  `intel-mac`, `size-comment`, `plan` and `verify-tag` were added, and, once
  phase 1 had merged, `platform`, `bench-regression` and the `.deb` jobs. On
  2026-10-28 `intel-mac` was made optional again, leaving 36 checks. On
  2026-11-02, with P2-IDX-03, DEV-73 folded macOS's `clippy` and both its
  `test` legs into `checks (macos-26)`, leaving 34. P2-TEST-01 adds the five
  `fuzz-smoke` checks, 39, P3-MCP-01 `fuzz-smoke (jsonrpc)`, 40, P4-TUI-07
  `pixels (macos-26)` and `pixels (ubuntu-24.04)`, 42, P3-MCP-06
  `mcp-conformance (ubuntu-24.04)` and `mcp-conformance (macos-26)`, 44, and
  P5-SEC-04 `fuzz-smoke (index_rows)`, 45, and P5-CORE-18
  `sqlite-crates-io`, 46 in all below, once they merge.

  These checks run on a pull request into `main`, and on one labelled
  `full-ci`. GitHub's stacked pull requests run as if into `main`: the pull
  requests of a stack it recognises take `main`'s protection and run these
  checks too. Any other pull request into another branch, the middle of a
  longer stack, runs `fmt`, `deny`, `changelog`, `quick` (clippy and the
  tests on `ubuntu-24.04`) and release.yml's `verify-tag` alone (DEV-73): no
  protection applies to it, and
  before it merges `strict` makes it take `main`, which runs the full set on
  its new head. The top of a stack carries `full-ci`, so the whole stack's
  code runs the full set once per push.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/branches/main/protection --input - <<'EOF'
  {
    "required_status_checks": {
      "strict": true,
      "checks": [
        { "context": "fmt", "app_id": 15368 },
        { "context": "checks (macos-15)", "app_id": 15368 },
        { "context": "clippy (ubuntu-24.04)", "app_id": 15368 },
        { "context": "clippy (ubuntu-24.04-arm)", "app_id": 15368 },
        { "context": "test (ubuntu-24.04, default)", "app_id": 15368 },
        { "context": "test (ubuntu-24.04-arm, default)", "app_id": 15368 },
        { "context": "test (ubuntu-24.04, locale)", "app_id": 15368 },
        { "context": "test (ubuntu-24.04-arm, locale)", "app_id": 15368 },
        { "context": "platform (macos-15)", "app_id": 15368 },
        { "context": "platform (ubuntu-24.04)", "app_id": 15368 },
        { "context": "platform (ubuntu-24.04-arm)", "app_id": 15368 },
        { "context": "bench-regression (macos-15)", "app_id": 15368 },
        { "context": "bench-regression (ubuntu-24.04)", "app_id": 15368 },
        { "context": "bench-regression (ubuntu-24.04-arm)", "app_id": 15368 },
        { "context": "msrv (pinned)", "app_id": 15368 },
        { "context": "msrv (stable)", "app_id": 15368 },
        { "context": "sqlite-crates-io", "app_id": 15368 },
        { "context": "deny", "app_id": 15368 },
        { "context": "fuzz-smoke (sql)", "app_id": 15368 },
        { "context": "fuzz-smoke (ncdu)", "app_id": 15368 },
        { "context": "fuzz-smoke (gdu)", "app_id": 15368 },
        { "context": "fuzz-smoke (gpscan)", "app_id": 15368 },
        { "context": "fuzz-smoke (args)", "app_id": 15368 },
        { "context": "fuzz-smoke (jsonrpc)", "app_id": 15368 },
        { "context": "fuzz-smoke (index_rows)", "app_id": 15368 },
        { "context": "mcp-conformance (ubuntu-24.04)", "app_id": 15368 },
        { "context": "mcp-conformance (macos-15)", "app_id": 15368 },
        { "context": "docs", "app_id": 15368 },
        { "context": "schemas", "app_id": 15368 },
        { "context": "size (macos-15)", "app_id": 15368 },
        { "context": "size (ubuntu-24.04)", "app_id": 15368 },
        { "context": "build-time", "app_id": 15368 },
        { "context": "repro", "app_id": 15368 },
        { "context": "pixels (macos-15)", "app_id": 15368 },
        { "context": "pixels (ubuntu-24.04)", "app_id": 15368 },
        { "context": "changelog", "app_id": 15368 },
        { "context": "size-comment", "app_id": 15368 },
        { "context": "verify-tag", "app_id": 15368 },
        { "context": "plan", "app_id": 15368 },
        { "context": "deb-assets", "app_id": 15368 },
        { "context": "deb (amd64)", "app_id": 15368 },
        { "context": "deb (arm64)", "app_id": 15368 },
        { "context": "deb-install (debian:12, amd64)", "app_id": 15368 },
        { "context": "deb-install (debian:12, arm64)", "app_id": 15368 },
        { "context": "deb-install (ubuntu:22.04, amd64)", "app_id": 15368 },
        { "context": "deb-install (ubuntu:22.04, arm64)", "app_id": 15368 }
      ]
    },
    "enforce_admins": true,
    "required_pull_request_reviews": {
      "dismiss_stale_reviews": false,
      "require_code_owner_reviews": false,
      "require_last_push_approval": false,
      "required_approving_review_count": 0
    },
    "restrictions": null,
    "required_linear_history": true,
    "allow_force_pushes": false,
    "allow_deletions": false,
    "block_creations": false,
    "required_conversation_resolution": false,
    "lock_branch": false,
    "allow_fork_syncing": false
  }
  EOF
  ```

- [x] Merge queue: replaced by the strict required checks above. GitHub offers
  merge queues only to repositories owned by an organisation, and this one belongs
  to a personal account. With `strict`, a pull request merges only after its checks
  have passed on a branch that is up to date with `main`, which is the guarantee
  the queue would give. The cost is an "Update branch" and a second CI run when
  `main` has moved. The author decided this on 2026-10-22, and ci.yml has no
  `merge_group` trigger.

## Merge methods

- [x] Squash merging only. Merge commits and rebase merging are off, so each
  package lands on `main` as one commit.

## Actions

- [x] The `GITHUB_TOKEN` is read-only by default and cannot approve pull requests.
  Workflows widen it per job; in ci.yml only the size comment gets
  `pull-requests: write`.
- [x] Actions must be pinned to a full commit SHA. ci.yml already pins every
  action, and a `p0_ci_01_*` test checks that. With this setting GitHub also
  refuses an unpinned action in any other workflow, such as release.yml (P0-CI-02).

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/actions/permissions -F enabled=true -f allowed_actions=all -F sha_pinning_required=true
  ```

- [x] Workflows from fork pull requests wait for approval, for every outside
  contributor.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/actions/permissions/fork-pr-contributor-approval -f approval_policy=all_external_contributors
  ```

The self-hosted bench runners take main's nightly only: nightly-bench.yml from
`main`, started by its schedule or by a dispatch of `main`. No setting does this
for a repository of a personal account (runner groups, which can hold runners to
chosen workflows, belong to organizations), and the workflows' own conditions
are in files a branch can edit. So it is no item of this checklist: each runner
refuses every other job itself, with the job-started hook
`scripts/runners/job-started.sh`. The author installs it on each runner machine
by the steps in [runners.md](runners.md#the-job-started-hook), which also check
it and undo it.

## Security

- [x] Private vulnerability reporting, which `SECURITY.md` points reporters at.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/private-vulnerability-reporting
  ```

- [x] Dependabot alerts.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/vulnerability-alerts
  ```

- [x] Secret scanning, with push protection.

- [ ] The repository variable `FUZZ_AGE_RECIPIENT` (P5-TEST-02): the public key
  [nightly-fuzz.yml](../.github/workflows/nightly-fuzz.yml) and ci.yml's
  `fuzz-smoke` encrypt an input that fails a fuzz target to. `age-keygen -o KEY`
  makes the pair and prints the public key, `age1...`. The private key, `KEY`,
  stays off GitHub and out of the repository. Without the variable such an input
  is not kept.

  ```sh
  gh api -X POST repos/kawadeomkar/duscope/actions/variables -f name=FUZZ_AGE_RECIPIENT -f value=age1...
  ```

## Labels

- [x] The `no-changelog` label. The author sets it on a pull request with nothing
  user-visible, and the `changelog` check then accepts the pull request without a
  `changelog.d/<ID>.md` fragment.

  ```sh
  gh label create no-changelog --repo kawadeomkar/duscope --color cfd3d7 --description "Nothing user-visible: no changelog.d fragment needed"
  ```

- [x] The `full-ci` label (DEV-73). The author sets it on the top pull request of
  a stack, which then runs the full set of checks though it is not a pull request
  into `main`.

  ```sh
  gh label create full-ci --repo kawadeomkar/duscope --color 0e8a16 --description "Run every CI job on a pull request into another branch than main (the top of a stack)"
  ```

## Environments

A secret that only a release step needs is a secret of a GitHub environment, not
of the repository: GitHub gives a repository secret to every workflow run of a
push or a pull request from a branch of the repository, on any branch, but an
environment's secrets only to a job that names the environment, and only on a
ref the environment's deployment policy allows. The same policy is how GitHub
Pages is deployed. Each job names its environment in its workflow; a test holds
every secret release.yml and apt.yml read to a job that names one
(P5-REL-02). Four environments, each with a deployment policy; `release` also
waits for the author's approval. GitHub never shows a secret's value, so each is
set from the token or key itself. Set them once the pull request that names them
has merged, before the next release tag and the key ceremony: a job that names
an environment that does not exist yet makes it, with no policy.

- [ ] `tap`: release.yml's `homebrew` job, for `v*` tags alone, holding
  `HOMEBREW_GITHUB_API_TOKEN`. Create it, set the secret in it, and once the
  pull request that names it has merged, delete the repository's copy (until
  then the job reads that one; with both, the environment's wins).

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/environments/tap --input - <<'EOF'
  { "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } }
  EOF
  gh api -X POST repos/kawadeomkar/duscope/environments/tap/deployment-branch-policies -f name='v*' -f type=tag
  gh secret set HOMEBREW_GITHUB_API_TOKEN --env tap --repo kawadeomkar/duscope
  # Once the pull request that names the environment has merged:
  gh secret delete HOMEBREW_GITHUB_API_TOKEN --repo kawadeomkar/duscope
  ```

- [ ] `apt`: apt.yml's `build` job, from `main` alone (apt.yml runs after a
  release through `workflow_run`, and on a dispatch, both of `main`), where the
  key ceremony (P5-SEC-02) sets `APT_SIGNING_SUBKEY` and
  `APT_SIGNING_PASSPHRASE` ([apt.md](apt.md#rotating-the-signing-subkey)). No
  repository secret of either name exists, and none is made.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/environments/apt --input - <<'EOF'
  { "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } }
  EOF
  gh api -X POST repos/kawadeomkar/duscope/environments/apt/deployment-branch-policies -f name=main -f type=branch
  ```

- [ ] `github-pages`: apt.yml's `publish` job deploys the site, the apt
  repository under `/apt`, with `actions/deploy-pages`, from `main` alone. Pages
  made this environment when it was set up, with the deployment policy
  `gh-pages`. Two changes, once the pull request that deploys from it has merged
  (apt.yml publishes nothing before the key ceremony, so nothing is served
  meanwhile): Pages' source becomes GitHub Actions in place of the `gh-pages`
  branch, so no branch holds what Pages serves and no run's `contents: write`
  can change it; and the environment's policy becomes `main` in place of
  `gh-pages`, so no other branch's copy of apt.yml can deploy. The `gh-pages`
  branch, no longer served, can be deleted after the first deployment.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/pages -f build_type=workflow
  gh api -X PUT repos/kawadeomkar/duscope/environments/github-pages --input - <<'EOF'
  { "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } }
  EOF
  gh api repos/kawadeomkar/duscope/environments/github-pages/deployment-branch-policies --jq '.branch_policies[] | [.id, .name, .type] | @tsv'
  gh api -X DELETE repos/kawadeomkar/duscope/environments/github-pages/deployment-branch-policies/<the id of gh-pages>
  gh api -X POST repos/kawadeomkar/duscope/environments/github-pages/deployment-branch-policies -f name=main -f type=branch
  ```

- [ ] `release`: release.yml's `publish-crates` job, for `v*` tags alone, which
  waits for the author's approval on the run's page. Make the environment with
  the commands below, then, in its settings (Settings, Environments, `release`),
  tick the protection rule that requires approval before a deployment, name the
  author as the one who approves, and leave "Prevent self-review" unticked, as
  the author pushes the tag and approves the run. It holds no secret: crates.io's
  trusted publishing trusts the job's OIDC token, which names the environment.
  Then replace each of the six crates' trusted publisher on crates.io (the
  crate's Settings, Trusted Publishing) with one for the repository
  `kawadeomkar/duscope`, the workflow `release.yml` and the environment
  `release`: delete the one with no environment, since it stays valid for any
  run beside the new one. The limit of this gate is in
  [RELEASING.md](RELEASING.md#secrets).

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/environments/release --input - <<'EOF'
  { "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } }
  EOF
  gh api -X POST repos/kawadeomkar/duscope/environments/release/deployment-branch-policies -f name='v*' -f type=tag
  # Once approval is required in the settings, the rules hold it and the tag policy:
  gh api repos/kawadeomkar/duscope/environments/release --jq '[.protection_rules[].type]'
  ```

- [ ] Release immutability: once a release is published, its assets and its tag
  cannot change, so nothing, a replaced tool in a later run included, can edit
  an earlier release. No release step changes a published release: `host`
  creates each one with its assets. One procedure does: pulling a release
  ([RELEASING.md](RELEASING.md#pulling-a-release)) deletes its assets, and the
  apt repository passes over it because it builds its suites from the releases
  that still have both `.deb`s. An immutable release's assets cannot be deleted,
  so turn this on once that procedure no longer depends on deleting them, not
  before.

  ```sh
  gh api -X PUT repos/kawadeomkar/duscope/immutable-releases
  gh api repos/kawadeomkar/duscope/immutable-releases --jq .enabled   # true
  ```

- [ ] No repository secret that nothing reads. `CARGO_REGISTRY_TOKEN` published
  v0.0.1, before trusted publishing ([RELEASING.md](RELEASING.md#secrets)), and
  was still a repository secret after v0.4.0, with `publish-update` on all six
  crates. Revoke the token on crates.io (Account Settings, API Tokens), then
  delete the secret.

  ```sh
  gh api -X DELETE repos/kawadeomkar/duscope/actions/secrets/CARGO_REGISTRY_TOKEN
  ```

## Owned by other packages

- [x] GitHub Pages, for the apt repository: P0-REPO-03. Served at
  https://kawadeomkar.github.io/duscope/ with HTTPS enforced, from the `gh-pages`
  branch, which holds a placeholder page until apt.yml publishes `/apt`. From
  P5-REL-02, apt.yml's `publish` job deploys the site from the `github-pages`
  environment, with `pages: write` and `id-token: write` in that job alone, once
  Pages' source is GitHub Actions ([Environments](#environments)).
- [x] Protection for `v*` tags (P0-CI-02): a tag ruleset under which only a
  repository administrator, the author, may create, move or delete a `v*` tag.
  Tags are never moved or deleted (a pulled release burns its number), and the
  `GITHUB_TOKEN` cannot create one. release.yml's `verify-tag` job checks the
  signature as well, so a tag pushed past the rule still releases nothing.
  `actor_id` 5 is the built-in admin role. Applied on 2026-10-24 as ruleset
  25776511, "Release tags". The rule goes by the tag's name alone, so the
  author creates a patch's tag on its `hotfix/vX.Y.Z` branch
  ([RELEASING.md](RELEASING.md#from-a-hotfix-branch)) as on `main`. No ruleset
  or protection covers `hotfix/*` branches (read on 2026-11-15), so pushing one
  needs no setting either, and no check is required before a pull request into
  one merges. So for a patch, verify-tag's check that the tag's commit is on its
  hotfix branch proves only that someone pushed it there: the signed tag is the
  gate, and the author signs only a commit whose checks passed. A ruleset on
  `hotfix/*` that requires a pull request and `main`'s checks would make it mean
  what it means for `main`; there is none.

  ```sh
  gh api -X POST repos/kawadeomkar/duscope/rulesets --input - <<'EOF'
  {
    "name": "Release tags",
    "target": "tag",
    "enforcement": "active",
    "conditions": { "ref_name": { "include": ["refs/tags/v*"], "exclude": [] } },
    "rules": [{ "type": "creation" }, { "type": "update" }, { "type": "deletion" }],
    "bypass_actors": [{ "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always" }]
  }
  EOF
  ```

- [x] Protection for the `bench-results` branch (P0-BENCH-02): a branch ruleset
  under which nobody, administrators included, may delete the branch or rewrite its
  history. The nightly benchmark job only adds commits to it, so its pushes pass.
  Applied on 2026-10-25 as ruleset 25818907, "bench-results".

  ```sh
  gh api -X POST repos/kawadeomkar/duscope/rulesets --input - <<'EOF'
  {
    "name": "bench-results",
    "target": "branch",
    "enforcement": "active",
    "conditions": { "ref_name": { "include": ["refs/heads/bench-results"], "exclude": [] } },
    "rules": [{ "type": "deletion" }, { "type": "non_fast_forward" }]
  }
  EOF
  ```

## Changing the required checks

A renamed job, a new matrix entry or a new job in ci.yml or release.yml changes
the check names. Update the PUT above in the same pull request:
`p0_ci_01_settings_require_exactly_the_required_checks` works out the name each
job a pull request runs reports from its `name:` and matrix (its id, for a job
with neither), and fails unless they are exactly the checks in the PUT. A new
release.yml job that runs only for a tag goes on the test's tag-only list
instead, and a ci.yml job that should not gate a merge on its optional list.
When the author runs the PUT depends on the change:

- A check is added: after the merge. Until then branch protection does not wait
  for the new check.
- A check is renamed or removed: just before merging that pull request. Branch
  protection waits for every name in the PUT, and the pull request reports only
  the new names, so with the old settings it could never merge (administrators
  are included). Other open pull requests then wait on the new names until they
  are updated with `main`, which `strict` asks of them anyway.

## Auditing

```sh
gh api repos/kawadeomkar/duscope/branches/main/protection
gh api repos/kawadeomkar/duscope --jq '{allow_squash_merge, allow_merge_commit, allow_rebase_merge, security_and_analysis}'
gh api repos/kawadeomkar/duscope/actions/permissions
gh api repos/kawadeomkar/duscope/actions/permissions/workflow
gh api repos/kawadeomkar/duscope/actions/permissions/fork-pr-contributor-approval
gh api repos/kawadeomkar/duscope/private-vulnerability-reporting
gh api repos/kawadeomkar/duscope/vulnerability-alerts --silent && echo "Dependabot alerts: on"
gh api repos/kawadeomkar/duscope/rulesets
gh api repos/kawadeomkar/duscope/actions/variables
gh api repos/kawadeomkar/duscope/actions/secrets --jq '.secrets[].name'
gh api repos/kawadeomkar/duscope/environments --jq '.environments[].name'
for e in tap apt github-pages release; do gh api "repos/kawadeomkar/duscope/environments/$e/deployment-branch-policies" --jq ".branch_policies[] | \"$e \\(.type) \\(.name)\""; gh api "repos/kawadeomkar/duscope/environments/$e/secrets" --jq '.secrets[].name'; done
gh api repos/kawadeomkar/duscope/environments/release --jq '[.protection_rules[].type]'
gh api repos/kawadeomkar/duscope/pages --jq .build_type
gh api repos/kawadeomkar/duscope/immutable-releases --jq .enabled
gh label list --repo kawadeomkar/duscope
```
