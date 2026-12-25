use crate::workflow::canonical_workflow;
use crate::{DELIVERY_TOOL, Result, apply, plan_change, read_existing, template};
use akros_config::{
    CiOptions, CiWorkflow, Config, Delivery, Pin, QualificationReports, Recipe, Stack,
    WebsiteArtifact, WebsiteCheck, WebsiteContext,
};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, value};

const RUST_TOOLS: &str = include_str!("../../../templates/rust-cli/mise.toml");
const JS_TOOLS: &str = include_str!("../../../templates/react-native/mise.toml");
const GODOT_TOOLS: &str = include_str!("../../../templates/godot-game/mise.toml");
const ACTIONS_TOOLS: &str = include_str!("../../../templates/github-actions/mise.toml");
const GODOT_ADDON_CI: &str =
    include_str!("../../../templates/godot-addon/.github/workflows/ci.yml");
const GODOT_ADDON_SETUP: &str = "      - name: Setup\n        run: mise run setup\n";
const GODOT_ADDON_SETUP_TOKEN: &str = concat!(
    "      - name: Setup\n",
    "        run: mise run setup\n",
    "        env:\n",
    "          GITHUB_TOKEN: ${{ github.token }}\n",
);
const NATIVE_CI: &str = include_str!("../../../templates/rust-cli/native/ci.yml");
const WEBSITE_CI: &str = include_str!("../../../templates/website-check/ci.yml");
const WEBSITE_CHECK_STEPS: &str = concat!(
    "        uses: ./.akros\n",
    "        with:\n",
    "          task: prepare-merge\n",
    "      - uses: ./.akros\n",
    "      - name: Setup\n",
    "        run: mise run setup\n",
    "      - name: Check\n",
    "        run: mise run check\n",
);
const WEBSITE_INLINE_CHECK_STEPS: &str =
    include_str!("../../../templates/website-check/inline-check-steps.yml");
const NATIVE_CARGO_CACHE: &str = "          cache: cargo\n";
const NATIVE_TRUSTED_WINDOWS_CACHE: &str = concat!(
    "          cache: >-\n",
    "            ${{ matrix.target == 'x86_64-pc-windows-msvc' &&\n",
    "            (github.event_name == 'push' && github.ref == 'refs/heads/main' ||\n",
    "             github.event_name == 'pull_request' && github.base_ref == 'main') &&\n",
    "            'cargo cargo-target' || 'cargo' }}\n",
);

const FILES: &[&str] = &[
    "akros.toml",
    "mise.toml",
    ".akros/action.yml",
    ".github/dependabot.yml",
    ".github/actionlint.yaml",
    ".github/workflows/ci.yml",
    ".github/workflows/merge.yml",
];

/// Mise says only that it cannot find the command, and `mise install` does not install Akros.
const AKROS_INSTALLED: &str = "command -v akros >/dev/null || { echo 'Install Akros on this computer: mise use --global github:nicodes/akros' >&2; exit 1; }";

const DELIVERY_WORKFLOWS: &[&str] = &[".github/workflows/deploy.yml", ".github/workflows/ops.yml"];

