pub(super) mod manifests;

use super::scope::repository;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Evidence {
    kind: &'static str,
    path: Option<String>,
    reference: String,
}

type Links<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

#[derive(Default)]
struct Graph<'a> {
    evidence: BTreeMap<(&'a str, &'a str), BTreeSet<Evidence>>,
    dependencies: Links<'a>,
    dependents: Links<'a>,
}

impl<'a> Graph<'a> {
    fn add(&mut self, consumer: &'a str, dependency: &'a str, evidence: Evidence) {
        self.evidence
            .entry((consumer, dependency))
            .or_default()
            .insert(evidence);
        self.dependencies
            .entry(consumer)
            .or_default()
            .insert(dependency);
        self.dependents
            .entry(dependency)
            .or_default()
            .insert(consumer);
    }

    fn edges(&self) -> Vec<Value> {
        self.evidence
            .iter()
            .map(|((consumer, dependency), evidence)| {
                json!({"consumer":consumer,"dependency":dependency,"evidence":evidence})
            })
            .collect()
    }

    fn impact(&self, target: &'a str) -> Value {
        let direct = self.dependents.get(target).cloned().unwrap_or_default();
        let mut impacted = BTreeSet::from([target]);
        let mut pending = vec![target];
        while let Some(project) = pending.pop() {
            for &consumer in self.dependents.get(project).into_iter().flatten() {
                if impacted.insert(consumer) {
                    pending.push(consumer);
                }
            }
        }

        let mut remaining: BTreeMap<_, _> = impacted
            .iter()
            .map(|&project| {
                let count = self
                    .dependencies
                    .get(project)
                    .into_iter()
                    .flatten()
                    .filter(|dependency| impacted.contains(*dependency))
                    .count();
                (project, count)
            })
            .collect();
        let mut ready: BTreeSet<_> = remaining
            .iter()
            .filter_map(|(&project, &count)| (count == 0).then_some(project))
            .collect();
        let mut order = Vec::new();
        while let Some(project) = ready.pop_first() {
            order.push(project);
            for &consumer in self.dependents.get(project).into_iter().flatten() {
                let count = remaining
                    .get_mut(consumer)
                    .expect("all dependents are impacted");
                *count -= 1;
                if *count == 0 {
                    ready.insert(consumer);
                }
            }
        }

        let complete = order.len() == impacted.len();
        let cycles = if complete {
            Vec::new()
        } else {
            let blocked = remaining
                .into_iter()
                .filter_map(|(project, count)| (count > 0).then_some(project))
                .collect();
            self.cycles(&blocked)
        };
        impacted.remove(target);
        json!({
            "ok":complete,"target":target,"direct_dependents":direct,
            "affected":impacted,"order":complete.then_some(order),"cycles":cycles
        })
    }

    fn cycles(&self, blocked: &BTreeSet<&'a str>) -> Vec<BTreeSet<&'a str>> {
        // Two passes over the residual graph find its strongly connected components.
        let mut finished = Vec::new();
        let mut visited = BTreeSet::new();
        for &start in blocked {
            let mut pending = vec![(start, false)];
            while let Some((project, expanded)) = pending.pop() {
                if expanded {
                    finished.push(project);
                } else if visited.insert(project) {
                    pending.push((project, true));
                    for &consumer in self.dependents.get(project).into_iter().flatten() {
                        if blocked.contains(consumer) && !visited.contains(consumer) {
                            pending.push((consumer, false));
                        }
                    }
                }
            }
        }

        let mut cycles = Vec::new();
        let mut remaining = blocked.clone();
        for start in finished.into_iter().rev() {
            if !remaining.remove(start) {
                continue;
            }
            let mut component = BTreeSet::from([start]);
            let mut pending = vec![start];
            while let Some(project) = pending.pop() {
                for &dependency in self.dependencies.get(project).into_iter().flatten() {
                    if remaining.remove(dependency) {
                        component.insert(dependency);
                        pending.push(dependency);
                    }
                }
            }
            if component.len() > 1 || self.evidence.contains_key(&(start, start)) {
                cycles.push(component);
            }
        }
        cycles.sort_unstable();
        cycles
    }
}

pub(super) fn run(
    root: &Path,
    keys: &BTreeSet<String>,
    dependencies: &BTreeMap<String, Vec<String>>,
    command: &str,
    target: Option<&str>,
) -> Result<Value, String> {
    let key = |name: &str| {
        keys.get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("Project {name} is outside the selected workspace"))
    };
    let target = match command {
        "graph" if target.is_none() => None,
        "dependents" | "impact" => Some(key(target.ok_or("A project is required")?)?),
        _ => return Err("Expected graph, dependents or impact".into()),
    };

