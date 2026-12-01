use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::Span;
use serde::Serialize;
use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::{Item, ItemExternCrate, ItemUse, UseTree, Visibility};

use crate::modules::{Module, ModuleKey, Modules, Scope};
use crate::repository::Repository;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Internal,
    ThirdParty,
    Standard,
}

impl Kind {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::ThirdParty => "third_party",
            Self::Standard => "standard",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Destination {
    pub kind: Kind,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Reference {
    pub line: usize,
    pub column: usize,
    pub scope: usize,
    pub module: String,
    pub syntax: &'static str,
    pub path: String,
}

#[derive(Serialize)]
pub(crate) struct Edge {
    pub from: String,
    #[serde(flatten)]
    pub destination: Destination,
    pub references: BTreeSet<Reference>,
}

#[derive(Serialize)]
pub(crate) struct SourceFile {
    pub file: String,
    pub package: String,
    pub modules: BTreeSet<Membership>,
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Membership {
    pub scope: usize,
    pub path: String,
}

#[derive(Serialize)]
pub(crate) struct Unresolved {
    pub file: String,
    #[serde(flatten)]
    pub reference: Reference,
}

#[derive(Serialize)]
pub(crate) struct Graph {
    schema_version: u32,
    pub revision: String,
    pub scopes: Vec<Scope>,
    pub files: Vec<SourceFile>,
    pub edges: Vec<Edge>,
    pub unresolved: Vec<Unresolved>,
}

type Edges = BTreeMap<(String, Destination), BTreeSet<Reference>>;
type UnresolvedByFile = BTreeSet<(String, Reference)>;

impl Graph {
    pub fn scan(repo: &Repository) -> Self {
        let modules = Modules::index(repo);
        let dependencies: Vec<_> = (0..modules.scopes.len())
            .map(|scope| dependencies(repo, &modules, scope))
            .collect();
        let mut files = BTreeMap::<&str, BTreeSet<Membership>>::new();
        let mut edges = Edges::new();
        let mut unresolved = UnresolvedByFile::new();
        for (key, alternatives) in &modules.lookup {
            let path = module_path(key);
            for module in alternatives {
                files.entry(module.file).or_default().insert(Membership {
                    scope: key.target,
                    path: path.clone(),
                });
                let mut scan = Scanner {
                    key,
                    module,
                    path: &path,
                    index: &modules,
                    dependencies: &dependencies[key.target],
                    edges: &mut edges,
                    unresolved: &mut unresolved,
                };
                for item in module.items {
                    if !matches!(item, Item::Mod(_)) {
                        scan.visit_item(item);
                    }
                }
            }
        }
        let files = files.into_iter().map(|(file, modules)| SourceFile {
            file: file.into(),
            package: repo.packages[repo.sources[file].package].name.clone(),
            modules,
        });
        Self {
            schema_version: 1,
            revision: repo.revision.clone(),
            scopes: modules.scopes,
            files: files.collect(),
            edges: edges
                .into_iter()
                .map(|((from, destination), references)| Edge {
                    from,
                    destination,
                    references,
                })
                .collect(),
            unresolved: unresolved
                .into_iter()
                .map(|(file, reference)| Unresolved { file, reference })
                .collect(),
        }
    }
}

fn module_path(key: &ModuleKey) -> String {
    if key.path.is_empty() {
        "crate".into()
    } else {
        format!("crate::{}", key.path.join("::"))
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Dependency {
    Internal(usize),
    ThirdParty(String),
}

fn dependencies(
    repo: &Repository,
    modules: &Modules<'_>,
    scope: usize,
) -> BTreeMap<String, BTreeSet<Dependency>> {
    let mut result = BTreeMap::<String, BTreeSet<Dependency>>::new();
    let package_index = modules.packages[scope];
    let package = &repo.packages[package_index];
    let build_script = modules.scopes[scope].kind == "custom-build";
    for dependency in &package.dependencies {
        if build_script != (dependency.kind.as_deref() == Some("build")) {
            continue;
        }
        let name = dependency
            .rename
            .as_ref()
            .unwrap_or(&dependency.name)
            .replace('-', "_");
        let internal = dependency.path.as_ref().and_then(|path| {
            repo.packages
                .iter()
                .position(|candidate| candidate.manifest_path.parent() == Some(path.as_path()))
        });
        let target = internal
            .and_then(|package| modules.libraries.get(&package).copied())
            .map_or_else(
                || Dependency::ThirdParty(dependency.name.clone()),
                Dependency::Internal,
            );
        result.entry(name).or_default().insert(target);
    }
    if !build_script {
        if let Some(&library) = modules.libraries.get(&package_index) {
            let alias = modules.scopes[library].target.replace('-', "_");
            result
                .entry(alias)
                .or_default()
                .insert(Dependency::Internal(library));
        }
    }
    result
}

struct Scanner<'a, 'repo> {
    key: &'a ModuleKey,
    module: &'a Module<'repo>,
    path: &'a str,
    index: &'a Modules<'repo>,
    dependencies: &'a BTreeMap<String, BTreeSet<Dependency>>,
    edges: &'a mut Edges,
    unresolved: &'a mut UnresolvedByFile,
}

impl Scanner<'_, '_> {
    fn module_destinations(&self, mut key: ModuleKey, suffix: &[String]) -> Vec<Destination> {
        let mut item = None;
        for component in suffix {
            key.path.push(component.clone());
            if !self.index.lookup.contains_key(&key) {
                key.path.pop();
                item = Some(component.as_str());
                break;
            }
        }
        self.index
            .lookup
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|module| item.is_none_or(|name| module.may_bind(name)))
            .map(|module| Destination {
                kind: Kind::Internal,
                to: module.file.into(),
            })
            .collect()
    }

    fn resolve(&self, path: &[String], absolute: bool) -> Vec<Destination> {
        let Some((first, suffix)) = path.split_first() else {
            return Vec::new();
        };
        let mut key = self.key.clone();
        if !absolute {
            match first.as_str() {
                "crate" => {
                    if self.index.scopes[key.target].kind == "unassigned" {
                        return Vec::new();
                    }
                    key.path.clear();
                    return self.module_destinations(key, suffix);
                }
                "self" => return self.module_destinations(key, suffix),
                "super" => {
                    let skip = path
                        .iter()
                        .take_while(|part| part.as_str() == "super")
                        .count();
                    if skip > key.path.len() {
                        return Vec::new();
                    }
                    key.path.truncate(key.path.len() - skip);
                    return self.module_destinations(key, &path[skip..]);
                }
                _ => {
                    key.path.push(first.clone());
                    if self.index.lookup.contains_key(&key) {
                        return self.module_destinations(key, suffix);
                    }
                }
            }
        }
        if let Some(dependencies) = self.dependencies.get(first) {
            let mut results = Vec::new();
            for dependency in dependencies {
                match dependency {
                    Dependency::Internal(target) => results.extend(self.module_destinations(
                        ModuleKey {
                            target: *target,
                            path: vec![],
                        },
                        suffix,
                    )),
                    Dependency::ThirdParty(package) => results.push(Destination {
                        kind: Kind::ThirdParty,
                        to: package.clone(),
                    }),
                }
            }
            return results;
        }
        if matches!(
            first.as_str(),
            "std" | "core" | "alloc" | "proc_macro" | "test"
        ) {
            return vec![Destination {
                kind: Kind::Standard,
                to: first.clone(),
            }];
        }
        Vec::new()
    }

    fn record(&mut self, path: &[String], absolute: bool, syntax: &'static str, span: Span) {
        let position = span.start();
        let reference = Reference {
            line: position.line,
            column: position.column + 1,
            scope: self.key.target,
            module: self.path.into(),
            syntax,
            path: format!("{}{}", if absolute { "::" } else { "" }, path.join("::")),
        };
        let destinations = self.resolve(path, absolute);
        let file = self.module.file;
        if destinations.is_empty() && syntax != "qualified" {
            self.unresolved.insert((file.into(), reference));
            return;
        }
        for destination in destinations {
            if destination.kind != Kind::Internal || destination.to != file {
                self.edges
                    .entry((file.into(), destination))
                    .or_default()
                    .insert(reference.clone());
            }
        }
    }

    fn import(
        &mut self,
        tree: &UseTree,
        prefix: &mut Vec<String>,
        absolute: bool,
        syntax: &'static str,
    ) {
        match tree {
            UseTree::Path(path) => {
                prefix.push(path.ident.unraw().to_string());
                self.import(&path.tree, prefix, absolute, syntax);
                prefix.pop();
            }
            UseTree::Group(group) => {
                for item in &group.items {
                    self.import(item, prefix, absolute, syntax);
                }
            }
            UseTree::Name(name) => self.import_leaf(&name.ident, prefix, absolute, syntax),
            UseTree::Rename(name) => self.import_leaf(&name.ident, prefix, absolute, syntax),
            UseTree::Glob(glob) => {
                prefix.push("*".into());
                self.record(prefix, absolute, syntax, glob.star_token.span);
                prefix.pop();
            }
        }
    }

    fn import_leaf(
        &mut self,
        ident: &syn::Ident,
        prefix: &mut Vec<String>,
        absolute: bool,
        syntax: &'static str,
    ) {
        let is_group_self = ident == "self" && !prefix.is_empty();
        if !is_group_self {
            prefix.push(ident.unraw().to_string());
        }
        self.record(prefix, absolute, syntax, ident.span());
        if !is_group_self {
            prefix.pop();
        }
    }
}

impl<'ast> Visit<'ast> for Scanner<'_, '_> {
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        let syntax = if matches!(item.vis, Visibility::Inherited) {
            "use"
        } else {
            "reexport"
        };
        self.import(
            &item.tree,
            &mut Vec::new(),
            item.leading_colon.is_some(),
            syntax,
        );
    }

    fn visit_item_extern_crate(&mut self, item: &'ast ItemExternCrate) {
        if item.ident != "self" {
            self.record(
                &[item.ident.unraw().to_string()],
                true,
                "extern_crate",
                item.ident.span(),
            );
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.len() > 1 || path.leading_colon.is_some() {
            let parts: Vec<_> = path
                .segments
                .iter()
                .map(|segment| segment.ident.unraw().to_string())
                .collect();
            self.record(
                &parts,
                path.leading_colon.is_some(),
                "qualified",
                path.segments[0].ident.span(),
            );
        }
        visit::visit_path(self, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{Dependency as CargoDependency, Package, Source, Target};

    #[test]
    fn direct_edges_follow_files_and_cargo_aliases_across_source_scopes() {
        let repo = Repository {
            revision: "fixture".into(),
            packages: vec![
                Package {
                    name: "remuda-core".into(),
                    manifest_path: "core/Cargo.toml".into(),
                    dependencies: vec![],
                    targets: vec![library("remuda_core", "core/src/lib.rs")],
                },
                Package {
                    name: "remuda-native".into(),
                    manifest_path: "native/Cargo.toml".into(),
                    dependencies: vec![
                        dependency("remuda-core", "domain", Some("core")),
                        dependency("serde", "codec", None),
                        dependency("unused", "unused", None),
                    ],
                    targets: vec![library("remuda_native", "native/src/lib.rs")],
                },
            ],
            sources: [
                source(0, "core/src/lib.rs", "pub mod api; mod model;"),
                source(0, "core/src/api.rs", "pub use crate::model::Session;"),
                source(0, "core/src/model.rs", "pub struct Session;"),
                source(
                    1,
                    "native/src/lib.rs",
                    r#"
                    #[path = "bridge"]
                    mod outer { #[path = "reader.rs"] mod reader; }
                    mod local;
                    #[cfg_attr(windows, path = "windows.rs")]
                    mod platform;
                "#,
                ),
                source(
                    1,
                    "native/src/bridge/reader.rs",
                    r#"
                    use domain::api::Session;
                    use crate::local::{self as sibling, Thing};
                    use crate::platform::*;
                    use unknown::Old;
                    fn nested() {
                        use codec::Serialize;
                        let _ = domain::api::Session;
                    }
                "#,
                ),
                source(1, "native/src/local.rs", "pub struct Thing;"),
                source(
                    1,
                    "native/src/platform.rs",
                    "pub const PLATFORM: &str = \"one\";",
                ),
                source(
                    1,
                    "native/src/windows.rs",
                    "pub const PLATFORM: &str = \"two\";",
                ),
                source(
                    1,
                    "native/src/orphan.rs",
                    "use codec::Deserialize; use std::fmt;",
                ),
            ]
            .into_iter()
            .collect(),
        };

        let graph = Graph::scan(&repo);
        let reader = "native/src/bridge/reader.rs";
        let from_reader: BTreeMap<_, _> = graph
            .edges
            .iter()
            .filter(|edge| edge.from == reader)
            .map(|edge| (edge.destination.to.as_str(), edge))
            .collect();
        assert_eq!(
            from_reader.keys().copied().collect::<Vec<_>>(),
            [
                "core/src/api.rs",
                "native/src/local.rs",
                "native/src/platform.rs",
                "native/src/windows.rs",
                "serde"
            ]
        );
        let core = from_reader["core/src/api.rs"];
        assert_eq!(core.references.len(), 2);
        assert!(core
            .references
            .iter()
            .any(|site| site.syntax == "qualified"));
        assert_eq!(from_reader["native/src/local.rs"].references.len(), 2);
        let codec = from_reader["serde"];
        assert_eq!(codec.destination.kind, Kind::ThirdParty);
        assert_eq!(codec.references.first().unwrap().line, 7);

        let file = graph.files.iter().find(|file| file.file == reader).unwrap();
        assert_eq!(file.modules.first().unwrap().path, "crate::outer::reader");
        let orphan = graph
            .files
            .iter()
            .find(|file| file.file == "native/src/orphan.rs")
            .unwrap();
        let scope = &graph.scopes[orphan.modules.first().unwrap().scope];
        assert_eq!(scope.kind, "unassigned");
        assert!(graph
            .edges
            .iter()
            .any(|edge| edge.from == orphan.file && edge.destination.kind == Kind::Standard));
        let unresolved = graph.unresolved.first().unwrap();
        assert_eq!(unresolved.file, reader);
        assert_eq!(unresolved.reference.path, "unknown::Old");
        assert_eq!(graph.unresolved.len(), 1);
        assert!(graph.edges.iter().any(|edge| edge.from == "core/src/api.rs"
            && edge.destination.to == "core/src/model.rs"
            && edge.references.first().unwrap().syntax == "reexport"));
    }

    fn library(name: &str, file: &str) -> Target {
        Target {
            name: name.into(),
            src_path: file.into(),
            kind: vec!["lib".into()],
        }
    }

    fn dependency(name: &str, rename: &str, path: Option<&str>) -> CargoDependency {
        CargoDependency {
            name: name.into(),
            rename: Some(rename.into()),
            path: path.map(Into::into),
            kind: None,
        }
    }

    fn source(package: usize, file: &str, text: &str) -> (String, Source) {
        (
            file.into(),
            Source {
                package,
                syntax: syn::parse_file(text).unwrap(),
            },
        )
    }
}