pub fn declared_ci_template(config: &Config) -> Option<Cow<'static, str>> {
    let template = match config.workflows.ci.as_ref()? {
        CiWorkflow::GodotAddon => GODOT_ADDON_CI,
        CiWorkflow::GodotAddon20Minutes => {
            return Some(Cow::Owned(godot_addon_ci(
                GODOT_ADDON_CI,
                20,
                GODOT_ADDON_SETUP,
            )));
        }
        CiWorkflow::GodotAddon40MinutesSetupToken => {
            return Some(Cow::Owned(godot_addon_ci(
                GODOT_ADDON_CI,
                40,
                GODOT_ADDON_SETUP_TOKEN,
            )));
        }
        CiWorkflow::GodotAppSourceBound => {
            include_str!("../../../templates/godot-app/source-bound/ci.yml")
        }
        CiWorkflow::RustCliNative => NATIVE_CI,
        CiWorkflow::Configured(CiOptions::RustCliNativeFourPlatform(options)) => {
            return Some(Cow::Owned(native_ci_four_platform(
                NATIVE_CI,
                options.advisory_env.as_str(),
            )));
        }
        CiWorkflow::RustCliNativeSixPlatform => {
            return Some(Cow::Owned(native_ci_six_platform(
                NATIVE_CI,
                "macos-26",
                NATIVE_CARGO_CACHE,
            )));
        }
        CiWorkflow::RustCliNativeSixPlatformMacos15 => {
            return Some(Cow::Owned(native_ci_six_platform(
                NATIVE_CI,
                "macos-15",
                NATIVE_CARGO_CACHE,
            )));
        }
        CiWorkflow::RustCliNativeSixPlatformMacos15WindowsCache => {
            return Some(Cow::Owned(native_ci_six_platform(
                NATIVE_CI,
                "macos-15",
                NATIVE_TRUSTED_WINDOWS_CACHE,
            )));
        }
        CiWorkflow::JavascriptPackage => {
            include_str!("../../../templates/javascript-package/.github/workflows/ci.yml")
        }
        CiWorkflow::Configured(CiOptions::WebsiteCheck(options)) => {
            return Some(Cow::Owned(website_ci(
                WEBSITE_CI,
                *options,
                WEBSITE_CHECK_STEPS,
            )));
        }
        CiWorkflow::Configured(CiOptions::WebsiteCheckInline {}) => {
            return Some(Cow::Owned(website_ci(
                WEBSITE_CI,
                WebsiteCheck {
                    context: WebsiteContext::Test,
                    artifact: None,
                },
                WEBSITE_INLINE_CHECK_STEPS,
            )));
        }
        CiWorkflow::Configured(CiOptions::PreparedApplication(options)) => {
            return Some(Cow::Owned(prepared_application_ci(
                options.qualification_reports,
            )));
        }
    };
    Some(Cow::Borrowed(template))
}

fn godot_addon_ci(template: &str, timeout_minutes: u8, setup: &str) -> String {
    let template = canonical_workflow(Cow::Borrowed(template));
    template
        .replacen(
            "    timeout-minutes: 45\n",
            &format!("    timeout-minutes: {timeout_minutes}\n"),
            1,
        )
        .replacen(GODOT_ADDON_SETUP, setup, 1)
}

fn prepared_application_ci(reports: QualificationReports) -> String {
    let paths = match reports {
        QualificationReports::BrowserIntegrationE2e => concat!(
            "            .artifacts/browser/\n",
            "            .artifacts/integration/\n",
            "            .artifacts/e2e/",
        ),
        QualificationReports::SecurityIntegration => concat!(
            "            .artifacts/security/\n",
            "            .artifacts/integration/",
        ),
    };
    include_str!("../../../templates/prepared-application/ci.yml")
        .replace("@QUALIFICATION_PATHS@", paths)
}

fn native_ci_six_platform(template: &str, darwin_arm_runner: &str, native_cache: &str) -> String {
    const MATRIX: &str =
        include_str!("../../../templates/rust-cli/native/ci-matrix-six-platform.yml");
    let matrix = MATRIX.replace("'@DARWIN_ARM_RUNNER@'", darwin_arm_runner);
    native_ci_matrix(template, &matrix, native_cache)
}

fn native_ci_matrix(template: &str, matrix: &str, native_cache: &str) -> String {
    const MATRIX_START: &str = "        include:";
    const MATRIX_END: &str = "    runs-on: ${{ matrix.runner }}";

    let template = canonical_workflow(Cow::Borrowed(template));
    let (before, matrix_and_job) = template
        .split_once(MATRIX_START)
        .expect("native CI has a matrix include list");
    let (_, after) = matrix_and_job
        .split_once(MATRIX_END)
        .expect("native CI has a matrix runner after the include list");
    let after = after.replacen(NATIVE_CARGO_CACHE, native_cache, 1);
    format!("{before}{matrix}{MATRIX_END}{after}")
}

