//! Works out a workspace's SonarQube identity (key, name) and build system from
//! every place a project can declare it, so local scans and the MCP server use the
//! same key as CI.
use quick_xml::events::Event;
use regex_lite::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf, absolute};

/// Build systems, which decide how a project is scanned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Build {
    /// sonar-scanner CLI (JS/TS, Python, Go, PHP, shell, ...).
    #[default]
    Cli,
    /// sonar-maven-plugin (needs compiled classes).
    Maven,
    /// The sonarqube gradle plugin.
    Gradle,
    /// dotnet-sonarscanner begin/build/end.
    Dotnet,
}

impl Build {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Maven => "maven",
            Self::Gradle => "gradle",
            Self::Dotnet => "dotnet",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Cli, Self::Maven, Self::Gradle, Self::Dotnet]
            .into_iter()
            .find(|b| b.name() == name)
    }
}

type Props = BTreeMap<String, String>;

/// A detected SonarQube project.
#[derive(Clone, Debug, Default)]
pub struct Project {
    /// Where the scan runs.
    pub root: PathBuf,
    /// sonar.projectKey
    pub key: String,
    /// sonar.projectName
    pub name: String,
    /// The human-readable origin of `key`.
    pub key_source: String,
    pub name_source: String,
    pub build: Build,
    /// sonar-project.properties, if present.
    pub props_file: Option<PathBuf>,
    /// Extra sonar.* properties found (sources, exclusions, ...).
    pub props: Props,
}

/// Explicit declarations beat build-tool defaults, which beat the dir name.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    SonarProps,
    SonarcloudProps,
    BuildExplicit,
    Pyproject,
    DotnetExplicit,
    Ci,
    BuildDefault,
    /// package.json's name when package.json is tooling in another language's repo.
    ToolingPackage,
    DirName,
}

/// One possible key/name with its origin; the lowest rank wins.
struct Candidate {
    rank: Rank,
    key: String,
    name: String,
    source: String,
    props: Props,
}

impl Candidate {
    fn new(rank: Rank, source: impl Into<String>) -> Self {
        Self {
            rank,
            key: String::new(),
            name: String::new(),
            source: source.into(),
            props: Props::new(),
        }
    }

    /// A project named `name`, with the key made from it.
    fn named(rank: Rank, name: &str, source: impl Into<String>) -> Self {
        Self {
            key: sanitize_key(name),
            name: name.into(),
            ..Self::new(rank, source)
        }
    }

    /// Takes in one declared property.
    fn declare(&mut self, name: &str, value: &str) {
        match name {
            "sonar.projectKey" => self.key = value.into(),
            "sonar.projectName" => self.name = value.into(),
            _ if name.starts_with("sonar.") => drop(self.props.insert(name.into(), value.into())),
            _ => {}
        }
    }
}

/// These identify a project root; the topmost one under the git root wins.
const STRONG_MARKERS: [&str; 7] = [
    "sonar-project.properties",
    ".sonarcloud.properties",
    "pom.xml",
    "settings.gradle",
    "settings.gradle.kts",
    "build.gradle",
    "build.gradle.kts",
];
const WEAK_MARKERS: [&str; 5] = [
    "package.json",
    "pyproject.toml",
    "go.mod",
    "composer.json",
    "Cargo.toml",
];

/// The project root for `dir`: the topmost dir between dir and its git root
/// holding a strong marker (so a Maven/Gradle module resolves to its parent
/// build), else the nearest dir with any project file, else the git root, else
/// dir itself. A git repository of the home folder (dotfiles), or around it, is
/// not the project of what lies in it.
pub fn find_root(dir: &Path) -> PathBuf {
    find_root_below(dir, home().as_deref())
}

