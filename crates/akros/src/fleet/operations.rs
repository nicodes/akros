use super::{Pins, checkout, edits, read, revision, runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: u32 = 1;
const SIZE_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Checkpoint {
    Pending,
    Writing,
    Applied,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    FleetUpgradeApply,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    version: u32,
    id: String,
    kind: Kind,
    created_at: u64,
    updated_at: u64,
    last_error: Option<String>,
    checkpoints: BTreeMap<String, Checkpoint>,
    reviewed_plan: Value,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn plan_id(plan: &Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(plan).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn projects(plan: &Value) -> Result<&[Value], String> {
    plan["projects"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "Expected reviewed projects".into())
}

fn project_key(row: &Value) -> Result<&str, String> {
    row["path"]
        .as_str()
        .ok_or_else(|| "Missing project path".into())
}

fn edit_keys(plan: &Value) -> Result<Vec<&str>, String> {
    let mut keys = Vec::new();
    for row in projects(plan)? {
        let changes = row["edits"]["changes"]
            .as_array()
            .ok_or("Missing reviewed edits")?;
        if !changes.is_empty() {
            keys.push(project_key(row)?);
        }
    }
    Ok(keys)
}

impl Operation {
    fn new(reviewed_plan: Value) -> Result<Self, String> {
        let id = plan_id(&reviewed_plan)?;
        let checkpoints = edit_keys(&reviewed_plan)?
            .into_iter()
            .map(|key| (key.to_owned(), Checkpoint::Pending))
            .collect();
        let created_at = now();
        Ok(Self {
            version: VERSION,
            id,
            kind: Kind::FleetUpgradeApply,
            created_at,
            updated_at: created_at,
            last_error: None,
            checkpoints,
            reviewed_plan,
        })
    }

    fn validate(&self, id: &str) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!("Unsupported operation version {}", self.version));
        }
        if self.id != id || plan_id(&self.reviewed_plan)? != id {
            return Err("Operation ID does not match the reviewed plan".into());
        }
        let keys = edit_keys(&self.reviewed_plan)?;
        let mut incomplete = false;
        if self.checkpoints.len() != keys.len()
            || keys.into_iter().any(|key| {
                let state = self.checkpoints.get(key);
                let invalid = match state {
                    Some(Checkpoint::Applied | Checkpoint::Writing) => incomplete,
                    Some(Checkpoint::Pending) => false,
                    None => true,
                };
                incomplete |= state != Some(&Checkpoint::Applied);
                invalid
            })
        {
            return Err("Invalid operation checkpoints".into());
        }
        Ok(())
    }

    fn complete(&self) -> bool {
        self.checkpoints
            .values()
            .all(|state| *state == Checkpoint::Applied)
    }

    fn state(&self) -> &'static str {
        if self.complete() && self.last_error.is_none() {
            "complete"
        } else {
            "paused"
        }
    }

    fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "state": self.state(),
            "root": self.reviewed_plan["root"],
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "last_error": self.last_error,
            "projects_applied": self.checkpoints.values().filter(|&&s| s == Checkpoint::Applied).count(),
            "projects_to_edit": self.checkpoints.len(),
        })
    }

    fn report(&self, command: &str) -> (Value, bool) {
        let written: Vec<_> = self
            .checkpoints
            .iter()
            .filter_map(|(path, state)| (*state == Checkpoint::Applied).then_some(path))
            .collect();
        let ok = self.complete() && self.last_error.is_none();
        (
            json!({
                "version": VERSION,
                "operation": command,
                "kind": self.kind,
                "operation_id": self.id,
                "state": self.state(),
                "ok": ok,
                "root": self.reviewed_plan["root"],
                "evaluator": self.reviewed_plan["evaluator"],
                "summary_before": self.reviewed_plan["summary"],
                "projects_before": self.reviewed_plan["projects"],
                "written": written,
                "error": self.last_error,
            }),
            ok,
        )
    }
}

pub(super) struct Store(pub(super) PathBuf);

pub(super) struct OperationLock(File);

impl Drop for OperationLock {
    fn drop(&mut self) {
        // Release explicitly even when another thread has just forked a subprocess
        // with a temporary copy of the descriptor before exec.
        let _ = self.0.unlock();
    }
}