fn native_ci_four_platform(template: &str, advisory_env: &str) -> String {
    const MATRIX: &str =
        include_str!("../../../templates/rust-cli/native/ci-matrix-four-platform.yml");
    let rendered = native_ci_matrix(template, MATRIX, NATIVE_CARGO_CACHE);
    let mut rendered = canonical_workflow(Cow::Owned(rendered)).into_owned();
    let test_env = format!("    timeout-minutes: 45\n    env:\n      {advisory_env}: '0'\n");
    let native_env = format!(
        "      AKROS_RUST_ARCH: ${{{{ matrix.arch }}}}\n      {advisory_env}: ${{{{ matrix.target == 'aarch64-unknown-linux-musl' && '1' || '0' }}}}\n"
    );
    for (anchor, replacement) in [
        ("    timeout-minutes: 45\n", test_env.as_str()),
        ("    defaults:\n      run:\n        shell: bash\n", ""),
        (
            "      AKROS_RUST_ARCH: ${{ matrix.arch }}\n",
            native_env.as_str(),
        ),
        (
            "        run: mise run build:native\n      - name: Test\n        run: mise run test\n",
            "        run: mise run build:native\n      - name: Test native\n        run: mise run _test-native\n",
        ),
    ] {
        let (before, after) = rendered
            .split_once(anchor)
            .unwrap_or_else(|| panic!("four-platform native CI template is missing {anchor:?}"));
        rendered = format!("{before}{replacement}{after}");
    }
    rendered
}

fn website_ci(template: &str, options: WebsiteCheck, steps: &str) -> String {
    const TESTED_SITE: &str = include_str!("../../../templates/website-check/tested-site.yml");
    let context = match options.context {
        WebsiteContext::Test => "Test",
        WebsiteContext::Ci => "ci",
    };
    let artifact = match options.artifact {
        Some(WebsiteArtifact::TestedSite) => TESTED_SITE,
        None => "",
    };
    template
        .replace("@CONTEXT@", context)
        .replace("@CHECK_STEPS@", steps)
        .replace("@ARTIFACT@", artifact)
}

pub fn parse_recipe_spec(spec: &str) -> Result<Recipe> {
    let (name, path) = spec.split_once(':').unwrap_or((spec, "."));
    let recipe = Recipe::new(name, path);
    recipe.validate()?;
    Ok(recipe)
}

pub fn initialize_recipes(
    root: &Path,
    recipes: &[Recipe],
    delivery: Option<Delivery>,
    pin: &Pin,
    force: bool,
) -> Result<Vec<PathBuf>> {
    if force
        && delivery.is_none()
        && let Some(existing) = read_existing(root, "akros.toml")?
        && Config::parse(std::str::from_utf8(&existing.contents)?)?
            .delivery
            .is_some()
    {
        return Err("Use --with-komizo to preserve existing delivery setup".into());
    }
    let mut planned = FILES
        .iter()
        .chain(DELIVERY_WORKFLOWS.iter().filter(|_| delivery.is_some()))
        .map(|&path| {
            let generated = recipe_template(recipes, delivery, path, pin)?;
            plan_change(root, path, generated, force)
        })
        .collect::<Result<Vec<_>>>()?;
    let mise = planned
        .iter_mut()
        .find(|change| change.path == root.join("mise.toml"))
        .expect("recipe scaffold has Mise configuration");
    let mut document = mise.contents.parse::<DocumentMut>()?;
    let test = &mut document["tasks"]["test"];
    if test.get("run").and_then(Item::as_str) == Some("akros stack test") {
        test["run"] = value("akros recipe test");
    }
    let managed = test.get("run").and_then(Item::as_str) == Some("akros recipe test");
    mise.contents = document.to_string();
    if !managed {
        let config = planned
            .iter_mut()
            .find(|change| change.path == root.join("akros.toml"))
            .expect("recipe scaffold has Akros configuration");
        config.contents = recipe_config(recipes, delivery, false)?;
    }
    apply(planned)
}

