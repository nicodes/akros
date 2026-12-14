use super::{
    Inventory, checkout,
    operations::{Store, sync_directory},
    read, revision, verification,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Target {
    path: String,
    policy: String,
    base: String,
    head: String,
    tree: String,
    branch: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u8,
    operation: String,
    root: PathBuf,
    driver_sha256: String,
    projects: Vec<Target>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct Receipt {
    stage: String,
    source: String,
    reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    operation_id: String,
    path: String,
    receipts: Vec<Receipt>,
    error: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn driver_digest(path: &Path) -> Result<String, String> {
    let mut file = crate::regular_file::open(path, 128 * 1024 * 1024)
        .map_err(|_| "Cannot open rollout driver")?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|_| "Cannot read rollout driver")?;
    Ok(format!("{:x}", hash.finalize()))
}

fn object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn target(root: &Path, key: &str, policy: &str) -> Result<Target, String> {
    let dir = checkout(root, key)?;
    verification::clean(&dir)?;
    let head = revision(&dir)?;
    let git = |args: &[&str]| -> Result<String, String> {
        let out = Command::new("git")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .current_dir(&dir)
            .args(args)
            .output()
            .map_err(|_| "Cannot inspect Git checkout")?;
        if !out.status.success() {
            return Err("Expected a committed candidate on a branch".into());
        }
        Ok(String::from_utf8(out.stdout)
            .map_err(|_| "Non-UTF8 Git metadata")?
            .trim()
            .to_owned())
    };
    let branch = git(&["symbolic-ref", "--short", "HEAD"])?;
    let base = git(&["show", "-s", "--format=%P", &head])?;
    let tree = git(&["rev-parse", &format!("{head}^{{tree}}")])?;
    if !object_id(&base)
        || !object_id(&tree)
        || branch.is_empty()
        || branch.starts_with('-')
        || matches!(branch.as_str(), "main" | "master")
    {
        return Err("Use a single-parent candidate on a feature branch".into());
    }
    verification::required(policy)?;
    Ok(Target {
        path: key.into(),
        branch,
        base,
        head,
        tree,
        policy: policy.into(),
    })
}

impl Target {
    fn stages(&self) -> Result<Vec<&'static str>, String> {
        let mut stages = vec!["pull_request", "candidate", "merge"];
        stages.extend_from_slice(verification::required(&self.policy)?);
        Ok(stages)
    }

    fn check(&self, receipts: &[Receipt]) -> Result<Option<&'static str>, String> {
        let stages = self.stages()?;
        if receipts.len() > stages.len() {
            return Err("Too many stage receipts".into());
        }
        let mut source = &self.head;
        for (r, stage) in receipts.iter().zip(&stages) {
            if r.stage != *stage
                || r.reference.trim().is_empty()
                || r.reference.len() > 2048
                || r.reference.chars().any(char::is_control)
            {
                return Err("Unexpected stage or missing reference".into());
            }
            if *stage == "merge" {
                if !object_id(&r.source)
                    || r.source.len() != self.head.len()
                    || r.source == self.base
                    || r.base.as_ref() != Some(&self.base)
                    || r.tree.as_ref() != Some(&self.tree)
                {
                    return Err("Merge receipt must match the reviewed parent and tree".into());
                }
                source = &r.source;
            }
            if &r.source != source || (*stage == "candidate" && r.base.as_ref() != Some(&self.base))
            {
                return Err("Stage source or candidate base differs from review".into());
            }
        }
        Ok(stages.get(receipts.len()).copied())
    }
}

fn save(dir: &Path, file: &Path, journal: &Journal) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, journal)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(file).map_err(|e| e.error)?;
        sync_directory(dir)
    };
    write().map_err(|e| format!("Cannot save rollout progress: {e}"))
}

fn load(file: &Path, id: &str, t: &Target) -> Result<Journal, String> {
    if !file.try_exists().map_err(|e| e.to_string())? {
        return Ok(Journal {
            operation_id: id.into(),
            path: t.path.clone(),
            receipts: Vec::new(),
            error: None,
        });
    }
    let journal: Journal =
        serde_json::from_str(&read(file)?).map_err(|_| "Invalid rollout journal")?;
    if journal.operation_id != id || journal.path != t.path {
        return Err("Rollout journal belongs to a different plan or project".into());
    }
    t.check(&journal.receipts)?;
    Ok(journal)
}

