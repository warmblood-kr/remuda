use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Item, ItemMod, Lit, Meta, Token, UseTree};

use crate::repository::{source_path, Repository};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ModuleKey {
    pub target: usize,
    pub path: Vec<String>,
}

impl ModuleKey {
    fn child(&self, name: String) -> Self {
        let mut child = self.clone();
        child.path.push(name);
        child
    }
}

pub(crate) struct Module<'a> {
    pub file: &'a str,
    pub items: &'a [Item],
    names: BTreeSet<String>,
    has_glob: bool,
}

impl Module<'_> {
    pub fn may_bind(&self, name: &str) -> bool {
        name == "*" || self.names.contains(name) || self.has_glob
    }
}

#[derive(Serialize)]
pub(crate) struct Scope {
    pub package: String,
    pub target: String,
    pub kind: String,
    pub root: Option<String>,
}

pub(crate) struct Modules<'a> {
    pub lookup: BTreeMap<ModuleKey, Vec<Module<'a>>>,
    pub scopes: Vec<Scope>,
    pub libraries: BTreeMap<usize, usize>,
    pub packages: Vec<usize>,
}

struct Location<'a> {
    file: &'a str,
    items: &'a [Item],
    module_dir: PathBuf,
    attribute_dir: PathBuf,
}

impl<'a> Location<'a> {
    fn file(file: &'a str, items: &'a [Item], is_root: bool, path_override: bool) -> Self {
        let path = Path::new(file);
        let parent = path.parent().unwrap_or(Path::new(""));
        let module_dir = if is_root || path_override || path.ends_with("mod.rs") {
            parent.to_owned()
        } else {
            path.with_extension("")
        };
        Self {
            file,
            items,
            module_dir,
            attribute_dir: parent.to_owned(),
        }
    }

    fn inline(&self, name: &str, items: &'a [Item], path: Option<&str>) -> Self {
        let dir = match path {
            Some(path) => self.attribute_dir.join(path),
            None => self.module_dir.join(name),
        };
        Self {
            file: self.file,
            items,
            module_dir: dir.clone(),
            attribute_dir: dir,
        }
    }

    fn candidates(&self, name: &str, paths: &ModulePaths) -> BTreeSet<(PathBuf, bool)> {
        let mut candidates = BTreeSet::new();
        if !paths.overrides_default {
            candidates.insert((self.module_dir.join(format!("{name}.rs")), false));
            candidates.insert((self.module_dir.join(name).join("mod.rs"), false));
        }
        for relative in &paths.paths {
            candidates.insert((self.attribute_dir.join(relative), true));
        }
        candidates
    }
}

impl<'a> Modules<'a> {
    pub fn index(repo: &'a Repository) -> Self {
        let mut index = Self {
            lookup: BTreeMap::new(),
            scopes: Vec::new(),
            libraries: BTreeMap::new(),
            packages: Vec::new(),
        };
        for (package_index, package) in repo.packages.iter().enumerate() {
            for target in &package.targets {
                let file = source_path(&target.src_path).unwrap();
                let Some((file, source)) = repo.sources.get_key_value(&file) else {
                    continue;
                };
                let id = index.scopes.len();
                if target.is_library() {
                    index.libraries.insert(package_index, id);
                }
                index.scopes.push(Scope {
                    package: package.name.clone(),
                    target: target.name.clone(),
                    kind: target.kind().to_owned(),
                    root: Some(file.clone()),
                });
                index.packages.push(package_index);
                let key = ModuleKey {
                    target: id,
                    path: vec![],
                };
                let location = Location::file(file, &source.syntax.items, true, false);
                index.collect(repo, key, location, &mut Vec::new());
            }
        }
        let assigned: BTreeSet<_> = index
            .lookup
            .values()
            .flatten()
            .map(|module| module.file)
            .collect();
        for (file, source) in repo
            .sources
            .iter()
            .filter(|(file, _)| !assigned.contains(file.as_str()))
        {
            let id = index.scopes.len();
            index.scopes.push(Scope {
                package: repo.packages[source.package].name.clone(),
                target: file.clone(),
                kind: "unassigned".into(),
                root: None,
            });
            index.packages.push(source.package);
            let key = ModuleKey {
                target: id,
                path: vec![],
            };
            let location = Location::file(file, &source.syntax.items, true, false);
            index.collect(repo, key, location, &mut Vec::new());
        }
        index
    }