pub fn recipe_template(
    recipes: &[Recipe],
    delivery: Option<Delivery>,
    path: &str,
    pin: &Pin,
) -> Result<String> {
    let config = recipe_config(recipes, delivery, true)?;
    Ok(match path {
        "akros.toml" => config,
        "mise.toml" => mise(recipes, delivery, pin)?,
        ".github/dependabot.yml" => dependabot(recipes)?,
        ".github/workflows/ci.yml" => include_str!("recipe-ci.yml").replace(
            "@CARGO_CACHE@",
            if recipes.iter().any(is_rust) {
                "        with:\n          cache: cargo\n"
            } else {
                ""
            },
        ),
        path if DELIVERY_WORKFLOWS.contains(&path) && delivery.is_some() => {
            template(Stack::ReactNative, delivery, path, pin)?
        }
        path if FILES.contains(&path) => template(Stack::RustCli, None, path, pin)?,
        _ => return Err(format!("no recipe template for {path}").into()),
    })
}

fn recipe_config(recipes: &[Recipe], delivery: Option<Delivery>, managed: bool) -> Result<String> {
    let mut document = DocumentMut::new();
    document["version"] = value(2);
    if delivery.is_some() {
        document["delivery"] = value("komizo");
    }
    if managed {
        document["managed_tests"] = value(true);
    }

    let mut entries = ArrayOfTables::new();
    for recipe in recipes {
        let mut entry = Table::new();
        entry["name"] = value(&recipe.name);
        entry["path"] = value(&recipe.path);
        if !recipe.ingredients.is_empty() {
            entry["ingredients"] = value(recipe.ingredients.iter().collect::<Array>());
        }
        if !recipe.exclude.is_empty() {
            entry["exclude"] = value(recipe.exclude.iter().collect::<Array>());
        }
        entries.push(entry);
    }
    document["recipes"] = Item::ArrayOfTables(entries);
    document["merge"]["required_checks"] = value(["Test"].into_iter().collect::<Array>());
    let rendered = document.to_string();
    Config::parse(&rendered)?;
    Ok(rendered)
}

struct Mise {
    document: DocumentMut,
    components: BTreeMap<&'static str, Vec<String>>,
}

impl Mise {
    fn new(delivery: Option<Delivery>, pin: &Pin) -> Result<Self> {
        let base = template(Stack::GithubActions, None, "mise.toml", pin)?;
        let base = base.parse::<DocumentMut>()?;
        let mut document = DocumentMut::new();
        document["tools"] = base["tools"].clone();
        document["settings"] = base["settings"].clone();
        if delivery.is_some() {
            let tool = DELIVERY_TOOL.parse::<DocumentMut>()?;
            document["tools"]["github:nicodes/komizo"] = tool["github:nicodes/komizo"].clone();
        }
        Ok(Self {
            document,
            components: BTreeMap::new(),
        })
    }

    fn root_task(&mut self, name: &str, description: &str, commands: &[&str]) {
        let mut steps = commands.iter().copied().collect::<Array>();
        for task in self.components.get(name).into_iter().flatten() {
            let mut invocation = InlineTable::new();
            invocation.insert("task", task.as_str().into());
            steps.push(invocation);
        }
        let run = if steps.len() == 1 && commands.len() == 1 {
            value(commands[0])
        } else {
            value(steps)
        };
        self.task(name, description, run);
    }

    fn component_task(
        &mut self,
        recipe: &Recipe,
        phase: &'static str,
        description: &str,
        run: String,
    ) {
        let name = format!("recipe:{}:{phase}", recipe.id());
        let mut task = Table::new();
        task["description"] = value(format!("{description} ({})", recipe.path));
        if recipe.path != "." {
            task["dir"] = value(&recipe.path);
        }
        task["run"] = value(run);
        self.document["tasks"][&name] = Item::Table(task);
        self.components.entry(phase).or_default().push(name);
    }

    fn task(&mut self, name: &str, description: &str, run: Item) {
        let mut task = Table::new();
        task["description"] = value(description);
        task["run"] = run;
        self.document["tasks"][name] = Item::Table(task);
    }

