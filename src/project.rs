// project.rs — TOML/INI manifest parser for IX-Lang `.ixproj` multi-file projects.
// Supports [project], [sources], [shaders], [build], and [simd] sections.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::SimdMode;

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ProjectManifest {
    pub root_dir: PathBuf,
    pub name: String,
    pub version: String,
    pub entry: PathBuf,
    pub headers: Vec<PathBuf>,
    pub sources: Vec<PathBuf>,
    pub shaders: Vec<PathBuf>,
    pub shader_targets: Vec<String>,
    pub hlsl_model: String,
    pub split_stages: bool,
    pub target: String,      // "native" | "linux-x64" | "windows-x64"
    pub build_type: String,  // "exe" | "dll" | "lib"
    pub opt_level: String,   // "-O0" | "-O2" | "-O3"
    pub output_dir: PathBuf,
    pub simd_mode: SimdMode,
    pub fast_math: Option<bool>,
    pub no_bounds_checks: Option<bool>,
    pub win_gui: bool,
    pub win_host: Option<String>,
    pub prebuild_scripts: Vec<PathBuf>,
    pub postbuild_scripts: Vec<PathBuf>,
    pub scripts_silent: bool,
    /// `[dependencies]` entries: (name, path relative to the project root, version).
    pub dependencies: Vec<(String, String, Option<String>)>,
    /// Package search roots contributed by dependencies (their root and `src/`).
    pub dep_roots: Vec<std::path::PathBuf>,
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        let c = bytes[i];
        if c == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_str = !in_str;
        } else if !in_str && (c == b'#' || c == b';') {
            return &line[..i];
        }
    }
    line
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn parse_list(val: &str) -> Vec<String> {
    let t = val.trim();
    let inner = if t.starts_with('[') && t.ends_with(']') {
        &t[1..t.len() - 1]
    } else {
        t
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    for ch in inner.chars() {
        if ch == '"' || ch == '\'' {
            in_str = !in_str;
            cur.push(ch);
        } else if ch == ',' && !in_str {
            let u = unquote(&cur);
            if !u.is_empty() {
                out.push(u);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let u = unquote(&cur);
    if !u.is_empty() {
        out.push(u);
    }
    out
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Semver-ish matcher: `1.2.3`, `^1.2`, `~1.2`, `>=1.0`, `1.x`.
fn version_satisfies(req: &str, actual: &str) -> bool {
    let req = req.trim();
    let num = |s: &str| -> Vec<u32> {
        s.trim_start_matches(|c: char| !c.is_ascii_digit())
            .split('.')
            .filter_map(|p| p.parse::<u32>().ok())
            .collect()
    };
    let a = num(actual);
    if req.starts_with(">=") {
        let r = num(&req[2..]);
        for (i, want) in r.iter().enumerate() {
            match a.get(i) {
                Some(have) if have != want => return have > want,
                Some(_) => {}
                None => return false,
            }
        }
        return true;
    }
    let core = req.trim_start_matches(['^', '~']);
    let r = num(core);
    if r.is_empty() {
        return true;
    }
    // `^`/`~`/`x` treat the omitted components as wildcards; a bare exact
    // version requires an exact match of the components given.
    let wildcard = req.starts_with('^') || req.starts_with('~') || core.contains('x') || core.contains('*');
    for (i, want) in r.iter().enumerate() {
        match a.get(i) {
            Some(have) if have == want => {}
            _ => return false,
        }
    }
    wildcard || a.len() == r.len()
}

/// Add a package root (+ its `src/`) and, recursively, the roots of its own
/// `[dependencies]` (depth-limited, cycle-safe).
fn collect_dep_roots(
    root: &Path,
    out: &mut Vec<PathBuf>,
    visited: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let canon = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_path_buf());
    if !visited.insert(canon) {
        return;
    }
    out.push(root.to_path_buf());
    let src = root.join("src");
    if src.is_dir() {
        out.push(src);
    }
    // recurse into the package manifest's own dependencies
    let mut manifest: Option<PathBuf> = None;
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let q = e.path();
            if q.extension().and_then(|s| s.to_str()) == Some("ixproj") {
                manifest = Some(q);
                break;
            }
        }
    }
    if let Some(pm) = manifest {
        if let Ok(text) = fs::read_to_string(&pm) {
            let mut section = String::new();
            for line in text.lines() {
                let lt = strip_comment(line).trim();
                if lt.is_empty() {
                    continue;
                }
                if lt.starts_with('[') && lt.ends_with(']') {
                    section = lt[1..lt.len() - 1].trim().to_ascii_lowercase();
                    continue;
                }
                if section == "dependencies" {
                    if let Some(eq) = lt.find('=') {
                        let raw = lt[eq + 1..].trim();
                        let p = if raw.starts_with('{') {
                            let inner = raw.trim_start_matches('{').trim_end_matches('}');
                            let mut path = String::new();
                            for part in inner.split(',') {
                                if let Some(e2) = part.find('=') {
                                    if part[..e2].trim().eq_ignore_ascii_case("path") {
                                        path = unquote(part[e2 + 1..].trim());
                                    }
                                }
                            }
                            path
                        } else {
                            unquote(raw)
                        };
                        if !p.is_empty() {
                            let child = root.join(&p);
                            if child.exists() {
                                collect_dep_roots(&child, out, visited, depth + 1);
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn load_manifest(path: &Path) -> Result<ProjectManifest, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("cannot read project manifest `{}`: {e}", path.display()))?;
    let root_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let mut section = String::new();
    let mut kv: HashMap<(String, String), String> = HashMap::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some(eq) = line.find('=') else {
            return Err(format!(
                "{}:{}: expected `key = value` in `.ixproj`",
                path.display(),
                idx + 1
            ));
        };
        let key = line[..eq].trim().to_ascii_lowercase();
        let val = line[eq + 1..].trim().to_string();
        kv.insert((section.clone(), key), val);
    }

    let get = |sec: &str, key: &str| kv.get(&(sec.to_string(), key.to_string()));

    let name = get("project", "name")
        .map(|s| unquote(s))
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("ix_app")
                .to_string()
        });
    let version = get("project", "version")
        .map(|s| unquote(s))
        .unwrap_or_else(|| "1.0.0".into());
    let entry_s = get("project", "entry")
        .map(|s| unquote(s))
        .ok_or_else(|| "`.ixproj` missing required `[project] entry = \"main.ix\"`".to_string())?;
    let entry = root_dir.join(&entry_s);

    let headers: Vec<PathBuf> = get("sources", "headers")
        .map(|v| parse_list(v).into_iter().map(|p| root_dir.join(p)).collect())
        .unwrap_or_default();
    let sources: Vec<PathBuf> = get("sources", "files")
        .map(|v| parse_list(v).into_iter().map(|p| root_dir.join(p)).collect())
        .unwrap_or_default();

    let shaders: Vec<PathBuf> = get("shaders", "files")
        .map(|v| parse_list(v).into_iter().map(|p| root_dir.join(p)).collect())
        .unwrap_or_default();
    let shader_targets: Vec<String> = get("shaders", "targets")
        .map(|v| parse_list(v).into_iter().map(|s| s.to_ascii_lowercase()).collect())
        .unwrap_or_else(|| {
            if shaders.is_empty() {
                Vec::new()
            } else {
                vec!["hlsl".into(), "glsl".into()]
            }
        });
    let hlsl_model = get("shaders", "hlsl_model")
        .map(|v| unquote(v))
        .unwrap_or_else(|| "6.0".into());
    let split_stages = get("shaders", "split_stages")
        .and_then(|v| parse_bool(v))
        .unwrap_or(false);

    let target = get("build", "target")
        .map(|v| unquote(v).to_ascii_lowercase())
        .unwrap_or_else(|| "native".into());
    let build_type = get("build", "type")
        .map(|v| unquote(v).to_ascii_lowercase())
        .unwrap_or_else(|| "exe".into());
    let opt_raw = get("build", "opt")
        .map(|v| unquote(v))
        .unwrap_or_else(|| "O3".into());
    let opt_level = if opt_raw.starts_with('-') {
        opt_raw
    } else {
        format!("-{opt_raw}")
    };
    let output_dir = get("build", "output_dir")
        .map(|v| root_dir.join(unquote(v)))
        .unwrap_or_else(|| root_dir.join("build"));
    let win_gui = get("build", "subsystem")
        .map(|v| unquote(v).eq_ignore_ascii_case("windows") || unquote(v).eq_ignore_ascii_case("gui"))
        .unwrap_or(false);
    let win_host = get("build", "win_host")
        .map(|v| root_dir.join(unquote(v)).to_string_lossy().into_owned());

    let simd_mode = match get("simd", "mode")
        .or_else(|| get("build", "simd"))
        .map(|v| unquote(v).to_ascii_lowercase())
        .as_deref()
    {
        Some("native") => SimdMode::Native,
        _ => SimdMode::Avx2,
    };
    let fast_math = get("simd", "fast_math")
        .or_else(|| get("build", "fast_math"))
        .and_then(|v| parse_bool(v));
    let no_bounds_checks = get("build", "no_bounds_checks").and_then(|v| parse_bool(v));

    let prebuild_scripts: Vec<PathBuf> = get("scripts", "prebuild")
        .map(|v| parse_list(v).into_iter().map(|p| root_dir.join(p)).collect())
        .unwrap_or_default();
    let postbuild_scripts: Vec<PathBuf> = get("scripts", "postbuild")
        .map(|v| parse_list(v).into_iter().map(|p| root_dir.join(p)).collect())
        .unwrap_or_default();
    let scripts_silent = get("scripts", "silent")
        .and_then(|v| parse_bool(v))
        .unwrap_or(true);

    // ── [dependencies] ──────────────────────────────────────────────
    // Two accepted forms:
    //   dep = "libs/dep"                              (plain path)
    //   dep = { path = "libs/dep", version = "1.2.0" } (inline table)
    let mut dependencies: Vec<(String, String, Option<String>)> = Vec::new();
    let mut dep_keys: Vec<String> = kv
        .keys()
        .filter(|(sec, _)| sec == "dependencies")
        .map(|(_, k)| k.clone())
        .collect();
    dep_keys.sort();
    for name in dep_keys {
        let raw = kv
            .get(&("dependencies".to_string(), name.clone()))
            .cloned()
            .unwrap_or_default();
        let (path, version) = if raw.trim().starts_with('{') {
            let inner = raw.trim().trim_start_matches('{').trim_end_matches('}').to_string();
            let mut path = String::new();
            let mut ver = None;
            for part in inner.split(',') {
                let Some(eq) = part.find('=') else { continue };
                let k = part[..eq].trim().to_ascii_lowercase();
                let v = unquote(part[eq + 1..].trim());
                match k.as_str() {
                    "path" => path = v,
                    "version" => ver = Some(v),
                    _ => {}
                }
            }
            (path, ver)
        } else {
            (unquote(&raw), None)
        };
        if path.is_empty() {
            return Err(format!(
                "`.ixproj` dependency `{name}` needs a `path` (e.g. `{name} = {{ path = \"libs/{name}\" }}`)"
            ));
        }
        dependencies.push((name, path, version));
    }

    // Validate existence of referenced files upfront.
    if !entry.exists() {
        return Err(format!("entry file `{}` does not exist", entry.display()));
    }
    for h in &headers {
        if !h.exists() {
            return Err(format!("header `.ixh` file `{}` does not exist", h.display()));
        }
    }
    for s in &sources {
        if !s.exists() {
            return Err(format!("source file `{}` does not exist", s.display()));
        }
    }
    for sh in &shaders {
        if !sh.exists() {
            return Err(format!("shader `.ixs` file `{}` does not exist", sh.display()));
        }
    }
    for sc in prebuild_scripts.iter().chain(postbuild_scripts.iter()) {
        if !sc.exists() {
            return Err(format!("script `.ixsh` file `{}` does not exist", sc.display()));
        }
    }
    let mut dep_roots: Vec<PathBuf> = Vec::new();
    let mut visited_deps: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for (name, p, req_ver) in &dependencies {
        let root = root_dir.join(p);
        if !root.exists() {
            return Err(format!(
                "`.ixproj` dependency `{name}` path `{}` does not exist",
                root.display()
            ));
        }
        // version constraint check against the dependency's own manifest
        let dep_manifest = root.join("ixproj_info_placeholder");
        let _ = dep_manifest;
        let mut dep_pkg_manifest: Option<PathBuf> = None;
        for cand in [root.join(format!("{name}.ixproj")), root.join("package.ixproj")] {
            if cand.exists() {
                dep_pkg_manifest = Some(cand);
                break;
            }
        }
        if dep_pkg_manifest.is_none() {
            if let Ok(rd) = fs::read_dir(&root) {
                for e in rd.flatten() {
                    let q = e.path();
                    if q.extension().and_then(|s| s.to_str()) == Some("ixproj") {
                        dep_pkg_manifest = Some(q);
                        break;
                    }
                }
            }
        }
        if let Some(pm) = dep_pkg_manifest {
            if let Ok(text) = fs::read_to_string(&pm) {
                let mut actual = String::new();
                for line in text.lines() {
                    let lt = strip_comment(line).trim();
                    if lt.to_ascii_lowercase().starts_with("version") {
                        if let Some(eq) = lt.find('=') {
                            actual = unquote(lt[eq + 1..].trim());
                        }
                    }
                }
                if let Some(req) = req_ver {
                    if !actual.is_empty() && !version_satisfies(req, &actual) {
                        return Err(format!(
                            "dependency `{name}` requires version `{req}` but `{}` provides `{actual}`",
                            pm.display()
                        ));
                    }
                }
            }
        }
        collect_dep_roots(&root, &mut dep_roots, &mut visited_deps, 0);
    }

    Ok(ProjectManifest {
        root_dir,
        name,
        version,
        entry,
        headers,
        sources,
        shaders,
        shader_targets,
        hlsl_model,
        split_stages,
        target,
        build_type,
        opt_level,
        output_dir,
        simd_mode,
        fast_math,
        no_bounds_checks,
        win_gui,
        win_host,
        prebuild_scripts,
        postbuild_scripts,
        scripts_silent,
        dependencies,
        dep_roots,
    })
}
