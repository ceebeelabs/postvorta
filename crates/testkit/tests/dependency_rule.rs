//! The crate dependency rule (ADR 0027 and docs/07-architecture.md, section 1)
//! and the workspace lints, checked from the manifests.

use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

/// Each crate and the crates of ours it may depend on, as in the table of
/// docs/07-architecture.md, section 1. Any crate may also have `testkit` as a
/// dev-dependency, and itself, by `path = "."`, to turn on a feature for its
/// own tests.
const RULE: &[(&str, &[&str])] = &[
    ("postvorta-model", &[]),
    ("postvorta-astro", &["postvorta-model"]),
    ("postvorta-fits", &["postvorta-model"]),
    ("postvorta-motion", &["postvorta-model"]),
    ("postvorta-store", &["postvorta-model", "postvorta-fits"]),
    ("postvorta-indi", &["postvorta-model", "postvorta-fits"]),
    ("postvorta-phd2", &["postvorta-model"]),
    ("postvorta-astap", &["postvorta-model"]),
    (
        "postvorta-core",
        &[
            "postvorta-model",
            "postvorta-astro",
            "postvorta-fits",
            "postvorta-motion",
            "postvorta-store",
        ],
    ),
    (
        "postvorta",
        &[
            "postvorta-model",
            "postvorta-astro",
            "postvorta-fits",
            "postvorta-motion",
            "postvorta-store",
            "postvorta-indi",
            "postvorta-phd2",
            "postvorta-astap",
            "postvorta-core",
        ],
    ),
    ("postvorta-testkit", &["postvorta-model"]),
];

const TESTKIT: &str = "postvorta-testkit";

const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

fn read(manifest: &Path) -> Table {
    let text = fs::read_to_string(manifest)
        .unwrap_or_else(|error| panic!("{}: {error}", manifest.display()));
    text.parse()
        .unwrap_or_else(|error| panic!("{}: {error}", manifest.display()))
}

/// What breaks the rules in the workspace at `root`; empty when nothing does.
fn violations(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let manifest = read(&root.join("Cargo.toml"));
    let workspace = manifest["workspace"].as_table().expect("[workspace]");

    // Only this layout is read below, so any other must not pass unread.
    let members = Value::Array(vec![Value::String("crates/*".into())]);
    if workspace.get("members") != Some(&members)
        || workspace.contains_key("exclude")
        || manifest.contains_key("package")
    {
        found.push("the workspace's members must be exactly crates/*".into());
    }

    let mut folders: Vec<PathBuf> = fs::read_dir(root.join("crates"))
        .expect("crates/")
        .map(|entry| entry.expect("an entry of crates/").path())
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();

    let shared = workspace.get("dependencies").and_then(Value::as_table);
    for folder in folders {
        check_member(&read(&folder.join("Cargo.toml")), shared, &mut found);
    }
    found
}

