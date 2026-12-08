use super::render::{
    insert, json_strings, paths, render_config, render_dependabot, section, set_task, shell,
    supported, timeout, token,
};
use super::{
    DEPENDABOT, Pin, Result, Stack, boolean, read_yaml, relative, remove_generated, strings, text,
};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use toml::{Table, Value};
use toml_edit::{Array, DocumentMut, Item, value};

mod workflows;

pub(super) fn render(
    root: &Path,
    manifest: &Table,
    plan: &Json,
    pin: &Pin,
) -> Result<BTreeMap<&'static str, String>> {
    supported(
        manifest,
        &[
            "version",
            "recipe",
            "components",
            "node",
            "package",
            "artifacts",
            "lint",
            "security",
            "tests",
            "ci",
            "publication",
            "clean",
        ],
        "Rust CLI manifest",
    )?;
    let package = section(manifest, "package")?;
    supported(
        package,
        &[
            "binary",
            "files",
            "version_arguments",
            "version_fields",
            "version_template",
            "release_metadata",
            "info_arguments",
            "info_fields",
            "info_exact",
            "native_targets",
        ],
        "Rust CLI package",
    )?;
    let binary = text(package, "binary")?
        .filter(|name| token(name))
        .ok_or("Expected a declared executable name")?;
    let files = strings(package, "files")?;
    if files != ["README.md", "LICENSE"] && files != ["README.md"] {
        return Err(
            "The Rust CLI converter requires the standard README and optional LICENSE archive files".into(),
        );
    }
    let publication = section(manifest, "publication")?;
    supported(
        publication,
        &[
            "tag_prefix",
            "initial",
            "initial_version",
            "version_identity",
            "validation_timeout",
            "acceptance_timeout",
            "cargo_manifest",
        ],
        "Rust CLI publication",
    )?;
    if !matches!(
        text(publication, "initial")?.unwrap_or("first"),
        "first" | "bump"
    ) || !matches!(
        text(publication, "version_identity")?.unwrap_or("tag"),
        "tag" | "number"
    ) {
        return Err(
            "The Rust CLI converter requires a supported initial version and version identity"
                .into(),
        );
    }
    let prefix = text(publication, "tag_prefix")?.unwrap_or("v");
    if !token(prefix) || !prefix.ends_with('v') {
        return Err("Expected a literal release tag prefix".into());
    }
    let pipeline = workflows::render(root, manifest, pin, binary, prefix)?;
    let mise = render_mise(root, manifest, plan, pin, binary)?;
    Ok(BTreeMap::from([
        ("akros.toml", render_config(plan, Stack::RustCli)?),
        ("mise.toml", mise),
        (
            ".akros/action.yml",
            crate::template(Stack::RustCli, ".akros/action.yml", pin)?,
        ),
        (
            DEPENDABOT,
            render_dependabot(root, pin, Stack::RustCli, plan)?,
        ),
        (".github/workflows/ci.yml", pipeline.ci),
        (
            ".github/workflows/merge.yml",
            crate::template(Stack::RustCli, ".github/workflows/merge.yml", pin)?,
        ),
        (".github/workflows/release.yml", pipeline.release),
        (".github/workflows/security.yml", pipeline.security),
    ]))
}

