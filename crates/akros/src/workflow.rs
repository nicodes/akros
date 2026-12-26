use akros_config::{CONFIG_PATH, Config, Pin, ReleaseTag};
use akros_init::workflow::{
    Drift, Observation, UpdatePlan, Workflow, plan_render, prepare_update, render,
};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{
    env,
    process::{self, ExitCode},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_DECLARATIONS_BYTES: u64 = 1024 * 1024;

pub(super) fn cli() -> Command {
    let local_command = |name, description| {
        Command::new(name)
            .about(description)
            .arg(
                Arg::new("format")
                    .long("format")
                    .value_parser(["json"])
                    .help("Report all workflow results as JSON"),
            )
            .arg(
                Arg::new("declarations-only")
                    .long("declarations-only")
                    .action(ArgAction::SetTrue)
                    .hide(true),
            )
    };
    Command::new("akros workflow")
        .about("Manage workflows declared in akros.toml")
        .after_help(
            "For source-bound Godot app CI, set ci = \"godot-app-source-bound\" under [workflows].\n\
             For Godot add-on CI, set ci = \"godot-addon\", \"godot-addon-20-minutes\", or \"godot-addon-40-minutes-setup-token\" under [workflows].\n\
             For prepared application CI, set kind = \"prepared-application\" and qualification_reports = \"browser-integration-e2e\" or \"security-integration\" under [workflows.ci].\n\
             For website CI, set kind = \"website-check\" and context = \"test\" or \"ci\" under [workflows.ci].\n\
             For the fixed website Test workflow with inline merge preparation, set kind = \"website-check-inline\" under [workflows.ci].\n\
             For macOS 15 native CI with the Windows x86-64 compile cache on pushes and pull requests to main, set ci = \"rust-cli-native-six-platform-macos-15-windows-cache\" under [workflows].\n\
             For four-target Linux and macOS CI, set kind = \"rust-cli-native-four-platform\" and advisory_env under [workflows.ci].\n\
             For Godot add-on Security, set kind = \"godot-addon\", daily_at_utc, timeout_minutes, and preparation under [workflows.security].\n\
             For pull-request Source checks, set source_checks = \"bash-script\" under [workflows] and check in scripts/source-checks.sh.\n\
             For website advisory Security with Mise setup, set kind = \"website-advisory\", daily_at_utc, and task = \"test:security\" or \"vuln\" under [workflows.security].\n\
             For Preview signal, set preview_signal = \"blacksmith-2vcpu-ubuntu-2404\" or \"ubuntu-24.04\" under [workflows].",
        )
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(local_command("render", "Write declared workflow files"))
        .subcommand(local_command("check", "Check declared workflow files for drift"))
        .subcommand(
            Command::new("update")
                .about("Prepare a workflow update using a verified Akros release")
                .long_about("Preview a workflow-only update. Verify the exact target release and render its declared workflows in a temporary directory. Use --apply to write the pin, declarations, workflows and their Git line-ending rules together. Use a target release that supports this command.")
                .arg(Arg::new("release").long("release").value_name("TAG").required(true))
                .arg(Arg::new("sha").long("sha").value_name("COMMIT").required(true))
                .arg(
                    Arg::new("declarations")
                        .long("declarations")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Read a replacement [workflows] table from a TOML file"),
                )
                .arg(Arg::new("format").long("format").value_parser(["json"]).help("Report the candidate, repeat check and writes as JSON"))
                .arg(
                    Arg::new("verify-repeat")
                        .long("verify-repeat")
                        .action(ArgAction::SetTrue)
                        .help("Require a second update of the staged candidate to make no changes"),
                )
                .arg(Arg::new("apply").long("apply").action(ArgAction::SetTrue)),
        )
}

fn parse(arguments: &[OsString]) -> std::result::Result<ArgMatches, clap::Error> {
    cli().try_get_matches_from(
        std::iter::once(OsStr::new("akros workflow"))
            .chain(arguments.iter().map(OsString::as_os_str)),
    )
}

pub(super) fn run(arguments: &[OsString]) -> ExitCode {
    let matches = match parse(arguments) {
        Ok(matches) => matches,
        Err(error) => return crate::enrollment::finish(Err(error.into())),
    };
    let (action, options) = matches.subcommand().unwrap();
    if action == "update" {
        return run_update(options);
    }
    if options.contains_id("format") {
        return run_json(action, options);
    }
    crate::enrollment::finish(run_text(action, options))
}

fn run_text(action: &str, options: &ArgMatches) -> Result<()> {
    let current = env::current_dir()?;
    let root = root(&current)?;
    let config = load(root, options)?;
    if action == "render" {
        for path in render(root, &config)? {
            println!("{path}");
        }
    } else {
        for workflow in Workflow::ALL {
            if let Some(drift) = workflow.check(root, &config)? {
                return Err(
                    format!("{}: {drift}. Run akros workflow render.", workflow.path()).into(),
                );
            }
        }
    }
    Ok(())
}

fn root(current: &Path) -> Result<&Path> {
    akros_check::find_root(current)
        .ok_or_else(|| "No akros.toml found in this directory or its parents".into())
}

fn load(root: &Path, options: &ArgMatches) -> Result<Config> {
    if options.get_flag("declarations-only") {
        Ok(Config::parse(&read_declarations(&root.join(CONFIG_PATH))?)?)
    } else {
        Ok(Config::load(root)?)
    }
}

fn report(action: &str, pin: Option<&Pin>, evaluator: Value) -> Value {
    json!({
        "version": 1,
        "action": action,
        "ok": false,
        "status": "error",
        "evaluator": evaluator,
        "target_pin": pin.map(|pin| json!({"tag": pin.tag().as_str(), "commit": pin.sha()})),
        "changed_paths": [],
        "written_paths": [],
    })
}

fn local_report(action: &str, pin: Option<&Pin>, evaluator: Value) -> Value {
    let mut report = report(action, pin, evaluator);
    for key in ["checked_paths", "missing_paths"] {
        report[key] = json!([]);
    }
    report
}

// The launcher can report dispatch errors, but did not evaluate any workflows.
pub(super) fn dispatch_failure(arguments: &[OsString], pin: Option<&Pin>, error: &str) -> bool {
    let [command, rest @ ..] = arguments else {
        return false;
    };
    if command != "workflow" {
        return false;
    }
    let Ok(matches) = parse(rest) else {
        return false;
    };
    let (action, options) = matches.subcommand().unwrap();
    if action == "update" || !options.contains_id("format") {
        return false;
    }
    let mut report = local_report(action, pin, Value::Null);
    report["error"] = json!(error);
    println!("{report}");
    true
}

fn run_json(action: &str, options: &ArgMatches) -> ExitCode {
    let report = json_result(action, options, env::current_dir());
    println!("{report}");
    ExitCode::from(u8::from(report["ok"] != true))
}

fn json_result(action: &str, options: &ArgMatches, current: std::io::Result<PathBuf>) -> Value {
    let root = current
        .as_ref()
        .map_err(|error| error.to_string().into())
        .and_then(|current| root(current));
    let pin = root.as_ref().ok().and_then(|root| Pin::load(root).ok());
    let mut report = local_report(
        action,
        pin.as_ref(),
        json!({
            "version": crate::runtime::VERSION,
            "commit": Some(crate::runtime::BUILD_SHA).filter(|commit| !commit.is_empty()),
        }),
    );
    if let Err(error) =
        root.and_then(|root| evaluate_json(action, root, &load(root, options)?, &mut report))
    {
        report["error"] = json!(error.to_string());
    }
    report
}

fn evaluate_json(action: &str, root: &Path, config: &Config, report: &mut Value) -> Result<()> {
    if action == "check" {
        let mut errors = Vec::new();
        for workflow in Workflow::ALL {
            match workflow.observe(root, config) {
                Ok(Some(file)) => record(report, &file),
                Ok(None) => {}
                Err(error) => errors.push(format!("{}: {error}", workflow.path())),
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("\n").into());
        }
        let status = if report["checked_paths"].as_array().unwrap().is_empty() {
            "no_declarations"
        } else if ["missing_paths", "changed_paths"]
            .iter()
            .any(|key| !report[key].as_array().unwrap().is_empty())
        {
            "drift"
        } else {
            "clean"
        };
        report["status"] = json!(status);
        report["ok"] = json!(status != "drift");
    } else {
        let plan = plan_render(root, config)?;
        if plan.observations().is_empty() {
            report["status"] = json!("no_declarations");
            return Err("Declare a workflow in akros.toml to render it".into());
        }
        for file in plan.observations() {
            record(report, file);
        }
        // A write failure may also have a rollback failure. Do not claim a final write list.
        report["written_paths"] = Value::Null;
        let written = plan.apply()?;
        report["status"] = json!(if written.is_empty() {
            "clean"
        } else {
            "rendered"
        });
        report["written_paths"] = json!(written);
        report["ok"] = json!(true);
    }
    Ok(())
}

fn record(report: &mut Value, file: &Observation) {
    report["checked_paths"]
        .as_array_mut()
        .unwrap()
        .push(json!(file.path));
    let key = match file.drift {
        Some(Drift::Missing) => "missing_paths",
        Some(Drift::Edited) => "changed_paths",
        None => return,
    };
    report[key].as_array_mut().unwrap().push(json!(file.path));
}

fn run_update(options: &ArgMatches) -> ExitCode {
    let write = options.get_flag("apply");
    let repeat = options.get_flag("verify-repeat");
    let mut report = report("update", None, Value::Null);
    report["mode"] = json!(if write { "apply" } else { "preview" });
    report["repeat"] = json!({
        "status": if repeat { "not_run" } else { "not_requested" },
        "changed_paths": [],
    });
    let result = evaluate_update(options, write, repeat, &mut report);
    if options.contains_id("format") {
        if let Err(error) = &result {
            report["error"] = json!(error.to_string());
        }
        println!("{report}");
        return ExitCode::from(u8::from(result.is_err()));
    }
    crate::enrollment::finish(result.map(|paths| {
        for path in paths {
            println!("{path}");
        }
    }))
}

fn evaluate_update(
    options: &ArgMatches,
    write: bool,
    repeat: bool,
    report: &mut Value,
) -> Result<Vec<&'static str>> {
    let target = Pin::from_release(
        options.get_one::<String>("sha").unwrap(),
        ReleaseTag::parse(options.get_one::<String>("release").unwrap())?,
    )?;
    report["target_pin"] = json!({"tag": target.tag().as_str(), "commit": target.sha()});
    let current = env::current_dir()?;
    let root = root(&current)?;
    let declarations = options
        .get_one::<PathBuf>("declarations")
        .map(|path| read_declarations(path))
        .transpose()?;
    let mut binary = None;
    let plan = prepare_update(root, &target, declarations.as_deref(), |staged| {
        let executable = crate::runtime::install_verified(&staged.join("release-cache"), &target)?;
        report["evaluator"] = json!({"version": target.tag().as_str(), "commit": target.sha()});
        render_candidate(&executable, staged)?;
        binary = Some(executable);
        Ok(())
    })?;
    finish_update(
        plan,
        &target,
        declarations.as_deref(),
        write,
        repeat,
        report,
        |staged| render_candidate(binary.as_deref().unwrap(), staged),
    )
}

