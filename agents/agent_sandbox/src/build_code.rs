//! Finds the project's files that run without anyone starting them: what Cargo runs while it
//! builds, and the scripts that Git hooks and CI call. It only reads files, because asking Cargo
//! would already run a toolchain and configuration that the project chooses.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::protected_paths::{ProtectedPath, fold, folded};

const MAX_DIRECTORIES: usize = 50_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PROJECTS: usize = 16;
/// A file changed again this soon can keep the same time on some filesystems.
const TIME_RESOLUTION: Duration = Duration::from_secs(2);

const SCRIPT_EXTENSIONS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "py", "rb", "pl", "js", "mjs", "cjs", "ts", "mts", "cts", "ps1",
    "bat", "cmd", "lua",
];

/// Reads what changed since the last call, so it blocks for longest on the first one.
pub(crate) fn classify(root: &Path, path: &Path) -> Option<ProtectedPath> {
    static PROJECTS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<Project>>>>> =
        LazyLock::new(Default::default);
    let relative = path.strip_prefix(root).ok()?;
    let project = {
        let mut projects = lock(&PROJECTS);
        if projects.len() >= MAX_PROJECTS && !projects.contains_key(root) {
            projects.clear();
        }
        projects.entry(root.to_path_buf()).or_default().clone()
    };
    let mut project = lock(&project);
    project.refresh(root);
    project.findings.classify(path, relative)
}

/// The cache is only ever replaced by complete values, so a panic elsewhere leaves it usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Project {
    directories: HashMap<PathBuf, Cached<Listing>>,
    files: HashMap<PathBuf, Cached<Parsed>>,
    findings: Findings,
}

struct Cached<T> {
    stamp: Option<Stamp>,
    value: Arc<T>,
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    length: u64,
    /// On Unix the inode and when it last changed, which a program cannot set back.
    identity: (u64, i64, i64),
    settled: bool,
}

impl Stamp {
    fn read(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        let modified = metadata.modified().ok();
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
        };
        #[cfg(not(unix))]
        let identity = (0, 0, 0);
        Some(Self {
            settled: modified
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > TIME_RESOLUTION),
            modified,
            length: metadata.len(),
            identity,
        })
    }
}

impl<T: PartialEq> Cached<T> {
    /// Whether the value had to change.
    fn refresh(&mut self, path: &Path, read: impl FnOnce(&Path) -> T) -> bool {
        let stamp = Stamp::read(path);
        if stamp == self.stamp && stamp.as_ref().is_none_or(|stamp| stamp.settled) {
            return false;
        }
        self.stamp = stamp;
        let value = read(path);
        let changed = value != *self.value;
        if changed {
            self.value = Arc::new(value);
        }
        changed
    }
}

fn cached<T: PartialEq>(
    cache: &mut HashMap<PathBuf, Cached<T>>,
    path: &Path,
    read: impl FnOnce(&Path) -> T,
) -> Arc<T> {
    if let Some(cached) = cache.get(path) {
        return cached.value.clone();
    }
    let stamp = Stamp::read(path);
    let value = Arc::new(read(path));
    cache.insert(
        path.to_path_buf(),
        Cached {
            stamp,
            value: value.clone(),
        },
    );
    value
}

#[derive(Default, PartialEq)]
struct Listing {
    directories: Vec<PathBuf>,
    /// Only for the directories of hooks and workflows, where every file counts.
    files: Vec<PathBuf>,
    has_manifest: bool,
}

#[derive(PartialEq)]
enum Parsed {
    Manifest(Option<Box<Manifest>>),
    Source(Vec<Reference>),
    /// Words in a script or workflow that may name another file.
    Words(Vec<String>),
}

#[derive(Default)]
struct Findings {
    /// Relative to the project, with their case folded, like everything here.
    executed_files: HashSet<PathBuf>,
    executed_packages: Vec<PathBuf>,
    packages: HashSet<PathBuf>,
    called_files: HashSet<PathBuf>,
}

impl Findings {
    fn classify(&self, path: &Path, relative: &Path) -> Option<ProtectedPath> {
        let relative = folded(relative);
        if self.executed_files.contains(&relative) || self.is_in_executed_package(&relative) {
            return Some(ProtectedPath::Build);
        }
        (self.called_files.contains(&relative) && may_be_script(path))
            .then_some(ProtectedPath::Automation)
    }