fn find_root_below(dir: &Path, home: Option<&Path>) -> PathBuf {
    let dir = clean(dir);
    let git_root = dir.ancestors().find(|d| d.join(".git").exists());
    // From a folder in home, by its name or where a link leads, the search ends below
    // home, even in a repository around it.
    let inside = |home: &Path| dir.starts_with(clean(home)) || real(&dir).starts_with(real(home));
    let home = home.filter(|home| inside(home));
    let ends = |d: &Path| {
        let holds = |home: &Path| clean(home).starts_with(d) || real(home).starts_with(real(d));
        home.is_some_and(holds) && !is_set_up(d)
    };
    let chain: Vec<&Path> = match git_root {
        Some(root) => dir
            .ancestors()
            .take_while(|d| d.starts_with(root) && !ends(d))
            .collect(),
        None => vec![&dir], // outside git: don't wander up into unrelated dirs
    };
    let has = |d: &Path, markers: &[&str]| markers.iter().any(|m| d.join(m).exists());
    let strong = chain.iter().rev().find(|d| has(d, &STRONG_MARKERS));
    let weak = || chain.iter().find(|d| has(d, &WEAK_MARKERS) || is_dotnet(d));
    let git_root = git_root.filter(|root| chain.last() == Some(root));
    strong.or_else(weak).copied().or(git_root).unwrap_or(&dir).into()
}

/// Whether a folder is only where a program happened to start, and no project: the
/// home folder, one that contains it (unless it is a repository or a build, as
/// when a sandbox puts HOME inside the checkout) or the root of a disk. One set up
/// as a project always is one. A client that runs one process for every project
/// names such a folder for all of them.
pub fn is_nobodys(root: &Path) -> bool {
    is_nobodys_at(root, home().as_deref())
}

/// The home folder, from the system when HOME is not set.
fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| !home.as_os_str().is_empty())
}

fn is_nobodys_at(root: &Path, home: Option<&Path>) -> bool {
    let project = || root.join(".git").exists() || STRONG_MARKERS.iter().any(|m| root.join(m).exists());
    let around_home = home.map(real).is_some_and(|home| {
        let root = real(root);
        home == root || home.starts_with(&root) && !project()
    });
    (around_home || root.parent().is_none()) && !is_set_up(root)
}

/// Whether someone made this folder a SonarQube project by hand.
fn is_set_up(dir: &Path) -> bool {
    ["sonar-project.properties", ".sonarless.env"]
        .iter()
        .any(|f| dir.join(f).exists())
}

fn real(path: &Path) -> PathBuf {
    crate::files::real_path(path).unwrap_or_else(|_| clean(path))
}

/// The absolute path without `.` and `..` (Go's filepath.Abs).
pub fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in absolute(p).unwrap_or_else(|_| p.into()).components() {
        match c {
            std::path::Component::ParentDir => drop(out.pop()),
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Inspects `root` (use `find_root` first) and returns its project identity.
pub fn detect(root: &Path) -> Project {
    let root = clean(root);
    let mut p = Project {
        build: detect_build(&root),
        ..Project::default()
    };
    let mut found = vec![];
    if let Some(c) = from_properties(&root, "sonar-project.properties", Rank::SonarProps) {
        found.push(c);
        p.props_file = Some(root.join("sonar-project.properties"));
    }
    found.extend(from_properties(&root, ".sonarcloud.properties", Rank::SonarcloudProps));
    found.extend(from_maven(&root));
    found.extend(from_gradle(&root));
    found.extend(from_pyproject(&root));
    found.extend(from_dotnet(&root));
    found.extend(from_ci(&root));
    let languages = from_language_manifests(&root);
    let (package, tooling) = from_package_json(&root, &languages);
    found.extend(package);
    for mut l in languages {
        if tooling {
            l.candidate.source += "; package.json is tooling";
        }
        found.push(l.candidate);
    }
    found.push(Candidate::named(Rank::DirName, &base_name(&root), "directory name"));

    found.sort_by_key(|c| c.rank);
    for c in found {
        if p.key.is_empty() && !c.key.is_empty() {
            (p.key, p.key_source) = (c.key, c.source.clone());
        }
        if p.name.is_empty() && !c.name.is_empty() {
            (p.name, p.name_source) = (c.name, c.source);
        }
        for (k, v) in c.props {
            p.props.entry(k).or_insert(v);
        }
    }
    if p.name.is_empty() {
        (p.name, p.name_source) = (p.key.clone(), p.key_source.clone());
    }
    p.root = root;
    p
}

fn base_name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
}

fn read(path: PathBuf) -> Option<String> {
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into())
}

/// The files of `dir` with one of these extensions, sorted.
fn with_extension(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    out.retain(|p| p.extension().is_some_and(|e| extensions.iter().any(|want| e == *want)));
    out.sort();
    out
}

