// build_cache.rs — incremental object cache for the native C backend (v1.4.0).
//
// `IX-Lang` compiles the whole program in one pass (types are global), but the
// generated C is split into a *shared header* plus one compilation unit per
// source module.  This module keeps the resulting `.o` files in a
// content-addressed cache:
//
//   <cache>/<profile>/ix_prelude.h      shared prelude (runtime + types + protos)
//   <cache>/<profile>/ix_state.c/.o     process-wide mutable runtime state
//   <cache>/<profile>/u_<hash>.c/.o     one unit per `.ix` / `<stdlib>/…` module
//   <cache>/<profile>/ix_entry.c/.o     `main()` wrapper
//   <cache>/<profile>/manifest.txt      key -> content hash map
//
// A unit is recompiled only when its own text, the shared header, or the
// compiler flag set changed; everything else is relinked from cached objects.
// Zero external dependencies: plain `std`, `gcc`/`cc`/`clang` from PATH.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::codegen_c::CUnits;

/// FNV-1a 64-bit — small, dependency-free, good enough for cache keys.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn hash_str(s: &str) -> u64 {
    fnv1a(s.as_bytes())
}

#[derive(Clone, Debug, Default)]
pub struct IncrementalStats {
    pub units_total: usize,
    pub units_rebuilt: usize,
    pub units_reused: usize,
    pub link_only: bool,
    pub cache_dir: PathBuf,
    pub elapsed_ms: f64,
}

impl IncrementalStats {
    pub fn summary(&self) -> String {
        format!(
            "{} units ({} rebuilt, {} cached){}",
            self.units_total,
            self.units_rebuilt,
            self.units_reused,
            if self.link_only { ", link only" } else { "" }
        )
    }
}

/// Detect the system C compiler used for both `-c` and linking.
fn find_cc() -> Result<&'static str, String> {
    for c in ["gcc", "cc", "clang"] {
        if Command::new(c)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(match c {
                "gcc" => "gcc",
                "cc" => "cc",
                _ => "clang",
            });
        }
    }
    Err("no native C compiler (gcc/cc/clang) found in PATH".into())
}

fn read_manifest(dir: &Path) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    if let Ok(text) = fs::read_to_string(dir.join("manifest.txt")) {
        for line in text.lines() {
            let mut it = line.split_whitespace();
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                if let Ok(h) = u64::from_str_radix(v, 16) {
                    map.insert(k.to_string(), h);
                }
            }
        }
    }
    map
}

fn write_manifest(dir: &Path, map: &HashMap<String, u64>) -> Result<(), String> {
    let mut text = String::new();
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for k in keys {
        text.push_str(&format!("{k} {:016x}\n", map[k]));
    }
    fs::write(dir.join("manifest.txt"), text)
        .map_err(|e| format!("incremental cache: cannot write manifest: {e}"))
}