fn render_mise(
    root: &Path,
    manifest: &Table,
    plan: &Json,
    pin: &Pin,
    binary: &str,
) -> Result<String> {
    let original = fs::read_to_string(root.join("mise.toml"))?;
    let kept = remove_generated(&original, "TASKS")?;
    if kept == original {
        return Err("Expected the generated Cookbook Mise task block".into());
    }
    let mut mise: DocumentMut = kept.parse()?;
    if let Some(version) = mise["tools"]
        .get("cargo:cargo-audit")
        .and_then(Item::as_str)
        .map(str::to_owned)
    {
        mise["tools"]
            .as_table_mut()
            .ok_or("Expected a tool table")?
            .remove("cargo:cargo-audit");
        insert(
            &mut mise["tools"],
            "aqua:rustsec/rustsec/cargo-audit",
            value(version),
        )?;
    }
    for (name, version) in [
        (
            "github:nicodes/akros",
            pin.tag().as_str().trim_start_matches('v'),
        ),
        ("gh", "2.83.0"),
        ("gitleaks", "8.30.1"),
        ("jq", "1.8.1"),
    ] {
        if mise["tools"].get(name).is_none() {
            insert(&mut mise["tools"], name, value(version))?;
        }
    }
    if !mise.contains_key("settings") {
        let mut settings = toml_edit::Table::new();
        settings["task"] = Item::Table(toml_edit::Table::new());
        mise["settings"] = Item::Table(settings);
    }
    if !mise.contains_key("tasks") {
        mise["tasks"] = Item::Table(toml_edit::Table::new());
    }
    mise["settings"]["task"]["run_auto_install"] = value(false);
    let tasks = &mut mise["tasks"];
    set_task(tasks, "help", "List implemented commands", vec!["printf '%s\\n' 'mise run setup' 'mise run fmt' 'mise run build' 'mise run test' 'mise run clean'".to_owned()])?;

    let components = section(manifest, "components")?;
    supported(
        components,
        &["rust", "rust_tests", "native", "ui", "runtime"],
        "Rust CLI components",
    )?;
    let mut setup = vec![
        "mise install --locked".to_owned(),
        "mise exec -- akros --fetch".to_owned(),
        "mise exec -- rustup component add rustfmt clippy".to_owned(),
    ];
    setup.extend(
        cargo(plan, "fetch")?
            .into_iter()
            .map(|command| format!("mise exec -- {command}")),
    );
    if let Some(runtime) = components.get("runtime") {
        let runtime = runtime
            .as_table()
            .ok_or("Expected a runtime source table")?;
        supported(runtime, &["manifest"], "runtime inputs")?;
        let filename = text(runtime, "manifest")?
            .filter(|name| relative(name))
            .ok_or("Expected a repository-relative runtime input manifest")?;
        setup.push(format!(
            "mise exec -- akros runtime-inputs {}",
            shell(filename)
        ));
    }
    setup.extend(
        node(plan, "setup")?
            .into_iter()
            .map(|command| format!("mise exec -- bash -ec {}", shell(&command))),
    );
    set_task(
        tasks,
        "setup",
        "Prepare pinned tools, locked dependencies and runtime files",
        setup,
    )?;

    let mut format = cargo(plan, "fmt")?;
    format.extend(node(plan, "fmt")?);
    set_task(tasks, "fmt", "Format source files", format)?;
    let clean = section(manifest, "clean")?;
    supported(clean, &["paths"], "cleanup")?;
    set_task(
        tasks,
        "clean",
        "Remove generated outputs",
        vec![format!("akros clean {}", paths(clean, "paths")?)],
    )?;

    let build = render_build(manifest, plan, binary, false)?;
    let native_build = render_build(manifest, plan, binary, true)?;
    set_task(
        tasks,
        "build",
        "Build and package the host executables",
        build,
    )?;
    set_task(
        tasks,
        "build:native",
        "Build and package the selected native target",
        native_build,
    )?;
    let mut lint = cargo(plan, "fmt-check")?;
    lint.extend(cargo(plan, "lint")?);
    lint.extend(node(plan, "lint")?);
    if let Some(lint_config) = manifest.get("lint") {
        let lint_config = lint_config.as_table().ok_or("Expected a lint table")?;
        supported(lint_config, &["shell_paths"], "lint")?;
        lint.push(format!("shellcheck {}", paths(lint_config, "shell_paths")?));
    }
    lint.extend(declared_tests(plan, "lint", binary)?);
    lint.extend(["actionlint".to_owned(), "akros check".to_owned()]);
    set_task(
        tasks,
        "test:lint",
        "Check source formatting, lints and repository policy",
        lint,
    )?;

    let mut unit = cargo(plan, "unit")?;
    let named = plan["named_cargo_tests"]
        .as_array()
        .ok_or("Missing named Cargo checks")?;
    for check in named {
        if check["suite"] != "unit"
            || check["reuse_native_build"] != false
            || check["platforms"]
                .as_array()
                .is_none_or(|platforms| !platforms.is_empty())
        {
            return Err("Named Cargo checks require a mapping for their non-host coverage".into());
        }
        unit.push(render_command(&check["argv"])?);
    }
    unit.extend(node(plan, "unit")?);
    unit.extend(declared_tests(plan, "unit", binary)?);
    set_task(tasks, "test:unit", "Run Cargo and UI unit checks", unit)?;

    let inventory = manifest.contains_key("security");
    let manifests = if inventory {
        let security = section(manifest, "security")?;
        supported(security, &["rust_inventory_manifests"], "Rust security")?;
        let evidence = section(manifest, "artifacts")?;
        supported(evidence, &["evidence_paths"], "Rust build evidence")?;
        if strings(evidence, "evidence_paths")? != [".artifacts/security/rust-source.json"] {
            return Err(
                "The Rust CLI converter requires the declared source inventory report path".into(),
            );
        }
        strings(security, "rust_inventory_manifests")?
    } else if !manifest.contains_key("artifacts")
        && components
            .get("rust")
            .and_then(Value::as_array)
            .is_some_and(|rust| {
                rust.len() == 1
                    && rust[0].get("manifest").and_then(Value::as_str) == Some("Cargo.toml")
            })
    {
        vec!["Cargo.toml"]
    } else {
        return Err("Multi-package Rust projects must declare a source inventory".into());
    };
    if manifests.is_empty()
        || manifests
            .iter()
            .any(|name| !relative(name) || !name.ends_with("Cargo.toml"))
    {
        return Err("Declare the Cargo manifests in the Rust security inventory".into());
    }
    let mut security_tasks =
        vec!["gitleaks dir --redact --no-banner --max-target-megabytes=4 .".to_owned()];
    for (index, manifest) in manifests.into_iter().enumerate() {
        let lockfile = Path::new(manifest).with_file_name("Cargo.lock");
        let lockfile = shell(
            lockfile
                .to_str()
                .ok_or("Expected a UTF-8 Cargo lockfile path")?,
        );
        security_tasks.push(format!("cargo audit --file {lockfile}"));
        if inventory {
            security_tasks.push(format!("mkdir -p .artifacts/security/rust-inputs/{index} && cp -- {lockfile} .artifacts/security/rust-inputs/{index}/Cargo.lock"));
        }
    }
    if inventory {
        security_tasks.push("trivy fs --quiet --scanners vuln --pkg-types library --include-dev-deps --list-all-pkgs --format json --output .artifacts/security/rust-source.json .artifacts/security/rust-inputs".to_owned());
    }
    security_tasks.extend(node(plan, "security")?);
    security_tasks.extend(declared_tests(plan, "security", binary)?);
    set_task(
        tasks,
        "test:security",
        "Check source and locked Rust and npm dependencies",
        security_tasks,
    )?;

    let integration = plan["test_commands"]
        .as_object()
        .ok_or("Missing native test commands")?;
    if integration.contains_key("e2e") {
        return Err(
            "The Rust CLI migration requires a mapping for additional product suites".into(),
        );
    }
    let cases = integration
        .get("integration")
        .and_then(Json::as_array)
        .filter(|cases| !cases.is_empty())
        .ok_or("Missing the native integration test suite")?;
    let targets = section(manifest, "package")?["native_targets"]
        .as_array()
        .ok_or("Expected the approved native target matrix")?;
    let mut selected = BTreeMap::<String, Vec<&str>>::new();
    for target in targets {
        let target = target.as_table().ok_or("Expected a native target table")?;
        let triple = text(target, "target")?.ok_or("Missing native Rust target")?;
        for check in strings(target, "checks")? {
            if !cases.iter().any(|case| case["source"] == check) {
                return Err(
                    format!("Native check {check} must be declared in tests.integration").into(),
                );
            }
            selected.entry(check.to_owned()).or_default().push(triple);
        }
    }
    let mut integration: Vec<_> = cases
        .iter()
        .map(|case| {
            let command = test_case(case, binary)?;
            let source = case["source"]
                .as_str()
                .ok_or("Missing an integration test source path")?;
            let mut platforms = "''".to_owned();
            for target in selected.get(source).into_iter().flatten() {
                platforms.push('|');
                platforms.push_str(target);
            }
            Ok(format!(
                "case \"${{AKROS_RUST_TARGET:-}}\" in {platforms}) {command} ;; esac"
            ))
        })
        .collect::<Result<_>>()?;
    integration.insert(
        0,
        format!(
            "{} | cmp -s .artifacts/build/source.sha256 -",
            source_checksum()
        ),
    );
    integration.insert(
        1,
        format!(
            "{} --check .artifacts/build/executable.sha256",
            sha256_command()
        ),
    );
    set_task(
        tasks,
        "test:integration",
        "Run the declared CLI and installer integration checks",
        integration,
    )?;
    set_task(
        tasks,
        "test:native",
        "Verify static linkage on the Linux release targets",
        vec![format!(
            "case ${{AKROS_RUST_TARGET:-}} in *-linux-*) ELF_HEADERS=$(readelf -W -l -d .artifacts/build/{}) && ! printf '%s\\n' \"$ELF_HEADERS\" | grep -Eq 'INTERP|\\(NEEDED\\)' ;; esac",
            shell(binary)
        )],
    )?;
    let mut test = toml_edit::Table::new();
    test["description"] = value("Run declared checks without rebuilding");
    test["depends"] = value(
        [
            "test:lint",
            "test:unit",
            "test:security",
            "test:integration",
            "test:native",
        ]
        .into_iter()
        .collect::<Array>(),
    );
    insert(tasks, "test", Item::Table(test))?;
    for name in [
        "help",
        "setup",
        "fmt",
        "clean",
        "build",
        "build:native",
        "test:lint",
        "test:unit",
        "test:security",
        "test:integration",
        "test:native",
    ] {
        tasks[name]["shell"] = value("bash -euo pipefail -c");
    }
    Ok(format!("{}\n", mise.to_string().trim_end()))
}