    /// Any Rust file of the package, because a new module there is one edit away from running.
    fn is_in_executed_package(&self, relative: &Path) -> bool {
        if relative
            .extension()
            .is_none_or(|extension| extension != "rs")
        {
            return false;
        }
        let Some(package) = relative
            .ancestors()
            .skip(1)
            .find(|directory| self.packages.contains(*directory))
        else {
            return false;
        };
        self.executed_packages.iter().any(|path| path == package)
            && relative.strip_prefix(package).is_ok_and(|path| {
                !["tests", "benches", "examples"]
                    .iter()
                    .any(|directory| path.starts_with(directory))
            })
    }
}

impl Project {
    fn refresh(&mut self, root: &Path) {
        let mut changed = self.directories.is_empty();
        for (path, directory) in &mut self.directories {
            let every_file = lists_every_file(root, path);
            changed |= directory.refresh(path, |path| list(path, every_file));
        }
        for (path, file) in &mut self.files {
            changed |= match &*file.value {
                Parsed::Manifest(_) => file.refresh(path, read_manifest),
                Parsed::Source(_) => file.refresh(path, read_source),
                Parsed::Words(_) => file.refresh(path, read_words),
            };
        }
        if changed {
            let mut directories = std::mem::take(&mut self.directories);
            let mut files = std::mem::take(&mut self.files);
            let mut scan = Scan {
                root,
                seen_directories: HashSet::new(),
                seen_files: HashSet::new(),
                directories: &mut directories,
                files: &mut files,
                findings: Findings::default(),
            };
            scan.run();
            let Scan {
                seen_directories,
                seen_files,
                findings,
                ..
            } = scan;
            directories.retain(|path, _| seen_directories.contains(path));
            files.retain(|path, _| seen_files.contains(path));
            *self = Self {
                directories,
                files,
                findings,
            };
        }
    }
}

struct Scan<'a> {
    root: &'a Path,
    seen_directories: HashSet<PathBuf>,
    seen_files: HashSet<PathBuf>,
    directories: &'a mut HashMap<PathBuf, Cached<Listing>>,
    files: &'a mut HashMap<PathBuf, Cached<Parsed>>,
    findings: Findings,
}