fn write_if_changed(path: &Path, content: &str) -> Result<bool, String> {
    if let Ok(old) = fs::read_to_string(path) {
        if old == content {
            return Ok(false);
        }
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("cannot create `{}`: {e}", p.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("cannot write `{}`: {e}", path.display()))?;
    Ok(true)
}

/// Compile every unit, reusing cached objects, then link the program.
pub fn build_incremental(
    units: &CUnits,
    out_path: &Path,
    cache_root: &Path,
    compile_flags: &[String],
    link_flags: &[String],
    verbose: bool,
) -> Result<IncrementalStats, String> {
    let t0 = Instant::now();
    let cc = find_cc()?;

    // The cache is keyed by the exact compiler flag set: a different `-O` level
    // or profile must never reuse objects built with other flags.
    let profile_src = format!(
        "ixc {} | cc={cc} | {:?}",
        env!("CARGO_PKG_VERSION"),
        compile_flags
    );
    let profile = format!("{:016x}", hash_str(&profile_src));
    let dir = cache_root.join(&profile);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create cache `{}`: {e}", dir.display()))?;

    let mut stats = IncrementalStats {
        cache_dir: dir.clone(),
        ..Default::default()
    };

    // ── shared header ────────────────────────────────────────────────
    let hdr_path = dir.join("ix_prelude.h");
    let header_hash = hash_str(&units.header);
    write_if_changed(&hdr_path, &units.header)?;

    let mut old_manifest = read_manifest(&dir);
    let mut new_manifest: HashMap<String, u64> = HashMap::new();
    new_manifest.insert("__header__".into(), header_hash);

    let mut objects: Vec<PathBuf> = Vec::new();
    let mut any_rebuilt = false;

    // ── fixed units: runtime state + entry wrapper ───────────────────
    let mut fixed: Vec<(&str, &str)> = vec![("ix_state.c", units.state.as_str())];
    fixed.push(("ix_entry.c", units.entry.as_str()));

    let mut compile_unit = |name: &str, text: &str| -> Result<PathBuf, String> {
        let c_path = dir.join(name);
        write_if_changed(&c_path, text)?;
        let o_path = dir.join(format!("{}.o", name.trim_end_matches(".c")));
        let key = format!("{name}");
        let h = hash_str(text);
        let cached = old_manifest.get(&key).copied() == Some(h)
            && old_manifest.get("__header__").copied() == Some(header_hash)
            && o_path.exists();
        new_manifest.insert(key, h);
        if cached {
            stats.units_reused += 1;
            Ok(o_path)
        } else {
            let mut cmd = Command::new(cc);
            cmd.arg("-std=c11").args(compile_flags).arg("-c");
            cmd.arg(&c_path).arg("-o").arg(&o_path);
            if verbose {
                eprintln!("[ixc] cc -c {name}");
            }
            let out = cmd
                .output()
                .map_err(|e| format!("failed to launch `{cc}`: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "native backend `{cc}` failed in `{name}`:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            stats.units_rebuilt += 1;
            any_rebuilt = true;
            Ok(o_path)
        }
    };

    for (name, text) in &fixed {
        objects.push(compile_unit(name, text)?);
    }

    // ── per-module units ─────────────────────────────────────────────
    let mut live: HashSet<String> = HashSet::new();
    for u in &units.units {
        let name = format!("u_{:016x}.c", hash_str(&u.key));
        live.insert(name.clone());
        live.insert(name.trim_end_matches(".c").to_string());
        objects.push(compile_unit(&name, &u.body)?);
    }
    live.insert("ix_state.c".into());
    live.insert("ix_entry.c".into());

    stats.units_total = objects.len();

    // prune stale objects from previous builds
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let fname = match p.file_name().and_then(|s| s.to_str()) {
                Some(f) => f.to_string(),
                None => continue,
            };
            let stem = fname.trim_end_matches(".o");
            let stale = (fname.starts_with("u_") || fname == "ix_state.c" || fname == "ix_entry.c")
                && !live.contains(&fname)
                && !live.contains(stem)
                && (fname.ends_with(".c") || fname.ends_with(".o"));
            if stale {
                let _ = fs::remove_file(&p);
            }
        }
    }

    // ── link ─────────────────────────────────────────────────────────
    let need_link = any_rebuilt
        || !out_path.exists()
        || fs::metadata(out_path).map(|m| m.len() == 0).unwrap_or(true);
    if need_link {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let tmp_out = out_path.with_extension("ix_link_tmp");
        let mut cmd = Command::new(cc);
        for o in &objects {
            cmd.arg(o);
        }
        cmd.arg("-o").arg(&tmp_out);
        cmd.args(link_flags);
        if verbose {
            eprintln!("[ixc] cc link {} objects -> {}", objects.len(), out_path.display());
        }
        let out = cmd
            .output()
            .map_err(|e| format!("failed to launch `{cc}`: {e}"))?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp_out);
            return Err(format!(
                "native link failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        fs::rename(&tmp_out, out_path).map_err(|e| format!("cannot move link output: {e}"))?;
        stats.link_only = !any_rebuilt;
    } else {
        stats.link_only = true;
    }

    write_manifest(&dir, &new_manifest)?;
    stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;
    Ok(stats)
}

/// Total size and unit count of a cache directory tree (for `ixc cache`).
pub fn cache_report(root: &Path) -> (u64, usize, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let mut profiles = 0usize;
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                profiles += 1;
                if let Ok(inner) = fs::read_dir(e.path()) {
                    for f in inner.flatten() {
                        if let Ok(m) = f.metadata() {
                            if m.is_file() {
                                bytes += m.len();
                                files += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    (bytes, files, profiles)
}

/// Remove every cached object (keeps the directory itself).
pub fn clear_cache(root: &Path) -> Result<usize, String> {
    let mut removed = 0usize;
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                removed += fs::remove_dir_all(&p).map(|_| 1).unwrap_or(0);
            } else if fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}