fn state_error(error: io::Error) -> String {
    format!("Cannot access operation state: {error}")
}

#[cfg(unix)]
fn check_private(metadata: &Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o022 != 0 {
        return Err(
            "Operation state must be owned by the current user and writable only by that user"
                .into(),
        );
    }
    Ok(())
}

#[cfg(windows)]
fn check_private(metadata: &Metadata) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("Operation state cannot use a reparse point".into());
    }
    Ok(())
}

impl Store {
    fn open(path: &Path, create: bool) -> Result<Option<Self>, String> {
        if create {
            #[cfg(unix)]
            let new_directories = path
                .ancestors()
                .take_while(|directory| {
                    !directory.as_os_str().is_empty()
                        && directory
                            .symlink_metadata()
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                })
                .collect::<Vec<_>>();
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path).map_err(state_error)?;
            #[cfg(unix)]
            for directory in new_directories {
                let parent = directory
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty());
                sync_directory(parent.unwrap_or(Path::new("."))).map_err(state_error)?;
            }
        }
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(state_error(error)),
        };
        if !metadata.is_dir() {
            return Err("Expected a real operation state directory".into());
        }
        check_private(&metadata)?;
        Ok(Some(Self(path.canonicalize().map_err(state_error)?)))
    }

    pub(super) fn required(path: &Path, create: bool) -> Result<Self, String> {
        Self::open(path, create)?.ok_or_else(|| "Operation state directory does not exist".into())
    }

    pub(super) fn lock(&self) -> Result<OperationLock, String> {
        let path = self.0.join(".lock");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(state_error(error)),
        }
        let lock = crate::regular_file::open(&path, 0).map_err(state_error)?;
        check_private(&lock.metadata().map_err(state_error)?)?;
        lock.try_lock()
            .map_err(|e| format!("Cannot lock operation state: {e}"))?;
        Ok(OperationLock(lock))
    }

    fn journal_path(&self, id: &str) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err("Expected a 64-character lowercase hexadecimal operation ID".into());
        }
        Ok(self.0.join(format!("{id}.json")))
    }

    fn read(&self, id: &str) -> Result<Option<Operation>, String> {
        let path = self.journal_path(id)?;
        let file = match crate::regular_file::open(&path, SIZE_LIMIT) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(state_error(error)),
        };
        check_private(&file.metadata().map_err(state_error)?)?;
        let mut bytes = Vec::new();
        file.take(SIZE_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(state_error)?;
        if bytes.len() as u64 > SIZE_LIMIT {
            return Err("Operation journal is too large".into());
        }
        let operation: Operation = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Invalid operation journal: {e}"))?;
        operation.validate(id)?;
        Ok(Some(operation))
    }

    fn load(&self, id: &str) -> Result<Operation, String> {
        self.read(id)?
            .ok_or_else(|| format!("Unknown operation {id}"))
    }

    fn write(&self, operation: &mut Operation) -> Result<(), String> {
        operation.updated_at = now();
        let bytes = serde_json::to_vec(operation).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > SIZE_LIMIT {
            return Err("Operation journal is too large".into());
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.0).map_err(state_error)?;
        file.write_all(&bytes).map_err(state_error)?;
        file.as_file().sync_all().map_err(state_error)?;
        file.persist(self.journal_path(&operation.id)?)
            .map_err(|e| state_error(e.error))?;
        sync_directory(&self.0).map_err(state_error)
    }
}

pub(super) fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

// The state before and after an interrupted write is resolved from the exact reviewed bytes.
fn verify_project(
    root: &Path,
    row: &Value,
    state: Option<Checkpoint>,
) -> Result<(PathBuf, Pins, bool), String> {
    let path = checkout(root, project_key(row)?)?;
    let configuration = read(&path.join("akros.toml"))?;
    let digest = format!("{:x}", Sha256::digest(configuration.as_bytes()));
    if revision(&path)? != row["source"] || digest != row["config_sha256"] {
        return Err("Checkout source or Akros configuration changed after review".into());
    }
    let targets: Pins =
        serde_json::from_value(row["targets"].clone()).map_err(|e| e.to_string())?;
    let current = edits::preview(&path, &targets)?;
    let expected = &row["edits"];
    if state != Some(Checkpoint::Applied) && &current == expected {
        return Ok((path, targets, false));
    }
    if matches!(state, Some(Checkpoint::Writing | Checkpoint::Applied))
        && current["before_sha256"] == expected["after_sha256"]
        && current["lock_sha256"] == expected["lock_sha256"]
        && current["blocked"] == json!([])
        && current["changes"] == json!([])
        && current["next_argv"] == expected["next_argv"]
    {
        return Ok((path, targets, true));
    }
    Err("Mise manifest or lock state changed after review".into())
}

