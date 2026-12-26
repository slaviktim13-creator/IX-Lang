// modgraph.rs — module dependency graph for IX-Lang v1.4.0.
//
// Resolves every `import a::b;` of a program (or an `.ixproj` package tree)
// against an ordered list of search roots, builds a DAG, detects cycles and
// emits a deterministic topological build order.  `ixc graph` prints the graph;
// the builder uses the same resolver so imports inside local packages
// (`[dependencies]` of `.ixproj`) are found automatically.
//
// Search order for `import my_lib::net;`
//   1. `<dir of the importing file>/my_lib/net.{ix,ixh,ixg,ixsh}`
//   2. `<dir of the importing file>/my_lib.ix`
//   3. `<project root>/my_lib/net.ix`
//   4. for every `[dependencies]` package: `<pkg root>/my_lib/net.ix` and
//      `<pkg root>/src/my_lib/net.ix`
//   5. bundled standard library `std::*`
//
// Zero external dependencies: plain `std` + the compiler's own lexer-free
// textual import scanner (line based, comment aware).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::project::ProjectManifest;

#[derive(Clone, Debug)]
pub struct DepPackage {
    pub name: String,
    pub root: PathBuf,
    pub version: Option<String>,
    pub manifest: Option<ProjectManifest>,
}

#[derive(Clone, Debug)]
pub struct ModuleNode {
    /// User-facing module name: `std::math3d`, `my_lib::net`, or file stem.
    pub name: String,
    /// Resolved location (`<stdlib>/math3d` for bundled modules).
    pub path: String,
    /// Imports exactly as written in the source.
    pub imports: Vec<String>,
    /// Resolved targets (module names) in declaration order.
    pub resolved: Vec<String>,
    pub is_stdlib: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ModuleGraph {
    pub nodes: BTreeMap<String, ModuleNode>,
    pub order: Vec<String>,
    pub cycles: Vec<Vec<String>>,
    pub roots: Vec<String>,
    pub search_roots: Vec<PathBuf>,
    pub packages: Vec<DepPackage>,
}

impl ModuleGraph {
    pub fn edge_count(&self) -> usize {
        self.nodes.values().map(|n| n.resolved.len()).sum()
    }
}

/// Strip `//` line comments and `/* … */` blocks, keeping string literals intact.
fn strip_comments(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Collect `import …;` module paths from one source file.
pub fn scan_imports(src: &str) -> Vec<String> {
    let text = strip_comments(src);
    let mut out = Vec::new();
    for raw in text.split(';') {
        let stmt = raw.trim();
        if !stmt.starts_with("import") {
            continue;
        }
        let rest = stmt[6..].trim();
        let module: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':' || *c == '.')
            .collect();
        if !module.is_empty() {
            out.push(module);
        }
    }
    out
}

fn candidates_for(module: &str) -> Vec<String> {
    let mut v = Vec::new();
    if module.contains("::") {
        v.push(module.replace("::", "/"));
    } else {
        v.push(module.to_string());
    }
    v
}

fn try_file(base: &Path, stem: &str) -> Option<PathBuf> {
    let p = base.join(stem);
    if p.extension().is_some() {
        return p.exists().then_some(p);
    }
    for ext in ["ix", "ixh", "ixg", "ixsh"] {
        let c = p.with_extension(ext);
        if c.exists() {
            return Some(c);
        }
    }
    None
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve one import from `from_dir` using the search roots.
pub fn resolve_import(
    module: &str,
    from_dir: &Path,
    roots: &[PathBuf],
) -> Option<(String, PathBuf, bool)> {
    if let Some(m) = crate::stdlib::get(module) {
        return Some((module.to_string(), PathBuf::from(format!("<stdlib>/{}", m.name)), true));
    }
    for stem in candidates_for(module) {
        if let Some(p) = try_file(from_dir, &stem) {
            let canon = normalize(&p);
            return Some((module.to_string(), canon, false));
        }
    }
    for r in roots {
        for stem in candidates_for(module) {
            if let Some(p) = try_file(r, &stem) {
                return Some((module.to_string(), normalize(&p), false));
            }
        }
    }
    None
}

/// Build the module graph starting at `entry`.
pub fn build_graph(
    entry: &Path,
    roots: &[PathBuf],
    packages: &[DepPackage],
    verbose: bool,
) -> Result<ModuleGraph, String> {
    let mut g = ModuleGraph {
        search_roots: roots.to_vec(),
        packages: packages.to_vec(),
        ..Default::default()
    };
    let entry_dir = entry
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    // A module is identified by its resolved path; the entry is the first root.
    let entry_key = normalize(entry).to_string_lossy().into_owned();
    let mut queue: Vec<(String, PathBuf, bool)> = vec![(
        entry
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main")
            .to_string(),
        normalize(entry),
        false,
    )];
    let mut seen: HashSet<String> = HashSet::new();
    let mut by_path: HashMap<String, String> = HashMap::new();
    by_path.insert(entry_key, queue[0].0.clone());

    while let Some((name, path, is_std)) = queue.pop() {
        let key = path.to_string_lossy().into_owned();
        if !seen.insert(key.clone()) {
            continue;
        }
        let src = if is_std {
            let m = crate::stdlib::get(&name)
                .ok_or_else(|| format!("missing bundled module `{name}`"))?;
            m.source.to_string()
        } else {
            match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    if verbose {
                        eprintln!("[modgraph] skip `{}`: {e}", path.display());
                    }
                    continue;
                }
            }
        };
        let imports = scan_imports(&src);
        let from_dir = if is_std {
            entry_dir.clone()
        } else {
            path.parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| entry_dir.clone())
        };
        let mut resolved = Vec::new();
        for imp in &imports {
            match resolve_import(imp, &from_dir, roots) {
                Some((mname, mpath, mstd)) => {
                    let mkey = mpath.to_string_lossy().into_owned();
                    let label = matching_label(imp, &mname, packages, roots, mpath.as_path());
                    by_path.insert(mkey.clone(), label.clone());
                    resolved.push(label);
                    if !seen.contains(&mkey) {
                        queue.push((mname, mpath, mstd));
                    }
                }
                None => {
                    if verbose {
                        eprintln!("[modgraph] unresolved import `{imp}` in `{name}`");
                    }
                }
            }
        }
        g.nodes.insert(
            name.clone(),
            ModuleNode {
                name,
                path: key,
                imports,
                resolved,
                is_stdlib: is_std,
            },
        );
    }

    g.roots = g
        .nodes
        .values()
        .filter(|n| {
            !g.nodes
                .values()
                .any(|m| m.resolved.iter().any(|r| r == &n.name))
        })
        .map(|n| n.name.clone())
        .collect();

    // ── topological order (DFS with cycle detection) ──
    let mut color: HashMap<String, u8> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let names: Vec<String> = g.nodes.keys().cloned().collect();
    let mut cycles: Vec<Vec<String>> = Vec::new();
    for n in names {
        if color.get(&n).copied().unwrap_or(0) == 0 {
            dfs(n, &g, &mut color, &mut stack, &mut order, &mut cycles);
        }
    }
    g.order = order;
    g.cycles = cycles;
    Ok(g)
}

