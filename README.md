# akros

Akros is a Rust CLI for scaffolding and checking repository build, test, and release configuration.

## Development

With [Mise](https://mise.jdx.dev/) installed, run `mise run help` for the available tasks.

```sh
mise run setup
mise run build
mise run test
```

Run `akros check` from an app with `akros.toml` to validate its Mise configuration, action pin, and workflows. Use `akros check --format github` for GitHub Actions annotations.