    fn component_tests(&mut self, recipe: &Recipe) {
        let prefix = format!("recipe:{}:test", recipe.id());
        let mut steps = Array::new();
        for group in ["lint", "unit"] {
            let task = format!("{prefix}:{group}");
            if self.document["tasks"].get(&task).is_some() {
                let mut invocation = InlineTable::new();
                invocation.insert("task", task.into());
                steps.push(invocation);
            }
        }
        self.task(&prefix, "Run this recipe's authored tests", value(steps));
    }

    fn add_tools(&mut self, recipe: &Recipe, source: &str, extras: &[&str]) -> Result<()> {
        let defaults = source.parse::<DocumentMut>()?;
        for &name in recipe.sdk_tools().iter().chain(extras) {
            if self.document["tools"].get(name).is_none() {
                self.document["tools"][name] = defaults["tools"][name].clone();
            }
        }
        Ok(())
    }
}

fn mise(recipes: &[Recipe], delivery: Option<Delivery>, pin: &Pin) -> Result<String> {
    let mut mise = Mise::new(delivery, pin)?;
    for recipe in recipes {
        match recipe.name.as_str() {
            "rust-backend" | "rust-cli" | "rust-package" => add_rust(&mut mise, recipe)?,
            "typescript-frontend"
            | "typescript-website"
            | "typescript-package"
            | "react-native-app"
            | "react-native-package" => add_javascript(&mut mise, recipe)?,
            "godot-app" => add_godot(&mut mise, recipe)?,
            "godot-addon" => add_godot_addon(&mut mise, recipe)?,
            "github-actions" => add_actions(&mut mise, recipe)?,
            name => return Err(format!("no scaffold for recipe {name}").into()),
        }
        mise.component_tests(recipe);
    }

    mise.root_task(
        "setup",
        "Install pinned tools and fetch locked dependencies",
        &[
            AKROS_INSTALLED,
            "mise install",
            "mise exec -- akros --fetch",
        ],
    );
    mise.root_task("build", "Build and verify the recipe outputs", &[]);
    mise.root_task(
        "test",
        "Run implemented test groups",
        &["akros recipe test"],
    );
    let lint: &[&str] = if recipes.iter().any(|recipe| recipe.name == "github-actions") {
        &["akros check"]
    } else {
        &["akros check", "actionlint"]
    };
    mise.root_task("test:lint", "Check repository policy and source", lint);
    mise.root_task("test:unit", "Run the authored tests", &[]);
    let mut security = "akros recipe security --all-sizes".to_owned();
    for recipe in recipes {
        let audit = match recipe.manifest() {
            Some("Cargo.toml") => "cargo",
            Some("package.json") => "bun",
            _ => continue,
        };
        security.push_str(&format!(" --{audit} '{}'", recipe.path));
    }
    mise.root_task(
        "test:security",
        "Scan source and audit dependencies",
        &[&security],
    );
    let mut help = "printf '%s\\n' 'mise run setup' 'mise run build' 'mise run test'".to_owned();
    if mise.components.contains_key("fmt") {
        mise.root_task("fmt", "Apply source formatting", &[]);
        help.push_str(" 'mise run fmt'");
    }
    mise.root_task("help", "List implemented commands", &[&help]);
    Ok(mise.document.to_string())
}

fn is_rust(recipe: &Recipe) -> bool {
    matches!(
        recipe.name.as_str(),
        "rust-backend" | "rust-cli" | "rust-package"
    )
}

fn require_file(file: &str, command: &str) -> String {
    format!(
        "test -f '{file}' || {{ printf '%s\\n' 'Missing {file} in the recipe directory' >&2; exit 1; }}\n{command}"
    )
}