fn matching_label(
    written: &str,
    resolved_name: &str,
    packages: &[DepPackage],
    _roots: &[PathBuf],
    path: &Path,
) -> String {
    if !written.contains("::") {
        return written.to_string();
    }
    // Prefer a package-relative label when the file lives inside a dependency.
    for p in packages {
        if path.starts_with(&p.root) {
            let rel = path.strip_prefix(&p.root).unwrap_or(path);
            let rel = rel.with_extension("");
            let rel_s: String = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("::");
            if rel_s.ends_with(resolved_name) {
                return rel_s;
            }
        }
    }
    resolved_name.to_string()
}

fn dfs(
    node: String,
    g: &ModuleGraph,
    color: &mut HashMap<String, u8>,
    stack: &mut Vec<String>,
    order: &mut Vec<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    color.insert(node.clone(), 1);
    stack.push(node.clone());
    if let Some(n) = g.nodes.get(&node) {
        for dep in &n.resolved {
            match color.get(dep).copied().unwrap_or(0) {
                0 => dfs(dep.clone(), g, color, stack, order, cycles),
                1 => {
                    // back edge -> cycle
                    if let Some(pos) = stack.iter().position(|x| x == dep) {
                        let mut cyc: Vec<String> = stack[pos..].to_vec();
                        cyc.push(dep.clone());
                        if !cycles.iter().any(|c| c.len() == cyc.len() && c[0] == cyc[0]) {
                            cycles.push(cyc);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    stack.pop();
    color.insert(node.clone(), 2);
    order.push(node);
}

/// Pretty report used by `ixc graph`.
pub fn render(g: &ModuleGraph) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "module graph: {} modules, {} edges\n",
        g.nodes.len(),
        g.edge_count()
    ));
    if !g.search_roots.is_empty() {
        out.push_str("search roots:\n");
        for r in &g.search_roots {
            out.push_str(&format!("  {}\n", r.display()));
        }
    }
    if !g.packages.is_empty() {
        out.push_str("packages:\n");
        for p in &g.packages {
            out.push_str(&format!(
                "  {} v{} @ {}\n",
                p.name,
                p.version.as_deref().unwrap_or("?"),
                p.root.display()
            ));
        }
    }
    out.push_str("modules:\n");
    for (name, n) in &g.nodes {
        out.push_str(&format!(
            "  {}{}  ({}){}\n",
            if n.is_stdlib { "[std] " } else { "" },
            name,
            n.path,
            if n.resolved.is_empty() { "  [leaf]" } else { "" }
        ));
        for dep in &n.resolved {
            out.push_str(&format!("      -> {dep}\n"));
        }
    }
    if !g.cycles.is_empty() {
        out.push_str("cycles:\n");
        for c in &g.cycles {
            out.push_str(&format!("  {}\n", c.join(" -> ")));
        }
    }
    out.push_str("build order:\n  ");
    out.push_str(&g.order.join("\n  "));
    out.push('\n');
    out
}