fn finish_update(
    plan: UpdatePlan,
    target: &Pin,
    declarations: Option<&str>,
    write: bool,
    repeat: bool,
    report: &mut Value,
    render: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<&'static str>> {
    let changed = plan.changed_paths();
    report["changed_paths"] = json!(changed);
    if repeat {
        let repeated = plan.repeat(target, declarations, render);
        let repeated = match repeated {
            Ok(paths) => paths,
            Err(error) => {
                report["repeat"]["status"] = json!("failed");
                return Err(format!("Workflow update repeat failed: {error}").into());
            }
        };
        if !repeated.is_empty() {
            report["repeat"]["status"] = json!("changed");
            report["repeat"]["changed_paths"] = json!(repeated);
            return Err(format!(
                "Workflow update repeat would change: {}",
                repeated.join(", ")
            )
            .into());
        }
        report["repeat"]["status"] = json!("stable");
    }
    if write && !changed.is_empty() {
        // The existing writer can fail during rollback, so an error may leave writes unconfirmed.
        report["written_paths"] = Value::Null;
    }
    let paths = plan.finish(write)?;
    if write {
        report["written_paths"] = json!(paths);
    }
    report["status"] = json!(if paths.is_empty() {
        "clean"
    } else if write {
        "applied"
    } else {
        "preview"
    });
    report["ok"] = json!(true);
    Ok(paths)
}