fn render_build(manifest: &Table, plan: &Json, binary: &str, native: bool) -> Result<Vec<String>> {
    let components = section(manifest, "components")?;
    let static_crt = if native {
        "case \"$AKROS_RUST_TARGET\" in *-pc-windows-msvc) export RUSTFLAGS=\"${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+crt-static\" ;; esac; "
    } else {
        ""
    };
    let mut operations = node(plan, "build")?;
    let ui = components
        .get("ui")
        .map(|value| {
            value
                .as_array()
                .ok_or("Expected a list of UI build declarations")
        })
        .transpose()?;
    for ui in ui.into_iter().flatten() {
        let ui = ui.as_table().ok_or("Expected a UI table")?;
        supported(ui, &["required_files"], "embedded UI")?;
        for path in strings(ui, "required_files")? {
            if !relative(path) {
                return Err("UI files must be relative to .artifacts/ui".into());
            }
            operations.push(format!(
                "test -s {}",
                shell(&format!(".artifacts/ui/{path}"))
            ));
        }
    }
    let cargo = plan["cargo_argv"]["build"]
        .as_array()
        .ok_or("Missing Cargo build vectors")?;
    let rust = components
        .get("rust")
        .and_then(Value::as_array)
        .ok_or("Missing declared Cargo components")?;
    let package = section(manifest, "package")?;
    let simple = !components.contains_key("native");
    let roles = components
        .get("native")
        .map(|value| {
            value
                .as_array()
                .ok_or("Expected the native component graph")
        })
        .transpose()?;
    if native {
        operations.push("test -n \"$AKROS_RUST_TARGET\"".to_owned());
        operations
            .push("case \"$AKROS_RUST_ARCH\" in x86_64|arm64) ;; *) exit 1 ;; esac".to_owned());
    }
    let target = if native {
        " --target \"$AKROS_RUST_TARGET\""
    } else {
        ""
    };
    if simple {
        if cargo.len() != 1
            || rust.len() != 1
            || rust[0].get("manifest").and_then(Value::as_str) != Some("Cargo.toml")
        {
            return Err("Expected one root Cargo executable".into());
        }
        let publication = manifest.get("publication").and_then(Value::as_table);
        let version = if publication
            .and_then(|table| table.get("version_identity"))
            .and_then(Value::as_str)
            == Some("number")
        {
            let prefix = publication
                .and_then(|table| table.get("tag_prefix"))
                .and_then(Value::as_str)
                .unwrap_or("v");
            format!(
                "if [[ -n ${{AKROS_RELEASE_TAG:-}} ]]; then VERSION=${{AKROS_RELEASE_TAG#{}}}; fi; ",
                shell(prefix)
            )
        } else {
            String::new()
        };
        let args = strings(package, "version_arguments")?;
        if args != ["version"] && args != ["--version"] {
            return Err("Expected the documented textual version command".into());
        }
        let template =
            text(package, "version_template")?.ok_or("Missing executable version template")?;
        let check = textual_identity(template, binary)?;
        let target_path = if native { "/$AKROS_RUST_TARGET" } else { "" };
        let executable =
            format!("\"${{CARGO_TARGET_DIR:-target}}{target_path}/release/{binary}$suffix\"");
        let mut operation = format!(
            "{}; {static_crt}COMMIT=$(git rev-parse HEAD); VERSION=${{AKROS_RELEASE_TAG:-${{VERSION:-dev}}}}; {version}DATE=${{AKROS_RELEASE_DATE:-${{DATE:-unknown}}}}; env COMMIT=\"$COMMIT\" VERSION=\"$VERSION\" DATE=\"$DATE\" {}{target}; actual=$({executable} {}) && expected=$({check}) && test \"$actual\" = \"$expected\"",
            executable_suffix(),
            render_command(&cargo[0])?,
            shell(args[0]),
        );
        if package.contains_key("info_arguments")
            || package.contains_key("info_fields")
            || package.contains_key("info_exact")
        {
            let fields = section(package, "info_fields")?;
            if strings(package, "info_arguments")? != ["--build-info"]
                || boolean(package, "info_exact")? != Some(true)
                || fields.len() != 2
                || text(fields, "version")? != Some("{version}")
                || text(fields, "commit")? != Some("{commit}")
            {
                return Err("Expected exact version and commit from --build-info".into());
            }
            operation.push_str(&format!(" && {executable} --build-info | jq -e --arg version \"$VERSION\" --arg commit \"$COMMIT\" '. == {{version: $version, commit: $commit}}' >/dev/null"));
        }
        operations.push(operation);
    } else if roles.is_none_or(|roles| roles.len() != cargo.len() || rust.len() != cargo.len()) {
        return Err("Expected one native role for each declared Cargo build vector".into());
    }
    for ((vector, component), role) in cargo.iter().zip(rust).zip(roles.into_iter().flatten()) {
        let role = role.as_table().ok_or("Expected a native role table")?;
        supported(
            role,
            &[
                "name",
                "role",
                "component",
                "binary",
                "output",
                "checks",
                "environment",
            ],
            "native role",
        )?;
        if text(role, "component")? != component.get("name").and_then(Value::as_str) {
            return Err("Native roles must follow the declared Cargo component order".into());
        }
        let environment = role
            .get("environment")
            .and_then(Value::as_table)
            .ok_or("Expected the native role build environment")?;
        let mut command = format!(
            "{static_crt}AKROS_COMMIT=$(git rev-parse HEAD); AKROS_VERSION=${{AKROS_RELEASE_TAG:-devel}}; env"
        );
        for (name, template) in environment {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
            {
                return Err("Expected literal native build environment names".into());
            }
            let expansion = match template.as_str() {
                Some("{commit}") => "\"$AKROS_COMMIT\"".to_owned(),
                Some("{version}") => "\"$AKROS_VERSION\"".to_owned(),
                _ => return Err("Unsupported native build environment binding".into()),
            };
            command.push_str(&format!(" {name}={expansion}"));
        }
        let vector = json_strings(vector)?;
        for argument in vector {
            command.push(' ');
            command.push_str(&shell(argument));
        }
        command.push_str(target);
        operations.push(command);
        if native {
            let role_binary = text(role, "binary")?
                .filter(|name| token(name))
                .ok_or("Expected a literal native executable name")?;
            let output = text(role, "output")?.ok_or("Missing native build output path")?;
            let (literal, expansion) = output
                .split_once("{platform}_{arch}")
                .ok_or("Expected the native output platform and architecture placeholders")?;
            if !literal.starts_with(".artifacts/") || !relative(literal) || !expansion.is_empty() {
                return Err("Native output must be a declared path in .artifacts with platform and architecture suffixes".into());
            }
            let parent = Path::new(literal)
                .parent()
                .and_then(Path::to_str)
                .ok_or("Expected the native output directory")?;
            operations.push(format!("mkdir -p {} && install -m 755 \"${{CARGO_TARGET_DIR:-target}}/$AKROS_RUST_TARGET/release/{role_binary}\" {}\"${{AKROS_RUST_PLATFORM:-$(uname -s)}}_$AKROS_RUST_ARCH\"", shell(parent), shell(literal)));
        }
    }
    operations.push("mkdir -p .artifacts/build".to_owned());
    let target_dir = if native { "/$AKROS_RUST_TARGET" } else { "" };
    operations.push(format!("{}; install -m 755 \"${{CARGO_TARGET_DIR:-target}}{target_dir}/release/{binary}$suffix\" \".artifacts/build/{binary}$suffix\"", executable_suffix()));
    operations.push("akros clean dist".to_owned());
    let files = strings(package, "files")?;
    let archive_files = if files.is_empty() {
        String::new()
    } else {
        format!(" --archive-files {}", shell(&files.join(",")))
    };
    let linkage_check = if native {
        " --static-windows-crt true"
    } else {
        ""
    };
    operations.push(format!(
        "akros package --tag \"${{AKROS_RELEASE_TAG:-build}}\" --binary {}{target} --output dist{archive_files}{linkage_check}",
        shell(binary)
    ));
    if boolean(package, "release_metadata")? == Some(true) {
        if manifest
            .get("publication")
            .and_then(|value| value.get("version_identity"))
            .and_then(Value::as_str)
            != Some("tag")
        {
            return Err("Release metadata requires the complete release tag identity".into());
        }
        operations.push("jq -nc --arg revision \"$(git rev-parse HEAD)\" --arg version \"${AKROS_RELEASE_TAG:-${VERSION:-dev}}\" '{revision: $revision, version: $version}' > dist/release.json".to_owned());
    }
    if !simple {
        let fields = section(package, "version_fields")?;
        if fields.get("result.commit").and_then(Value::as_str) != Some("{commit}")
            || fields.get("result.version").and_then(Value::as_str) != Some("{version}")
            || strings(package, "version_arguments")? != ["--json", "version"]
        {
            return Err(
                "The native version verifier needs a mapping for the declared machine identity"
                    .into(),
            );
        }
        operations.push(format!(".artifacts/build/{} --json version | jq -e --arg commit \"$(git rev-parse HEAD)\" '.result.commit == $commit' >/dev/null", shell(binary)));
        operations.push(format!("if test -n \"${{AKROS_RELEASE_TAG:-}}\"; then .artifacts/build/{} --json version | jq -e --arg version \"$AKROS_RELEASE_TAG\" '.result.version == $version' >/dev/null; fi", shell(binary)));
    }
    operations.push(format!(
        "{} > .artifacts/build/source.sha256",
        source_checksum()
    ));
    operations.push(format!(
        "{}; {} \".artifacts/build/{binary}$suffix\" > .artifacts/build/executable.sha256",
        executable_suffix(),
        sha256_command(),
    ));
    Ok(operations)
}