impl Scan<'_> {
    fn list(&mut self, path: &Path) -> Arc<Listing> {
        self.seen_directories.insert(path.to_path_buf());
        let every_file = lists_every_file(self.root, path);
        cached(self.directories, path, |path| list(path, every_file))
    }

    fn parsed(&mut self, path: &Path, read: fn(&Path) -> Parsed) -> Arc<Parsed> {
        self.seen_files.insert(path.to_path_buf());
        cached(self.files, path, read)
    }

    fn manifest(&mut self, directory: &Path) -> Arc<Parsed> {
        self.parsed(&directory.join("Cargo.toml"), read_manifest)
    }

    fn run(&mut self) {
        let mut pending = std::collections::VecDeque::from([self.root.to_path_buf()]);
        let mut manifests = Vec::new();
        while let Some(directory) = pending.pop_front() {
            if self.seen_directories.len() >= MAX_DIRECTORIES {
                log::warn!(
                    "{} has more than {MAX_DIRECTORIES} folders; build code in the others is found by name only",
                    self.root.display()
                );
                break;
            }
            let listing = self.list(&directory);
            if listing.has_manifest {
                manifests.push(directory);
            }
            pending.extend(listing.directories.iter().cloned());
        }
        self.find_build_code(manifests);
        self.find_called_scripts();
    }

    fn find_build_code(&mut self, mut pending: Vec<PathBuf>) {
        // The workspace may start above the folder that is open.
        pending.extend(self.root.ancestors().skip(1).map(Path::to_path_buf));
        let mut packages = HashMap::new();
        let mut sources = Vec::new();
        let mut executed = Vec::new();
        let mut patches = HashMap::new();
        while let Some(directory) = pending.pop() {
            if packages.contains_key(&directory) {
                continue;
            }
            let parsed = self.manifest(&directory);
            let Parsed::Manifest(Some(manifest)) = &*parsed else {
                continue;
            };
            for (name, path) in &manifest.patches {
                let path = real_path(&directory.join(path));
                patches.insert(name.clone(), path.clone());
                pending.push(path);
            }
            // Finds packages in folders the walk leaves out.
            for path in manifest
                .dependencies
                .iter()
                .chain(&manifest.build_dependencies)
                .chain(manifest.workspace_dependencies.values())
                .filter_map(|dependency| dependency.path.as_ref())
            {
                pending.push(real_path(&directory.join(path)));
            }
            packages.insert(directory, parsed);
        }

        let resolve = |directory: &Path, dependency: &Dependency| -> Option<PathBuf> {
            if let Some(path) = &dependency.path {
                return Some(real_path(&directory.join(path)));
            }
            if dependency.workspace {
                let own = packages.get(directory).and_then(manifest_of);
                let workspace = own
                    .and_then(|manifest| manifest.workspace.as_ref())
                    .map(|path| real_path(&directory.join(path)));
                for ancestor in workspace
                    .iter()
                    .map(PathBuf::as_path)
                    .chain(directory.ancestors())
                {
                    let Some(inherited) = packages
                        .get(ancestor)
                        .and_then(manifest_of)
                        .and_then(|manifest| manifest.workspace_dependencies.get(&dependency.key))
                    else {
                        continue;
                    };
                    return match &inherited.path {
                        Some(path) => Some(real_path(&ancestor.join(path))),
                        None => patches.get(&inherited.package).cloned(),
                    };
                }
            }
            patches.get(&dependency.package).cloned()
        };

        for (directory, parsed) in &packages {
            let Some(manifest) = manifest_of(parsed).filter(|manifest| manifest.is_package) else {
                continue;
            };
            if let Ok(relative) = directory.strip_prefix(self.root) {
                self.findings.packages.insert(folded(relative));
            }
            for script in &manifest.build_scripts {
                sources.push((directory.join(script), directory.clone()));
            }
            if manifest.is_proc_macro {
                executed.push(directory.clone());
            }
            executed.extend(
                manifest
                    .build_dependencies
                    .iter()
                    .filter_map(|dependency| resolve(directory, dependency)),
            );
        }
        // Whatever those are built from runs with them.
        let mut seen = HashSet::new();
        while let Some(directory) = executed.pop() {
            if !seen.insert(directory.clone()) {
                continue;
            }
            let Some(manifest) = packages.get(&directory).and_then(manifest_of) else {
                continue;
            };
            if let Ok(relative) = directory.strip_prefix(self.root) {
                self.findings.executed_packages.push(folded(relative));
            }
            sources.push((directory.join(&manifest.library), directory.clone()));
            executed.extend(
                manifest
                    .dependencies
                    .iter()
                    .filter_map(|dependency| resolve(&directory, dependency)),
            );
        }
        self.follow_sources(sources);
    }

    /// Adds each file and the files it makes part of itself. Ones that do not exist count too,
    /// because an agent could create them.
    fn follow_sources(&mut self, mut pending: Vec<(PathBuf, PathBuf)>) {
        let mut seen = HashSet::new();
        while let Some((path, package)) = pending.pop() {
            let path = normalize(&path);
            if !seen.insert(path.clone()) {
                continue;
            }
            self.add_executed(&path);
            let parsed = self.parsed(&path, read_source);
            let Parsed::Source(references) = &*parsed else {
                continue;
            };
            let directory = path.parent().unwrap_or(&path);
            let own_directory = path.with_extension("");
            for reference in references {
                match reference {
                    // Which of the two applies depends on how this file itself was named, and
                    // protecting one file too many is harmless.
                    Reference::Module { parents, name } => {
                        for base in [directory, &own_directory] {
                            let base = base.join(parents);
                            pending.push((base.join(format!("{name}.rs")), package.clone()));
                            pending.push((base.join(name).join("mod.rs"), package.clone()));
                        }
                    }
                    Reference::ModuleAt { parents, path } => {
                        for base in [directory, &own_directory] {
                            pending.push((base.join(parents).join(path), package.clone()));
                        }
                        pending.push((directory.join(path), package.clone()));
                    }
                    Reference::Include(path) => {
                        pending.push((directory.join(path), package.clone()));
                    }
                    Reference::IncludeFromPackage(path) => {
                        pending.push((package.join(path), package.clone()));
                    }
                }
            }
        }
    }

    fn add_executed(&mut self, path: &Path) {
        for path in [path.to_path_buf(), real_path(path)] {
            if let Ok(relative) = path.strip_prefix(self.root) {
                self.findings.executed_files.insert(folded(relative));
            }
        }
    }

    fn find_called_scripts(&mut self) {
        let mut pending = Vec::new();
        for name in [
            ".pre-commit-config.yaml",
            ".pre-commit-config.yml",
            "lefthook.yml",
            "lefthook.yaml",
            ".gitlab-ci.yml",
        ] {
            pending.push(self.root.join(name));
        }
        let mut directories = AUTOMATION_DIRECTORIES
            .iter()
            .map(|path| self.root.join(path))
            .collect::<Vec<_>>();
        while let Some(directory) = directories.pop() {
            let listing = self.list(&directory);
            pending.extend(listing.files.iter().cloned());
            directories.extend(listing.directories.iter().cloned());
        }
        let mut seen = HashSet::new();
        while let Some(path) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            let parsed = self.parsed(&path, read_words);
            let Parsed::Words(words) = &*parsed else {
                continue;
            };
            let directory = path.parent().unwrap_or(self.root).to_path_buf();
            for word in words {
                for base in [self.root, directory.as_path()] {
                    let called = real_path(&base.join(word));
                    let Ok(relative) = called.strip_prefix(self.root) else {
                        continue;
                    };
                    if self.findings.called_files.insert(folded(relative))
                        && called.is_file()
                        && may_be_script(&called)
                    {
                        pending.push(called);
                    }
                }
            }
        }
    }
}