fn render_candidate(binary: &Path, staged: &Path) -> Result<()> {
    for command in ["render", "check"] {
        crate::process_output::bounded(
            process::Command::new(binary)
                .current_dir(staged)
                .args(["workflow", command, "--declarations-only"])
                .env_remove("AKROS_DEV")
                .env_remove("AKROS_ALLOW_DOWNLOAD"),
            Duration::from_secs(30),
        )?;
    }
    Ok(())
}

fn read_declarations(path: &Path) -> Result<String> {
    let mut contents = String::new();
    crate::regular_file::open(path, MAX_DECLARATIONS_BYTES)?
        .take(MAX_DECLARATIONS_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_DECLARATIONS_BYTES {
        return Err(format!("{} exceeds 1 MiB", path.display()).into());
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use akros_config::PIN_PATH;
    use std::fs;

    const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
    const DECLARATIONS: &str =
        "[workflows]\nsource_checks = 'bash-script'\n[workflows.documentation]\nhistory = 'full'\n";
    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const PATHS: &[&str] = &[
        Workflow::Documentation.path(),
        Workflow::SourceChecks.path(),
    ];

    fn fixture(config: &str) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(CONFIG_PATH), config).unwrap();
        fs::write(
            temp.path().join("Cargo.toml"),
            "[package]\nname = 'fixture'\nversion = '0.1.0'\n",
        )
        .unwrap();
        fs::create_dir(temp.path().join(".akros")).unwrap();
        fs::write(
            temp.path().join(PIN_PATH),
            format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v1.0.0\n"),
        ).unwrap();
        temp
    }

    fn report_at(root: &Path, action: &str) -> Value {
        let arguments = [action.into(), "--format=json".into()];
        let matches = parse(&arguments).unwrap();
        json_result(
            action,
            matches.subcommand_matches(action).unwrap(),
            Ok(root.to_owned()),
        )
    }

    #[test]
    fn json_reports_all_missing_edited_and_written_paths() {
        let temp = fixture(&format!("{CONFIG}{DECLARATIONS}"));
        let root = temp.path();
        let missing = report_at(root, "check");
        assert_eq!(missing["version"], 1);
        assert_eq!(missing["action"], "check");
        assert_eq!(
            missing["target_pin"],
            json!({"tag": "v1.0.0", "commit": COMMIT})
        );
        assert_eq!(missing["evaluator"]["version"], crate::runtime::VERSION);
        assert_eq!(missing["status"], "drift");
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["checked_paths"], json!(PATHS));
        assert_eq!(missing["missing_paths"], json!(PATHS));
        assert_eq!(missing["changed_paths"], json!([]));
        assert_eq!(missing["written_paths"], json!([]));
        assert!(!root.join(".github").exists());

        let created = report_at(root, "render");
        assert_eq!(created["status"], "rendered");
        assert_eq!(created["missing_paths"], json!(PATHS));
        assert_eq!(created["written_paths"], json!(PATHS));
        for path in PATHS {
            fs::write(root.join(path), "edited\n").unwrap();
        }
        let drift = report_at(root, "check");
        assert_eq!(drift["status"], "drift");
        assert_eq!(drift["checked_paths"], json!(PATHS));
        assert_eq!(drift["missing_paths"], json!([]));
        assert_eq!(drift["changed_paths"], json!(PATHS));
        assert_eq!(drift["written_paths"], json!([]));
        for path in PATHS {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"edited\n");
        }

        let rendered = report_at(root, "render");
        assert_eq!(rendered["status"], "rendered");
        assert_eq!(rendered["ok"], true);
        assert_eq!(rendered["checked_paths"], json!(PATHS));
        assert_eq!(rendered["changed_paths"], json!(PATHS));
        assert_eq!(rendered["written_paths"], json!(PATHS));
        for action in ["check", "render"] {
            let clean = report_at(root, action);
            assert_eq!(clean["status"], "clean");
            assert_eq!(clean["ok"], true);
            assert_eq!(clean["checked_paths"], json!(PATHS));
            for key in ["missing_paths", "changed_paths", "written_paths"] {
                assert_eq!(clean[key], json!([]));
            }
        }
    }

    #[test]
    fn json_distinguishes_no_declarations_and_failure() {
        let temp = fixture(CONFIG);
        let root = temp.path();
        let check = report_at(root, "check");
        assert_eq!(check["status"], "no_declarations");
        assert_eq!(check["ok"], true);
        assert_eq!(check["checked_paths"], json!([]));
        let render = report_at(root, "render");
        assert_eq!(render["status"], "no_declarations");
        assert_eq!(render["ok"], false);
        assert_eq!(render["written_paths"], json!([]));

        fs::write(root.join(CONFIG_PATH), "invalid TOML").unwrap();
        for action in ["check", "render"] {
            let failed = report_at(root, action);
            assert_eq!(failed["status"], "error");
            assert_eq!(failed["ok"], false);
            assert!(failed["error"].is_string());
            assert_eq!(failed["written_paths"], json!([]));
        }
        assert!(!root.join(".github").exists());
    }

    #[test]
    fn json_check_reports_other_drift_when_one_file_cannot_be_read() {
        let temp = fixture(&format!("{CONFIG}{DECLARATIONS}"));
        let root = temp.path();
        fs::create_dir_all(root.join(PATHS[0])).unwrap();
        let failed = report_at(root, "check");
        assert_eq!(failed["status"], "error");
        assert_eq!(failed["ok"], false);
        assert!(failed["error"].as_str().unwrap().contains(PATHS[0]));
        assert_eq!(failed["missing_paths"], json!([PATHS[1]]));
        assert_eq!(failed["written_paths"], json!([]));
    }

    #[test]
    fn update_repeat_compares_the_complete_staged_candidate_before_any_write() {
        let temp = fixture(&format!("{CONFIG}{DECLARATIONS}"));
        let root = temp.path();
        let target =
            Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.0.1").unwrap()).unwrap();
        let prepare = || prepare_update(root, &target, Some(DECLARATIONS), render_fixture).unwrap();
        let paths = [PIN_PATH, ".gitattributes", PATHS[0], PATHS[1]];
        let source = fs::read(root.join(PIN_PATH)).unwrap();
        let mut preview = report("update", Some(&target), Value::Null);
        let result = finish_update(
            prepare(),
            &target,
            Some(DECLARATIONS),
            false,
            true,
            &mut preview,
            render_fixture,
        )
        .unwrap();
        assert_eq!(result, paths);
        assert_eq!(preview["status"], "preview");
        assert_eq!(preview["repeat"]["status"], "stable");
        assert_eq!(preview["written_paths"], json!([]));
        assert_eq!(fs::read(root.join(PIN_PATH)).unwrap(), source);
        assert!(!root.join(".github").exists());
        assert!(!root.join(".gitattributes").exists());

        let mut applied = report("update", Some(&target), Value::Null);
        let result = finish_update(
            prepare(),
            &target,
            Some(DECLARATIONS),
            true,
            true,
            &mut applied,
            render_fixture,
        )
        .unwrap();
        assert_eq!(result, paths);
        assert_eq!(applied["written_paths"], json!(paths));
        assert_eq!(applied["repeat"]["status"], "stable");
        assert_eq!(Pin::load(root).unwrap(), target);
        let before = paths.map(|path| fs::read(root.join(path)).unwrap());
        let mut clean = report("update", Some(&target), Value::Null);
        assert!(
            finish_update(
                prepare(),
                &target,
                Some(DECLARATIONS),
                true,
                false,
                &mut clean,
                |_| {
                    panic!("an unrequested repeat ran");
                }
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(clean["status"], "clean");
        assert_eq!(clean["written_paths"], json!([]));
        assert_eq!(paths.map(|path| fs::read(root.join(path)).unwrap()), before);
    }

    #[test]
    fn update_refuses_to_write_if_the_repeat_changes_or_fails() {
        let temp = fixture(&format!("{CONFIG}{DECLARATIONS}"));
        let root = temp.path();
        let target =
            Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.0.1").unwrap()).unwrap();
        let original = fs::read(root.join(PIN_PATH)).unwrap();
        for write in [false, true] {
            for status in ["changed", "failed"] {
                let plan = prepare_update(root, &target, None, render_fixture).unwrap();
                let mut output = report("update", Some(&target), Value::Null);
                let error =
                    finish_update(plan, &target, None, write, true, &mut output, |staged| {
                        render_fixture(staged)?;
                        if status == "failed" {
                            return Err("target check failed".into());
                        }
                        fs::write(staged.join(PATHS[0]), "different bytes")?;
                        Ok(())
                    })
                    .unwrap_err();
                assert!(error.to_string().contains("Workflow update repeat"));
                assert_eq!(output["repeat"]["status"], status);
                if status == "changed" {
                    assert_eq!(output["repeat"]["changed_paths"], json!([PATHS[0]]));
                }
                assert_eq!(output["written_paths"], json!([]));
                assert_eq!(fs::read(root.join(PIN_PATH)).unwrap(), original);
                assert!(!root.join(".github").exists());
                assert!(!root.join(".gitattributes").exists());
            }
        }
    }

    fn render_fixture(staged: &Path) -> Result<()> {
        let config = Config::parse(&fs::read_to_string(staged.join(CONFIG_PATH))?)?;
        render(staged, &config)?;
        Ok(())
    }
}