    let mut graph = Graph::default();
    for (consumer, edges) in dependencies {
        let consumer = key(consumer)?;
        let mut seen = BTreeSet::new();
        for dependency in edges {
            let dependency = key(dependency)?;
            if !seen.insert(dependency) {
                return Err(format!("Repeated dependency {consumer} -> {dependency}"));
            }
            graph.add(
                consumer,
                dependency,
                Evidence {
                    kind: "inventory",
                    path: None,
                    reference: dependency.to_owned(),
                },
            );
        }
    }
    let projects = keys
        .iter()
        .map(|key| {
            repository(root, key)
                .map(|checkout| (key.as_str(), checkout))
                .map_err(|error| format!("{key}: {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    manifests::collect(root, &projects, &mut graph)?;

    match (command, target) {
        ("dependents", Some(target)) => Ok(json!({
            "ok":true,"target":target,
            "direct_dependents":graph.dependents.get(target).cloned().unwrap_or_default()
        })),
        ("impact", Some(target)) => Ok(graph.impact(target)),
        _ => Ok(json!({"ok":true,"projects":keys,"edges":graph.edges()})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    fn graph(edges: &[(&'static str, &'static str)]) -> Graph<'static> {
        let mut graph = Graph::default();
        for &(consumer, dependency) in edges {
            graph.add(
                consumer,
                dependency,
                Evidence {
                    kind: "inventory",
                    path: None,
                    reference: dependency.to_owned(),
                },
            );
        }
        graph
    }

    #[test]
    fn orders_the_impacted_subgraph_by_dependencies() {
        let graph = graph(&[
            ("web", "api"),
            ("web", "cli"),
            ("cli", "core"),
            ("api", "core"),
            ("api", "outside"),
            ("core", "outside"),
            ("other", "other"),
        ]);
        assert_eq!(
            graph.impact("core"),
            json!({"ok":true,"target":"core","direct_dependents":["api","cli"],
                "affected":["api","cli","web"],"order":["core","api","cli","web"],"cycles":[]})
        );
    }

    #[test]
    fn distinguishes_cycles_from_their_downstream_dependents() {
        let graph = graph(&[
            ("a", "core"),
            ("a", "b"),
            ("b", "a"),
            ("c", "a"),
            ("d", "c"),
            ("d", "d"),
            ("e", "c"),
            ("f", "e"),
            ("e", "f"),
        ]);
        let impact = graph.impact("core");
        assert_eq!(impact["affected"], json!(["a", "b", "c", "d", "e", "f"]));
        assert_eq!(impact["cycles"], json!([["a", "b"], ["d"], ["e", "f"]]));
        assert_eq!(impact["ok"], false);
        assert!(impact["order"].is_null());
    }

    fn checkout(root: &Path, name: &str, origin: Option<&str>) {
        let path = root.join(name);
        fs::create_dir(&path).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&path)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
        };
        git(&["init", "-q"]);
        if let Some(origin) = origin {
            git(&["config", "remote.origin.url", origin]);
        }
    }

    fn write(root: &Path, name: &str, source: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    #[test]
    fn combines_nested_manifest_provenance_with_inventory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        checkout(&root, "app", None);
        checkout(
            &root,
            "library",
            Some("git@git.example.org:group/library.git"),
        );
        checkout(
            &root,
            "controls",
            Some("git@github.com:Actions/Checkout.git"),
        );
        checkout(&root, "nested", Some("https://github.com/actions/cache"));
        write(&root, "app/.gitignore", "local/\n");
        write(&root, "app/local/package.json", "invalid ignored JSON");
        write(
            &root,
            "app/crates/shell/Cargo.toml",
            "[target.'cfg(unix)'.dependencies]\nlib = { git = 'https://user:secret@git.example.org/group/library.git' }\n",
        );
        write(
            &root,
            "app/package.json",
            r#"{"dependencies":{"library":"file:../library","transitive":"^1.0.0"}}"#,
        );
        write(
            &root,
            "app/game/gdam.lock",
            r#"{"version":1,"requirements":{"@actions/checkout":"v1"},"addons":{"@actions/cache@v1":{"name":"@actions/cache"}}}"#,
        );
        write(
            &root,
            "app/game/gdam.toml",
            "[addons.'actions/checkout']\ntag = 'v1'\n",
        );
        write(
            &root,
            "app/.github/workflows/build.yml",
            "jobs:\n  build:\n    uses: actions/checkout/.github/workflows/build.yml@v1\n",
        );
        write(
            &root,
            "app/mise.toml",
            "[tools]\n'github:actions/checkout' = 'v1'\n",
        );
        write(
            &root,
            "controls/addon/gdam.toml",
            "[addons.'actions/cache']\ntag = 'v1'\n",
        );

        let keys = ["app", "library", "controls", "nested"]
            .map(str::to_owned)
            .into_iter()
            .collect();
        let dependencies = BTreeMap::from([("app".into(), vec!["library".into()])]);
        let report = run(&root, &keys, &dependencies, "graph", None).unwrap();
        let edges = report["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[0]["consumer"], "app");
        assert_eq!(edges[0]["dependency"], "controls");
        assert_eq!(
            edges[0]["evidence"],
            json!([
                {"kind":"github_action","path":".github/workflows/build.yml","reference":"actions/checkout/.github/workflows/build.yml@v1"},
                {"kind":"godot_addon","path":"game/gdam.toml","reference":"actions/checkout@v1"},
                {"kind":"godot_lock","path":"game/gdam.lock","reference":"@actions/checkout@v1"},
                {"kind":"mise","path":"mise.toml","reference":"github:actions/checkout"}
            ])
        );
        assert_eq!(edges[1]["dependency"], "library");
        assert_eq!(
            edges[1]["evidence"],
            json!([
                {"kind":"cargo","path":"crates/shell/Cargo.toml","reference":"git.example.org/group/library"},
                {"kind":"inventory","path":null,"reference":"library"},
                {"kind":"package","path":"package.json","reference":"../library"}
            ])
        );
        assert_eq!(
            run(&root, &keys, &dependencies, "dependents", Some("nested")).unwrap()["direct_dependents"],
            json!(["controls"])
        );
        assert_eq!(
            run(&root, &keys, &dependencies, "impact", Some("nested")).unwrap()["order"],
            json!(["nested", "controls", "app"])
        );
        assert!(run(&root, &keys, &dependencies, "impact", Some("missing")).is_err());
    }

    #[test]
    fn rejects_unselected_inventory_dependencies_and_invalid_manifests() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        checkout(&root, "app", None);
        let keys = BTreeSet::from(["app".to_owned()]);
        let entries = BTreeMap::from([("app".into(), vec!["missing".into()])]);
        assert!(run(&root, &keys, &entries, "graph", None).is_err());

        write(&root, "app/game/gdam.lock", "not JSON");
        let error = run(&root, &keys, &BTreeMap::new(), "graph", None).unwrap_err();
        assert!(error.contains("app/game/gdam.lock"), "{error}");
    }
}