fn is_dotnet(dir: &Path) -> bool {
    !with_extension(dir, &["sln", "csproj"]).is_empty()
}

fn detect_build(root: &Path) -> Build {
    if root.join("pom.xml").exists() {
        return Build::Maven;
    }
    if [
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ]
    .iter()
    .any(|f| root.join(f).exists())
    {
        return Build::Gradle;
    }
    if is_dotnet(root) { Build::Dotnet } else { Build::Cli }
}

// --- sonar-project.properties / .sonarcloud.properties ---

fn from_properties(root: &Path, file: &str, rank: Rank) -> Option<Candidate> {
    let mut c = Candidate::new(rank, file);
    for (k, v) in read_properties(&root.join(file))? {
        c.declare(&k, &v);
    }
    Some(c)
}

/// Parses a Java .properties file (key=value or key: value, # and ! comments,
/// backslash line continuations).
fn read_properties(path: &Path) -> Option<Props> {
    let text = read(path.into())?;
    let mut lines = text.lines().map(str::trim);
    let mut out = Props::new();
    while let Some(first) = lines.next() {
        let mut line = first.to_owned();
        while line.ends_with('\\') {
            let Some(next) = lines.next() else { break };
            line.pop();
            line += next;
        }
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        if let Some((k, v)) = line.split_once(['=', ':']) {
            out.insert(k.trim().into(), v.trim().into());
        }
    }
    Some(out)
}

// --- Maven ---

/// The texts of a pom's elements, by path below <project> ("parent/groupId").
fn pom_values(text: &str) -> Option<Vec<(String, String)>> {
    let mut reader = quick_xml::Reader::from_str(text);
    let (mut path, mut out) = (Vec::<String>::new(), vec![]);
    let mut value = String::new();
    loop {
        match reader.read_event().ok()? {
            // The Go version read only UTF-8 and named the project after its folder
            // otherwise: a key found now would start a second project, without the
            // history of the first.
            Event::Decl(d)
                if d.encoding()
                    .is_some_and(|e| !e.is_ok_and(|e| e.eq_ignore_ascii_case("utf-8"))) =>
            {
                return None;
            }
            Event::Start(e) => {
                path.push(e.local_name().as_ref().to_owned());
                value.clear();
            }
            Event::Text(t) => value += &t,
            Event::GeneralRef(r) => {
                value += quick_xml::escape::resolve_predefined_entity(&r).unwrap_or_default();
            }
            Event::CData(t) => value += &t,
            Event::End(_) => {
                if path.len() > 1 {
                    out.push((path[1..].join("/"), value.trim().into()));
                }
                path.pop();
                value.clear();
            }
            Event::Eof => return path.is_empty().then_some(out),
            _ => {}
        }
    }
}

fn from_maven(root: &Path) -> Vec<Candidate> {
    let Some(values) = read(root.join("pom.xml")).and_then(|t| pom_values(&t)) else {
        return vec![];
    };
    let get = |path: &str| values.iter().find(|(p, _)| p == path).map_or("", |(_, v)| v.as_str());
    let mut explicit = Candidate::new(Rank::BuildExplicit, "pom.xml <properties>");
    for (path, value) in &values {
        if let Some(name) = path.strip_prefix("properties/") {
            explicit.declare(name, value);
        }
    }
    if explicit.key.contains("${") {
        explicit.key.clear(); // a property reference; fall back to the plugin's default
    }
    let mut out = vec![explicit];
    let artifact = get("artifactId");
    if !artifact.is_empty() {
        let group = if get("groupId").is_empty() {
            get("parent/groupId")
        } else {
            get("groupId")
        };
        let mut c = Candidate::new(Rank::BuildDefault, "pom.xml groupId:artifactId");
        // sonar-maven-plugin's default
        c.key = if group.is_empty() {
            artifact.into()
        } else {
            format!("{group}:{artifact}")
        };
        let name = get("name");
        c.name = if name.is_empty() || name.contains("${") {
            artifact.into()
        } else {
            name.into()
        };
        out.push(c);
    }
    out
}

// --- Gradle ---

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