fn add_rust(mise: &mut Mise, recipe: &Recipe) -> Result<()> {
    mise.add_tools(recipe, RUST_TOOLS, &["aqua:rustsec/rustsec/cargo-audit"])?;
    mise.document["tools"]["jq"] = value("1.8.1");
    let (target, artifact) = if recipe.name == "rust-package" {
        (
            "--lib",
            r#".target.kind[] | select(. == "lib" or . == "rlib" or . == "dylib" or . == "cdylib" or . == "staticlib" or . == "proc-macro")"#,
        )
    } else {
        ("--bins", r#".target.kind[] | select(. == "bin")"#)
    };
    let build = format!(
        r#"messages=$(cargo build --locked --release {target} --message-format=json-render-diagnostics) || exit
artifacts=$(printf '%s\n' "$messages" | jq -ers '[.[] | select(.reason == "compiler-artifact") | select({artifact}) | .filenames[]] | if length == 0 then error("Cargo produced no matching artifacts") else .[] end') || exit
printf '%s\n' "$artifacts" | while IFS= read -r artifact; do
    test -s "$artifact" || {{ printf 'Missing Cargo output: %s\n' "$artifact" >&2; exit 1; }}
done"#
    );
    for (phase, description, command) in [
        (
            "setup",
            "Fetch locked Cargo dependencies",
            "cargo fetch --locked",
        ),
        ("build", "Build and verify Cargo artifacts", &build),
        ("fmt", "Format Rust source", "cargo fmt --all"),
        (
            "test:lint",
            "Check Rust formatting and lint",
            "cargo fmt --all --check && cargo clippy --locked --all-targets -- -D warnings",
        ),
        ("test:unit", "Run Cargo tests", "cargo test --locked"),
    ] {
        mise.component_task(
            recipe,
            phase,
            description,
            require_file("Cargo.toml", command),
        );
    }
    Ok(())
}

fn add_javascript(mise: &mut Mise, recipe: &Recipe) -> Result<()> {
    mise.add_tools(recipe, JS_TOOLS, &[])?;
    let build = match recipe.name.as_str() {
        "react-native-app" => {
            r#"bun x --no-install expo export --platform web --output-dir dist &&
test -s dist/index.html"#
        }
        "react-native-package" | "typescript-package" => "bun run build && bun pm pack --dry-run",
        _ => {
            r#"bun run build || exit
for output in dist build out .next .output; do
    if test -d "$output" && test -n "$(find "$output" -type f -size +0c -print -quit)"; then
        exit 0
    fi
done
printf '%s\n' 'Build produced no files in dist, build, out, .next or .output. Set the recipe build task to verify your output path.' >&2
exit 1"#
        }
    };
    for (phase, description, command) in [
        (
            "setup",
            "Install locked Bun dependencies",
            "bun install --frozen-lockfile",
        ),
        ("build", "Build and verify JavaScript outputs", build),
        ("test:lint", "Run the package lint script", "bun run lint"),
        ("test:unit", "Run the package test script", "bun run test"),
    ] {
        mise.component_task(
            recipe,
            phase,
            description,
            require_file("package.json", command),
        );
    }
    Ok(())
}

fn add_godot(mise: &mut Mise, recipe: &Recipe) -> Result<()> {
    mise.add_tools(recipe, GODOT_TOOLS, &[])?;
    mise.component_task(
        recipe,
        "build",
        "Import the Godot project and verify its cache",
        require_file(
            "project.godot",
            r#""${GODOT_BIN:-godot}" --headless --path . --editor --import --quit && test -d .godot"#,
        ),
    );
    mise.component_task(
        recipe,
        "test:unit",
        "Run authored Godot test cases",
        require_file(
            "project.godot",
            "akros godot suite --project . --directory tests --sentinel-prefix PASSED:",
        ),
    );
    Ok(())
}

fn add_godot_addon(mise: &mut Mise, recipe: &Recipe) -> Result<()> {
    mise.add_tools(recipe, GODOT_TOOLS, &[])?;
    let depth = if recipe.path == "." {
        0
    } else {
        recipe.path.split('/').count()
    };
    let mut paths = String::from(". ./tests");
    for level in 1..=depth {
        let ancestor = "../".repeat(level);
        paths.push_str(&format!(" {ancestor}. {ancestor}tests"));
    }
    let prepare = format!(
        r#"host=${{AKROS_GODOT_ADDON_HOST:-}}
if test -z "$host"; then
    for project in {paths}; do
        if test -f "$project/project.godot"; then
            host=$project
            break
        fi
    done
fi
test -n "$host" && test -f "$host/project.godot" || {{
    printf '%s\n' 'Missing Godot host project. Set AKROS_GODOT_ADDON_HOST to the authored host directory, relative to the add-on.' >&2
    exit 1
}}"#
    );
    for (phase, description, run) in [
        (
            "build",
            "Import the authored Godot add-on host and verify its cache",
            r#""${GODOT_BIN:-godot}" --headless --path "$host" --editor --import --quit && test -d "$host/.godot""#,
        ),
        (
            "test:unit",
            "Run the authored Godot add-on host tests",
            r#"akros godot suite --project "$host" --directory "$host/${AKROS_GODOT_ADDON_TESTS:-tests}" --sentinel-prefix PASSED:"#,
        ),
    ] {
        let command = require_file("plugin.cfg", &format!("{prepare}\n{run}"));
        mise.component_task(recipe, phase, description, command);
    }
    Ok(())
}

fn add_actions(mise: &mut Mise, recipe: &Recipe) -> Result<()> {
    mise.add_tools(recipe, ACTIONS_TOOLS, &[])?;
    mise.component_task(
        recipe,
        "build",
        "Validate the GitHub workflow definitions",
        "actionlint".to_owned(),
    );
    mise.component_task(
        recipe,
        "test:unit",
        "Run authored GitHub Actions fixtures",
        require_file("tests/actions.sh", "bash tests/actions.sh"),
    );
    Ok(())
}

fn dependabot(recipes: &[Recipe]) -> Result<String> {
    let mut document: Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.github/dependabot.yml"
    ))?;
    let updates = document["updates"]
        .as_array_mut()
        .ok_or("Missing Dependabot updates")?;
    let mut cargo = updates.pop().ok_or("Missing Cargo Dependabot defaults")?;
    let mut directories: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for recipe in recipes {
        let ecosystem = if is_rust(recipe) {
            "cargo"
        } else if recipe.sdk_tools().contains(&"bun") {
            "bun"
        } else {
            continue;
        };
        directories
            .entry(ecosystem)
            .or_default()
            .insert(if recipe.path == "." {
                "/".to_owned()
            } else {
                format!("/{}", recipe.path)
            });
    }
    if let Some(directories) = directories.get("cargo") {
        cargo
            .as_object_mut()
            .expect("Cargo update is an object")
            .remove("directory");
        cargo["directories"] = json!(directories);
        updates.push(cargo);
    }
    if let Some(directories) = directories.get("bun") {
        updates.push(json!({
            "package-ecosystem": "bun",
            "directories": directories,
            "schedule": {"interval": "weekly"},
        }));
    }
    Ok(serde_saphyr::to_string(&document)?)
}