fn source_checksum() -> String {
    format!(
        "{{ git rev-parse HEAD && git diff --binary HEAD --; }} | {}",
        sha256_command()
    )
}

fn sha256_command() -> &'static str {
    "$(if command -v sha256sum >/dev/null; then printf '%s' sha256sum; else printf '%s' 'shasum -a 256'; fi)"
}

fn executable_suffix() -> &'static str {
    "suffix=; case \"${AKROS_RUST_TARGET:-}:$(uname -s)\" in *-windows-*:*|*:MINGW*|*:MSYS*|*:CYGWIN*) suffix=.exe ;; esac"
}

fn textual_identity(template: &str, binary: &str) -> Result<String> {
    let mut command = "printf '%s'".to_owned();
    let mut remaining = template;
    while let Some((literal, suffix)) = remaining.split_once('{') {
        if literal.contains('}') {
            return Err("Unexpected closing delimiter in the version template".into());
        }
        let (token, rest) = suffix
            .split_once('}')
            .ok_or("Unclosed version placeholder")?;
        let value = match token {
            "binary" => shell(binary),
            "version" => "\"$VERSION\"".to_owned(),
            "commit" => "\"$COMMIT\"".to_owned(),
            "date" => "\"$DATE\"".to_owned(),
            _ => return Err("Unknown textual version placeholder".into()),
        };
        command.push_str(&format!(" {} {value}", shell(literal)));
        remaining = rest;
    }
    if remaining.contains('}') {
        return Err("Unexpected closing delimiter in the version template".into());
    }
    command.push_str(&format!(" {}", shell(remaining)));
    Ok(command)
}