fn invoke(driver: &Path, t: &Target, journal: &Journal, stage: &str) -> Result<Receipt, String> {
    // Never evaluate an executable name or shell fragment from the plan or checkout.
    let request = json!({"version":1,"operation_id":journal.operation_id,"project":t,
        "stage":stage,"receipts":journal.receipts});
    let mut child = Command::new(driver)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Cannot launch the reviewed driver")?;
    let result = (|| {
        child
            .stdin
            .take()
            .ok_or("Missing driver input")?
            .write_all(request.to_string().as_bytes())
            .map_err(|_| "Driver closed input")?;
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .ok_or("Missing driver output")?
            .take(8193)
            .read_to_end(&mut out)
            .map_err(|_| "Cannot read stage receipt")?;
        if out.len() > 8192 {
            return Err("Oversized driver response");
        }
        let status = child.wait().map_err(|_| "Cannot wait for driver")?;
        if !status.success() {
            return Err("Driver failed. Review the provider status and resume");
        }
        serde_json::from_slice(&out).map_err(|_| "Expected one stage receipt")
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.map_err(String::from)
}

struct Run<'a> {
    plan: &'a Plan,
    id: String,
    dir: PathBuf,
    driver: Option<PathBuf>,
}

impl Run<'_> {
    fn advance(&self, t: &Target) -> Result<Journal, String> {
        let file = self.dir.join(format!("{}.json", digest(t.path.as_bytes())));
        let mut journal = load(&file, &self.id, t)?;
        let Some(driver) = &self.driver else {
            return Ok(journal);
        };
        while let Some(stage) = t.check(&journal.receipts)? {
            let attempt = (|| {
                if target(&self.plan.root, &t.path, &t.policy)? != *t {
                    return Err("Candidate checkout changed after review".into());
                }
                if driver_digest(driver)? != self.plan.driver_sha256 {
                    return Err("Driver changed after review".into());
                }
                let receipt = invoke(driver, t, &journal, stage)?;
                let mut updated = journal.receipts.clone();
                updated.push(receipt);
                t.check(&updated)?;
                journal.receipts = updated;
                Ok::<_, String>(())
            })();
            journal.error = attempt.err();
            save(&self.dir, &file, &journal)?;
            if journal.error.is_some() {
                break;
            }
        }
        Ok(journal)
    }

    fn row(&self, t: &Target) -> Value {
        let j = match self.advance(t) {
            Ok(j) => j,
            Err(error) => {
                return json!({"path":t.path,"ok":false,"status":"blocked","code":"JOURNAL_ERROR","error":error,"next_action":"Inspect the private journal before retrying"});
            }
        };
        let next = t.check(&j.receipts).expect("validated receipts");
        let status = if j.error.is_some() {
            "blocked"
        } else if next.is_none() {
            "complete"
        } else {
            "pending"
        };
        let code = match status {
            "blocked" => "STAGE_FAILED",
            "pending" => "STAGE_PENDING",
            _ => "COMPLETE",
        };
        json!({"path":t.path,"policy":t.policy,"ok":next.is_none(),"status":status,"code":code,
            "next_stage":next,"receipts":j.receipts,"error":j.error,
            "next_action":match status{"blocked"=>Some("Check stage evidence and resume"),"pending"=>Some("Run or resume the reviewed rollout"),_=>None}})
    }

    fn report(&self, jobs: usize) -> Value {
        let projects = &self.plan.projects;
        let counter = AtomicUsize::new(0);
        let mut rows = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..jobs.min(projects.len()) {
                workers.push(scope.spawn(|| {
                    let mut rows = Vec::new();
                    while let Some(t) = projects.get(counter.fetch_add(1, Ordering::Relaxed)) {
                        rows.push(self.row(t));
                    }
                    rows
                }));
            }
            workers
                .into_iter()
                .flat_map(|w| w.join().expect("rollout worker"))
                .collect::<Vec<_>>()
        });
        rows.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        let count = |status: &str| rows.iter().filter(|r| r["status"] == status).count();
        let complete = count("complete");
        json!({"version":1,"operation":if self.driver.is_some(){"rollout"}else{"status"},"operation_id":self.id,"ok":complete==projects.len(),
            "summary":{"total":projects.len(),"complete":complete,"pending":count("pending"),"blocked":count("blocked")},
            "projects":rows})
    }
}

