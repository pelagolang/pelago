//! Packages that Islet installed: reading `deps/map.yaml` and adding the packages it names to a [`Program`].
//!
//! `islet install` writes `deps/map.yaml` next to the project (see `islet/docs/resolved-map.md`): one import scope
//! per package and per workspace member, each mapping an import key (`json`, `json/v2`) to a package folder under
//! `deps/` or to another member (`member:libs/core`). The compiler never runs Islet and never reads `islet.lock`;
//! this file is all it needs.
//!
//! Each package has its own import table (`Package::imports`), filled from the map, so two packages may use
//! different versions of one dependency in the same build. A package for each distinct target is loaded once and
//! named by the target (`json@1.5.0`).
//!
//! A second major is written as a module path inside the import: `import json.v2.decode` is the dependency
//! `json`, then its second major. The package for the key `json/v2` goes into `Package::majors` under
//! `("json", "v2")`, so it needs no `json` of its own. The plain key `json` is major 0 or 1.

use crate::package::{collect_files, PackageId, Program};
use crate::yaml::{self, Diag, Val};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

/// What one package or member imports: key to target (`json@1.5.0` or `member:libs/core`).
type Imports = BTreeMap<String, String>;

#[derive(Debug, Default, PartialEq)]
pub struct DepMap {
    /// Package id to (folder below `deps/`, its imports).
    pub packages: BTreeMap<String, (String, Imports)>,
    /// Member path to its imports.
    pub members: BTreeMap<String, Imports>,
}

fn str_of(n: &yaml::Node, what: &str) -> Result<String, yaml::PErr> {
    match &n.v {
        Val::Str(s) => Ok(s.clone()),
        _ => Err(yaml::PErr::new(n.at, format!("{what} must be text"))),
    }
}

fn imports_of(n: &yaml::Node) -> Result<Imports, yaml::PErr> {
    let Val::Table(t) = &n.v else {
        return Err(yaml::PErr::new(n.at, "`imports` must be a mapping"));
    };
    let mut out = Imports::new();
    for e in &t.entries {
        out.insert(e.key.clone(), str_of(&e.node, "an import target")?);
    }
    Ok(out)
}

impl DepMap {
    pub fn parse(text: &str) -> Result<DepMap, String> {
        let read = || -> Result<DepMap, yaml::PErr> {
            let root = yaml::parse(text)?;
            match root.get("format") {
                Some(n) if n.v == Val::Int(1) => {}
                Some(n) => {
                    return Err(yaml::PErr::new(
                        n.at,
                        "unsupported `format` (this pelago reads `format: 1`)",
                    ))
                }
                None => return Err(yaml::PErr::new(0, "the map needs `format: 1`")),
            }
            let mut map = DepMap::default();
            if let Some(Val::Table(t)) = root.get("packages").map(|n| &n.v) {
                for e in &t.entries {
                    let Val::Table(p) = &e.node.v else {
                        return Err(yaml::PErr::new(e.node.at, "a package is a mapping"));
                    };
                    let dir = match p.get("dir") {
                        Some(n) => str_of(n, "`dir`")?,
                        None => return Err(yaml::PErr::new(e.key_at, "`dir` is missing")),
                    };
                    let imports = match p.get("imports") {
                        Some(n) => imports_of(n)?,
                        None => Imports::new(),
                    };
                    map.packages.insert(e.key.clone(), (dir, imports));
                }
            }
            if let Some(Val::Table(t)) = root.get("members").map(|n| &n.v) {
                for e in &t.entries {
                    let Val::Table(m) = &e.node.v else {
                        return Err(yaml::PErr::new(e.node.at, "a member is a mapping"));
                    };
                    let imports = match m.get("imports") {
                        Some(n) => imports_of(n)?,
                        None => Imports::new(),
                    };
                    map.members.insert(e.key.clone(), imports);
                }
            }
            Ok(map)
        };
        read().map_err(|e| {
            let d = Diag::new("", text, e);
            format!("{}:{}: {}", d.line, d.col, d.msg)
        })
    }
}

/// The `deps/map.yaml` closest above `start` (a directory), if any.
pub fn find_map(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let f = d.join("deps").join("map.yaml");
        if f.is_file() {
            return Some(f);
        }
        dir = d.parent();
    }
    None
}