fn first_match(pattern: &str, text: &str) -> Option<String> {
    regex(pattern).captures(text)?.get(1).map(|m| m.as_str().into())
}

fn from_gradle(root: &Path) -> Vec<Candidate> {
    let read_all = |files: [&str; 2]| files.iter().filter_map(|f| read(root.join(f))).collect::<Vec<_>>();
    let builds = read_all(["build.gradle", "build.gradle.kts"]);
    let settings = read_all(["settings.gradle", "settings.gradle.kts"]);
    let gradle_properties = read_properties(&root.join("gradle.properties"));
    if builds.is_empty() && settings.is_empty() && gradle_properties.is_none() {
        return vec![];
    }
    let gradle_properties = gradle_properties.unwrap_or_default();
    let mut explicit = Candidate::new(Rank::BuildExplicit, "gradle sonar { properties }");
    for build in &builds {
        // property("sonar.projectKey", "x") / property "sonar.projectKey", "x" /
        // properties["sonar.projectKey"] = "x"
        for pattern in [
            r#"property\s*\(?\s*["'](sonar\.[A-Za-z.]+)["']\s*,\s*["']([^"'$]+)["']"#,
            r#"properties\s*\[\s*["'](sonar\.[A-Za-z.]+)["']\s*\]\s*=\s*["']([^"'$]+)["']"#,
        ] {
            for m in regex(pattern).captures_iter(build) {
                explicit.declare(&m[1], &m[2]);
            }
        }
    }
    for (k, v) in &gradle_properties {
        // systemProp.sonar.x=... or sonar.x=... in gradle.properties
        match k.strip_prefix("systemProp.").unwrap_or(k) {
            "sonar.projectKey" if explicit.key.is_empty() => {
                explicit.key = v.clone();
                explicit.source = "gradle.properties".into();
            }
            "sonar.projectName" if explicit.name.is_empty() => explicit.name = v.clone(),
            _ => {}
        }
    }
    let last = |pattern: &str, texts: &[String]| texts.iter().filter_map(|t| first_match(pattern, t)).next_back();
    let name =
        last(r#"(?m)^\s*rootProject\.name\s*=\s*["']([^"']+)["']"#, &settings).unwrap_or_else(|| base_name(root));
    let group = last(r#"(?m)^\s*group\s*=?\s*["']([^"']+)["']"#, &builds);
    let group = group
        .or_else(|| gradle_properties.get("group").cloned())
        .unwrap_or_default();
    let mut default = Candidate::new(Rank::BuildDefault, "gradle group:rootProject.name");
    default.key = if group.is_empty() {
        name.clone()
    } else {
        format!("{group}:{name}")
    }; // the plugin's default
    default.name = name;
    vec![explicit, default]
}

// --- pyproject.toml [tool.sonar] ---

fn from_pyproject(root: &Path) -> Option<Candidate> {
    let text = read(root.join("pyproject.toml"))?;
    let mut c = Candidate::new(Rank::Pyproject, "pyproject.toml [tool.sonar]");
    for (k, v) in section(&text, "tool.sonar") {
        let k = k.trim_matches(['"', '\'']);
        c.declare(&format!("sonar.{}", k.strip_prefix("sonar.").unwrap_or(k)), v);
    }
    (!c.key.is_empty() || !c.name.is_empty() || !c.props.is_empty()).then_some(c)
}

/// The `key = value` lines of [name] in a TOML or setup.cfg file, unquoted:
/// enough for plain strings, not a TOML parser.
fn section<'a>(text: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let (header, mut inside, mut out) = (format!("[{name}]"), false, vec![]);
    for s in text.lines().map(str::trim) {
        if s.starts_with('[') {
            inside = s == header;
        } else if inside && !s.starts_with(['#', ';']) {
            out.extend(
                s.split_once('=')
                    .map(|(k, v)| (k.trim(), v.trim().trim_matches(['"', '\'']))),
            );
        }
    }
    out
}

// --- .NET ---

fn from_dotnet(root: &Path) -> Vec<Candidate> {
    let mut explicit = Candidate::new(Rank::DotnetExplicit, "Directory.Build.props");
    for file in ["SonarQube.Analysis.xml", "Directory.Build.props"] {
        let Some(text) = read(root.join(file)) else { continue };
        for pattern in [
            r#"<Property\s+Name="(sonar\.[A-Za-z.]+)"\s*>([^<$]+)</Property>"#,
            r#"<SonarQubeSetting\s+Include="(sonar\.[A-Za-z.]+)"\s*>\s*<Value>([^<$]+)</Value>"#,
        ] {
            for m in regex(pattern).captures_iter(&text) {
                match &m[1] {
                    "sonar.projectKey" => {
                        explicit.key = m[2].trim().into();
                        explicit.source = file.into();
                    }
                    "sonar.projectName" => explicit.name = m[2].trim().into(),
                    _ => {}
                }
            }
        }
    }
    let mut out = vec![];
    if !explicit.key.is_empty() || !explicit.name.is_empty() {
        out.push(explicit);
    }
    let first = |ext| with_extension(root, &[ext]).into_iter().next();
    if let Some(file) = first("sln").or_else(|| first("csproj")) {
        let name = file.file_stem().unwrap_or_default().to_string_lossy();
        out.push(Candidate::named(Rank::BuildDefault, &name, base_name(&file)));
    }
    out
}

// --- CI pipelines ---

const CI_KEY_PATTERNS: [&str; 4] = [
    r#"-Dsonar\.projectKey=["']?([A-Za-z0-9_.:\-]+)"#,
    r#"(?m)\bsonar\.projectKey\s*[=:]\s*["']?([A-Za-z0-9_.:\-]+)"#,
    r#"(?m)^\s*(?:SONAR_PROJECT_KEY|SONAR_PROJECTKEY|projectKey)\s*:\s*["']?([A-Za-z0-9_.:\-]+)["']?\s*$"#,
    r#"/k:["']?([A-Za-z0-9_.:\-]+)"#, // dotnet-sonarscanner begin /k:KEY
];

fn from_ci(root: &Path) -> Option<Candidate> {
    let single = [
        ".gitlab-ci.yml",
        "Jenkinsfile",
        "azure-pipelines.yml",
        "bitbucket-pipelines.yml",
        ".circleci/config.yml",
    ];
    let mut files: Vec<PathBuf> = single.iter().map(|f| root.join(f)).collect();
    for ext in ["yml", "yaml"] {
        files.extend(with_extension(&root.join(".github/workflows"), &[ext]));
    }
    files.into_iter().find_map(|f| {
        let text = read(f.clone())?;
        let key = CI_KEY_PATTERNS.iter().find_map(|p| first_match(p, &text))?;
        let rel = f.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        Some(Candidate {
            key,
            ..Candidate::new(Rank::Ci, format!("{rel} (CI)"))
        })
    })
}

// --- other languages' manifests (scanned with the CLI scanner) ---

/// A build-default name from a non-JS manifest, with the source extension of its
/// language (to weigh it against package.json).
struct Language {
    candidate: Candidate,
    extension: &'static str,
}

/// The project name of go.mod, Cargo.toml, pyproject.toml / setup.cfg and
/// composer.json, in that order.
fn from_language_manifests(root: &Path) -> Vec<Language> {
    let mut out = vec![];
    let mut add = |name: &str, source: &str, extension| {
        if !name.is_empty() {
            out.push(Language {
                candidate: Candidate::named(Rank::BuildDefault, name, source),
                extension,
            });
        }
    };
    let value = |file: &str, name: &str| {
        let text = read(root.join(file))?;
        section(&text, name)
            .into_iter()
            .find(|(k, v)| *k == "name" && !v.is_empty())
            .map(|(_, v)| v.to_owned())
    };
    let module = read(root.join("go.mod"));
    if let Some(m) = module.and_then(|t| first_match(r#"(?m)^\s*module\s+"?([^\s"/]+(?:/[^\s"/]+)*)"?"#, &t)) {
        let mut parts = m.rsplit('/');
        let last = parts.next().unwrap_or_default();
        let major = last
            .strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let name = if major { parts.next().unwrap_or(last) } else { last }; // example.com/x/v2 -> x
        add(name, "go.mod module", "go");
    }
    add(
        &value("Cargo.toml", "package").unwrap_or_default(),
        "Cargo.toml [package] name",
        "rs",
    );
    for (file, name, source) in [
        ("pyproject.toml", "project", "pyproject.toml [project] name"),
        ("pyproject.toml", "tool.poetry", "pyproject.toml [tool.poetry] name"),
        ("setup.cfg", "metadata", "setup.cfg [metadata] name"),
    ] {
        if let Some(n) = value(file, name) {
            add(&n, source, "py");
            break;
        }
    }
    let composer = read(root.join("composer.json")).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    add(
        composer.as_ref().and_then(|c| c["name"].as_str()).unwrap_or_default(),
        "composer.json name",
        "php",
    );
    out
}

// --- package.json ---

/// package.json's candidates and whether package.json is tooling: another
/// language's manifest names the project, package.json declares no entry point
/// (main, module, exports, bin, browser, types), and JS/TS sources don't outnumber
/// that language's. A tooling package.json's name ranks below the other
/// manifest's; its "sonar" block always counts.
fn from_package_json(root: &Path, languages: &[Language]) -> (Vec<Candidate>, bool) {
    let package = read(root.join("package.json")).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    // Any other shape made the Go version pass over the file: a key found now would
    // start a second project, without the history of the first.
    let string = |v: &Value| v.is_string() || v.is_null();
    let as_go_read_it = |p: &Value| {
        let sonar = &p["sonar"];
        let settings = sonar.is_null() || sonar.as_object().is_some_and(|s| s.values().all(string));
        p.is_object() && string(&p["name"]) && settings
    };
    let Some(package) = package.filter(as_go_read_it) else {
        return (vec![], false);
    };
    let mut out = vec![];
    // Not a standard field, but honored if present.
    if let Some(key) = package["sonar"]["projectKey"].as_str().filter(|k| !k.is_empty()) {
        let mut c = Candidate::new(Rank::BuildExplicit, "package.json \"sonar\"");
        c.key = key.into();
        c.name = package["sonar"]["projectName"].as_str().unwrap_or_default().into();
        out.push(c);
    }
    let entry_point = ["main", "module", "exports", "bin", "browser", "types"]
        .iter()
        .any(|k| package.get(k).is_some());
    let tooling = !languages.is_empty() && !entry_point && {
        let extensions: Vec<_> = languages.iter().map(|l| l.extension).collect();
        let (js, other) = count_sources(root, &extensions);
        js <= other
    };
    if let Some(name) = package["name"].as_str().filter(|n| !n.is_empty()) {
        let rank = if tooling {
            Rank::ToolingPackage
        } else {
            Rank::BuildDefault
        };
        out.push(Candidate::named(rank, name, "package.json name"));
    }
    (out, tooling)
}

const JS_EXTENSIONS: [&str; 10] = ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "vue", "svelte"];

/// Counts the JS/TS files under `root` and those with one of `others`, skipping
/// hidden dirs, dependencies, build output and virtualenvs.
fn count_sources(root: &Path, others: &[&str]) -> (usize, usize) {
    const SKIP: [&str; 9] = [
        "node_modules",
        "vendor",
        "dist",
        "build",
        "target",
        "out",
        "coverage",
        "__pycache__",
        "venv",
    ];
    // Bounds the walk on huge trees; the ratio is settled long before.
    const MAX_COUNTED: usize = 20_000;
    let (mut js, mut other, mut seen) = (0, 0, 0);
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if !name.starts_with('.') && !SKIP.contains(&name.as_str()) {
                    dirs.push(entry.path());
                }
                continue;
            }
            seen += 1;
            if seen > MAX_COUNTED {
                return (js, other);
            }
            let extension = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
            js += usize::from(JS_EXTENSIONS.contains(&extension.as_str()));
            other += usize::from(others.contains(&extension.as_str()));
        }
    }
    (js, other)
}