pub(super) fn execute(args: &clap::ArgMatches) -> Result<(Value, bool), String> {
    let opt = |name: &str| args.get_one::<PathBuf>(name).map(PathBuf::as_path);
    let req = |name: &str| opt(name).ok_or_else(|| format!("Supply --{name}"));
    let step = args
        .get_one::<String>("step")
        .map_or("status", String::as_str);
    if opt("evidence").is_some() {
        return Err("Use fleet verify for supplied evidence".into());
    }
    if step == "plan" {
        if opt("plan").is_some() || opt("state-dir").is_some() || args.contains_id("jobs") {
            return Err("Supply --plan, --state-dir and --jobs only on execution".into());
        }
        let root = req("root")?.canonicalize().map_err(|e| e.to_string())?;
        let members = Inventory::load(Some(req("inventory")?), &root)?.members;
        let policies = verification::policies(req("policy")?)?;
        if !members.keys().eq(policies.keys()) {
            return Err("Verification policy must cover exactly the selected projects".into());
        }
        let projects = policies
            .into_iter()
            .map(|(key, policy)| target(&root, &key, &policy).map_err(|e| format!("{key}: {e}")))
            .collect::<Result<_, _>>()?;
        let plan = Plan {
            version: 1,
            operation: "rollout_plan".into(),
            root,
            driver_sha256: driver_digest(req("driver")?)?,
            projects,
        };
        let plan = serde_json::to_value(plan).map_err(|e| e.to_string())?;
        return Ok((
            json!({"version":1,"ok":true,"operation":"rollout_plan","operation_id":digest(plan.to_string().as_bytes()),"plan":plan}),
            true,
        ));
    }
    if ["inventory", "policy", "root"]
        .iter()
        .any(|k| opt(k).is_some())
    {
        return Err("The reviewed rollout plan already defines root, inventory and policy".into());
    }
    let saved: Value =
        serde_json::from_str(&read(req("plan")?)?).map_err(|_| "Invalid rollout plan")?;
    let id = digest(saved["plan"].to_string().as_bytes());
    if saved["operation_id"] != id || saved["ok"] != true {
        return Err("Review a fresh rollout plan".into());
    }
    let plan: Plan =
        serde_json::from_value(saved["plan"].clone()).map_err(|_| "Invalid reviewed plan")?;
    if plan.version != 1
        || plan.operation != "rollout_plan"
        || !plan.root.is_absolute()
        || plan.projects.is_empty()
        || plan.projects.windows(2).any(|t| t[0].path >= t[1].path)
    {
        return Err("Invalid rollout plan scope".into());
    }
    for t in &plan.projects {
        t.stages()?;
    }
    let driver = if step == "status" {
        if opt("driver").is_some() || args.contains_id("jobs") {
            return Err("Status only reads the saved journal".into());
        }
        None
    } else {
        let file = req("driver")?;
        if !file.is_absolute() || driver_digest(file)? != plan.driver_sha256 {
            return Err("Use an absolute path to the reviewed driver".into());
        }
        Some(file.to_path_buf())
    };
    let dir = req("state-dir")?.join(format!("rollout-{id}"));
    let store = Store::required(&dir, step == "apply")?;
    let _lock = driver.as_ref().map(|_| store.lock()).transpose()?;
    let run = Run {
        plan: &plan,
        id,
        dir: store.0.clone(),
        driver,
    };
    let result = run.report(usize::from(*args.get_one::<u16>("jobs").unwrap_or(&1)));
    let ok = result["ok"] == true;
    Ok((result, ok))
}

#[cfg(test)]
mod tests;