/// Does `deps/map.yaml` still describe `islet.lock`? Only the package list is compared (name and version of every
/// package): the compiler never reads hashes or signers, and `islet install` checks those. No lock next to the
/// map means nothing to compare. Returns what differs, or `None`.
fn stale(root: &Path, map: &DepMap) -> Option<String> {
    let text = std::fs::read_to_string(root.join("islet.lock")).ok()?;
    let doc = match yaml::parse(&text) {
        Ok(d) => d,
        Err(e) => return Some(format!("islet.lock does not read: {}", e.msg)),
    };
    let locked: std::collections::BTreeSet<&str> = match doc.get("packages").map(|n| &n.v) {
        Some(Val::Table(t)) => t.entries.iter().map(|e| e.key.as_str()).collect(),
        _ => Default::default(),
    };
    let mapped: std::collections::BTreeSet<&str> =
        map.packages.keys().map(String::as_str).collect();
    let missing: Vec<&str> = locked.difference(&mapped).copied().collect();
    let extra: Vec<&str> = mapped.difference(&locked).copied().collect();
    if missing.is_empty() && extra.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !missing.is_empty() {
        parts.push(format!("locked but not installed: {}", missing.join(", ")));
    }
    if !extra.is_empty() {
        parts.push(format!(
            "installed but no longer locked: {}",
            extra.join(", ")
        ));
    }
    Some(parts.join("; "))
}

/// The map above `start`, read: its path, the folder that holds `deps/`, and its contents.
fn read_map(start: &Path) -> Result<Option<(PathBuf, PathBuf, DepMap)>, String> {
    let Some(map_path) = find_map(start) else {
        return Ok(None);
    };
    let text =
        std::fs::read_to_string(&map_path).map_err(|e| format!("{}: {e}", map_path.display()))?;
    let map = DepMap::parse(&text).map_err(|e| format!("{}:{e}", map_path.display()))?;
    let root = map_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or(Path::new("."))
        .to_path_buf();
    Ok(Some((map_path, root, map)))
}

/// The folder of a member (`.` or `apps/cli`) below `root`.
fn member_dir(root: &Path, member: &str) -> PathBuf {
    member
        .split('/')
        .filter(|p| *p != ".")
        .fold(root.to_path_buf(), |d, p| d.join(p))
}

/// The project that a source file in folder `dir` belongs to, when a map says so.
pub(crate) struct Project {
    /// The member's folder, or the folder of an installed package.
    pub dir: PathBuf,
    /// The folders of the other members below `dir`: their files are not this project's.
    pub nested: Vec<PathBuf>,
}

/// Finds the deepest member (or installed package) of the closest map that holds `dir`. `None` when there is no
/// map, or nothing in it holds `dir`.
pub(crate) fn project_of(dir: &Path) -> Result<Option<Project>, String> {
    let Some((_, root, map)) = read_map(dir)? else {
        return Ok(None);
    };
    let deps = root.join("deps");
    let found = if dir.starts_with(&deps) {
        map.packages
            .values()
            .map(|(d, _)| member_dir(&deps, d))
            .filter(|d| dir.starts_with(d))
            .max_by_key(|d| d.components().count())
    } else {
        map.members
            .keys()
            .map(|m| member_dir(&root, m))
            .filter(|d| dir.starts_with(d))
            .max_by_key(|d| d.components().count())
    };
    Ok(found.map(|found| Project {
        nested: map
            .members
            .keys()
            .map(|m| member_dir(&root, m))
            .filter(|d| *d != found && d.starts_with(&found))
            .collect(),
        dir: found,
    }))
}

/// The folders of every member of the closest map above `dir`, other than the root itself.
pub(crate) fn members_below(dir: &Path) -> Vec<PathBuf> {
    match read_map(dir) {
        Ok(Some((_, root, map))) => map
            .members
            .keys()
            .map(|m| member_dir(&root, m))
            .filter(|d| *d != root && d.starts_with(dir))
            .collect(),
        _ => Vec::new(),
    }
}

/// The folders of the members that import the member in `dir`, directly or not. An error when one of them
/// cannot be read: a rename must not leave it behind.
pub(crate) fn dependents(dir: &Path) -> Result<Vec<Project>, String> {
    let Some((_, root, map)) = read_map(dir)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for member in map.members.keys() {
        let other = member_dir(&root, member);
        if other == dir {
            continue;
        }
        let uses = Tree::read(&other)?.is_some_and(|t| t.packages.iter().any(|p| p.dir == dir));
        if uses {
            out.extend(project_of(&other)?);
        }
    }
    Ok(out)
}