fn cargo(plan: &Json, operation: &str) -> Result<Vec<String>> {
    match plan["cargo_argv"].get(operation) {
        Some(vectors) => vectors
            .as_array()
            .ok_or("Expected Cargo vectors")?
            .iter()
            .map(render_command)
            .collect(),
        None => Ok(Vec::new()),
    }
}

fn node(plan: &Json, task: &str) -> Result<Vec<String>> {
    let packages = plan["node_commands"]
        .as_array()
        .ok_or("Expected Node packages")?;
    let mut commands = Vec::new();
    for package in packages {
        let cwd = package["cwd"]
            .as_str()
            .ok_or("Missing Node working directory")?;
        if let Some(package_commands) = package["commands"].get(task) {
            for vector in package_commands
                .as_array()
                .ok_or("Expected Node command vectors")?
            {
                commands.push(format!("cd {} && {}", shell(cwd), render_command(vector)?));
            }
        }
    }
    Ok(commands)
}

fn render_command(argv: &Json) -> Result<String> {
    Ok(json_strings(argv)?
        .into_iter()
        .map(shell)
        .collect::<Vec<_>>()
        .join(" "))
}

fn declared_tests(plan: &Json, suite: &str, binary: &str) -> Result<Vec<String>> {
    plan["test_commands"]
        .get(suite)
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|case| test_case(case, binary))
        .collect()
}

