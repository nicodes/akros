# akros

Akros is a Rust CLI for scaffolding repositories, checking build, test, and release configuration, and managing a fleet of local checkouts.

## Install

Install Akros with Mise or download an archive for your platform. [GitHub Releases](https://github.com/nicodes/akros/releases)

```sh
mise use --global github:nicodes/akros@0.6.0
```

## Development

With [Mise](https://mise.jdx.dev/) installed, run `mise run help` for the available tasks.

```sh
mise run setup
mise run build
mise run test
```

Run `akros check` from an app with `akros.toml` to validate its Mise configuration, action pin, and workflows. Use `akros check --format json` for a versioned result with an `ok` flag, findings and fixes. Use `akros stack plan --format json` for the stack, delivery selection and ordered Mise test tasks without running them. Use `akros check --format github` for GitHub Actions annotations. Composite action repositories can select `stack = "github-actions"` for the CI, release, and dependency workflow checks.

Run `akros inspect` before setup to see the declared stack, Mise commands, managed test order and configuration findings. Use `akros inspect --format json` for the versioned report, which also records the evaluator, the app's action pin and the declared and locked versions of its stack and delivery tools. Commands are reported as Mise argument arrays. The report reads local configuration and uses the running Akros binary even when the app pins a different evaluator. It leaves setup, task execution and release verification to their explicit commands. The `ok` flag describes the local configuration findings from that evaluator.

`akros init --stack <stack>` scaffolds an existing project. Available stacks are `rust-cli`, `godot-game`, `godot-addon`, `react-native`, and `github-actions`. Commit a Mise lock for the generated tool versions and adapt the build and test tasks to the project's authored entry points. New scaffolds use managed tests. Delivery is optional.

Set `[merge] mode = "review"` and `akros = "auto"` to require manual review of dependency updates while allowing isolated Akros pin updates to merge after the robot verifies the published release, its exact tag commit and exact-head CI. If `akros` is omitted, pin updates inherit the repository's merge mode.

### Project identity

Identify one project and component per checkout with an optional section in `akros.toml`. Multiple components can share the same project name.

```toml
[project]
name = "Harbor"
kind = "product"
component = "client"
```

Choose `foundation`, `tool`, `package`, `product` or `support` for the role of this repository. The role is descriptive. Stack policy and delivery remain explicit. Inspection reports the project, selectable task capabilities, configuration health and recommended actions with diagnostic codes. A missing identity is reported as null. Configuration health describes local checks only.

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

Use `[[check.allow]]` with the exemptible rule, repository-relative path, and reason. A `job` or `task` field narrows a workflow or Mise exemption. For an intentionally unmanaged vendor or fixture lockfile, give `C-DEPS-PATHS` an explicit file or directory exemption. Invalid workflow YAML, write access in pull request jobs, and Mise task auto-installation are enforced regardless of exemptions.

`C-SHA` accepts full, lowercase 40-character commit SHAs for remote actions. GitHub-owned actions under `actions/` or `github/` can also use a major tag such as `v4`.

Run a headless Godot test with a deadline and an exact success marker. Akros fails the test if Godot reports an engine error, even if the process exits successfully. Set `GODOT_BIN` to use a specific editor binary.

```sh
akros godot test --project . --script tests/serialization.gd --timeout 60 \
  --sentinel TEST_FAILURES:0 --assertions-regex '^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$'
```

Use `akros godot suite` with a project, test directory, and `--sentinel-prefix` to require every `*_test.gd` in that directory to pass.

`akros clean` removes the generated paths supplied by the repository's cleanup task. `akros runtime-inputs MANIFEST` prepares application runtime files during explicit setup. Both commands keep path validation in the CLI and input selection in the repository.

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
akros fleet upgrade plan --root ./workspace --inventory ./fleet.toml > review.json
# Read review.json before applying it.
akros fleet upgrade apply --root ./workspace --inventory ./fleet.toml --plan review.json --state-dir ./private-state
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

Run each returned lock command in the indicated checkout after review, check the resulting lockfile and repeat the plan. Use the pinned check and the project's setup, build and tests to validate the result. Fleet operations never run project tasks, update locks, publish or deploy.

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

The optional stages are `ci`, `deployment`, `live` and `authenticated`. Each observation applies only to the recorded commit. A different revision reports stale and missing evidence reports unknown. Akros compares supplied records without authenticating their issuer. `managed_inputs_match_head` compares only the local Akros configuration, action pin, Mise file and lock to that commit. It can be unknown. Use fresh evidence for every newly committed change.

### Compose SDK requirements

In a project's `akros.toml`, add the SDKs used alongside its primary stack. A game with native code might use the following configuration.

```toml
version = 1
stack = "godot-game"
stack_version = 1
components = ["rust"]

[tool_versions]
python = "3.13.11"
```

The optional components are `rust`, `godot`, `node` and `bun`. Each selects the corresponding template SDK version. Explicit components and custom pins are enforced even without managed tests. The primary stack keeps its SDK defaults when `stack_version = 1`. Pin other tools in `[tool_versions]` and keep the matching declarations and locks in Mise. Inspect reports expected, declared and locked versions. Check reports all SDK mismatches together.

## Managed test groups

For a project with a pinned Akros release, set `stack_version = 1` beside `stack` in `akros.toml`. Keep the product test tasks in `mise.toml`. Give the top-level test task a description and one command.

```toml
[tasks.test]
description = "Run the project tests"
run = "akros stack test"
```

Run `akros stack plan` to review the commands, then `mise run test` to run them in order. Define `test:lint` and `test:security`. Other declared `test:*` tasks are included automatically. A failing group stops the run.

To run specific groups first or last, add an optional `[test_order]` table to `akros.toml`. For example, if your project defines these groups, use the following configuration.

```toml
[test_order]
first = ["test:unit"]
last = ["test:integration"]
```

Each list runs in the order given. Unlisted tests keep their normal order between the two lists. Both lists are optional. Repeated names and missing groups fail validation.

Use `akros template mise.toml` to review tool versions before changing a pin. Managed projects check the stack template’s Rust, Godot, Node and Bun, or Actionlint versions as applicable. Projects that supply their own Godot installation can declare the matching stable version in `env.GODOT_VERSION`. Run `akros check` after updating the tools and lockfile. Omit `stack_version` to retain the original task configuration.

## Optional Komizo delivery

Run `akros init --stack godot-game --with-komizo` or `akros init --stack react-native --with-komizo` to add [Komizo](https://github.com/nicodes/komizo#plan-build-and-verify-a-packet). Without that flag, initialization skips the deployment and operations workflows and the Komizo tool.

For an existing app, add `delivery = "komizo"` beside `stack` in `akros.toml`. Add this entry to `[tools]` in `mise.toml`.

```toml
"github:nicodes/komizo" = { version = "v0.8.0", os = ["linux", "macos"], matching = "komizo_", bin = "komizo" }
```

Run `mise lock github:nicodes/komizo`, commit the lock and run `mise run setup`. Review `akros template .github/workflows/deploy.yml` and `akros template .github/workflows/ops.yml` against your delivery policy. The deploy template builds and uploads a packet. Configure publication and host access separately. Pin reusable workflows from `nicodes/komizo/.github/workflows/` to a full commit SHA and pass the same SHA as `komizo-ref`.

Supply `deploy/packet.toml` and build the application outputs before invoking Komizo directly.

```sh
komizo packet build deploy/packet.toml .artifacts/delivery
komizo packet verify .artifacts/delivery "$(git rev-parse HEAD)"
```

The client checks packet contents and source binding locally. The deployment workflow verifies the inventory's attestation before publication.