#[cfg(test)]
mod tests {
    use super::{Config, declared_ci_template, native_ci_four_platform};
    use super::{
        GODOT_ADDON_CI, GODOT_ADDON_SETUP, GODOT_ADDON_SETUP_TOKEN, NATIVE_CI,
        NATIVE_TRUSTED_WINDOWS_CACHE, WEBSITE_CI, WEBSITE_INLINE_CHECK_STEPS, WebsiteCheck,
        WebsiteContext, canonical_workflow, godot_addon_ci, native_ci_six_platform, website_ci,
    };
    use std::borrow::Cow;

    #[test]
    fn four_platform_ci_accepts_only_a_product_advisory_key() {
        let declaration = |key: &str| {
            format!(
                "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n[workflows.ci]\nkind = 'rust-cli-native-four-platform'\nadvisory_env = {key:?}\n"
            )
        };
        let config = Config::parse(&declaration("DEMO_RUN_ADVISORIES")).unwrap();
        let actual = declared_ci_template(&config).unwrap();
        let crlf = NATIVE_CI.replace("\r\n", "\n").replace('\n', "\r\n");
        assert_eq!(
            native_ci_four_platform(&crlf, "DEMO_RUN_ADVISORIES"),
            actual
        );
        let workflow: serde_json::Value = serde_saphyr::from_str(&actual).unwrap();
        let jobs = &workflow["jobs"];
        assert_eq!(jobs["test"]["env"]["DEMO_RUN_ADVISORIES"], "0");
        let native = &jobs["native"];
        assert_eq!(
            native["env"]["DEMO_RUN_ADVISORIES"],
            "${{ matrix.target == 'aarch64-unknown-linux-musl' && '1' || '0' }}"
        );
        assert!(native.get("defaults").is_none());
        assert_eq!(
            native["strategy"]["matrix"]["include"],
            serde_json::json!([
                {"target": "x86_64-unknown-linux-musl", "runner": "ubuntu-24.04", "platform": "Linux", "arch": "x86_64", "timeout_minutes": 75},
                {"target": "aarch64-unknown-linux-musl", "runner": "ubuntu-24.04-arm", "platform": "Linux", "arch": "arm64", "timeout_minutes": 25},
                {"target": "x86_64-apple-darwin", "runner": "macos-15-intel", "platform": "Darwin", "arch": "x86_64", "timeout_minutes": 25},
                {"target": "aarch64-apple-darwin", "runner": "macos-15", "platform": "Darwin", "arch": "arm64", "timeout_minutes": 25},
            ])
        );
        assert_eq!(
            native["steps"].as_array().unwrap().last().unwrap(),
            &serde_json::json!({"name": "Test native", "run": "mise run _test-native"})
        );
        for key in [
            "CI",
            "AKROS_RUN_ADVISORIES",
            "demo_RUN_ADVISORIES",
            "DEMO\n_RUN_ADVISORIES",
        ] {
            assert!(Config::parse(&declaration(key)).is_err());
        }
        assert!(
            Config::parse(&format!(
                "{}command = 'other'\n",
                declaration("DEMO_RUN_ADVISORIES")
            ))
            .is_err()
        );
    }