/// One package that a project needs.
#[derive(Clone, Debug, Hash)]
pub(crate) struct TreePackage {
    /// `json@1.5.0` or `member:libs/core`.
    pub target: String,
    pub dir: PathBuf,
    imports: Imports,
}

/// Everything one project imports, directly or not.
#[derive(Clone, Debug, Hash)]
pub(crate) struct Tree {
    own: Imports,
    pub packages: Vec<TreePackage>,
}

impl Tree {
    /// What the project in the folder `start` needs, from the `deps/map.yaml` above it. `None` without a map,
    /// or when the map does not know the folder.
    pub(crate) fn read(start: &Path) -> Result<Option<Tree>, String> {
        let Some((map_path, root, map)) = read_map(start)? else {
            return Ok(None);
        };
        if let Some(why) = stale(&root, &map) {
            return Err(format!(
                "{}: deps/ is out of date with islet.lock ({why}); run `islet install`",
                map_path.display()
            ));
        }
        let rel = start
            .strip_prefix(&root)
            .map_err(|_| "the project is not below its deps folder".to_string())?;
        let member = if rel.as_os_str().is_empty() {
            ".".to_string()
        } else {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        };
        let deps_dir = root.join("deps");
        // A member, or one of the installed packages itself (an editor opens those too).
        let own = map.members.get(&member).or_else(|| {
            map.packages
                .values()
                .find(|(d, _)| member_dir(&deps_dir, d) == start)
                .map(|(_, i)| i)
        });
        let Some(own) = own.cloned() else {
            return Ok(None);
        };
        // Every distinct target once.
        let mut packages: Vec<TreePackage> = Vec::new();
        let mut queue: VecDeque<String> = own.values().cloned().collect();
        while let Some(target) = queue.pop_front() {
            if packages.iter().any(|p| p.target == target) {
                continue;
            }
            let (dir, imports) = match target.strip_prefix("member:") {
                Some(m) => (
                    member_dir(&root, m),
                    map.members.get(m).cloned().unwrap_or_default(),
                ),
                None => match map.packages.get(&target) {
                    Some((d, i)) => (member_dir(&deps_dir, d), i.clone()),
                    None => return Err(format!("{target} is not in deps/map.yaml")),
                },
            };
            queue.extend(imports.values().cloned());
            packages.push(TreePackage {
                target,
                dir,
                imports,
            });
        }
        Ok(Some(Tree { own, packages }))
    }
}

impl Program {
    /// Adds the packages the project at `project` (already added as `pid`) imports, if a `deps/map.yaml` is found
    /// above it, and fills each package's import table. Without a map nothing changes.
    pub fn add_dependencies(&mut self, project: &Path, pid: PackageId) -> Result<(), String> {
        self.add_dependencies_shared(project, pid, &mut BTreeMap::new())
    }

    /// Like `add_dependencies`, for several projects in one program: a folder already in `loaded` (by its
    /// canonical path) is that package, so what two projects share is read and checked once.
    pub(crate) fn add_dependencies_shared(
        &mut self,
        project: &Path,
        pid: PackageId,
        shared: &mut BTreeMap<PathBuf, PackageId>,
    ) -> Result<(), String> {
        let abs =
            std::fs::canonicalize(project).map_err(|e| format!("{}: {e}", project.display()))?;
        let start = if abs.is_dir() {
            abs
        } else {
            abs.parent().map(Path::to_path_buf).unwrap_or(abs)
        };
        let Some(tree) = Tree::read(&start)? else {
            return Ok(());
        };
        self.add_tree(pid, &tree, shared, |_, dir| {
            let mut files = Vec::new();
            collect_files(dir, dir, &mut files)?;
            files.sort();
            Ok(files)
        })?;
        Ok(())
    }