const AUTOMATION_DIRECTORIES: &[&str] = &[
    ".husky",
    ".githooks",
    ".github/workflows",
    ".github/actions",
];

fn lists_every_file(root: &Path, directory: &Path) -> bool {
    AUTOMATION_DIRECTORIES
        .iter()
        .any(|path| directory.starts_with(root.join(path)))
}

fn list(path: &Path, every_file: bool) -> Listing {
    let mut listing = Listing::default();
    let Ok(entries) = std::fs::read_dir(path) else {
        return listing;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if kind.is_dir() {
            if every_file || !(name.starts_with('.') || matches!(&*name, "node_modules" | "target"))
            {
                listing.directories.push(entry.path());
            }
        } else if name.eq_ignore_ascii_case("cargo.toml") {
            listing.has_manifest = true;
        } else if every_file {
            listing.files.push(entry.path());
        }
    }
    listing.directories.sort();
    listing.files.sort();
    listing
}

fn read(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned())
}

#[derive(PartialEq)]
struct Dependency {
    key: String,
    package: String,
    path: Option<PathBuf>,
    workspace: bool,
}

impl Dependency {
    fn read(key: &str, value: &toml::Value) -> Self {
        let text = |name: &str| value.get(name).and_then(toml::Value::as_str);
        Self {
            key: key.into(),
            package: text("package").unwrap_or(key).into(),
            path: text("path").map(PathBuf::from),
            workspace: value.get("workspace").and_then(toml::Value::as_bool) == Some(true),
        }
    }
}

#[derive(PartialEq)]
struct Manifest {
    is_package: bool,
    is_proc_macro: bool,
    build_scripts: Vec<PathBuf>,
    library: PathBuf,
    workspace: Option<PathBuf>,
    dependencies: Vec<Dependency>,
    build_dependencies: Vec<Dependency>,
    workspace_dependencies: HashMap<String, Dependency>,
    patches: Vec<(String, PathBuf)>,
}

fn manifest_of(parsed: &Arc<Parsed>) -> Option<&Manifest> {
    match &**parsed {
        Parsed::Manifest(manifest) => manifest.as_deref(),
        _ => None,
    }
}

/// Cargo cannot build with a manifest that does not parse, so nothing runs because of one.
fn read_manifest(path: &Path) -> Parsed {
    Parsed::Manifest(
        read(path)
            .and_then(|text| text.parse::<toml::Table>().ok())
            .map(|table| Box::new(Manifest::read(&table))),
    )
}

