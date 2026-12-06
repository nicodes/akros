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

Run `akros check` from an app with `akros.toml` to validate its Mise configuration, action pin, and workflows. Use `akros check --format github` for GitHub Actions annotations.

Run a headless Godot test with a deadline and an exact success marker. Akros fails the test if Godot reports an engine error, even if the process exits successfully. Set `GODOT_BIN` to use a specific editor binary.

```sh
akros godot test --project . --script tests/serialization.gd --timeout 60 \
  --sentinel TEST_FAILURES:0 --assertions-regex '^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$'
```

Verify a built add-on against its checksum and the current checkout's `package.files` and `addon/` contents.

```sh
akros package --verify-addon dist/@owner_package.zip
```

Use `--archive-files` to select the files shipped alongside a native executable. An entry of the form `name=path` gives a repository file its name in the archive.

```sh
akros package --tag build --binary example --output dist \
  --archive-files README.md,LICENSE,notices.txt=vendor/NOTICE
```

## Migration

Use `akros init --from-cookbook` to inspect a conversion plan. For a supported flat Godot add-on, `akros init --from-cookbook --yes` replaces the generated configuration. Run `mise lock` afterwards to lock the tool versions, then run setup, build, and the repository checks.