fn continue_apply(store: &Store, operation: &mut Operation) -> Result<(), String> {
    let plan = operation.reviewed_plan.clone();
    if plan["evaluator"] != json!({"version":runtime::VERSION,"commit":runtime::BUILD_SHA}) {
        return Err("Resume with the Akros evaluator that reviewed the operation".into());
    }
    let root = PathBuf::from(plan["root"].as_str().ok_or("Missing reviewed workspace")?);
    if !root.is_absolute() || root.canonicalize().map_err(|e| e.to_string())? != root {
        return Err("The reviewed workspace directory changed".into());
    }
    let projects = projects(&plan)?;
    for row in projects {
        let key = project_key(row)?;
        verify_project(&root, row, operation.checkpoints.get(key).copied())
            .map_err(|e| format!("{key}: {e}"))?;
    }
    for row in projects {
        let key = project_key(row)?;
        let Some(state @ (Checkpoint::Pending | Checkpoint::Writing)) =
            operation.checkpoints.get(key).copied()
        else {
            continue;
        };
        let (path, targets, already_written) =
            verify_project(&root, row, Some(state)).map_err(|e| format!("{key}: {e}"))?;
        if state == Checkpoint::Pending {
            operation
                .checkpoints
                .insert(key.to_owned(), Checkpoint::Writing);
            operation.last_error = None;
            store.write(operation)?;
        }
        if !already_written {
            edits::apply(&path, &targets, &row["edits"]).map_err(|e| format!("{key}: {e}"))?;
        }
        sync_directory(&path).map_err(|e| format!("{key}: Cannot sync Mise edit: {e}"))?;
        operation
            .checkpoints
            .insert(key.to_owned(), Checkpoint::Applied);
        operation.last_error = None;
        store.write(operation)?;
    }
    Ok(())
}

fn run(store: &Store, mut operation: Operation, command: &str) -> (Value, bool) {
    let result = if !operation.complete() {
        continue_apply(store, &mut operation)
    } else if operation.last_error.take().is_some() {
        store.write(&mut operation)
    } else {
        Ok(())
    };
    if let Err(error) = result {
        // Reload the last persisted checkpoint if the failure was in the journal write itself.
        if let Ok(saved) = store.load(&operation.id) {
            operation = saved;
        }
        operation.last_error = Some(error);
        if let Err(error) = store.write(&mut operation) {
            operation
                .last_error
                .as_mut()
                .unwrap()
                .push_str(&format!(". {error}"));
        }
    }
    operation.report(command)
}

pub(super) fn apply(state_dir: &Path, plan: Value) -> Result<(Value, bool), String> {
    let store = Store::required(state_dir, true)?;
    let _lock = store.lock()?;
    let mut operation = Operation::new(plan)?;
    if let Some(saved) = store.read(&operation.id)? {
        operation = saved;
    } else {
        store.write(&mut operation)?;
    }
    Ok(run(&store, operation, "apply"))
}

pub(crate) fn list(state_dir: &Path) -> Result<Value, String> {
    let mut operations = Vec::new();
    if let Some(store) = Store::open(state_dir, false)? {
        for entry in fs::read_dir(&store.0).map_err(state_error)? {
            let entry = entry.map_err(state_error)?;
            let name = entry.file_name();
            if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json"))
                && valid_id(id)
            {
                let operation = store.load(id)?;
                operations.push((
                    operation.created_at,
                    operation.id.clone(),
                    operation.summary(),
                ));
            }
        }
    }
    operations.sort_by(|(a_time, a_id, _), (b_time, b_id, _)| {
        b_time.cmp(a_time).then_with(|| a_id.cmp(b_id))
    });
    let summaries: Vec<_> = operations
        .into_iter()
        .map(|(_, _, summary)| summary)
        .collect();
    Ok(json!({"version": VERSION, "ok": true, "operations": summaries}))
}