    /// Adds the packages of `tree`, taking the sources of each from `files_of` (the language server puts the
    /// open documents over what is on disk). Gives the package made or reused for each of `tree.packages`.
    pub(crate) fn add_tree(
        &mut self,
        pid: PackageId,
        tree: &Tree,
        shared: &mut BTreeMap<PathBuf, PackageId>,
        mut files_of: impl FnMut(usize, &Path) -> Result<Vec<(String, String)>, String>,
    ) -> Result<Vec<PackageId>, String> {
        let mut loaded: BTreeMap<&str, PackageId> = BTreeMap::new();
        let mut ids = Vec::new();
        for (i, package) in tree.packages.iter().enumerate() {
            let same = std::fs::canonicalize(&package.dir).unwrap_or_else(|_| package.dir.clone());
            let id = match shared.get(&same) {
                Some(id) => *id,
                None => {
                    let files = files_of(i, &package.dir)?;
                    let refs: Vec<(&str, &str)> = files
                        .iter()
                        .map(|(p, s)| (p.as_str(), s.as_str()))
                        .collect();
                    let id = self.add_package(&package.target, &refs);
                    self.packages[id.0 as usize].dependency =
                        !package.target.starts_with("member:");
                    // Its embeds stay inside its own folder: it never looks further up for a manifest.
                    self.set_disk(id, &package.dir);
                    self.packages[id.0 as usize].folder = Some(same.clone());
                    shared.insert(same, id);
                    id
                }
            };
            loaded.insert(&package.target, id);
            ids.push(id);
        }
        // Each package's table: key to package, and a second major under (name, major).
        let owners = std::iter::once((pid, &tree.own)).chain(
            tree.packages
                .iter()
                .zip(&ids)
                .map(|(p, id)| (*id, &p.imports)),
        );
        for (owner, imports) in owners {
            for (key, target) in imports {
                let dep = loaded[target.as_str()];
                let p = &mut self.packages[owner.0 as usize];
                match key.split_once('/') {
                    Some((base, major)) => {
                        p.majors.insert((base.to_string(), major.to_string()), dep);
                    }
                    None => {
                        p.imports.insert(key.clone(), dep);
                    }
                }
            }
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: &str = "format: 1\n\npackages:\n  json@1.5.0:\n    dir: json@1.5.0\n    imports:\n      units: units@0.2.4\n  units@0.2.4:\n    dir: units@0.2.4\n\nmembers:\n  .:\n    imports:\n      json: json@1.5.0\n";

    #[test]
    fn the_map_reads() {
        let m = DepMap::parse(MAP).unwrap();
        assert_eq!(m.packages["json@1.5.0"].0, "json@1.5.0");
        assert_eq!(m.packages["json@1.5.0"].1["units"], "units@0.2.4");
        assert_eq!(m.members["."]["json"], "json@1.5.0");
    }

    #[test]
    fn a_bad_map_says_where() {
        let e = DepMap::parse("format: 2\n").unwrap_err();
        assert!(e.contains("1:9") && e.contains("unsupported"), "{e}");
        assert!(DepMap::parse("packages: {}\n")
            .unwrap_err()
            .contains("format"));
    }

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("pelago-deps-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn two_majors_of_one_package_load_and_check() {
        let d = scratch("majors");
        write(
            &d.join("deps/map.yaml"),
            "format: 1\n\npackages:\n  json/v2@2.0.1:\n    dir: json/v2@2.0.1\n  json@1.5.0:\n    dir: json@1.5.0\n\nmembers:\n  .:\n    imports:\n      json: json@1.5.0\n      json/v2: json/v2@2.0.1\n",
        );
        write(
            &d.join("deps/json@1.5.0/decode.pel"),
            "pub fn one() -> int {\n    1\n}\n",
        );
        write(
            &d.join("deps/json/v2@2.0.1/decode.pel"),
            "pub fn two() -> int {\n    2\n}\n",
        );
        write(
            &d.join("main.pel"),
            "import { one } = json.decode\nimport { two } = json.v2.decode\n\nfn main() {\n    print(one(), two())\n}\n",
        );
        let mut program = Program::with_core();
        program.add_package_from_path(&d.join("main.pel")).unwrap();
        assert!(program.find_package("json@1.5.0").is_some());
        assert!(program.find_package("json/v2@2.0.1").is_some());
        // `deps/` is not part of the project itself.
        assert_eq!(
            program.packages.iter().filter(|p| p.name == "main").count(),
            1
        );
        let main = program.find_package("main").unwrap();
        assert!(program
            .modules
            .iter()
            .filter(|m| m.package == main)
            .all(|m| m.path == "main"));
        let res = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &res);
        assert!(
            typed.diagnostics.iter().all(|x| !x.is_error()),
            "{:?}",
            typed.diagnostics
        );
        assert!(program.diagnostics.is_empty());
    }

    #[test]
    fn two_packages_may_use_different_versions_of_one_dependency() {
        let d = scratch("scopes");
        write(
            &d.join("deps/map.yaml"),
            "format: 1\n\npackages:\n  a@1.0.0:\n    dir: a@1.0.0\n    imports:\n      units: units@0.3.0\n  units@0.2.0:\n    dir: units@0.2.0\n  units@0.3.0:\n    dir: units@0.3.0\n\nmembers:\n  .:\n    imports:\n      a: a@1.0.0\n      units: units@0.2.0\n",
        );
        write(
            &d.join("deps/a@1.0.0/api.pel"),
            "import { which } = units.u\n\npub fn seen() -> int {\n    which()\n}\n",
        );
        write(
            &d.join("deps/units@0.2.0/u.pel"),
            "pub fn which() -> int {\n    2\n}\n",
        );
        write(
            &d.join("deps/units@0.3.0/u.pel"),
            "pub fn which() -> int {\n    3\n}\n",
        );
        write(
            &d.join("main.pel"),
            "import { seen } = a.api\nimport { which } = units.u\n\nfn main() {\n    print(seen(), which())\n}\n",
        );
        let mut program = Program::with_core();
        program.add_package_from_path(&d.join("main.pel")).unwrap();
        let res = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &res);
        assert!(
            typed.diagnostics.iter().all(|x| !x.is_error()),
            "{:?}",
            typed.diagnostics
        );
        assert!(program.diagnostics.is_empty());
        // `a` sees units 0.3.0, the project sees units 0.2.0, and the program prints both.
        let l = crate::lower::lower(&program, &res, &typed);
        assert!(l.diagnostics.is_empty(), "{:?}", l.diagnostics);
        let o = crate::ir::run_full(&l.module, "main", &[]);
        assert_eq!(o.output.trim(), "3 2");
        assert!(program.find_package("units@0.2.0").is_some());
        assert!(program.find_package("units@0.3.0").is_some());
    }