    #[test]
    #[should_panic(expected = "four-platform native CI template is missing")]
    fn four_platform_ci_rejects_a_missing_edit_anchor() {
        let changed = NATIVE_CI.replace("    timeout-minutes: 45", "    timeout-minutes: 46");
        native_ci_four_platform(&changed, "DEMO_RUN_ADVISORIES");
    }

    #[test]
    fn inline_website_ci_preserves_output_from_crlf_templates() {
        let template = WEBSITE_CI.replace("\r\n", "\n");
        let steps = WEBSITE_INLINE_CHECK_STEPS.replace("\r\n", "\n");
        let options = WebsiteCheck {
            context: WebsiteContext::Test,
            artifact: None,
        };
        let expected = website_ci(&template, options, &steps);
        let from_crlf = website_ci(
            &template.replace('\n', "\r\n"),
            options,
            &steps.replace('\n', "\r\n"),
        );

        assert_eq!(canonical_workflow(Cow::Owned(from_crlf)), expected);
    }

    #[test]
    fn godot_addon_variants_render_from_lf_and_crlf_templates() {
        let lf = GODOT_ADDON_CI.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        for (timeout, setup, token_count) in
            [(20, GODOT_ADDON_SETUP, 0), (40, GODOT_ADDON_SETUP_TOKEN, 1)]
        {
            let actual = godot_addon_ci(&lf, timeout, setup);
            assert_eq!(godot_addon_ci(&crlf, timeout, setup), actual);
            assert!(actual.contains(&format!("    timeout-minutes: {timeout}\n")));
            assert!(actual.contains("    permissions:\n      contents: read\n"));
            assert_eq!(
                actual.matches("GITHUB_TOKEN: ${{ github.token }}").count(),
                token_count
            );
        }
    }

    #[test]
    fn native_windows_cache_renders_from_lf_and_crlf_templates() {
        let lf = NATIVE_CI.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        let expected = native_ci_six_platform(&lf, "macos-15", NATIVE_TRUSTED_WINDOWS_CACHE);

        assert!(expected.contains(NATIVE_TRUSTED_WINDOWS_CACHE));
        assert_eq!(
            native_ci_six_platform(&crlf, "macos-15", NATIVE_TRUSTED_WINDOWS_CACHE),
            expected
        );
    }
}