pub(crate) fn inspect(state_dir: &Path, id: &str) -> Result<Value, String> {
    let operation = Store::required(state_dir, false)?.load(id)?;
    let mut report = serde_json::to_value(&operation).map_err(|e| e.to_string())?;
    report["state"] = json!(operation.state());
    Ok(json!({"version": VERSION, "ok": true, "operation": report}))
}

pub(crate) fn resume(state_dir: &Path, id: &str) -> Result<(Value, bool), String> {
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        if std::env::var_os(name).is_some() {
            return Err(format!("Unset {name} before resuming a fleet operation"));
        }
    }
    let store = Store::required(state_dir, false)?;
    let _lock = store.lock()?;
    let operation = store.load(id)?;
    Ok(run(&store, operation, "resume"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "[tools]\npython = '3.12.1' # unchanged\n";
    const AFTER: &str = "[tools]\npython = '3.13.1' # unchanged\n";

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
    }

    fn fixture() -> (tempfile::TempDir, Value) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let config = "version=1\nstack='rust-cli'\n";
        let digest = format!("{:x}", Sha256::digest(config.as_bytes()));
        let targets = Pins::from([("python".into(), "3.13.1".into())]);
        let mut projects = Vec::new();
        for key in ["first", "second"] {
            let path = root.join(key);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("akros.toml"), config).unwrap();
            fs::write(path.join("mise.toml"), BEFORE).unwrap();
            git(&path, &["init", "-q"]);
            git(&path, &["add", "."]);
            git(&path, &["commit", "-qm", "fixture"]);
            projects.push(json!({
                "path": key,
                "source": revision(&path).unwrap(),
                "config_sha256": digest,
                "targets": targets,
                "edits": edits::preview(&path, &targets).unwrap(),
            }));
        }
        let plan = json!({
            "version": 1,
            "operation": "plan",
            "root": root,
            "evaluator": {"version": runtime::VERSION, "commit": runtime::BUILD_SHA},
            "projects": projects,
        });
        (temporary, plan)
    }

    #[test]
    fn completed_operations_keep_their_review_and_return_the_same_receipt() {
        let (root, plan) = fixture();
        let state_dir = root.path().join("state");
        assert_eq!(list(&state_dir).unwrap()["operations"], json!([]));
        assert!(!state_dir.exists());

        let (report, ok) = apply(&state_dir, plan.clone()).unwrap();
        assert!(ok);
        let id = report["operation_id"].as_str().unwrap();
        assert_eq!(report["written"], json!(["first", "second"]));
        assert_eq!(
            list(&state_dir).unwrap()["operations"][0]["state"],
            "complete"
        );
        let info = inspect(&state_dir, id).unwrap();
        assert_eq!(
            info["operation"]["checkpoints"],
            json!({"first":"applied","second":"applied"})
        );
        assert_eq!(info["operation"]["reviewed_plan"], plan);

        let first = root.path().join("first");
        fs::write(first.join("mise.toml"), "# later work").unwrap();
        git(&first, &["add", "."]);
        git(&first, &["commit", "-qm", "later work"]);
        let (repeated, ok) = resume(&state_dir, id).unwrap();
        assert!(ok);
        assert_eq!(repeated["written"], report["written"]);
        assert_eq!(
            fs::read_to_string(first.join("mise.toml")).unwrap(),
            "# later work"
        );
    }

    #[test]
    fn an_interrupted_write_recovers_on_either_side_of_the_rename() {
        for already_written in [false, true] {
            let (root, plan) = fixture();
            let state_dir = root.path().join("state");
            let store = Store::required(&state_dir, true).unwrap();
            let mut operation = Operation::new(plan).unwrap();
            operation
                .checkpoints
                .insert("first".into(), Checkpoint::Writing);
            store.write(&mut operation).unwrap();
            if already_written {
                fs::write(root.path().join("first/mise.toml"), AFTER).unwrap();
            }
            let (report, ok) = resume(&state_dir, &operation.id).unwrap();
            assert!(ok, "{report}");
            assert_eq!(report["written"], json!(["first", "second"]));
            for key in ["first", "second"] {
                assert_eq!(
                    fs::read_to_string(root.path().join(key).join("mise.toml")).unwrap(),
                    AFTER
                );
            }
        }
    }

    #[test]
    fn failed_preflight_never_writes_an_earlier_project() {
        let (root, plan) = fixture();
        let state_dir = root.path().join("state");
        let store = Store::required(&state_dir, true).unwrap();
        let mut operation = Operation::new(plan).unwrap();
        store.write(&mut operation).unwrap();
        let first = root.path().join("first/mise.toml");
        let second = root.path().join("second/mise.toml");
        fs::write(&second, AFTER).unwrap();

        // The same bytes are only accepted when this operation had started the write.
        let (report, ok) = resume(&state_dir, &operation.id).unwrap();
        assert!(!ok);
        assert!(report["error"].as_str().unwrap().contains("second"));
        assert_eq!(fs::read_to_string(&first).unwrap(), BEFORE);
        assert_eq!(
            inspect(&state_dir, &operation.id).unwrap()["operation"]["state"],
            "paused"
        );
        fs::write(&second, BEFORE).unwrap();

        let lock = root.path().join("second/mise.lock");
        fs::write(&lock, "").unwrap();
        assert!(!resume(&state_dir, &operation.id).unwrap().1);
        assert_eq!(fs::read_to_string(&first).unwrap(), BEFORE);
        fs::remove_file(lock).unwrap();

        let config = root.path().join("second/akros.toml");
        let original_config = fs::read_to_string(&config).unwrap();
        fs::write(&config, format!("{original_config}# local edit\n")).unwrap();
        assert!(!resume(&state_dir, &operation.id).unwrap().1);
        assert_eq!(fs::read_to_string(&first).unwrap(), BEFORE);
        fs::write(config, original_config).unwrap();

        git(
            &root.path().join("second"),
            &["commit", "--allow-empty", "-qm", "different source"],
        );
        let (report, ok) = resume(&state_dir, &operation.id).unwrap();
        assert!(!ok);
        assert!(report["error"].as_str().unwrap().contains("source"));
        assert_eq!(fs::read_to_string(&first).unwrap(), BEFORE);
    }

    #[test]
    fn cannot_replay_an_applied_edit_that_was_undone() {
        let (root, plan) = fixture();
        let state_dir = root.path().join("state");
        let store = Store::required(&state_dir, true).unwrap();
        let mut operation = Operation::new(plan).unwrap();
        operation
            .checkpoints
            .insert("first".into(), Checkpoint::Applied);
        store.write(&mut operation).unwrap();

        let (report, ok) = resume(&state_dir, &operation.id).unwrap();
        assert!(!ok);
        assert_eq!(report["written"], json!(["first"]));
        assert_eq!(
            fs::read_to_string(root.path().join("first/mise.toml")).unwrap(),
            BEFORE
        );
        assert_eq!(
            fs::read_to_string(root.path().join("second/mise.toml")).unwrap(),
            BEFORE
        );
    }

    #[test]
    fn journals_are_validated_and_mutators_take_an_exclusive_process_lock() {
        let (root, plan) = fixture();
        let state_dir = root.path().join("state");
        let store = Store::required(&state_dir, true).unwrap();
        let mut operation = Operation::new(plan).unwrap();
        store.write(&mut operation).unwrap();
        let lock = store.lock().unwrap();
        assert!(resume(&state_dir, &operation.id).is_err());
        assert!(inspect(&state_dir, &operation.id).is_ok());
        drop(lock);

        assert!(inspect(&state_dir, "../example").is_err());
        operation.reviewed_plan["projects"][0]["targets"]["python"] = json!("1.2.3");
        store.write(&mut operation).unwrap();
        assert!(
            resume(&state_dir, &operation.id)
                .unwrap_err()
                .contains("does not match")
        );
        assert_eq!(
            fs::read_to_string(root.path().join("first/mise.toml")).unwrap(),
            BEFORE
        );
    }

    #[cfg(unix)]
    #[test]
    fn state_directory_rejects_other_writers_and_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        Store::required(&state, true).unwrap();
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o077,
            0
        );
        let alias = root.path().join("alias");
        symlink(&state, &alias).unwrap();
        assert!(list(&alias).is_err());
        fs::set_permissions(&state, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(list(&state).is_err());
    }
}
