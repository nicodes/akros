# akros

Akros is a Rust CLI for scaffolding and checking repository build, test, and release configuration.

## Install

Install Akros with Mise or download an archive for your platform. [GitHub Releases](https://github.com/nicodes/akros/releases)

```sh
mise use --global github:nicodes/akros@0.4.0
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