impl Manifest {
    fn read(table: &toml::Table) -> Self {
        let package = table.get("package").or_else(|| table.get("project"));
        let library = table.get("lib");
        let build = package.and_then(|package| package.get("build"));
        let build_scripts = match build {
            Some(toml::Value::Boolean(false)) => Vec::new(),
            Some(toml::Value::String(path)) => vec![path.into()],
            Some(toml::Value::Array(paths)) => paths
                .iter()
                .filter_map(toml::Value::as_str)
                .map(PathBuf::from)
                .collect(),
            _ => vec!["build.rs".into()],
        };
        let is_true = |name: &str| {
            library
                .and_then(|library| library.get(name))
                .and_then(toml::Value::as_bool)
                == Some(true)
        };
        let has_crate_type = ["crate-type", "crate_type"].iter().any(|name| {
            library
                .and_then(|library| library.get(name))
                .and_then(toml::Value::as_array)
                .is_some_and(|types| types.iter().any(|kind| kind.as_str() == Some("proc-macro")))
        });
        let dependencies = |names: [&str; 2]| {
            let platforms = table
                .get("target")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|platforms| platforms.values())
                .filter_map(toml::Value::as_table);
            std::iter::once(table)
                .chain(platforms)
                .flat_map(|table| names.map(|name| table.get(name)))
                .flatten()
                .filter_map(toml::Value::as_table)
                .flatten()
                .map(|(key, value)| Dependency::read(key, value))
                .collect::<Vec<_>>()
        };
        let mut patches = Vec::new();
        let tables = table
            .get("patch")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|sources| sources.values())
            .chain(table.get("replace"))
            .filter_map(toml::Value::as_table);
        for (key, value) in tables.flatten() {
            // `[replace]` puts the version in the key.
            let key = key.split(':').next().unwrap_or(key);
            let patch = Dependency::read(key, value);
            if let Some(path) = patch.path {
                patches.push((patch.package, path));
            }
        }
        Self {
            is_package: package.is_some(),
            is_proc_macro: is_true("proc-macro") || is_true("proc_macro") || has_crate_type,
            build_scripts,
            library: library
                .and_then(|library| library.get("path"))
                .and_then(toml::Value::as_str)
                .unwrap_or("src/lib.rs")
                .into(),
            workspace: package
                .and_then(|package| package.get("workspace"))
                .and_then(toml::Value::as_str)
                .map(PathBuf::from),
            dependencies: dependencies(["dependencies", "dependencies"]),
            build_dependencies: dependencies(["build-dependencies", "build_dependencies"]),
            workspace_dependencies: table
                .get("workspace")
                .and_then(|workspace| workspace.get("dependencies"))
                .and_then(toml::Value::as_table)
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.clone(), Dependency::read(key, value)))
                .collect(),
            patches,
        }
    }
}

/// How one Rust file makes another part of itself.
#[derive(PartialEq)]
enum Reference {
    /// `parents` are the inline modules around the declaration.
    Module {
        parents: PathBuf,
        name: String,
    },
    ModuleAt {
        parents: PathBuf,
        path: PathBuf,
    },
    Include(PathBuf),
    IncludeFromPackage(PathBuf),
}

/// The compiler cannot read a file that has no valid tokens, so nothing runs from one.
fn read_source(path: &Path) -> Parsed {
    let mut references = Vec::new();
    if let Some(tokens) = read(path).and_then(|text| text.parse::<TokenStream>().ok()) {
        find_references(tokens, Path::new(""), &mut references);
    }
    Parsed::Source(references)
}