fn test_case(case: &Json, binary: &str) -> Result<String> {
    let program = json_strings(&case["argv"])?
        .into_iter()
        .map(|argument| {
            if argument == "{binary}" {
                format!("\"$AKROS_ROOT/.artifacts/build/{binary}$suffix\"")
            } else if argument == "python3" {
                "python".to_owned()
            } else {
                shell(argument)
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let directory = case["cwd"]
        .as_str()
        .ok_or("Expected a test working directory")?;
    let time = case["timeout_seconds"]
        .as_u64()
        .ok_or("Expected a test deadline")?;
    let portable_timeout = r#"import os
import signal
import subprocess
import sys

process = subprocess.Popen(sys.argv[2:], start_new_session=os.name != 'nt')
try:
    raise SystemExit(process.wait(timeout=int(sys.argv[1])))
except subprocess.TimeoutExpired:
    if os.name == 'nt':
        subprocess.run(['taskkill', '/pid', str(process.pid), '/t', '/f'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
        if process.poll() is None:
            process.kill()
    else:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    process.wait()
    raise SystemExit(124)
"#;
    Ok(format!(
        "{}; AKROS_ROOT=$PWD; if [[ -n $suffix ]] && command -v cygpath >/dev/null; then AKROS_ROOT=$(cygpath -m \"$PWD\"); fi; export AKROS_TEST_BINARY=\"$AKROS_ROOT/.artifacts/build/{binary}$suffix\"; cd {} && if [[ -z $suffix ]] && command -v timeout >/dev/null; then timeout {time}s {program}; else python -c {} {time} {program}; fi",
        executable_suffix(),
        shell(directory),
        shell(portable_timeout),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_stack_rust_release_tag_is_preserved_in_build_and_validation() {
        let manifest = toml::from_str(
            r#"
                [components]
                ui = []
                rust = [{ name = "cli" }]
                native = [{ component = "cli", binary = "fixture", output = ".artifacts/native/fixture_{platform}_{arch}", environment = { APP_VERSION = "{version}" } }]

                [package]
                version_arguments = ["--json", "version"]
                version_fields = { "result.version" = "{version}", "result.commit" = "{commit}" }
            "#,
        )
        .unwrap();
        let plan = serde_json::json!({
            "cargo_argv": { "build": [["cargo", "build", "--release"]] },
            "node_commands": [],
        });
        for native in [false, true] {
            let commands = render_build(&manifest, &plan, "fixture", native).unwrap();
            assert!(
                commands
                    .iter()
                    .any(|command| command.contains("APP_VERSION=\"$AKROS_VERSION\""))
            );
            assert!(
                commands
                    .iter()
                    .any(|command| command.contains("--arg version \"$AKROS_RELEASE_TAG\""))
            );
        }
    }
}