    #[test]
    fn no_map_changes_nothing() {
        let d = scratch("nomap");
        write(&d.join("main.pel"), "fn main() {\n}\n");
        let mut program = Program::with_core();
        program.add_package_from_path(&d.join("main.pel")).unwrap();
        assert!(program.packages.iter().all(|p| p.imports.is_empty()));
    }

    #[test]
    fn a_stale_deps_folder_is_refused_and_a_current_one_is_not() {
        let d = scratch("stale");
        let map = "format: 1\n\npackages:\n  json@1.5.0:\n    dir: json@1.5.0\n\nmembers:\n  .:\n    imports:\n      json: json@1.5.0\n";
        write(&d.join("deps/map.yaml"), map);
        write(
            &d.join("deps/json@1.5.0/decode.pel"),
            "pub fn one() -> int {\n    1\n}\n",
        );
        write(
            &d.join("main.pel"),
            "import { one } = json.decode\n\nfn main() {\n    print(one())\n}\n",
        );
        let lock = |pkgs: &str| format!("format: 1\n\npackages:\n{pkgs}");
        let h = "a".repeat(64);
        // The lock names what the map holds: fine.
        write(
            &d.join("islet.lock"),
            &lock(&format!("  json@1.5.0:\n    hash: \"{h}\"\n")),
        );
        let mut program = Program::with_core();
        program.add_package_from_path(&d.join("main.pel")).unwrap();
        // A newer version locked since the last install.
        write(
            &d.join("islet.lock"),
            &lock(&format!("  json@1.6.0:\n    hash: \"{h}\"\n")),
        );
        let mut program = Program::with_core();
        let e = program
            .add_package_from_path(&d.join("main.pel"))
            .unwrap_err();
        assert!(e.contains("out of date"), "{e}");
        assert!(e.contains("locked but not installed: json@1.6.0"), "{e}");
        assert!(
            e.contains("installed but no longer locked: json@1.5.0"),
            "{e}"
        );
        // No lock at all: nothing to compare.
        std::fs::remove_file(d.join("islet.lock")).unwrap();
        let mut program = Program::with_core();
        program.add_package_from_path(&d.join("main.pel")).unwrap();
    }
}
