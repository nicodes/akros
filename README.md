# akros

Akros is a Rust CLI for scaffolding and checking repository build, test, and release configuration.

## Install

Install Akros with Mise or download an archive for your platform. [GitHub Releases](https://github.com/nicodes/akros/releases)

```sh
mise use --global github:nicodes/akros@0.0.1
```

## Development

With [Mise](https://mise.jdx.dev/) installed, run `mise run help` for the available tasks.

```sh
mise run setup
mise run build
mise run test
```

Run `akros check` from an app with `akros.toml` to validate its Mise configuration, action pin, and workflows. Use `akros check --format github` for GitHub Actions annotations. Composite action repositories can select `stack = "github-actions"` for the CI, release, and dependency workflow checks.

`akros init --stack <stack>` scaffolds an existing project. Available stacks are `rust-cli`, `godot-game`, `godot-addon`, `react-native`, and `github-actions`. Commit a Mise lock for the generated tool versions and adapt the build and test tasks to the project's authored entry points. Delivery stacks build a packet from `deploy/packet.toml` and upload it for the app's delivery workflow.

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

Add-on releases end at `akros release publish`, which creates the GitHub release (mutable is fine; integrity comes from attestations, checksums and exact tag and commit checks); the gdam CLI resolves add-ons from it directly. The registry job, `GDAM_API_KEY` and `akros release retry` are gone. To migrate an existing add-on repository, bump its Akros pin, delete the `registry` and `registry-retry` jobs, the `retry-tag` and `retry-sha256` inputs, the `retry` guard on `identity` and the publish `outputs`, then drop `aviorstudio/gdam-actions/*` from `merge.managed` in `akros.toml`. Re-running `akros convert` on a legacy Cookbook repository emits the new workflow and ignores the obsolete `retry` and `registry_auth` keys. Embedded add-ons still publish the flat `<name>.gdam.zip` install archive next to the editor archive. An add-on's `gdam.toml` may key dependencies as `owner/repo` or the legacy `@owner/repo`; the packaged `gdam.json` always uses `owner/repo`, and install folders stay `@owner_repo`.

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

## Komizo delivery packets

To delegate to a separately installed [Komizo client](https://github.com/nicodes/komizo) with packet support, set `KOMIZO_BIN` to its executable path. The client receives the packet arguments unchanged. A client failure stops the command. Leave the variable unset for the bundled compatibility implementation.

Build the application's outputs first. `akros packet build` takes a committed TOML manifest and a fresh output directory. Set `version = 1`, `application` to the committed native Komizo declaration, and `renderer` to a released `tag`, `source` commit, and `sha256` table keyed by `x86_64` or `arm64`. Akros verifies the renderer's checksum and release attestation on Linux.

In `files`, map `static/<name>.tar.gz` to an exported directory and `images/<name>.oci.tar` to an OCI archive. Map each name to its registry path in `repositories`. Give each static member a `static_limits` entry with `max_bytes`, `max_file_bytes`, and `max_files`. The packet carries the native release descriptor and an inventory covering every payload and the renderer identity.

For stateful delivery, set `stateful_contract_source` to a committed TOML declaration. Each migration includes its repository-relative `source_path` and SHA-256. Akros checks the declaration and migration bytes against the exact commit and adds that commit to the packet contract. When the packet also names an existing generated `stateful_contract` JSON file, both representations must produce the same contract.

Serving metadata may point to a committed file. If the build emits the serving JSON, Akros requires a tracked CSP template containing `__APP_SCRIPT_HASHES__`. It expands that placeholder from the packaged HTML and compares the entire generated serving policy with the result.

```sh
akros packet build deploy/packet.toml .artifacts/delivery
akros packet verify .artifacts/delivery "$(git rev-parse HEAD)"
```

`verify` checks packet contents and source binding locally. The deployment workflow verifies the inventory's attestation before publication.

`akros check` accepts the delivery workflows from either `nicodes/komizo-actions/.github/workflows/` or `nicodes/komizo/.github/workflows/` while applications move between them, each pinned to a full commit SHA that also appears as `komizo-ref`. Use the location your host operator has admitted. The scaffolds do not name either one. A workflow triggered only by `workflow_call` is a published reusable workflow. It may read its named `workflow_call` secrets and check out its own named repository at a revision passed in as an input, and every other rule still applies.

## Migration

Use `akros init --from-cookbook` to inspect a conversion plan. `akros init --from-cookbook --yes` applies supported Rust CLI and flat Godot add-on conversions. Godot games and React Native applications supply their native Mise tasks and delivery workflows before applying the conversion. Akros preserves those tasks and delivery policies and replaces the legacy integration. Run `mise lock` afterwards to lock the tool versions, then run setup, build, and the repository checks.
