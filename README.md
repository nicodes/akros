# akros

Akros is a Rust CLI for scaffolding repositories, checking build, test, and release configuration, and managing a fleet of local checkouts.

## Install

Install Akros with Mise or download an archive for your platform. Replace `<VERSION>` with a published version from [GitHub Releases](https://github.com/nicodes/akros/releases). For command-level cleanup help and literal cleanup paths, choose a release that documents support for both.

```sh
mise use --global 'github:nicodes/akros@<VERSION>'
```

Each computer needs this global installation. The installed Akros reads the version in `.akros/action.yml` and runs that version for checks, tests, audits and merges. `.akros/action.yml` is the only place for the version. Do not add `github:nicodes/akros` to the repository's `mise.toml`: `akros check` warns about the entry. In GitHub Actions, the Akros action puts the same version on `PATH`.

On launchers that support command-level help for cleanup, use `akros <command> --help` or `-h` to show usage from the installed launcher. A help flag before `--` takes precedence over other command arguments. Help identifies the launcher version and works without reading the repository pin, running a task, or downloading a binary. On releases through v0.24.0, use only top-level `akros help` for cleanup help. Those releases can treat `--help`, `-h` and `--` as paths to remove.

Use `akros --which` to check the repository pin. Stdout gives the selected tag and path, which can be an expected cache path. Stderr identifies the launcher, the repository pin, its local availability, and the evaluator selected for pinned commands, if available. This command does not install the pin. `akros --self-version` identifies the launcher, while `akros version` follows the repository's runtime pin.

## Development

With [Mise](https://mise.jdx.dev/) installed, run `mise run help` for the available tasks.

```sh
mise run setup
mise run build
mise run test
```

## Compose a repository

A **recipe** identifies what you build and where its source lives. An **ingredient** describes technology used there. A repository shares one tool lock, a root command per phase and one CI workflow. Delivery is optional.

For an existing API and website, run the following from the repository root.

```sh
akros init --recipe rust-backend:api --recipe typescript-website:web
mise lock
akros doctor --format json
akros plan --format json
```

Review the generated tasks against your build outputs and tests. Commit the lock and the generated configuration. The generated CI runs the full Test job on every update of a ready pull request, and a new push cancels the run of the previous one. A draft starts no runner, so keep a pull request in draft to save minutes. Require the Test job before merging. Main runs the full suite. The generated merge workflow starts no job for a CI run that concluded skipped, so draft pull request updates allocate no runner.

For a single component, omit the path in the CLI. Use `path = "."` in `akros.toml`. The following example adds an explicit database ingredient.

```toml
version = 2
managed_tests = true

[[recipes]]
name = "rust-backend"
path = "api"
ingredients = ["postgres"]

[[recipes]]
name = "typescript-website"
path = "web"
```

| Recipe | Expected source |
| --- | --- |
| `rust-backend`, `rust-cli`, `rust-package` | Cargo.toml |
| `typescript-frontend`, `typescript-website`, `typescript-package` | package.json |
| `react-native-app`, `react-native-package` | package.json |
| `godot-app`, `godot-addon` | project.godot or plugin.cfg, respectively |
| `github-actions` | Workflow definitions and authored action tests |

For Godot add-ons, Akros looks for the nearest host project in the add-on directory, its ancestors and their tests directories. Set `AKROS_GODOT_ADDON_HOST` relative to the add-on and `AKROS_GODOT_ADDON_TESTS` relative to that host for a custom layout.

IDs come from the recipe path with slashes replaced by dots. Root recipes use their name. An ID collision, invalid relative path or unknown name fails validation. Declare recipes in build order. Use `akros inspect` to see IDs, paths, tool pins, detected ingredients and their sources.

Akros reads direct Cargo dependencies, inherited workspace dependencies requested by a member, and package.json dependencies in each recipe directory. It recognizes `astro`, `axum`, `clerk`, `expo`, `nativewind`, `playwright`, `qwik`, `react`, `react-native`, `solidjs`, `sqlx`, `tailwind`, `testcontainers`, `tokio`, `vite` and `vitest`. Use `exclude = ["vite"]` to suppress a detection. Explicit declarations take precedence over discovery. A name cannot appear in both lists.

Declare `docker`, `ghenv`, `godot-test`, `podman`, `postgres`, `redis`, `s3` and `sqlite` explicitly. Ingredients are descriptive. Service provisioning, credentials, migrations and delivery stay under explicit project control.

### Agent commands

```sh
akros inspect --format json
akros doctor --format json
akros plan test --changed api/src/main.rs --format json
akros setup
akros build
akros test --recipe api
akros test
akros check --format json
```

Inspection, diagnosis and planning use the running evaluator offline. Inspect returns the app pin, evaluator identity, recipe data, declared commands as Mise argument arrays, test order, tool declarations and lock versions. Doctor also checks for Mise on PATH. These checks leave installed SDKs, credentials, services and remote release verification to their explicit setup or verification steps. Review `evaluator.matches_action_pin` before treating a result as authoritative.

Plan lists setup, build and test in order or previews one phase. Check `configuration_ok` and `recommended_actions` separately from whether a plan could be produced. Setup can bootstrap the project's pinned tools. Build, test and dev delegate to the repository pin and require v0.7.0 or newer. Each command runs only the requested Mise task. Dev requires a declared task. With `--format json`, task logs go to stderr and stdout contains one report.

Use `--recipe ID` for an explicit selection or repeat `--changed PATH` for repository-relative changes. A single unambiguous component can use `recipe:<id>:build`, `recipe:<id>:test` or `recipe:<id>:dev` when declared. Setup always runs at the root. Shared paths, ambiguous ownership, root recipes and missing scoped tasks fall back to the repository task for change-based selection. Use scoped commands for local feedback and always run full validation before merging.

Use `akros plan test --since HEAD --format json` to include staged, unstaged and untracked paths. Supply a local base revision instead of HEAD to include committed changes. A rename considers both paths. Run `akros test --since HEAD` for the selected local test. Check `scope`, `changed_paths`, `next_command` and `full_validation_required` in the plan.

Use `akros recipe security --plan --format json` to preview a redacted Gitleaks scan. Omit `--plan` to run it. Use `--config` to require the root configuration and `--all-sizes` to remove the default 4 MB cutoff. The scan reads each file that Git tracks and each new file that Git does not ignore, also in submodules, and names the file and line of each finding. So `.gitleaks.toml` needs no list of build folders. The scan fails if Git cannot list the files. Install these tools through the project's setup task.

Add `--cargo`, `--npm` or `--bun`, each with an optional path, to audit dependencies. An audit fails only for a finding that the base does not have, and shows the others as warnings, also in the summary of the GitHub Actions job. So a new advisory does not block an unrelated pull request. In GitHub Actions, this comparison is only for the events `pull_request` and `merge_group`, and for the workflow `ci.yml`. In each other workflow, such as `release.yml`, `deploy.yml` or `security.yml`, and on the `schedule` event, every finding fails. So run `mise run test:security` in a daily workflow to see new advisories. The Akros action fetches the commit that the audit compares with. `akros recipe security --help` has the exact rules.

Run `akros check` to validate configuration, Mise tasks, workflows and the action pin. Use `--format json` for a versioned result with an `ok` flag, findings and fixes, or `--format github` for annotations. Use `akros recipe plan --format json` to see the managed test sequence without running it.

To migrate a version 1 declaration, pin Akros v0.7.0 or later in the action. Set `version = 2`, replace `stack` with one or more recipes, move `components` to `sdks` and replace `stack_version = 1` with `managed_tests = true`. Update the managed runner to `akros recipe test`. Existing repository-owned tests can omit `managed_tests`. Keep top-level settings above any recipe tables. Run `akros check` and compare test plans before merging.

Set `[merge] mode = "review"` and `akros = "auto"` to require manual review of dependency updates while allowing isolated Akros pin updates to merge after the robot verifies the published release, its exact tag commit and exact-head CI. If `akros` is omitted, pin updates inherit the repository's merge mode.

The merge robot does not merge while a `release.yml` run on `main` is unfinished, because a release that requires the current main fails when `main` moves. Unfinished means requested, queued, pending, in progress or waiting. As the last read before each merge, the robot lists that workflow's runs from the past 35 days, the longest GitHub lets a run last, 100 per page up to its usual page limit. It reports the pull request as `deferred`, stops the sweep and exits successfully without opening an issue or adding a label. `paused` is different: it means current main lacks final-source proof. A release run that waits for an environment approval (up to 30 days) or sits in a queue holds every merge for as long as it waits. Cancel the run to free the robot at once. Once the release ends, the robot merges on its next run: a watched CI completion, its daily schedule or a manual dispatch. That can be up to a day later. A repository without `release.yml` merges as before. If GitHub returns any other error while listing release runs, including more history than the page limit, the merge run fails without merging.

While the robot is paused, its output and job summary give the reason. If CI or Deploy failed on `main`, the robot also opens one issue, and closes it when `main` passes. A scheduled robot run fails when the pause is older than 24 hours, counted from the commit on `main` or from the open pause issue, whichever is older. Its error annotation gives the reason. Runs from other events stay green.

Run `akros merge status --owner <owner>` to list what needs somebody in all repositories of an owner. Repeat `--owner` for more owners. It lists each workflow whose newest scheduled run failed, or that failed two or more of its last seven scheduled runs in the past 7 days. The line shows how many of these runs failed. For repositories with `akros.toml` and `merge.yml`, it also lists robots without a scheduled run in the past 48 hours and Dependabot pull requests older than 7 days. It works in any directory, changes nothing and needs a little more than one GitHub request for each repository with workflows, so about 90 repositories take some minutes. A robot on an Akros version that cannot report a long pause shows up only through its old pull requests. Use `--format json` for programs. The exit status is 1 if something needs attention or a request failed; a failed request always prints an error.

In JSON, each `old-pull-request` row includes `number`, `age_days` (whole elapsed days), `head_sha`, and `check_rollup`. The SHA and GitHub rollup state come from the same observed head commit. A missing value is `null`. For example, a known head can have no rollup yet. A pull request just over seven days old still has an `age_days` value of `7`. These observations do not determine whether a pull request is eligible to merge. Other row kinds keep their existing fields.

To read evidence for one pull, use `akros merge status --pull 'OWNER/REPOSITORY#NUMBER' --head SHA --format json`. Use the SHA from the scan to detect a changed head. Omit `--head` to read the current head. This makes one read-only request and does not scan owners. A review label is only an observation. A current-head review decision requires a matching marker from the GitHub Actions bot among the latest 50 comments. Akros reports a failing check only if GitHub says the check is required for this pull request. The result is unknown if the head does not match or the needed evidence is missing or incomplete. A successful read exits `0`; a failed request exits `1`. Neither case determines merge eligibility.

### Reusable configuration check

Add a separate configuration check to a GitHub Actions caller. The reusable job checks the caller event's revision and runs `akros check` with GitHub annotations. It uses `contents: read` and needs no secrets, app tool installation or Actions caches. Keep the caller's existing required build and test jobs.

Replace `<WORKFLOW_SHA>` with the full commit SHA that contains the reusable workflow. The caller's checked-out `./.akros` action installs its pinned executable. Use an Akros release that accepts this SHA-pinned workflow call under `C-NOREUSE`.

```yaml
name: configuration
on:
  pull_request:
    types: [opened, synchronize, reopened, ready_for_review]

permissions: {}

jobs:
  configuration:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Configuration' || 'Configuration' }}
    if: github.event.pull_request.draft != true
    permissions:
      contents: read
    uses: nicodes/akros/.github/workflows/check-configuration.yml@<WORKFLOW_SHA>
```

The default runner is `ubuntu-24.04`. An organization caller with existing Blacksmith access can set `with.runner` to `blacksmith-2vcpu-ubuntu-2404`. The job executes the local action from the caller's selected revision. Use GitHub-hosted runners for untrusted pull request code. Select a non-GitHub runner only for revisions trusted to execute on that runner. GitHub reports the caller and called job names together, for example `Configuration / Check Akros configuration`.

### Generated workflows

For a version 2 configuration with a `godot-addon` recipe, add this table to `akros.toml`.

```toml
[workflows]
ci = "godot-addon"
```

The default timeout is 45 minutes. Select `ci = "godot-addon-20-minutes"` for a 20-minute job. Select `ci = "godot-addon-40-minutes-setup-token"` for a 40-minute job that passes the job's existing read-only GitHub token to Setup.

For a JavaScript package with a version 2 `github-actions` recipe, set `ci = "javascript-package"` in the same table. This profile runs a single `Build and test` job on `ubuntu-22.04` with a 10-minute timeout. Its manual dispatch accepts an optional `source` commit and verifies that commit before setup.

For an existing source-bound Godot CI workflow, set `ci = "godot-app-source-bound"` in the same table. Use a version 2 `godot-app` recipe at `app` and `blacksmith = true` under `[check]`. The `Build and test` job runs on `blacksmith-4vcpu-ubuntu-2404` for ready pull requests, merge queue checks, and manual dispatch. When dispatch supplies `source`, the job checks the exact checkout before setup. Keep the caller's `mise run setup`, `mise run build`, and `mise run test` tasks and its existing browser and security report paths.

For existing application CI with prepared dependency merges, use a version 2 configuration and `blacksmith = true` under `[check]`.

```toml
[workflows.ci]
kind = "prepared-application"
qualification_reports = "browser-integration-e2e"
```

Use `browser-integration-e2e` to upload `.artifacts/browser/`, `.artifacts/integration/`, and `.artifacts/e2e/`. Use `security-integration` to upload `.artifacts/security/` and `.artifacts/integration/`. The `Build and test` and `Validate dependency merge` checks use the same `blacksmith-4vcpu-ubuntu-2404` job. Prepared dispatch verifies `source`, prepares the exact `pr` and `head`, and checks the resulting tree after testing. Keep the caller's existing setup, build, test, report, and delivery tasks.

For a version 2 website with a root `github-actions` or `typescript-website` recipe, select the existing check context.

```toml
[workflows.ci]
kind = "website-check"
context = "test"
```

Use `context = "test"` for the `Test` check or `context = "ci"` for the `ci` check. The single job runs `mise run setup` and `mise run check` on `ubuntu-24.04` with a 40-minute timeout. If the existing check stages the website under `.artifacts/dist/` and uploads it for validation, add `artifact = "tested-site"`. The job uploads that directory, including hidden files, for seven days. It fails on an empty artifact. Site publishing stays with the repository's delivery provider.

Set `kind = "website-check-inline"` under `[workflows.ci]` for the fixed `Test` workflow that prepares dependency merges inline and runs the existing Mise setup and check tasks.

The `workflow render` and `workflow check` commands use the Akros release pinned in `.akros/action.yml`. Update the pin to a release that supports each declaration before opting in or in the same commit. Run `akros workflow render`, review the declared workflow files and commit them with the declarations.

Run `akros workflow check` to compare the checked-in files with their templates byte for byte. If your CI already runs `akros check`, that check reports drift as `C-WORKFLOW-DRIFT`. Declare each workflow only when its template matches the repository's existing behavior.

Add `--verify-repeat` to `akros workflow update` to prepare a second update in staging. It uses the same verified release and declarations, then compares the pin, configuration, Git attributes and all generated workflows byte for byte. If the second update fails or would change any bytes, Akros refuses the update before writing the checkout. Preview remains read-only.

For `workflow update --format json`, `target_pin` is the requested release and `evaluator` identifies the verified binary that evaluated the candidate, or is `null` if no evaluator was available. `changed_paths` lists the candidate changes and `written_paths` lists only writes to the checkout. `repeat.status` is `not_requested`, `not_run`, `stable`, `changed`, or `failed`. Only `stable` means that a second update completed and had no changes. `repeat.changed_paths` lists the paths that a second update would change.

With a pin that supports `--format json`, add it to `workflow check` or `workflow render` for one versioned result. The result identifies the evaluator that ran and the repository's target pin. It lists the declared paths checked, which files were missing or differed before the command, and which paths render wrote. A second render of an unchanged checkout reports `clean` with no writes. Status `no_declarations` distinguishes an empty declaration set from a clean comparison. Status `error` means evaluation or rendering failed. `evaluator` is `null` if dispatch failed, and `written_paths` is `null` if an error during writing leaves the final write list uncertain. The format does not change the command's exit status.

Use `akros workflow update --release <TAG> --sha <COMMIT>` from the installed Akros to preview a workflow-only upgrade. Select a published target release that supports `workflow update`. Akros verifies the target archive checksum and release attestation, then renders and checks the workflows with that executable. Add `--apply` to update `.akros/action.yml`, the declared files and their file-specific LF rules in `.gitattributes`. If the update also changes workflow settings, pass `--declarations <FILE>` with a replacement `[workflows]` table that keeps all the existing declarations. Akros writes that table to `akros.toml` in the same update.

When Dependabot or an advisory identifies an action update for a generated workflow, update the affected templates under `templates/` in a reviewed Akros pull request. Update the same action references in Akros's scanned workflows in that pull request. Once an Akros release contains the changes, prepare the caller update from a maintainer branch with `akros workflow update`. Review the diff. Run `akros --fetch` to install the new pin for local checks, then run `akros workflow check` and the caller's tests. Commit the update in a normal pull request. Keep Dependabot scanning the workflow files so it can still report action updates. Use the existing dependency update process for authored files.

In a version 2 configuration, `merge = "ci"` under `[workflows]` generates `.github/workflows/merge.yml`. This template watches completed `ci` runs and supports the standard scheduled and manual merge checks.

Set `source_checks = "bash-script"` under `[workflows]` to generate the pull-request-only `Source checks` job. Check in `scripts/source-checks.sh` with the repository's source test commands. The job runs `akros check` before the script and stops on a failing command.

Use `merge = "ci-legacy"` to preserve a CI-only workflow that also starts after eligible skipped runs. The repository checker still reports `C-MERGE-SKIPPED` for this profile. With `delivery = "komizo"`, use `merge = "ci-deploy-blacksmith"` to watch completed `ci` and `Deploy` runs on `blacksmith-2vcpu-ubuntu-2404`. Both `ci` and `ci-deploy-blacksmith` skip upstream runs with the conclusion `skipped`. All three profiles use the repository's existing merge policy and proof requirements.

If a `godot-addon` recipe uses the `addon` directory and publishes a flat ZIP through the standard manual release workflow, declare the existing archive stem and environment.

```toml
[workflows.release]
kind = "godot-addon"
addon = "@example_fixture"
environment = "release"
```

Set `environment` to the existing release environment when the publication job uses one. The release template uses `addon/plugin.cfg` for the version. It runs the repository's Mise tasks and verifies the attested assets before publication. Rendering writes the workflow definition only.

Use `tag_prefix` for a prefix other than `v`. `mode` defaults to `bump` and supports `plugin` to read the version directly. In bump mode, `initial = "bump"` uses `0.0.0` as the baseline when there are no prior tags. Set `resume = true` when the repository supports resuming an exact tagged release. Timeouts are in minutes. `validation_timeout` defaults to 20 and `publish_timeout` defaults to 10. Set `checksum = false` for a release without a separate checksum asset. List the basenames of extra attested files in `dist` under `evidence_assets`.

For a version 2 `rust-cli` recipe at the repository root, use the native CLI release profile when the repository already publishes the six native archives with `cli-v` tags.

```toml
[workflows.release]
kind = "rust-cli-native"
binary = "example-cli"
baseline = "1.2.3"
```

Set `binary` to the existing archive stem and `baseline` to the release planner's fallback version when no stable `cli-v` tag exists. The manual workflow runs the repository's Mise setup, native build and test tasks on x86-64 and ARM64 for Linux, macOS and Windows. It checks the six archives, attests them with their checksum manifest, and publishes the accepted files.

For a private disposable fixture with version 2 and `delivery = "komizo"`, declare its existing packet application and immutable provider inputs.

```toml
[workflows.deploy]
kind = "komizo-private-fixture"
komizo_ref = "1111111111111111111111111111111111111111"
application = "example-fixture"
core_ref = "2222222222222222222222222222222222222222"
core_release = "v0.7.1"
backup_ref = "3333333333333333333333333333333333333333"
```

Use full commit SHAs and set `core_release` to the release tag for `core_ref`. The profile writes `.github/workflows/deploy.yml` for the existing `packet-fixture` environment. Its repository-owned scripts have fixed entrypoints.

| Script in `tests/` | Arguments in order |
| --- | --- |
| `build_stateful_oci.sh` | None |
| `verify_packet_registry.py` | None |
| `prepare_disposable_host_inputs.sh` | Core commit, Core release tag, backup commit |
| `install_disposable_backup_provider.sh` | Backup commit |
| `prepare_disposable_kvm.sh` | None |
| `disposable_host.py` | None |

For an existing private game delivery with the packet, cold setup and inline notification checks, select the fixed game profile. Use configuration version 2 with `delivery = "komizo"` and a `godot-app` recipe.

```toml
[workflows.deploy]
kind = "komizo-private-game"
komizo_ref = "4444444444444444444444444444444444444444"
application = "example-game"
deployment_url = "https://game.example.org/"
```

Set `komizo_ref` to the current full provider commit and `deployment_url` to the HTTPS site root with its trailing slash. This profile uses the repository's existing Mise tasks, `tests/contracts/test_cold_checkout.py`, Blacksmith runners and `Production` environment. It verifies the site root and `release-manifest.json` for the tested revision. Compare the generated workflow with the existing caller before adoption.

### Generated native Rust CI

For a version 2 configuration with a `rust-cli` recipe, select `ci = "rust-cli-native"` in `[workflows]` to generate the inline native CI workflow. This profile runs the `Test` job and five native jobs for Linux x86-64 and ARM64, macOS x86-64 and ARM64, and Windows x86-64. It uses the repository's existing Mise tasks and Cargo download cache.

Select `ci = "rust-cli-native-six-platform"` for the same workflow with the six-platform matrix. In that matrix, macOS x86-64 runs before macOS ARM64, macOS ARM64 uses `macos-26`, and Windows ARM64 uses `windows-11-arm`.

Select `ci = "rust-cli-native-six-platform-macos-15"` when the six-platform workflow uses `macos-15` for macOS ARM64.

Select `ci = "rust-cli-native-six-platform-macos-15-windows-cache"` to add the Cargo compile cache for Windows x86-64 on pushes to `main` and pull requests targeting `main`. All other jobs and events use the Cargo download cache.

For the fixed four-target Linux and macOS profile, set `kind = "rust-cli-native-four-platform"` and an `advisory_env` such as `"DEMO_RUN_ADVISORIES"` under `[workflows.ci]`. The profile runs the existing `_test-native` Mise task and enables that advisory setting only on Linux ARM64.

Compare the rendered CI with your existing jobs and runner requirements before opting in. Use `akros workflow render` to write the workflow and `akros workflow check` to check it. If the existing Mise test tasks run `akros check`, that command checks the generated workflow in the same jobs.

If you render files without `workflow update` and Git converts line endings on checkout, add a rule such as `/.github/workflows/ci.yml text eol=lf` to the repository's root `.gitattributes` for each generated file.

### Generated scheduled Security

For a version 2 configuration with a root `rust-cli` recipe, add this table to manage `.github/workflows/security.yml`.

```toml
[workflows.security]
kind = "rust-cli-native"
daily_at_utc = "04:07"
```

Use a daily UTC time in `HH:MM` format. The workflow keeps the input-free manual dispatch and the audit job on `main`. It runs the repository's Mise setup and security tasks. If the job fails, it comments on an open issue titled `Security checks failed` or creates an issue with that title.

For a read-only advisory job in a version 2 configuration, use `kind = "dependency-advisory"` in the same table. The `Dependency advisories` job runs `mise run test:security` on `main` with `MISE_LOCKED=true`, `contents: read` and a 20-minute timeout. Keep the task in the repository.

For a `typescript-website` recipe that runs setup before the advisory check, set `kind = "website-advisory"`, `daily_at_utc`, and `task = "test:security"` or `task = "vuln"` in `[workflows.security]`.

For a version 2 configuration with a `godot-addon` recipe, declare the existing daily audit as follows.

```toml
[workflows.security]
kind = "godot-addon"
daily_at_utc = "04:17"
timeout_minutes = 60
preparation = "mise-locked"
```

Set `timeout_minutes` to the existing job timeout, from 1 to 180 minutes. Use `mise-locked` for `mise install --locked` or `npm-ci` for `npm ci --no-fund --no-audit`. The audit runs the repository's `mise run test:security` task on `main` and uses the same issue title as the native audit.

Compare the generated workflow with your current schedule, runner, audit steps and issue permissions before committing the declaration. If your checkout converts line endings, add `/.github/workflows/security.yml text eol=lf` to `.gitattributes`.

### Generated Maintenance reporting

In a version 2 configuration, add this table to manage `.github/workflows/maintenance.yml`.

```toml
[workflows.maintenance]
kind = "tools"
schedule = "daily"
```

The `tools` profile accepts `daily` at 09:21 UTC or `monday` at 09:53 UTC. Use `kind = "tools-and-packages"` without a `schedule` field to check tools on Monday at 09:25 UTC and inspect the Bun project in `app` on Monday at 13:25 UTC. Manual dispatch runs each configured job on `main`. The jobs keep their read-only permissions and retain the `tool-updates` and `package-updates` reports for 30 days.

### Generated Documentation policy

In a version 2 configuration, add this table to manage `.github/workflows/documentation-policy.yml` for the existing `Documentation policy` check.

```toml
[workflows.documentation]
history = "privacy-aware"
```

The default `history = "privacy-aware"` uses a shallow checkout for private repositories and a full checkout for public repositories. Use `history = "full"` if the documentation policy requires complete history even for a private repository. The single job runs the caller's existing `python3 .github/scripts/check-documentation.py` command on `ubuntu-24.04` with read-only contents access. Keep the repository's existing script and source policy. Check the generated workflow against the existing required check before adoption.

### Generated Preview signal

In a version 2 configuration with `delivery = "komizo"`, select the existing signal runner under `[workflows]` to manage `.github/workflows/preview-signal.yml`.

```toml
[workflows]
preview_signal = "blacksmith-2vcpu-ubuntu-2404"
```

Use `ubuntu-24.04` for the hosted runner. The `Signal owned preview change` job validates the pull request head SHA format for `labeled`, `synchronize`, `ready_for_review`, and `closed` events. It requires a same-repository, non-draft pull request against `main` with the `preview` label or a `closed` event. The separate `.github/workflows/preview.yml` runs the protected controller.

### Native Rust toolchain setup

In a native Rust job, pass one target triple as `native-rust-target` to `./.akros`. Declare the input with an empty default in `.akros/action.yml` and forward it as `native-rust-target: ${{ inputs.native-rust-target }}` to the pinned `actions/app` action. Use an Akros pin that supports the input.

```yaml
- uses: ./.akros
  with:
    cache: cargo
    native-rust-target: ${{ matrix.target }}
```

In setup mode, Akros installs `musl-tools` on Linux and adds the requested Rust target on the existing runner after app setup. Omit `native-rust-target` to skip that step. Keep the build and test commands in the native job.

### Project identity

Identify one project and component per checkout with an optional section in `akros.toml`. Multiple components can share the same project name.

```toml
[project]
name = "Harbor"
kind = "product"
component = "client"
```

Choose `foundation`, `tool`, `package`, `product` or `support` for the role of this repository. The role is descriptive. Recipe policy and delivery remain explicit. Inspection reports the project, selectable commands, configuration health and recommended actions with diagnostic codes. A missing identity is reported as null. Configuration health describes local checks only.

### Repository checks

Findings include a rule, file and line, and a fix. Run `akros check --explain <rule>` for guidance on a rule. Warnings leave the command successful when all error checks pass. New policy checks spend at least 30 days as warnings. Release notes identify promotions to errors as breaking changes.

| Rules | Severity | Introduced |
| --- | --- | --- |
| C-TASKS, C-HELP, C-NOBUILD, C-NOEMPTY, C-MISE | Error | v0.0.1 |
| C-PIN, C-NOREUSE, C-SHA, C-PERMS, C-SECRETS, C-PRT, C-REFS, C-CHECKOUT | Error | v0.0.1 |
| C-STRUCT, C-RUNNERS, C-DEPENDABOT, C-IMAGES, C-ZERO | Error | v0.0.1 |
| C-DOC | Error | v0.0.5 |
| C-PARSE | Error | v0.0.26 |
| C-DISPATCH, C-DEPS-PATHS, C-MISE-VERSION, C-TASK-SHAPE, C-MERGE-CHECKS | Warning | v0.0.26 |
| C-MERGE-SKIPPED | Warning | Next release |
| C-CACHE-MODE | Warning | Next release |
| C-WORKFLOW-DRIFT | Error for declared workflows | Next release |
| C-PREVIEW-QUEUE, C-PREVIEW-BYTES, C-PREVIEW-PLAN, C-PREVIEW-ACTION | Warning | Next release |

C-CACHE-MODE protects the caches that later runs restore. Only the trusted CI run may save them. The trusted run builds `main` code that nobody proposed: a push to `main`, or a dispatch on `main` with an empty `head` input. When CI provides main proof, the merge robot's final-source CI dispatch is such a run.

`ci.yml` sets `cache-mode: read` at the top. A job that should save caches is excluded from the trusted run by starting its condition with `!(github.ref == 'refs/heads/main' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch' && inputs.head == '')) &&`. Its copy, `<job>-main`, runs with exactly that trusted condition and `cache-mode: write`.

The copy may change only `if`, `name`, `cache-mode` and `permissions`. Every other key, including `steps`, `strategy`, `env` and `defaults`, must match. The templates share those keys through YAML anchors, one anchor per key, because GitHub does not support merge keys. In `needs`, the copy names the `-main` copy of each excluded job. The copy's name is a literal that no other check uses, so a skipped copy never satisfies a required check.

Shared keys must not read an excluded job through `needs`, in any form: `needs.<job>`, `needs['<job>']`, `needs.*`, `toJSON(needs)`, or an expression Akros cannot read. In the copy that job is absent, so anything guarded by it would be skipped. A job that has to read one stays unexcluded with `cache-mode: read`. Keeping that upstream job unexcluded is what lets the jobs after it be copied: leave `changes` unexcluded, and both `test` and `test-main` can need `changes` and read its outputs.

A job that needs an excluded job must either be excluded and copied itself, or be an aggregate. An aggregate needs both jobs, runs with `always()`, and reads their results only in the supported form, `${{ needs.<job>.result == 'skipped' && needs.<job>-main.result || needs.<job>.result }}`. That form is the only supported way to read results inside an aggregate, so the common `contains(needs.*.result, 'failure')` idiom is refused there.

The rule warns about any other `ci.yml` job that could save caches, including the dependency-validation dispatch. It covers only `ci.yml`: other workflows on `main` keep GitHub's trigger defaults. A missing copy, an extra copy, a copy that differs, and a follower that would not run on `main` are C-STRUCT errors rather than warnings. GitHub matches job ids in `needs` without regard to case, so in a workflow that uses the exclusion, every `needs` entry must be written exactly as the job id, and two job ids that differ only in case are an error. A half-applied migration tests nothing on `main`, and only a repository that adopts the exclusion can reach that state.

Releases before this check treat the excluded job and its copy as C-STRUCT errors. Bump the Akros pin to a release that contains the check before changing `ci.yml`, or in the same commit.

GitHub compares strings without regard to case. A dispatch on a branch named `MAIN` therefore satisfies the trusted condition and runs the copy with `cache-mode: write`. Its saves stay in that branch's own cache scope, which only that branch and its pull requests restore. The Akros action's own ref check is case-sensitive, so its cache steps only restore there.

Use `[[check.allow]]` with the exemptible rule, repository-relative path, and reason. A `job` or `task` field narrows a workflow or Mise exemption. For an intentionally unmanaged vendor or fixture lockfile, give `C-DEPS-PATHS` an explicit file or directory exemption. Invalid workflow YAML, write access in pull request jobs, and Mise task auto-installation are enforced regardless of exemptions.

`C-SHA` accepts full, lowercase 40-character commit SHAs for remote actions. GitHub-owned actions under `actions/` or `github/` can also use a major tag such as `v4`.

`C-NOREUSE` requires app workflow steps to use the local `./.akros` action. A workflow job can call `nicodes/akros/.github/workflows/check-configuration.yml` at a full, lowercase 40-character commit SHA. The caller job must grant `contents: read`, use only read permissions, and pass no secrets.

`C-STRUCT` allows `deploy.yml` to call `nicodes/komizo/.github/workflows/notify.yml` once as a terminal job when Komizo delivery is configured. Use the same full commit SHA and `komizo-ref` as the packet attestation, publication and deployment calls. Pass the results of `build-test`, `publish` and `deploy`, `github.sha` and the existing production environment. Give the job only `contents: read` and pass the optional `DISCORD_WEBHOOK_URL` secret explicitly. The build-and-test job remains the main proof when Deploy provides it. When all four `uses` pins move to the same commit, `akros fix delivery-refs` can align all four inputs together.

`C-RUNNERS` allows `blacksmith-2vcpu-ubuntu-2404`, `blacksmith-4vcpu-ubuntu-2404` and `blacksmith-4vcpu-ubuntu-2204` with `[check] blacksmith = true` in `akros.toml`. The two Ubuntu 24.04 labels can end in `;scheduling=flex` only when every workflow trigger is `schedule` or `workflow_dispatch`. Flex jobs can start up to 24 hours late. This applies to direct labels and matrix entries. With Actionlint 1.7.12, list the complete label, including the suffix, under `self-hosted-runner.labels` in `.github/actionlint.yaml`, for example:

```yaml
self-hosted-runner:
  labels:
    - 'blacksmith-2vcpu-ubuntu-2404;scheduling=flex'
```

Run a headless Godot test with a deadline and an exact success marker. Akros fails the test if Godot reports an engine error, even if the process exits successfully. Set `GODOT_BIN` to use a specific editor binary.

```sh
akros godot test --project . --script tests/serialization.gd --timeout 60 \
  --sentinel TEST_FAILURES:0 --assertions-regex '^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$'
```

Use `akros godot suite` with a project, test directory, and `--sentinel-prefix` to require every `*_test.gd` in that directory to pass.

`akros clean` removes the generated paths supplied by the repository's cleanup task. `akros runtime-inputs MANIFEST` prepares application runtime files during explicit setup. Both commands keep path validation in the CLI and input selection in the repository.

Use `akros clean -- PATH` for a literal path only if the launcher supports this syntax and runs cleanup itself. If cleanup would run in a different pinned binary, Akros stops without removing anything. Before retrying, align the launcher and repository pin on a release that supports this syntax. Do not use this syntax on releases through v0.24.0.

Verify a built add-on against its checksum and the current checkout's `package.files` and `addon/` contents.

```sh
akros package --verify-addon dist/@owner_package.zip
```

Run `akros godot web-templates` during setup with `--version` and the reviewed `--sha256` pin. Run `akros godot export-web` during build with the fixture project, preset, output path, and required output files.

Use `akros release publish` to publish a mutable GitHub release. The gdam CLI verifies attestations, checksums, the tag and its commit. Embedded add-ons still publish the flat `<name>.gdam.zip` install archive next to the editor archive. An add-on's `gdam.toml` may key dependencies as `owner/repo` or the legacy `@owner/repo`; the packaged `gdam.json` always uses `owner/repo`, and install folders stay `@owner_repo`.

Use `--archive-files` to select the files shipped alongside a native executable. An entry of the form `name=path` gives a repository file its name in the archive.

```sh
akros package --tag build --binary example --output dist \
  --archive-files README.md,LICENSE,notices.txt=vendor/NOTICE
```

## Manage a fleet

Run the installed Akros binary against local Git checkouts. No account, server or project setup is required. These commands use the running evaluator, including when a project pins an older release. Keep the inventory, evidence and generated reports private if they contain local paths or nonpublic project details.

```sh
akros fleet inspect --root ./workspace --format json
akros fleet drift --root ./workspace --inventory ./fleet.toml
akros upgrade plan --root ./workspace --inventory ./fleet.toml > review.json
# Read review.json before applying it.
akros upgrade apply --root ./workspace --inventory ./fleet.toml --plan review.json --state-dir ./private-state
```

The default root is the current directory. Discovery stops at each Git checkout and selects those with an `akros.toml`. It skips directory symlinks, hidden directories, vendor, node_modules and target. Use an external inventory to select only specific projects, including worktrees in hidden directories. Paths in the inventory are relative to the root. An explicit missing or invalid checkout blocks the plan. Use an active inventory or exclude archived directories when working with historical clones. Discovery does not query a hosting provider.

```toml
version = 1
projects = ["games/harbor", "services/weather"]
exclude = ["archive"]

[profiles.build]
python = "3.13.11"

[profiles.api]
rust = "1.94.0"

[assignments]
"games/harbor" = ["build"]
"services/weather" = ["build", "api"]
```

Omit `projects` to discover the workspace. Profiles add exact version requirements to assigned projects. Give exceptions their own profile. Conflicting requirements block the plan. Profiles cannot change the Akros or Komizo release identity. Update those providers through the repository's reviewed release workflow.

These operations emit versioned JSON. Inspection includes the full local report per project. Drift returns a nonzero exit code for drift, invalid configuration or blocked projects. A project without managed SDK requirements is marked unmanaged when its configuration passes. Planning can succeed with outstanding changes. Read `configuration_ok`, `edits.changes`, `edits.blocked` and `edits.next_argv` separately.

Apply recomputes the entire plan before any write and rejects a changed plan or blocked project. It replaces only reviewed, existing, simple version strings in `mise.toml`, preserving comments and other task content. Use exact semantic versions for automated edits. Coupled download options and checksums may require manual review. Writes are atomic per file. A later failure reports which projects were already written. The apply report describes inputs before the changes.

Run each returned lock command in the indicated checkout after review, check the resulting lockfile and repeat the plan. Use the pinned check and the project's setup, build and tests to validate the result. Local upgrade commands never run project tasks, update locks, publish or deploy.

### Workflow and dependency review

Use a recipe to describe a component and its validation phases. Use ingredients to explain optional tooling or service checks. Keep runner, permission, secret and deployment choices explicit. Existing required check names are part of branch protection. Name direct CI steps running `mise run setup`, `mise run build` and `mise run test` **Setup**, **Build** and **Test**.

```sh
akros fleet workflows --root ./workspace --inventory ./fleet.toml
akros fleet dependencies --root ./workspace --inventory ./fleet.toml
```

The workflow report groups CI variants by recipe and shows ingredients, trigger settings, runners, permissions and step naming findings. It reads the working tree and returns nonzero for blocked or divergent projects. Compare variants before changing any required job or platform.

The dependency report compares direct Cargo, npm and Mise declarations, including inherited Cargo workspace requirements. Use the reported manifest hashes to identify changed inputs. A candidate indicates a possible common version. Check registry availability, lockfiles and tests before adoption. Unsupported selectors require review. The report leaves files unchanged. Differences are findings. Input diagnostics cause a nonzero exit.

For dependency validation, the pinned composite action accepts `task: prepare-merge`. Give the step the reviewed `AKROS_BASE` and `AKROS_HEAD` environment variables. Set `AKROS_PR` for numeric PR validation and `AKROS_MERGE_BASE_DATE=true` for a consistent timestamp across jobs. The action checks the bot dispatch and current main revision and returns the resulting `tree` output. Keep the final tree and clean-worktree checks after the test steps.

In `task: setup`, the `cache` input selects caches by name, separated by any whitespace.

- `cargo` keeps Cargo downloads.
- `cargo-target` keeps the Rust target directory. The action asks `cargo metadata` for the directory, which honours `.cargo/config.toml`. If Cargo or `jq` cannot supply a non-empty `target_directory` string, the action logs a warning and uses `CARGO_TARGET_DIR`. If that variable is unset, the fallback is `target`. If the target directory is empty, contains glob characters, `!` or `~`, or is a symbolic link, the step fails with exit code 65. The cache key requires `rustc` from the app tools. The workspace must be at the repository root, and steps that use another `working-directory` are not covered. The action sets `CARGO_INCREMENTAL=0` unless that is already set.
- `tools` keeps the installed Mise tools.

The action uses these caches only in jobs defined in the repository's own `.github/workflows/ci.yml`. Reusable workflows get none. Switching main proof to Deploy does not move cache writes to Deploy. Without CI pushes or trusted CI dispatches, CI can restore existing caches but will not refresh them.

Trusted runs of `main` code save: a push to `main`, or a dispatch on `main` with an empty `head` input. Pull request, merge queue and dependency-validation dispatch runs only restore. Other workflows, including releases, get no cache.

The action identifies the workflow from `job.workflow_ref`. GitHub does not document that context for composite actions, and GitHub Enterprise Server lacks it. When it is empty, the action uses `github.workflow_ref` instead. This happens on GitHub Enterprise Server, or if composite actions turn out not to see the context. That reference names the caller, so a reusable workflow called from `ci.yml` then gets `write` or `read` like its caller. When any cache is selected, the step logs which reference it used and the resulting mode, so the run shows whether that limit applies.

These rules govern only the action's own steps. GitHub's cache scopes and the workflow's or job's `cache-mode` are the security boundary. Any job on `main` that may write caches can replace what later runs restore. Give only the push to `main` write access, and keep `cache-mode: read` for every other job.

Keys include the runner OS and architecture, `mise.lock` and every `Cargo.lock`. Target keys also include the runner image name (`ImageOS`, not its weekly version), `rustc -vV` and `/etc/os-release`. Steps that save restore only their exact key. Restore-only steps fall back to the newest cache with the same prefix.

### Verification policy

```sh
akros fleet verify --root ./workspace --inventory ./fleet.toml --policy policy.json --evidence results.json
```

The policy and evidence must each cover exactly the selected projects. For example, a single-project policy could be `{"version":1,"projects":{"games/harbor":"authenticated"}}`. Evidence uses the format below. The command checks local Git state and supplied observations. Your provider must check the actual service and protect the integrity of those receipts.

| Policy | Required evidence for this revision |
| --- | --- |
| `ci` | CI |
| `inactive` | CI with hosting explicitly inactive |
| `fixture` | CI and deployment |
| `public` | CI, deployment and live verification |
| `authenticated` | CI, deployment, live verification and sign-in |

Review each project's status, code, issues and next action. Missing required, failed or stale observations block verification. Use clean checkouts without submodules or hidden index changes.

### Run a reviewed rollout

Start with a single candidate commit on a feature branch in each selected clean checkout. Review the inventory and policy. Keep state and the provider executable outside your checkouts.

```sh
akros fleet rollout plan --root ./workspace --inventory ./fleet.toml --policy policy.json --driver "$DRIVER" > rollout.json
akros fleet rollout apply --plan rollout.json --driver "$DRIVER" --state-dir ./private-state --jobs 4
akros fleet status --plan rollout.json --state-dir ./private-state
akros fleet rollout resume --plan rollout.json --driver "$DRIVER" --state-dir ./private-state --jobs 4
```

Use an absolute path for `DRIVER`. Plan records the executable digest, candidate, branch, base, tree and policy. Inspect the saved plan before applying. Apply and resume invoke the trusted driver with your permissions. Status only reads saved progress. A nonzero result means the rollout is incomplete or blocked. State is written after each accepted stage. Projects can proceed independently, with one worker by default and up to 32. Use separate reviewed plans for dependent waves.

Akros sends one JSON object on standard input with `version`, `operation_id`, `project` (path, policy, base, head, tree, branch), `stage` and prior `receipts`. The provider is responsible for remote identity, current base and head checks, required jobs, protected deployment controls and service authentication. Reconcile existing effects on every retry using operation ID, path and stage. An interruption can occur after an external action but before its receipt is saved.

The driver exits successfully and writes one JSON object under 8 KiB only after verifying the requested stage. Return `stage`, full `source` and a nonempty `reference`. Keep credentials and sensitive logs out of receipts. Exit nonzero to pause a project.

| Stage | Receipt contract |
| --- | --- |
| `pull_request` | Candidate head and PR reference |
| `candidate` | Candidate head, reviewed `base` and passing validation reference |
| `merge` | Actual merged source, exact `base`, reviewed `tree` and merge reference |
| `ci`, `deployment`, `live`, `authenticated` | Merged source and stage-specific reference, in policy order |

Keep the driver and its dependencies under trusted, reviewed control. Only the executable itself is hashed. Resume checks the reviewed local candidate before each remaining stage. Completed stages are historical receipts. Recheck the current deployment and main revision before relying on them for a new change.

### Dependencies and change impact

```sh
akros fleet graph --root ./workspace --inventory ./fleet.toml
akros fleet dependents services/weather --root ./workspace --inventory ./fleet.toml
akros fleet impact services/weather --root ./workspace --inventory ./fleet.toml
```

Use exact checkout paths as keys. Graph commands accept explicit Git checkouts without Akros configuration. To keep ownership or relationships outside a repository, add these tables to the inventory above.

```toml
[identities."games/harbor"]
name = "Harbor"
kind = "product"
component = "client"

[dependencies]
"games/harbor" = ["services/weather"]
```

Conflicting project identities are rejected. Graph edges run from consumer to dependency and include their evidence. Akros compares local manifest references with selected checkouts and their Git origins. Supported sources include Cargo, npm package manifests, Godot add-ons, Mise and GitHub Actions. Explicit edges cover dependencies such as remote APIs. Unselected repositories, implicit runtime use and unsupported manifest formats can leave gaps. The graph reads working files, so check each source before using its results to plan changes.

Dependents lists direct consumers. Impact includes the changed checkout in a dependency-first order and returns the affected consumers separately. Cycles within that set produce a nonzero exit status with the affected projects, cycle groups and a null order.

Use `changed-paths` to check file changes within one GitHub pull request. Quote each repository-relative glob. `*` matches within a path component and `**` crosses directories. A path without glob characters matches that exact path.

```sh
akros changed-paths --format json -- Cargo.lock 'assets/**' '**/*Dockerfile*'
```

For example, the command returns `{"version":1,"changed":true,"reason":"matched path","path":"assets/logo.svg"}`. Without `--format json`, it prints one line. When no path matches, or when the comparison is uncertain, `path` is null and `reason` explains the answer. Exit 0 means the command returned an answer. Exit 64 means invalid arguments.

Only a `pull_request` event with full history and the expected merge commit checked out can return `changed: false`. Akros reads `GITHUB_EVENT_NAME` and `GITHUB_EVENT_PATH`. It compares the unique merge base with the PR head, then the base with the checked-out merge. Both sides of a rename count. Akros returns the first matching path in sorted order from the first comparison with any match. If a required comparison fails, Akros reports `changed: true`.

### Resume an upgrade

Use a private operation directory outside version control. Each upgrade apply requires `--state-dir`. It saves the reviewed plan before writing changes and records progress per checkout.

```sh
akros operations list --state-dir ./private-state
akros operations inspect "$id" --state-dir ./private-state
akros operations resume "$id" --state-dir ./private-state
```

Select the operation ID returned by apply or list. Resume checks the original workspace, evaluator, commits, configuration and reviewed Mise inputs before continuing. It recognizes completed writes and pauses on unexpected changes. Resolve those changes or generate a fresh plan. Keep operation files private on shared systems. Completion covers the approved edits only. Lock updates, pull requests, CI and deployments remain separate stages.

### Compare commit evidence

Pass `--evidence results.json` to attach observations from your own CI or deployment tooling. Supply the same options when reviewing and applying a plan. Each stage accepts a separate receipt. For example, a file containing only CI evidence looks like this.

```json
{
  "version": 1,
  "projects": {
    "games/harbor": {
      "ci": {
        "source": "0123456789abcdef0123456789abcdef01234567",
        "reference": "build-142",
        "passed": true
      }
    }
  }
}
```

Use a per-project `"not_applicable": ["authenticated"]` list for stages that do not apply. Providing a receipt for an excluded stage is an error. Unreported stages remain unknown.

The optional stages are `ci`, `deployment`, `live` and `authenticated`. Each observation applies only to the recorded commit. A different revision reports stale and missing evidence reports unknown. Akros compares supplied records without authenticating their issuer. `managed_inputs_match_head` compares the local Akros configuration, action pin, Mise file, lock and recipe manifest inputs to that commit. It can be unknown. Use fresh evidence for every newly committed change.

### Compose SDK requirements

In a project's `akros.toml`, add the SDKs used alongside the recipes. A game with native code might use the following configuration.

```toml
version = 2
managed_tests = true
sdks = ["rust"]
recipes = [{name = "godot-app", path = "."}]

[tool_versions]
python = "3.13.11"
```

The optional SDKs are `rust`, `godot`, `node` and `bun`. Each selects the corresponding template SDK version. Explicit SDKs and custom pins are enforced even without managed tests. Managed tests enforce the union of recipe SDK defaults. Pin other tools in `[tool_versions]` and keep the matching declarations and locks in Mise. Inspect reports expected, declared and locked versions. Check reports all SDK mismatches together.

## Managed test groups

For a project with a pinned Akros release, set `managed_tests = true` at the top level in `akros.toml`. Keep the product test tasks in `mise.toml`. Give the top-level test task a description and one command.

```toml
[tasks.test]
description = "Run the project tests"
run = "akros recipe test"
```

Run `akros recipe plan` to review the commands, then `mise run test` to run them in order. Define `test:lint` and `test:security`. Other declared `test:*` tasks are included automatically. A failing group stops the run.

To run specific groups first or last, add an optional `[test_order]` table to `akros.toml`. For example, if your project defines these groups, use the following configuration.

```toml
[test_order]
first = ["test:unit"]
last = ["test:integration"]
```

Each list runs in the order given. Unlisted tests keep their normal order between the two lists. Both lists are optional. Repeated names and missing groups fail validation.

Use `akros template mise.toml` to review tool versions before changing a pin. Managed projects check the recipe template’s Rust, Godot, Node and Bun, or Actionlint versions as applicable. Projects that supply their own Godot installation can declare the matching stable version in `env.GODOT_VERSION`. Run `akros check` after updating the tools and lockfile. Omit `managed_tests` to retain the original task configuration.

## Use Deploy as main proof

While `ci.yml` has a `push` trigger, CI supplies main proof. To use Deploy instead, configure `delivery` in `akros.toml` and remove `push` from `ci.yml`. Keep its ready pull request triggers, draft guard and required checks. If `[merge] validate_stale = true`, keep `workflow_dispatch` with `source`, `pr` and `head` in CI for proposed merge validation.

Set `deploy.yml` to run on every push to `main`, without path filters, and accept a string `source` on dispatch. Give it a read-only build-and-test job with a unique literal name, no matrix or dependencies, and no `continue-on-error`. Check out the workflow revision first with `persist-credentials: false`. Run `mise run setup`, `mise run build` and `mise run test` as separate, unconditional steps in that order, without `continue-on-error` or skipping Mise task dependencies. Other steps can record the source, upload artifacts between tasks, or collect logs after failure. Use this job condition:

```yaml
if: github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)
```

Attestation, publication and deployment jobs must depend on that job's success, directly or through another success-gated job. A follow-up can notify or file issues on failure: it must depend on a success-gated job, use steps rather than a reusable workflow, and explicitly grant only read access or `issues: write`. No success-gated job may need a follow-up. If a follow-up uses an environment, set `deployment: false` to avoid creating a deployment when tests fail.

In `merge.yml`, watch the exact Deploy workflow name alongside `ci`, for example `workflows: [ci, Deploy packet]`, on completed runs. Keep the skipped-run guard. The robot reads the workflow files and delivery setting at the exact main SHA through GitHub, and requires a successful main run and a successful build-and-test job in its latest attempt. After verifying a merge's parents and tested tree, it dispatches Deploy and any existing verification workflows that accept `source`.

## Optional Komizo delivery

Run `akros init --recipe godot-app --with-komizo` or `akros init --recipe react-native-app --with-komizo` to add [Komizo](https://github.com/nicodes/komizo#plan-build-and-verify-a-packet). Without that flag, initialization skips the deployment and operations workflows and the Komizo tool.

For an existing app, add `delivery = "komizo"` at the top level in `akros.toml`. Add this entry to `[tools]` in `mise.toml`.

```toml
"github:nicodes/komizo" = { version = "v0.8.0", os = ["linux", "macos"], matching = "komizo_", bin = "komizo" }
```

Run `mise lock github:nicodes/komizo`, commit the lock and run `mise run setup`. Review `akros template .github/workflows/deploy.yml` and `akros template .github/workflows/ops.yml` against your delivery policy. The deploy template builds and uploads a packet. Configure publication and host access separately. Pin reusable workflows from `nicodes/komizo/.github/workflows/` to a full commit SHA and pass the same SHA as `komizo-ref`.

A `preview.yml` job may call `accept-packet-preview.yml` to accept `/preview` comments into Komizo's per-pull-request queue. It is a preview delivery route like the others: the same pin and `komizo-ref` rules apply, and `akros fix delivery-refs` aligns it. That job may hold only `actions: write`, `contents: read`, `issues: write` and `pull-requests: read`, or less; every other `preview.yml` job keeps the earlier permissions. For a `preview.yml` with that job, Akros checks this much of the queued caller contract in Komizo's README section "Queued pull request previews". The file must open with Komizo's three-line queue `concurrency` block, byte for byte, with only empty lines and lines starting with `#` before it and no other line indented under it (C-PREVIEW-QUEUE). It must contain no byte-order mark, carriage return, tab, other control character, or Unicode line or paragraph separator (C-PREVIEW-BYTES). Both follow Komizo's own check exactly. Akros checks the selection job (C-PREVIEW-PLAN): some job must run Komizo's `packet_preview.py`, recognised by that file name as a word of a `run` command, quoted or not. Each such job must have `github.event_name == 'workflow_dispatch'` as a top-level `&&` term of its `if`, read as an expression, so a term in a parenthesised `&&` chain counts and a term under `||`, under `!` or inside a string does not. Every invocation must pass `--queued`. Akros checks reads of the action input (C-PREVIEW-ACTION): no other job, and no workflow-level `env`, may read `inputs.action`; read the selection job's `needs.<job>.outputs.action` instead. The selection job itself and top-level keys such as `run-name` may read it. Akros does not check Komizo's grammar for the later top-level lines; Komizo refuses a file that breaks it when it runs. These rules guard against honest mistakes rather than deliberate escapes, are warnings and cannot be exempted. A queue block without the accept job adds no finding: Komizo reads the block only from a queued caller, and on its own the block only orders each pull request's dispatches. The accept job belongs only in `preview.yml`, because Komizo's acceptor refuses to run from any other workflow file.

Dependabot updates only the `uses` pin. When `akros check` reports that `komizo-ref` must equal the pinned workflow commit and names `akros fix delivery-refs`, run that command. It sets the `komizo-ref` input of each job that delegates to a pinned Komizo workflow to the commit in that job's `uses` pin, the commit the workflow actually runs, so a `komizo-ref` deliberately set to another commit is moved back. It reads only the workflows `akros check` compares (`ci.yml`, `release.yml`, `deploy.yml`, `ops.yml`, `merge.yml` and `preview.yml`) and changes only the values the check compares. It changes a value only when it is written in one form: `komizo-ref: <value>` on its own line inside the job's block `with:` mapping, under a block `jobs:` mapping, with the value plain or in single or double quotes and optionally followed by a comment. It proves each change by parsing: replacing that value alone changes exactly that job's input, and the whole rewritten file parses to exactly the planned values and differs from the original only inside those values, so comments, quoting, line endings and ordering are kept byte for byte. Any other form, such as an anchor or alias, a merge key, a quoted key, a flow-style mapping, a block or folded scalar, a value on the next line or a tab in the line, is refused with its line and reason for the author to set by hand. It changes at most 32 values in one file and refuses a file that needs more. Each file is written to a new temporary file beside it and renamed over the original, so a file is either old or new, never partial. The replacement breaks any hard link to the original and is owned by the user who runs the command. A temporary file left by an interrupted run is listed as a notice and left in place. Checkouts of the Komizo repository are never edited. One at another commit is listed as a notice. It refuses, without writing anything, when one of those workflows pins more than one Komizo commit, has a value that is missing, an expression or not a string, has a value in another form or more than 32 values to change, or is a dangling symbolic link, unreadable, not UTF-8 or larger than 1 MiB. It also refuses when a symbolic link to one of those workflows needs a change, or when `.github/workflows` is itself a symbolic link. Other files in the directory never cause a refusal. Every change, notice and refusal names its file and line, and each change names the `uses` line its value comes from. Use `--check` to list changes without writing and `--format json` for a versioned report with the same keys on every exit path. Exit status: 0 aligned or written, 1 changes found under `--check`, 64 usage error, 65 refused, 74 a file could not be replaced or the workflows directory could not be read (the report lists the files replaced and not replaced), 78 no `akros.toml`. Under `--check` any non-zero status means not aligned or could not tell. `akros check` names the command only when it would succeed, and names the workflow that would block it otherwise. Above 256 KiB of workflows it gives the manual step without planning. The command runs in the installed Akros, so it works before the repository's Akros pin is updated.

Supply `deploy/packet.toml` and build the application outputs before invoking Komizo directly.

```sh
komizo packet build deploy/packet.toml .artifacts/delivery
komizo packet verify .artifacts/delivery "$(git rev-parse HEAD)"
```

The client checks packet contents and source binding locally. The deployment workflow verifies the inventory's attestation before publication.