/// Maps a name to SonarQube's allowed key charset ([A-Za-z0-9_.:-]):
/// "@scope/pkg" -> "scope:pkg".
fn sanitize_key(s: &str) -> String {
    let safe = |c: char| match c {
        '/' => ':',
        c if c.is_ascii_alphanumeric() || "_.:-".contains(c) => c,
        _ => '_',
    };
    s.strip_prefix('@').unwrap_or(s).chars().map(safe).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pom_in_another_encoding_keeps_the_key_the_go_version_gave() {
        let read = |encoding: &str| {
            let pom = format!("<?xml version=\"1.0\"{encoding}?><project><groupId>g</groupId></project>");
            super::pom_values(&pom).is_some()
        };
        assert!(read("") && read(" encoding=\"utf-8\""));
        assert!(!read(" encoding=\"ISO-8859-1\""));
    }

    #[test]
    fn a_package_json_the_go_version_passed_over_names_no_project() {
        let dir = tempfile::tempdir().unwrap();
        let key = |json: &str| {
            std::fs::write(dir.path().join("package.json"), json).unwrap();
            super::from_package_json(dir.path(), &[])
                .0
                .first()
                .map(|c| c.key.clone())
        };
        assert_eq!(key(r#"{"name":"a","sonar":{"projectKey":"k","x":null}}"#).unwrap(), "k");
        assert_eq!(key(r#"{"name":"a","sonar":{"exclusions":["dist"]}}"#), None);
        assert_eq!(key(r#"{"name":5}"#), None);
    }

    #[test]
    fn the_home_folder_is_no_project_unless_set_up_as_one() {
        let home = tempfile::tempdir().unwrap();
        let (at, app) = (home.path(), home.path().join("app"));
        std::fs::create_dir(&app).unwrap();
        assert!(super::is_nobodys_at(at, Some(at)) && super::is_nobodys_at(&at.join("app/.."), Some(at)));
        assert!(super::is_nobodys_at(at.ancestors().last().unwrap(), Some(at)));
        assert!(super::is_nobodys_at(at.parent().unwrap(), Some(at)));
        assert!(!super::is_nobodys_at(&app, Some(at)) && !super::is_nobodys_at(&app, None));
        std::fs::write(at.join("sonar-project.properties"), "").unwrap();
        assert!(!super::is_nobodys_at(at, Some(at)));
    }

    #[test]
    fn a_repository_of_the_home_folder_is_not_the_project_of_what_lies_in_it() {
        let around = tempfile::tempdir().unwrap();
        let around = crate::files::real_path(around.path()).unwrap();
        let home = around.join("me");
        let dir = |path: &str| {
            let dir = home.join(path);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };
        let (scripts, deep, app) = (dir("scripts"), dir("app/src/x"), dir("app"));
        std::fs::write(app.join("package.json"), "{}").unwrap();
        let root = |dir: &std::path::Path| super::find_root_below(dir, Some(&home));
        for repository in [&around, &home] {
            std::fs::create_dir(repository.join(".git")).unwrap();
            assert_eq!(
                (root(&scripts), root(&deep), root(&home)),
                (scripts.clone(), app.clone(), home.clone())
            );
        }
        std::fs::create_dir(app.join("src").join(".git")).unwrap();
        assert_eq!(root(&deep), app.join("src"));
        std::fs::write(home.join("sonar-project.properties"), "").unwrap();
        assert_eq!(root(&scripts), home, "set up as a project");
    }

    #[test]
    fn a_home_inside_a_checkout_leaves_the_checkout_a_project() {
        let checkout = tempfile::tempdir().unwrap();
        let checkout = crate::files::real_path(checkout.path()).unwrap();
        let (home, module) = (checkout.join(".home"), checkout.join("module"));
        for dir in [&home, &module, &checkout.join(".git")] {
            std::fs::create_dir(dir).unwrap();
        }
        for pom in [&checkout, &module] {
            std::fs::write(pom.join("pom.xml"), "<project/>").unwrap();
        }
        assert_eq!(super::find_root_below(&module, Some(&home)), checkout);
        assert!(!super::is_nobodys_at(&checkout, Some(&home)));
        assert_eq!(super::find_root_below(&home, Some(&home)), home);
        assert!(super::is_nobodys_at(&home, Some(&home)));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_work_folder_is_not_part_of_a_repository_in_home() {
        let disk = tempfile::tempdir().unwrap();
        let (home, code) = (disk.path().join("me"), disk.path().join("data/code"));
        for dir in [&home.join(".git"), &code.join("scripts")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink(&code, home.join("code")).unwrap();
        let scripts = home.join("code/scripts");
        assert_eq!(super::find_root_below(&scripts, Some(&home)), scripts);
    }
}