fn check_member(manifest: &Table, shared: Option<&Table>, found: &mut Vec<String>) {
    let name = manifest["package"]["name"].as_str().expect("package.name");

    let lints = manifest.get("lints").and_then(|l| l.get("workspace"));
    if lints.and_then(Value::as_bool) != Some(true) {
        found.push(format!("{name} does not take the workspace lints"));
    }

    let Some((_, allowed)) = RULE.iter().find(|(member, _)| *member == name) else {
        found.push(format!("{name} is not in the dependency rule"));
        return;
    };

    // The dependency tables at the top level and under each [target.*].
    let targets = manifest.get("target").and_then(Value::as_table);
    let scopes = std::iter::once(manifest).chain(
        targets
            .into_iter()
            .flat_map(Table::values)
            .filter_map(Value::as_table),
    );
    for scope in scopes {
        for kind in DEPENDENCY_TABLES {
            let Some(dependencies) = scope.get(kind).and_then(Value::as_table) else {
                continue;
            };
            for (key, entry) in dependencies {
                // An inherited dependency is declared in the root manifest,
                // which is where a rename or a path of it is written.
                let inherited = entry.get("workspace").and_then(Value::as_bool) == Some(true);
                let entry = if inherited {
                    &shared.expect("[workspace.dependencies]")[key.as_str()]
                } else {
                    entry
                };
                let dependency = entry.get("package").and_then(Value::as_str).unwrap_or(key);

                // Ours: a crate the rule names, or any crate by path.
                let ours = RULE.iter().any(|(member, _)| *member == dependency)
                    || entry.get("path").is_some();
                let testing = kind == "dev-dependencies" && dependency == TESTKIT;
                let itself = kind == "dev-dependencies"
                    && dependency == name
                    && entry.get("path").and_then(Value::as_str) == Some(".");
                if ours && !testing && !itself && !allowed.contains(&dependency) {
                    found.push(format!("{name} may not depend on {dependency} ({kind})"));
                }
            }
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dependency-rule")
        .join(name)
}

/// The violations of one member whose manifest ends with `rest`.
fn member(name: &str, rest: &str, shared: &str) -> Vec<String> {
    let manifest = format!("[package]\nname = \"{name}\"\n[lints]\nworkspace = true\n{rest}");
    let mut found = Vec::new();
    let shared: Table = shared.parse().unwrap();
    check_member(&manifest.parse().unwrap(), Some(&shared), &mut found);
    found
}

#[test]
fn this_workspace_keeps_the_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_eq!(violations(&root), Vec::<String>::new());
}

#[test]
fn a_forbidden_edge_fails() {
    assert_eq!(
        violations(&fixture("forbidden-edge")),
        ["postvorta-core may not depend on postvorta-indi (dependencies)"]
    );
}

#[test]
fn a_member_without_the_workspace_lints_fails() {
    assert_eq!(
        violations(&fixture("missing-lints")),
        ["postvorta-model does not take the workspace lints"]
    );
}

#[test]
fn every_way_of_writing_an_edge_is_read() {
    let refused = |kind: &str| {
        vec![format!(
            "postvorta-core may not depend on postvorta-indi ({kind})"
        )]
    };
    for (rest, kind) in [
        ("[dependencies]\npostvorta-indi = \"1\"", "dependencies"),
        (
            "[dependencies.postvorta-indi]\npath = \"../indi\"",
            "dependencies",
        ),
        (
            "[dependencies]\nx = { package = \"postvorta-indi\", path = \"../indi\" }",
            "dependencies",
        ),
        (
            "[dev-dependencies]\npostvorta-indi = \"1\"",
            "dev-dependencies",
        ),
        (
            "[build-dependencies]\npostvorta-indi = \"1\"",
            "build-dependencies",
        ),
        (
            "[target.'cfg(unix)'.dependencies]\npostvorta-indi = \"1\"",
            "dependencies",
        ),
    ] {
        assert_eq!(member("postvorta-core", rest, ""), refused(kind), "{rest}");
    }
    assert_eq!(
        member(
            "postvorta-core",
            "[dependencies]\nx.workspace = true",
            "x = { package = \"postvorta-indi\", path = \"crates/indi\" }",
        ),
        refused("dependencies")
    );
}

#[test]
fn testkit_is_for_dev_dependencies_only() {
    let testkit = "postvorta-testkit = { path = \"../testkit\" }";
    let dev = format!("[dev-dependencies]\n{testkit}");
    assert!(member("postvorta-core", &dev, "").is_empty());
    for kind in ["dependencies", "build-dependencies"] {
        assert_eq!(
            member("postvorta-core", &format!("[{kind}]\n{testkit}"), ""),
            [format!(
                "postvorta-core may not depend on postvorta-testkit ({kind})"
            )]
        );
    }
}

#[test]
fn a_crate_may_take_itself_for_its_own_tests_only() {
    let itself = "postvorta-store = { path = \".\", features = [\"x\"] }";
    let dev = format!("[dev-dependencies]\n{itself}");
    assert!(member("postvorta-store", &dev, "").is_empty());
    let refused = |kind: &str| {
        [format!(
            "postvorta-store may not depend on postvorta-store ({kind})"
        )]
    };
    for kind in ["dependencies", "build-dependencies"] {
        let rest = format!("[{kind}]\n{itself}");
        assert_eq!(member("postvorta-store", &rest, ""), refused(kind));
    }
    // The name alone does not show that it is this crate.
    let elsewhere = "[dev-dependencies]\npostvorta-store = { path = \"../other\" }";
    assert_eq!(
        member("postvorta-store", elsewhere, ""),
        refused("dev-dependencies")
    );
}

#[test]
fn outside_crates_pass_and_unknown_crates_of_ours_fail() {
    assert!(member("postvorta-core", "[dependencies]\ntoml = \"1\"", "").is_empty());
    assert_eq!(
        member(
            "postvorta-core",
            "[dependencies]\nhelper = { path = \"../../helper\" }",
            ""
        ),
        ["postvorta-core may not depend on helper (dependencies)"]
    );
    assert_eq!(
        member("postvorta-new", "", ""),
        ["postvorta-new is not in the dependency rule"]
    );
}