    fn collect(
        &mut self,
        repo: &'a Repository,
        key: ModuleKey,
        location: Location<'a>,
        ancestors: &mut Vec<&'a str>,
    ) {
        let (names, has_glob) = bindings(location.items);
        self.lookup.entry(key.clone()).or_default().push(Module {
            file: location.file,
            items: location.items,
            names,
            has_glob,
        });
        for item in location.items {
            if let Item::Mod(module) = item {
                self.collect_child(repo, &key, &location, module, ancestors);
            }
        }
    }

    fn collect_child(
        &mut self,
        repo: &'a Repository,
        key: &ModuleKey,
        location: &Location<'a>,
        module: &'a ItemMod,
        ancestors: &mut Vec<&'a str>,
    ) {
        let name = module.ident.unraw().to_string();
        let key = key.child(name.clone());
        let paths = ModulePaths::read(&module.attrs);
        if let Some((_, items)) = &module.content {
            let next = location.inline(&name, items, paths.paths.first().map(String::as_str));
            self.collect(repo, key, next, ancestors);
            return;
        }
        ancestors.push(location.file);
        let mut seen = BTreeSet::new();
        for (candidate, path_override) in location.candidates(&name, &paths) {
            let Some(file) = source_path(&candidate) else {
                continue;
            };
            let Some((file, source)) = repo.sources.get_key_value(&file) else {
                continue;
            };
            if !ancestors.contains(&file.as_str()) && seen.insert(file) {
                let next = Location::file(file, &source.syntax.items, false, path_override);
                self.collect(repo, key.clone(), next, ancestors);
            }
        }
        ancestors.pop();
    }
}

fn bindings(items: &[Item]) -> (BTreeSet<String>, bool) {
    let mut names = BTreeSet::new();
    let mut has_glob = false;
    for item in items {
        let ident = match item {
            Item::Const(item) => Some(&item.ident),
            Item::Enum(item) => Some(&item.ident),
            Item::ExternCrate(item) => {
                Some(item.rename.as_ref().map_or(&item.ident, |(_, alias)| alias))
            }
            Item::Fn(item) => Some(&item.sig.ident),
            Item::Macro(item) => item.ident.as_ref(),
            Item::Mod(item) => Some(&item.ident),
            Item::Static(item) => Some(&item.ident),
            Item::Struct(item) => Some(&item.ident),
            Item::Trait(item) => Some(&item.ident),
            Item::TraitAlias(item) => Some(&item.ident),
            Item::Type(item) => Some(&item.ident),
            Item::Union(item) => Some(&item.ident),
            Item::Use(item) => {
                import_bindings(&item.tree, None, &mut names, &mut has_glob);
                None
            }
            _ => None,
        };
        if let Some(ident) = ident {
            names.insert(ident.unraw().to_string());
        }
    }
    (names, has_glob)
}

fn import_bindings(
    item: &UseTree,
    parent: Option<&syn::Ident>,
    names: &mut BTreeSet<String>,
    has_glob: &mut bool,
) {
    match item {
        UseTree::Path(item) => import_bindings(&item.tree, Some(&item.ident), names, has_glob),
        UseTree::Group(item) => {
            for item in &item.items {
                import_bindings(item, parent, names, has_glob);
            }
        }
        UseTree::Name(item) => {
            let name = parent
                .filter(|_| item.ident == "self")
                .unwrap_or(&item.ident);
            names.insert(name.unraw().to_string());
        }
        UseTree::Rename(item) => {
            names.insert(item.rename.unraw().to_string());
        }
        UseTree::Glob(_) => *has_glob = true,
    }
}

#[derive(Default)]
struct ModulePaths {
    paths: Vec<String>,
    overrides_default: bool,
}

impl ModulePaths {
    fn read(attrs: &[Attribute]) -> Self {
        let mut entries = Self::default();
        for attr in attrs {
            if let Some(path) = literal_path(&attr.meta) {
                entries.overrides_default = true;
                entries.paths.push(path);
            } else if attr.path().is_ident("cfg_attr") {
                let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
                if let Ok(items) = attr.parse_args_with(parser) {
                    entries
                        .paths
                        .extend(items.iter().skip(1).filter_map(literal_path));
                }
            }
        }
        entries
    }
}

fn literal_path(meta: &Meta) -> Option<String> {
    let Meta::NameValue(value) = meta else {
        return None;
    };
    if !value.path.is_ident("path") {
        return None;
    }
    let Expr::Lit(value) = &value.value else {
        return None;
    };
    let Lit::Str(path) = &value.lit else {
        return None;
    };
    Some(path.value())
}