fn find_references(tokens: TokenStream, parents: &Path, references: &mut Vec<Reference>) {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    let mut paths = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        let next = tokens.get(index + 1);
        let after = tokens.get(index + 2);
        index += 1;
        match (token, next, after) {
            (TokenTree::Punct(mark), Some(TokenTree::Group(attribute)), _)
                if mark.as_char() == '#' && attribute.delimiter() == Delimiter::Bracket =>
            {
                find_path_attributes(attribute.stream(), &mut paths);
                index += 1;
            }
            (TokenTree::Ident(keyword), Some(TokenTree::Ident(name)), Some(end))
                if *keyword == "mod" =>
            {
                let name = name.to_string();
                let name = name.strip_prefix("r#").unwrap_or(&name).to_string();
                let paths = std::mem::take(&mut paths);
                match end {
                    TokenTree::Group(body) if body.delimiter() == Delimiter::Brace => {
                        for path in &paths {
                            find_references(body.stream(), &parents.join(path), references);
                        }
                        find_references(body.stream(), &parents.join(name), references);
                    }
                    _ => {
                        for path in paths {
                            references.push(Reference::ModuleAt {
                                parents: parents.into(),
                                path: path.into(),
                            });
                        }
                        // A path can depend on a `cfg`, so the usual place still counts.
                        references.push(Reference::Module {
                            parents: parents.into(),
                            name,
                        });
                    }
                }
                index += 2;
            }
            (
                TokenTree::Ident(name),
                Some(TokenTree::Punct(mark)),
                Some(TokenTree::Group(arguments)),
            ) if *name == "include" && mark.as_char() == '!' => {
                let mut literals = Vec::new();
                find_literals(arguments.stream(), &mut literals);
                if literals
                    .first()
                    .is_some_and(|name| name == "CARGO_MANIFEST_DIR")
                {
                    let path = literals.get(1..).unwrap_or_default().concat();
                    references.push(Reference::IncludeFromPackage(
                        path.trim_start_matches('/').into(),
                    ));
                } else if !literals.iter().any(|name| name == "OUT_DIR") {
                    references.push(Reference::Include(literals.concat().into()));
                }
                index += 2;
            }
            (TokenTree::Group(group), _, _) => {
                find_references(group.stream(), parents, references);
                if group.delimiter() == Delimiter::Brace {
                    paths.clear();
                }
            }
            (TokenTree::Punct(mark), _, _) if mark.as_char() == ';' => paths.clear(),
            _ => {}
        }
    }
}

/// The paths in `path = "..."`, also inside `cfg_attr`.
fn find_path_attributes(tokens: TokenStream, paths: &mut Vec<String>) {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    for (index, token) in tokens.iter().enumerate() {
        match (token, tokens.get(index + 1), tokens.get(index + 2)) {
            (TokenTree::Group(group), _, _) => find_path_attributes(group.stream(), paths),
            (TokenTree::Ident(name), Some(TokenTree::Punct(mark)), Some(value))
                if *name == "path" && mark.as_char() == '=' =>
            {
                find_literals(value.clone().into(), paths);
            }
            _ => {}
        }
    }
}

fn find_literals(tokens: TokenStream, literals: &mut Vec<String>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => find_literals(group.stream(), literals),
            TokenTree::Literal(literal) => {
                if let syn::Lit::Str(text) = syn::Lit::new(literal) {
                    literals.push(text.value());
                }
            }
            _ => {}
        }
    }
}

fn read_words(path: &Path) -> Parsed {
    let text = read(path).unwrap_or_default();
    let mut words = text
        .split(|character: char| {
            !(character.is_alphanumeric() || matches!(character, '_' | '.' | '/' | '-' | '$' | '@'))
        })
        .filter_map(|word| {
            // `$ROOT/script/x`, and what is left of `$(dirname "$0")/x`.
            let word = match word.strip_prefix('$') {
                Some(word) => word.split_once('/')?.1,
                None => word,
            };
            let word = word.trim_start_matches("./").trim_start_matches('/');
            word.contains(['/', '.']).then(|| word.to_string())
        })
        .collect::<Vec<_>>();
    words.sort_unstable();
    words.dedup();
    Parsed::Words(words)
}

/// Whether the file is one that a shell or an interpreter runs. A workflow names many others,
/// such as the paths that start it.
fn may_be_script(path: &Path) -> bool {
    let has_extension = path.extension().is_some_and(|extension| {
        SCRIPT_EXTENSIONS.contains(&fold(&extension.to_string_lossy()).as_str())
    });
    has_extension || starts_with_interpreter(path)
}

fn starts_with_interpreter(path: &Path) -> bool {
    use std::io::Read as _;
    // Opening a pipe would wait for its other end.
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let mut start = [0; 3];
    // Rust's inner attributes also start with `#!`.
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start.starts_with(b"#!") && !start.ends_with(b"["))
}

fn real_path(path: &Path) -> PathBuf {
    let path = normalize(path);
    path.canonicalize().unwrap_or(path)
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    normalized
}
