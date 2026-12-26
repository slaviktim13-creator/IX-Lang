mod ast;
mod build_cache;
mod codegen_c;
mod codegen_win_rs;
mod ir;
mod ixcfg;
mod ixsh;
mod gpu_rt;
mod runtime14;
mod stdlib;
mod lexer;
mod modgraph;
mod parser;
mod project;
mod sema;
mod shader;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::Instant;

use ast::{BuildProfile, SimdMode};
use codegen_c::CCodegen;
use codegen_win_rs::WinRsCodegen;
use parser::AstCache;
use shader::ShaderTarget;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Native,
    Linux,
    Windows,
}

struct CliOpts {
    input: PathBuf,
    output: Option<PathBuf>,
    target: Target,
    target_explicit: bool,
    is_lib: bool,
    run_after: bool,
    emit_ir: bool,
    emit_c: bool,
    emit_rs: bool,
    emit_shader: Option<ShaderTarget>,
    shader_sm: String,
    split_stages: bool,
    keep_temps: bool,
    opt_level: String,
    opt_explicit: bool,
    verbose: bool,
    win_gui: bool,
    win_host: Option<String>,
    force_game: bool,
    force_fast_math: bool,
    force_no_bounds: bool,
    simd_mode: Option<SimdMode>,
    shell_mode: bool,
    /// `ixc graph …` — print the resolved module dependency graph
    graph: bool,
    /// `ixc cache …` — inspect/clear the incremental object cache
    cache_cmd: Option<String>,
}

fn print_usage() {
    println!(
        "IX-Lang Native Optimizing Compiler (ixc) v1.4.0\n\
Supported extensions: .ix | .ixh | .ixg | .ixs | .ixproj | .ixsh | .ixcfg (zero-copy configs)\n\
Usage:\n\
  ixc [options] <input.ix|.ixg|.ixh|.ixs|.ixproj|.ixsh|.ixcfg>\n\
  ixc build [options] <input.ix|.ixg|.ixproj|.ixsh>\n\
  ixc run [options] <input.ix|.ixg|.ixproj|.ixsh>\n\
  ixc shell\n\
  ixc graph <input.ix|.ixproj>   Print resolved module dependency graph\n\
  ixc cache [--clear]            Inspect / clear the incremental object cache\n\
\n\
Options:\n\
  -o <path>            Output file path (ELF, .so, .exe, .dll, .hlsl, .glsl, IR, C)\n\
  --target <target>    native | linux | windows | linux-x64 | windows-x64\n\
  --subsystem <kind>   console | windows (Windows PE subsystem, default: console)\n\
  --win-host <path>    Attach native Win32 GUI host entry module\n\
  --lib                Emit shared library (.so / .dll) exporting `pub extern` / `ixsh_exec`\n\
  --shell, -i          Open interactive minimal `ixsh>` CLI shell with history\n\
  --emit <fmt>         hlsl | glsl | spirv | spvasm | ir | c | rs (shaders / dump)\n\
  --sm <model>         HLSL Shader Model: 5.0 | 6.0 (default: 5.0)\n\
  --split-stages       Emit separate .vert.glsl / .frag.glsl / .comp.glsl files\n\
  --simd <mode>        avx2 | native (default: avx2)\n\
  --game               Enable aggressive `.ixg` game/simulation profile\n\
  --fast-math          Enable -ffast-math / relaxed FP vectorization\n\
  --no-bounds-checks   Disable runtime bounds checks in arena/buffers\n\
  --emit-ir            Emit optimized IR with AVX2/FMA vectorization plan\n\
  --emit-c             Emit generated C11 + <immintrin.h> AVX2/FMA source\n\
  --emit-rs            Emit generated Rust + std::arch AVX2/FMA source\n\
  --keep-temps         Keep intermediate .c/.rs file next to output\n\
  --incremental        Rebuild only changed modules into cached .o files (default)\n\
  --no-incremental     Force a single-translation-unit build\n\
  --cache <dir>        Incremental object cache directory (default: <out>/.ixcache)\n\
  -O0 | -O2 | -O3      Native backend optimization level (default: -O3)\n\
  -v, --verbose        Show phase timings, AST cache hits, and IR stats\n\
  -V, --version        Print compiler version\n\
  -h, --help           Print this help message"
    );
}

fn parse_target(v: &str) -> Result<Target, String> {
    match v.to_ascii_lowercase().as_str() {
        "native" => Ok(Target::Native),
        "linux" | "linux-x64" | "x86_64-unknown-linux-gnu" => Ok(Target::Linux),
        "windows" | "windows-x64" | "win64" | "x86_64-pc-windows-msvc" | "x86_64-w64-mingw32" => {
            Ok(Target::Windows)
        }
        other => Err(format!("unknown target `{other}` (use native|linux-x64|windows-x64)")),
    }
}

fn parse_args() -> Result<CliOpts, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        process::exit(0);
    }
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut target = Target::Native;
    let mut target_explicit = false;
    let mut is_lib = false;
    let mut run_after = false;
    let mut emit_ir = false;
    let mut emit_c = false;
    let mut emit_rs = false;
    let mut emit_shader: Option<ShaderTarget> = None;
    let mut shader_sm = "5.0".to_string();
    let mut split_stages = false;
    let mut keep_temps = false;
    let mut opt_level = "-O3".to_string();
    let mut opt_explicit = false;
    let mut verbose = false;
    let mut win_gui = false;
    let mut win_host: Option<String> = None;
    let mut force_game = false;
    let mut force_fast_math = false;
    let mut force_no_bounds = false;
    let mut simd_mode: Option<SimdMode> = None;
    let mut shell_mode = false;
    let mut graph = false;
    let mut cache_cmd: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                process::exit(0);
            }
            "-V" | "--version" => {
                println!("ixc 1.4.0 (IX-Lang native compiler: .ix / .ixh / .ixg / .ixs / .ixproj / .ixsh / .ixcfg)");
                process::exit(0);
            }
            "shell" if i == 0 => {
                let code = ixsh::run_ixsh_repl(None)?;
                process::exit(code);
            }
            "build" if i == 0 => {}
            "run" if i == 0 => run_after = true,
            "graph" if i == 0 => graph = true,
            "cache" if i == 0 => {
                cache_cmd = Some(
                    args.get(1)
                        .filter(|a| !a.starts_with('-'))
                        .cloned()
                        .unwrap_or_else(|| "status".into()),
                );
                // `ixc cache --clear` and `ixc cache clear` both work
                if cache_cmd.as_deref() == Some("--clear") {
                    cache_cmd = Some("clear".into());
                }
            }
            "--clear" => {
                cache_cmd = Some("clear".into());
            }
            "--incremental" => {
                INCR_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            "--no-incremental" => {
                INCR_ENABLED.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            "--cache" => {
                i += 1;
                let v = args.get(i).ok_or("missing directory after `--cache`")?;
                if let Ok(mut g) = INCR_CACHE_DIR.lock() {
                    *g = Some(PathBuf::from(v));
                }
            }
            "--shell" | "-i" => shell_mode = true,
            "-o" => {
                i += 1;
                let v = args.get(i).ok_or("missing path after `-o`")?;
                output = Some(PathBuf::from(v));
            }
            "--emit" => {
                i += 1;
                let v = args.get(i).ok_or("missing format after `--emit`")?;
                match v.to_ascii_lowercase().as_str() {
                    "hlsl" | "hlsl5" => emit_shader = Some(ShaderTarget::Hlsl),
                    "hlsl6" => {
                        emit_shader = Some(ShaderTarget::Hlsl);
                        shader_sm = "6.0".into();
                    }
                    "glsl" | "glsl450" => emit_shader = Some(ShaderTarget::Glsl),
                    "spirv" | "spv" => emit_shader = Some(ShaderTarget::Spirv),
                    "spvasm" => emit_shader = Some(ShaderTarget::SpirvAsm),
                    "ir" => emit_ir = true,
                    "c" => emit_c = true,
                    "rs" => emit_rs = true,
                    other => {
                        return Err(format!(
                            "unknown emit format `{other}` (use hlsl|glsl|spirv|spvasm|ir|c|rs)"
                        ))
                    }
                }
            }
            "--sm" => {
                i += 1;
                let v = args.get(i).ok_or("missing shader model after `--sm`")?;
                shader_sm = match v.as_str() {
                    "5" | "5.0" | "5_0" => "5.0".into(),
                    "6" | "6.0" | "6_0" => "6.0".into(),
                    other => return Err(format!("unsupported HLSL shader model `{other}` (use 5.0|6.0)")),
                };
            }
            "--split-stages" => split_stages = true,
            "--simd" => {
                i += 1;
                let v = args.get(i).ok_or("missing value after `--simd`")?;
                simd_mode = Some(match v.to_ascii_lowercase().as_str() {
                    "avx2" => SimdMode::Avx2,
                    "native" => SimdMode::Native,
                    other => return Err(format!("unknown SIMD mode `{other}` (use avx2|native)")),
                });
            }
            "--game" => force_game = true,
            "--fast-math" => force_fast_math = true,
            "--no-bounds-checks" => force_no_bounds = true,
            "--subsystem" => {
                i += 1;
                let v = args.get(i).ok_or("missing value after `--subsystem`")?;
                win_gui = match v.as_str() {
                    "windows" | "gui" => true,
                    "console" | "cui" => false,
                    other => return Err(format!("unknown subsystem `{other}` (use console|windows)")),
                };
            }
            "--win-host" => {
                i += 1;
                let v = args.get(i).ok_or("missing path after `--win-host`")?;
                win_host = Some(v.clone());
            }
            "--target" => {
                i += 1;
                let v = args.get(i).ok_or("missing value after `--target`")?;
                target = parse_target(v)?;
                target_explicit = true;
            }
            "--lib" | "--shared" | "--dll" => is_lib = true,
            "--emit-ir" => emit_ir = true,
            "--emit-c" => emit_c = true,
            "--emit-rs" => emit_rs = true,
            "--keep-temps" => keep_temps = true,
            "-O0" | "-O2" | "-O3" => {
                opt_level = args[i].clone();
                opt_explicit = true;
            }
            "-v" | "--verbose" => verbose = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` (try `ixc --help`)"));
            }
            path => {
                if input.is_some() {
                    return Err(format!("unexpected extra input `{path}`"));
                }
                input = Some(PathBuf::from(path));
            }
        }
        i += 1;
    }

    // `ixc cache` works without an input path (it defaults to the workspace root)
    let input = match input {
        Some(p) => p,
        None => {
            if cache_cmd.is_some() {
                PathBuf::from(".")
            } else {
                return Err(
                    "missing input file (.ix, .ixg, .ixh, .ixs, .ixproj, or .ixsh)".to_string(),
                );
            }
        }
    };
    Ok(CliOpts {
        input,
        output,
        target,
        target_explicit,
        is_lib,
        run_after,
        emit_ir,
        emit_c,
        emit_rs,
        emit_shader,
        shader_sm,
        split_stages,
        keep_temps,
        opt_level,
        opt_explicit,
        verbose,
        win_gui,
        win_host,
        force_game,
        force_fast_math,
        force_no_bounds,
        simd_mode,
        shell_mode,
        graph,
        cache_cmd,
    })
}

fn default_output_path(input: &Path, target: Target, is_lib: bool) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a.out");
    match (target, is_lib) {
        (Target::Windows, true) => PathBuf::from(format!("{stem}.dll")),
        (Target::Windows, false) => PathBuf::from(format!("{stem}.exe")),
        (_, true) => PathBuf::from(format!("lib{stem}.so")),
        (_, false) => {
            if cfg!(windows) {
                PathBuf::from(format!("{stem}.exe"))
            } else {
                PathBuf::from(stem)
            }
        }
    }
}

fn find_tool(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ── incremental build configuration (set from the CLI) ──────────────────
static INCR_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static INCR_CACHE_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static INCR_VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn incr_enabled() -> bool {
    INCR_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

fn incr_cache_root(out_path: &Path) -> PathBuf {
    if let Some(d) = INCR_CACHE_DIR.lock().ok().and_then(|g| g.clone()) {
        return d;
    }
    out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(".ixcache")
}

/// Native compiler flag set shared by the one-shot and incremental paths.
fn native_compile_flags(
    opt_level: &str,
    is_lib: bool,
    profile: &BuildProfile,
    uses_ixsh: bool,
) -> Vec<String> {
    let mut f: Vec<String> = vec!["-std=c11".into(), opt_level.into()];
    if opt_level != "-O0" {
        if profile.simd_mode == SimdMode::Native {
            f.push("-march=native".into());
        }
        for x in ["-mavx2", "-mfma", "-fno-math-errno", "-fno-trapping-math"] {
            f.push(x.into());
        }
        if profile.fast_math || profile.game_mode {
            for x in [
                "-ffast-math",
                "-ftree-vectorize",
                "-fvect-cost-model=unlimited",
                "-funroll-loops",
            ] {
                f.push(x.into());
            }
        }
    }
    if is_lib {
        f.push("-shared".into());
        f.push("-fPIC".into());
    }
    if uses_ixsh {
        f.push("-lcurl".into());
    }
    f
}

/// Linker-only flag set for the incremental path (compile flags that are also
/// valid at link time are filtered out).
fn native_link_flags(flags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut skip_next = false;
    for f in flags {
        if skip_next {
            skip_next = false;
            continue;
        }
        matches!(
            f.as_str(),
            "-shared" | "-pthread" | "-lm" | "-lcurl" | "-fPIC"
        )
        .then(|| out.push(f.clone()));
    }
    out.push("-pthread".into());
    out.push("-lm".into());
    out
}

fn compile_native_c(
    c_path: &Path,
    out_path: &Path,
    opt_level: &str,
    is_lib: bool,
    profile: &BuildProfile,
    uses_ixsh: bool,
    verbose: bool,
) -> Result<(), String> {
    let cc = if find_tool("gcc") {
        "gcc"
    } else if find_tool("cc") {
        "cc"
    } else if find_tool("clang") {
        "clang"
    } else {
        return Err("no native C compiler (gcc/cc/clang) found in PATH".into());
    };

    let mut cmd = Command::new(cc);
    cmd.arg("-std=c11");
    cmd.arg(opt_level);
    if opt_level != "-O0" {
        if profile.simd_mode == SimdMode::Native {
            cmd.arg("-march=native");
        }
        cmd.args(["-mavx2", "-mfma", "-fno-math-errno", "-fno-trapping-math"]);
        if profile.fast_math || profile.game_mode {
            cmd.args([
                "-ffast-math",
                "-ftree-vectorize",
                "-fvect-cost-model=unlimited",
                "-funroll-loops",
            ]);
        }
    }
    if is_lib {
        cmd.args(["-shared", "-fPIC"]);
    }
    cmd.arg(c_path);
    cmd.arg("-o");
    cmd.arg(out_path);
    cmd.args(["-pthread", "-lm"]);
    if uses_ixsh {
        cmd.arg("-lcurl");
    }

    if verbose {
        eprintln!("[ixc] backend: {cmd:?}");
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to launch `{cc}`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "native backend `{cc}` failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

fn compile_windows_rs_source(
    rs_code: &str,
    out_path: &Path,
    opt_level: &str,
    is_lib: bool,
    win_gui: bool,
    no_checks: bool,
    keep_temps: bool,
    verbose: bool,
) -> Result<(), String> {
    let rs_path = out_path.with_extension("ix_tmp.rs");
    let crate_name: String = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ix_out")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    fs::write(&rs_path, rs_code).map_err(|e| format!("write temp .rs failed: {e}"))?;

    let home = env::var("HOME").unwrap_or_else(|_| "/home/user".into());
    let cache = PathBuf::from(&home).join(".cache/winbuild");
    let rustc_bin = {
        let cached = cache.join("official-root/bin/rustc");
        if cached.exists() {
            cached
        } else {
            PathBuf::from("rustc")
        }
    };
    let lld_link = cache.join("bin/lld-link");
    let sysroot_libs = cache.join("xwin-sysroot");

    let mut cmd = Command::new(&rustc_bin);
    cmd.args([
        "--edition",
        "2021",
        "--target",
        "x86_64-pc-windows-msvc",
        "-C",
        match opt_level {
            "-O0" => "opt-level=0",
            "-O2" => "opt-level=2",
            _ => "opt-level=3",
        },
        "-C",
        "target-feature=+crt-static,+avx2,+fma",
        "-C",
        "strip=symbols",
    ]);
    if no_checks {
        cmd.args(["-C", "overflow-checks=false", "-C", "debug-assertions=false"]);
    }
    if is_lib {
        cmd.args(["--crate-type", "cdylib"]);
    } else {
        cmd.args(["--crate-type", "bin"]);
    }
    if win_gui {
        cmd.arg("-C").arg("link-arg=/SUBSYSTEM:WINDOWS");
    }
    if lld_link.exists() {
        cmd.arg("-C").arg(format!("linker={}", lld_link.display()));
    }
    if sysroot_libs.exists() {
        for sub in [
            "crt/lib/x86_64",
            "sdk/lib/ucrt/x86_64",
            "sdk/lib/um/x86_64",
        ] {
            let p = sysroot_libs.join(sub);
            if p.exists() {
                cmd.arg("-L").arg(format!("native={}", p.display()));
            }
        }
    }
    // Link the common Win32/WinRT user-mode libraries when present in the
    // sysroot, so GUI / GDI+ / Direct2D / DWrite / shell hubs link out of the
    // box without an external build script.  Unused imports cost nothing:
    // lld-link only pulls objects that are actually referenced.
    {
        let um = sysroot_libs.join("sdk/lib/um/x86_64");
        if um.exists() {
            for lib in [
                "user32", "gdi32", "gdiplus", "dwrite", "d2d1", "d3d11", "dxgi",
                "shell32", "shlwapi", "ole32", "oleaut32", "comdlg32", "comctl32",
                "winmm", "psapi", "bcrypt", "crypt32", "version", "setupapi",
                "imm32", "msimg32", "uxtheme", "dwmapi", "opengl32", "wtsapi32",
            ] {
                if um.join(format!("{lib}.lib")).exists() || um.join(format!("{lib}.Lib")).exists() {
                    cmd.arg("-l").arg(lib);
                }
            }
        }
    }
    cmd.arg("--crate-name").arg(&crate_name);
    cmd.arg(&rs_path).arg("-o").arg(out_path);

    if verbose {
        eprintln!("[ixc] windows backend (MSVC + AVX2/FMA): {cmd:?}");
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to invoke `{}`: {e}", rustc_bin.display()))?;
    if !keep_temps {
        let _ = fs::remove_file(&rs_path);
    }
    if !out.status.success() {
        return Err(format!(
            "windows x64 backend failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

fn compile_windows(
    ir_prog: &ir::IrProgram,
    out_path: &Path,
    opt_level: &str,
    is_lib: bool,
    win_gui: bool,
    win_host: Option<&str>,
    keep_temps: bool,
    verbose: bool,
) -> Result<(), String> {
    let profile = &ir_prog.profile;
    // Prefer MinGW GCC if installed on host.
    if find_tool("x86_64-w64-mingw32-gcc") {
        let c_code = CCodegen::generate(ir_prog);
        let c_path = out_path.with_extension("ix_tmp.c");
        fs::write(&c_path, &c_code).map_err(|e| format!("write temp C failed: {e}"))?;
        let mut cmd = Command::new("x86_64-w64-mingw32-gcc");
        cmd.args([
            "-std=c11",
            opt_level,
            "-mavx2",
            "-mfma",
            "-fno-math-errno",
            "-fno-trapping-math",
        ]);
        if profile.fast_math || profile.game_mode {
            cmd.args(["-ffast-math", "-ftree-vectorize", "-funroll-loops"]);
        }
        if is_lib {
            cmd.arg("-shared");
        } else if win_gui {
            cmd.arg("-mwindows");
        }
        cmd.arg(&c_path).arg("-o").arg(out_path).arg("-lm");
        if ir_prog.uses_ixsh {
            cmd.args(["-lwinhttp", "-lcurl"]);
        }
        if verbose {
            eprintln!("[ixc] windows backend (mingw): {cmd:?}");
        }
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run mingw gcc: {e}"))?;
        if !keep_temps {
            let _ = fs::remove_file(&c_path);
        }
        if !out.status.success() {
            return Err(format!(
                "mingw backend failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        return Ok(());
    }

    // Fallback: built-in Rust + std::arch AVX2/FMA Windows MSVC backend using cached xwin sysroot.
    let rs_code = WinRsCodegen::generate(ir_prog, is_lib, win_gui, win_host);
    compile_windows_rs_source(
        &rs_code,
        out_path,
        opt_level,
        is_lib,
        win_gui,
        profile.game_mode || profile.no_bounds_checks,
        keep_temps,
        verbose,
    )
}

fn compile_code_bundle(
    entry: &Path,
    extra_files: &[PathBuf],
    out_path: &Path,
    target: Target,
    is_lib: bool,
    opt_level: &str,
    win_gui: bool,
    win_host: Option<&str>,
    profile_override: BuildProfile,
    emit_ir: bool,
    emit_c: bool,
    emit_rs: bool,
    keep_temps: bool,
    verbose: bool,
    allow_header_only: bool,
) -> Result<(parser::LoadedProgram, ir::IrProgram), String> {
    let t0 = Instant::now();
    let mut cache = AstCache::default();
    let loaded = parser::load_program_bundle(entry, extra_files, &mut cache)
        .map_err(|e| e.format_pretty())?;
    let t_parse = t0.elapsed();

    let checked = sema::check_program_opts(&loaded.program, &loaded.sources, allow_header_only)
        .map_err(|e| e.format_pretty())?;
    let t_sema = t0.elapsed();

    // Automatically escalate to aggressive `.ixg` game profile if any `.ixg` module is present.
    let mut profile = profile_override;
    if loaded.has_game_modules && !profile.game_mode {
        profile.game_mode = true;
        profile.fast_math = true;
        profile.no_bounds_checks = true;
        profile.align64 = true;
    }

    let mut ir_prog = ir::build_and_optimize_with_profile(&checked, profile);
    if !loaded.ixsh_sources.is_empty() {
        ir_prog.uses_ixsh = true;
        ir_prog.embedded_ixsh = loaded.ixsh_sources.clone();
    }
    if !loaded.ixcfg_schemas.is_empty() {
        ir_prog.ixcfg_schemas = loaded.ixcfg_schemas.clone();
    }
    let t_ir = t0.elapsed();

    if verbose {
        eprintln!(
            "[ixc] parsed {:.2} ms | sema {:.2} ms | IR+opt {:.2} ms | files={} (.ixh={} .ixg={} .ixsh={}) cache_hits={}/{} | profile={} | folds={} fma={} simd={} par={} red={}",
            t_parse.as_secs_f64() * 1e3,
            (t_sema - t_parse).as_secs_f64() * 1e3,
            (t_ir - t_sema).as_secs_f64() * 1e3,
            loaded.source_files.len() + loaded.header_files.len() + loaded.game_files.len() + loaded.ixsh_files.len(),
            loaded.header_files.len(),
            loaded.game_files.len(),
            loaded.ixsh_files.len(),
            loaded.cache_hits,
            loaded.cache_misses,
            if profile.game_mode { "ixg-game(fast-math,align64,no-bounds)" } else { "ix-standard" },
            ir_prog.stats.const_folds,
            ir_prog.stats.fma_fusions,
            ir_prog.stats.simd_kernels,
            ir_prog.stats.parallel_kernels,
            ir_prog.stats.simd_reductions,
        );
    }

    if allow_header_only {
        return Ok((loaded, ir_prog));
    }

    if emit_ir {
        let text = ir::format_ir(&ir_prog);
        fs::write(out_path, text).map_err(|e| format!("failed to write IR: {e}"))?;
        return Ok((loaded, ir_prog));
    }
    if emit_c {
        let c_code = CCodegen::generate(&ir_prog);
        fs::write(out_path, c_code).map_err(|e| format!("failed to write C: {e}"))?;
        return Ok((loaded, ir_prog));
    }
    if emit_rs {
        let rs_code = WinRsCodegen::generate(&ir_prog, is_lib, win_gui, win_host);
        fs::write(out_path, rs_code).map_err(|e| format!("failed to write RS: {e}"))?;
        return Ok((loaded, ir_prog));
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    let effective_target = if target == Target::Native && cfg!(windows) {
        Target::Windows
    } else {
        target
    };
    match effective_target {
        Target::Windows => {
            compile_windows(&ir_prog, out_path, opt_level, is_lib, win_gui, win_host, keep_temps, verbose)?;
        }
        Target::Native | Target::Linux => {
            let flags = native_compile_flags(opt_level, is_lib, &profile, ir_prog.uses_ixsh);
            if incr_enabled() {
                // ── incremental: shared header + one unit per source module ──
                let t_units = Instant::now();
                let units = CCodegen::generate_units(&ir_prog)?;
                let link_flags = native_link_flags(&flags);
                let cache_root = incr_cache_root(out_path);
                let stats = build_cache::build_incremental(
                    &units,
                    out_path,
                    &cache_root,
                    &flags
                        .iter()
                        .filter(|f| {
                            *f != "-shared" && *f != "-fPIC" && *f != "-lcurl"
                        })
                        .cloned()
                        .collect::<Vec<_>>(),
                    &link_flags,
                    verbose || INCR_VERBOSE.load(std::sync::atomic::Ordering::Relaxed),
                )?;
                if verbose {
                    eprintln!(
                        "[ixc] incremental: {} (units {:.1} ms, link+cc {:.1} ms, cache {})",
                        stats.summary(),
                        t_units.elapsed().as_secs_f64() * 1e3,
                        stats.elapsed_ms,
                        stats.cache_dir.display()
                    );
                }
            } else {
                let c_code = CCodegen::generate(&ir_prog);
                let c_path = out_path.with_extension("ix_tmp.c");
                fs::write(&c_path, &c_code).map_err(|e| format!("failed to write temp C: {e}"))?;
                let res = compile_native_c(&c_path, out_path, opt_level, is_lib, &profile, ir_prog.uses_ixsh, verbose);
                if !keep_temps {
                    let _ = fs::remove_file(&c_path);
                }
                res?;
            }
        }
    }
    Ok((loaded, ir_prog))
}

/// `ixc graph` — resolve and print the module dependency graph.
fn run_graph(opts: &CliOpts) -> Result<(), String> {
    let ext = opts
        .input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (entry, roots, packages) = if ext == "ixproj" {
        let manifest = project::load_manifest(&opts.input)?;
        let mut roots = vec![manifest.root_dir.clone()];
        roots.extend(manifest.dep_roots.iter().cloned());
        let packages = manifest
            .dependencies
            .iter()
            .map(|(n, p, v)| modgraph::DepPackage {
                name: n.clone(),
                root: manifest.root_dir.join(p),
                version: v.clone(),
                manifest: None,
            })
            .collect::<Vec<_>>();
        (manifest.entry.clone(), roots, packages)
    } else {
        let root = opts
            .input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        (opts.input.clone(), vec![root], Vec::new())
    };
    let g = modgraph::build_graph(&entry, &roots, &packages, opts.verbose)?;
    print!("{}", modgraph::render(&g));
    if !g.cycles.is_empty() {
        return Err(format!(
            "module graph has {} import cycle(s)",
            g.cycles.len()
        ));
    }
    Ok(())
}

fn run_project(opts: &CliOpts) -> Result<(), String> {
    let t0 = Instant::now();
    let manifest = project::load_manifest(&opts.input)?;
    fs::create_dir_all(&manifest.output_dir).map_err(|e| e.to_string())?;

    let target = if opts.target_explicit {
        opts.target
    } else {
        parse_target(&manifest.target)?
    };
    let is_lib = opts.is_lib || matches!(manifest.build_type.as_str(), "dll" | "lib" | "shared");
    let eff_target = if target == Target::Native && cfg!(windows) {
        Target::Windows
    } else {
        target
    };
    let bin_name = match (eff_target, is_lib) {
        (Target::Windows, true) => format!("{}.dll", manifest.name),
        (Target::Windows, false) => format!("{}.exe", manifest.name),
        (_, true) => format!("lib{}.so", manifest.name),
        (_, false) => manifest.name.clone(),
    };
    let out_path = opts
        .output
        .clone()
        .unwrap_or_else(|| manifest.output_dir.join(bin_name));

    let mut extra = Vec::new();
    extra.extend(manifest.headers.iter().cloned());
    extra.extend(manifest.sources.iter().cloned());

    // ── v1.4.0 module graph: dependency packages become import search roots ──
    {
        let mut roots = vec![manifest.root_dir.clone()];
        roots.extend(manifest.dep_roots.iter().cloned());
        parser::set_search_roots(roots.clone());
        let packages: Vec<modgraph::DepPackage> = manifest
            .dependencies
            .iter()
            .map(|(n, p, v)| modgraph::DepPackage {
                name: n.clone(),
                root: manifest.root_dir.join(p),
                version: v.clone(),
                manifest: None,
            })
            .collect();
        let graph = modgraph::build_graph(&manifest.entry, &roots, &packages, opts.verbose)?;
        if !graph.cycles.is_empty() {
            return Err(format!(
                "module graph has {} import cycle(s): {}",
                graph.cycles.len(),
                graph.cycles[0].join(" -> ")
            ));
        }
        if opts.verbose {
            eprintln!("[ixc] module graph: {}", modgraph::render(&graph));
        }
        if !manifest.dependencies.is_empty() {
            println!(
                "[ixproj] dependencies: {} package(s), {} module(s) resolved",
                manifest.dependencies.len(),
                graph.nodes.len()
            );
        }
    }

    let mut profile = BuildProfile::default();
    profile.simd_mode = opts.simd_mode.unwrap_or(manifest.simd_mode);
    if opts.force_game || manifest.fast_math == Some(true) {
        profile.game_mode = true;
    }
    if opts.force_fast_math || manifest.fast_math == Some(true) {
        profile.fast_math = true;
    }
    if opts.force_no_bounds || manifest.no_bounds_checks == Some(true) {
        profile.no_bounds_checks = true;
    }
    let opt_level = if opts.opt_explicit {
        opts.opt_level.as_str()
    } else if manifest.opt_level == "-O0" || manifest.opt_level == "-O2" || manifest.opt_level == "-O3" {
        manifest.opt_level.as_str()
    } else {
        opts.opt_level.as_str()
    };

    println!(
        "[ixproj] building `{}` v{} -> `{}` (target={}, type={}, simd={:?})",
        manifest.name,
        manifest.version,
        out_path.display(),
        manifest.target,
        manifest.build_type,
        profile.simd_mode,
    );

    // Run `[scripts] prebuild` `.ixsh` automation silently inside this process (no console window).
    for sc in &manifest.prebuild_scripts {
        let ts = Instant::now();
        let (rc, _log) = ixsh::run_ixsh_file_in_proc(
            sc,
            manifest.scripts_silent,
            &manifest.root_dir,
            opts.verbose,
        )?;
        println!(
            "[ixsh]   prebuild `{}` OK (code={rc}, silent={}, {:.1} ms)",
            sc.file_name().and_then(|s| s.to_str()).unwrap_or("script.ixsh"),
            manifest.scripts_silent,
            ts.elapsed().as_secs_f64() * 1e3
        );
    }

    let (loaded, ir_prog) = compile_code_bundle(
        &manifest.entry,
        &extra,
        &out_path,
        target,
        is_lib,
        opt_level,
        opts.win_gui || manifest.win_gui,
        opts.win_host.as_deref().or(manifest.win_host.as_deref()),
        profile,
        opts.emit_ir,
        opts.emit_c,
        opts.emit_rs,
        opts.keep_temps,
        opts.verbose,
        false,
    )?;

    let mut shader_outputs = Vec::new();
    for sh in &manifest.shaders {
        let stem = sh.file_stem().and_then(|s| s.to_str()).unwrap_or("shader");
        for stgt in &manifest.shader_targets {
            let (target_enum, ext) = match stgt.as_str() {
                "hlsl" | "hlsl5" | "hlsl6" => (ShaderTarget::Hlsl, "hlsl"),
                "glsl" | "glsl450" => (ShaderTarget::Glsl, "glsl"),
                "spirv" | "spv" => (ShaderTarget::Spirv, "spv"),
                "spvasm" => (ShaderTarget::SpirvAsm, "spvasm"),
                other => return Err(format!("unknown shader target `{other}` in `.ixproj`")),
            };
            let sm = if stgt == "hlsl6" {
                "6.0"
            } else {
                manifest.hlsl_model.as_str()
            };
            let sh_out = manifest.output_dir.join(format!("{stem}.{ext}"));
            let files = shader::compile_shader_file(
                sh,
                target_enum,
                sm,
                Some(&sh_out),
                opts.split_stages || manifest.split_stages,
            )?;
            for f in files {
                println!("[ixs]    emitted `{}` ({stgt})", f.display());
                shader_outputs.push(f);
            }
        }
    }

    // Run `[scripts] postbuild` `.ixsh` hooks silently.
    for sc in &manifest.postbuild_scripts {
        let ts = Instant::now();
        let (rc, _log) = ixsh::run_ixsh_file_in_proc(
            sc,
            manifest.scripts_silent,
            &manifest.root_dir,
            opts.verbose,
        )?;
        println!(
            "[ixsh]   postbuild `{}` OK (code={rc}, silent={}, {:.1} ms)",
            sc.file_name().and_then(|s| s.to_str()).unwrap_or("script.ixsh"),
            manifest.scripts_silent,
            ts.elapsed().as_secs_f64() * 1e3
        );
    }

    let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    println!(
        "[ixproj] OK in {:.2} ms | binary: `{}` ({sz} bytes) | .ixh={} .ix={} .ixg={} .ixs={} .ixsh={} | ast_cache_hits={} | simd={} fma={} | profile={}",
        t0.elapsed().as_secs_f64() * 1e3,
        out_path.display(),
        loaded.header_files.len(),
        loaded.source_files.len(),
        loaded.game_files.len(),
        shader_outputs.len(),
        loaded.ixsh_files.len() + manifest.prebuild_scripts.len() + manifest.postbuild_scripts.len(),
        loaded.cache_hits,
        ir_prog.stats.simd_kernels,
        ir_prog.stats.fma_fusions,
        if ir_prog.profile.game_mode { "ixg-game" } else { "ix-standard" },
    );

    if opts.run_after {
        if is_lib {
            return Err("cannot `run` a shared library project".into());
        }
        let status = Command::new(&out_path)
            .status()
            .map_err(|e| format!("failed to execute `{}`: {e}", out_path.display()))?;
        process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let opts = parse_args()?;
    let ext = opts
        .input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // 0. `ixc cache …` — incremental object cache maintenance
    if let Some(cmd) = opts.cache_cmd.clone() {
        let mut roots: Vec<PathBuf> = vec![incr_cache_root(&opts.input)];
        // project builds keep their cache next to the output directory
        if opts.input.is_dir() {
            let b = opts.input.join("build").join(".ixcache");
            if b.is_dir() {
                roots.push(b);
            }
        }
        let root = roots
            .iter()
            .find(|r| r.is_dir())
            .cloned()
            .unwrap_or_else(|| roots[0].clone());
        match cmd.as_str() {
            "clear" | "clean" => {
                let n = build_cache::clear_cache(&root)?;
                println!("[ixc] cache cleared: {} entries removed from `{}`", n, root.display());
            }
            "status" | _ => {
                let (bytes, files, profiles) = build_cache::cache_report(&root);
                println!(
                    "[ixc] cache `{}`: {} profile(s), {} file(s), {:.1} KiB",
                    root.display(),
                    profiles,
                    files,
                    bytes as f64 / 1024.0
                );
            }
        }
        return Ok(());
    }

    // 0a. `ixc graph <file.ix|file.ixproj>` — module dependency graph
    if opts.graph {
        return run_graph(&opts);
    }

    // 1. `.ixproj` multi-file project manifest
    if ext == "ixproj" {
        return run_project(&opts);
    }

    // 1a. `.ixcfg` typed zero-copy config validator / codegen
    if ext == "ixcfg" {
        let stem = opts.input.file_stem().and_then(|s| s.to_str()).unwrap_or("AppCfg");
        let camel: String = stem.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut ch = w.chars();
                match ch.next() {
                    Some(first) => first.to_ascii_uppercase().to_string() + ch.as_str(),
                    None => String::new(),
                }
            }).collect();
        let struct_name = if camel.is_empty() { "AppCfg".to_string() } else { camel };
        let (_, schema) = ixcfg::load_and_parse(&struct_name, &opts.input).map_err(|e| e.format_pretty())?;
        if opts.emit_c {
            let out = opts.output.unwrap_or_else(|| opts.input.with_extension("ixcfg.h"));
            fs::write(&out, ixcfg::emit_standalone_c(&schema)).map_err(|e| e.to_string())?;
            println!("[ixcfg] emitted C11 zero-copy header `{}` ({} fields)", out.display(), schema.fields.len());
            return Ok(());
        }
        if opts.emit_rs {
            let out = opts.output.unwrap_or_else(|| opts.input.with_extension("ixcfg.rs"));
            fs::write(&out, ixcfg::emit_win_rs_runtime(&schema)).map_err(|e| e.to_string())?;
            println!("[ixcfg] emitted Rust runtime `{}` ({} fields)", out.display(), schema.fields.len());
            return Ok(());
        }
        println!("[ixcfg] VALID `{}` -> struct `{}` ({} fields, zero-copy schema OK)",
            opts.input.display(), schema.struct_name, schema.fields.len());
        return Ok(());
    }

    // 1b. `.ixsh` IX Shell / Automation & Package Script
    if ext == "ixsh" {
        let src = fs::read_to_string(&opts.input)
            .map_err(|e| format!("cannot read `.ixsh` `{}`: {e}", opts.input.display()))?;
        let stem = opts
            .input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("ixsh_script");
        if opts.emit_c {
            let code = ixsh::emit_ixsh_standalone_c(stem, &src, opts.is_lib);
            if let Some(ref o) = opts.output {
                fs::write(o, code).map_err(|e| format!("write C failed: {e}"))?;
            } else {
                print!("{code}");
            }
            return Ok(());
        }
        if opts.emit_rs {
            let code = ixsh::emit_ixsh_standalone_win_rs(stem, &src, opts.is_lib);
            if let Some(ref o) = opts.output {
                fs::write(o, code).map_err(|e| format!("write RS failed: {e}"))?;
            } else {
                print!("{code}");
            }
            return Ok(());
        }
        // Interactive REPL shell mode
        if opts.shell_mode {
            let code = ixsh::run_ixsh_repl(Some(&opts.input))?;
            process::exit(code);
        }
        // Direct run (`ixc run script.ixsh` or `ixc script.ixsh` without `-o` / `--lib` / `--target`)
        if opts.run_after || (opts.output.is_none() && !opts.is_lib && !opts.target_explicit) {
            let cwd = opts
                .input
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));
            let (code, _) = ixsh::run_ixsh_file_in_proc(&opts.input, false, &cwd, opts.verbose)?;
            process::exit(code);
        }
        // Native compilation to standalone binary or C-ABI shared lib (.so / .dll) exporting `ixsh_exec()`
        let t0 = Instant::now();
        let out_path = opts
            .output
            .clone()
            .unwrap_or_else(|| default_output_path(&opts.input, opts.target, opts.is_lib));
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let eff_target = if opts.target == Target::Native && cfg!(windows) {
            Target::Windows
        } else {
            opts.target
        };
        match eff_target {
            Target::Windows => {
                let rs_code = ixsh::emit_ixsh_standalone_win_rs(stem, &src, opts.is_lib);
                compile_windows_rs_source(
                    &rs_code,
                    &out_path,
                    &opts.opt_level,
                    opts.is_lib,
                    opts.win_gui,
                    false,
                    opts.keep_temps,
                    opts.verbose,
                )?;
            }
            Target::Native | Target::Linux => {
                let c_code = ixsh::emit_ixsh_standalone_c(stem, &src, opts.is_lib);
                let c_path = out_path.with_extension("ixsh_tmp.c");
                fs::write(&c_path, &c_code).map_err(|e| format!("write temp C failed: {e}"))?;
                let prof = BuildProfile::default();
                let res = compile_native_c(&c_path, &out_path, &opts.opt_level, opts.is_lib, &prof, true, opts.verbose);
                if !opts.keep_temps {
                    let _ = fs::remove_file(&c_path);
                }
                res?;
            }
        }
        if opts.verbose {
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            eprintln!(
                "[ixsh] compiled `{}` -> `{}` ({sz} bytes) in {:.2} ms",
                opts.input.display(),
                out_path.display(),
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
        return Ok(());
    }

    // 2. `.ixs` cross-platform shader compiler
    if ext == "ixs" {
        let stgt = opts.emit_shader.ok_or_else(|| {
            "`.ixs` shader requires `--emit hlsl|glsl|spirv|spvasm` (optionally `--sm 5.0|6.0`, `--split-stages`)".to_string()
        })?;
        let written = shader::compile_shader_file(
            &opts.input,
            stgt,
            &opts.shader_sm,
            opts.output.as_deref(),
            opts.split_stages,
        )?;
        for p in written {
            println!("[ixs] compiled `{}` -> `{}`", opts.input.display(), p.display());
        }
        return Ok(());
    }

    // 3. `.ixh` header interface check (allows forward prototypes without bodies)
    if ext == "ixh" {
        let profile = BuildProfile::default();
        let dummy = PathBuf::from("/dev/null");
        let (loaded, _ir) = compile_code_bundle(
            &opts.input,
            &[],
            &dummy,
            opts.target,
            false,
            &opts.opt_level,
            false,
            None,
            profile,
            false,
            false,
            false,
            false,
            opts.verbose,
            true,
        )?;
        println!(
            "[ixh] interface `{}` OK (headers={}, cache_hits={})",
            opts.input.display(),
            loaded.header_files.len(),
            loaded.cache_hits
        );
        return Ok(());
    }

    // 4. `.ix` standard source or `.ixg` aggressive game/simulation module
    let mut profile = if ext == "ixg" || opts.force_game {
        BuildProfile::game()
    } else {
        BuildProfile::default()
    };
    if let Some(sm) = opts.simd_mode {
        profile.simd_mode = sm;
    }
    if opts.force_fast_math {
        profile.fast_math = true;
    }
    if opts.force_no_bounds {
        profile.no_bounds_checks = true;
    }

    if opts.emit_ir || opts.emit_c || opts.emit_rs {
        let t0 = Instant::now();
        let mut cache = AstCache::default();
        let loaded = parser::load_program_bundle(&opts.input, &[], &mut cache)
            .map_err(|e| e.format_pretty())?;
        let checked = sema::check_program_opts(&loaded.program, &loaded.sources, false)
            .map_err(|e| e.format_pretty())?;
        if loaded.has_game_modules {
            profile.game_mode = true;
            profile.fast_math = true;
            profile.no_bounds_checks = true;
            profile.align64 = true;
        }
        let ir_prog = ir::build_and_optimize_with_profile(&checked, profile);
        let text = if opts.emit_ir {
            ir::format_ir(&ir_prog)
        } else if opts.emit_c {
            CCodegen::generate(&ir_prog)
        } else {
            WinRsCodegen::generate(&ir_prog, opts.is_lib, opts.win_gui, opts.win_host.as_deref())
        };
        if let Some(ref o) = opts.output {
            fs::write(o, text).map_err(|e| format!("failed to write output: {e}"))?;
        } else {
            print!("{text}");
        }
        if opts.verbose {
            eprintln!("[ixc] emitted in {:.2} ms", t0.elapsed().as_secs_f64() * 1e3);
        }
        return Ok(());
    }

    let t0 = Instant::now();
    let out_path = opts
        .output
        .clone()
        .unwrap_or_else(|| default_output_path(&opts.input, opts.target, opts.is_lib));
    let (_loaded, _ir) = compile_code_bundle(
        &opts.input,
        &[],
        &out_path,
        opts.target,
        opts.is_lib,
        &opts.opt_level,
        opts.win_gui,
        opts.win_host.as_deref(),
        profile,
        false,
        false,
        false,
        opts.keep_temps,
        opts.verbose,
        false,
    )?;

    if opts.verbose {
        let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "[ixc] compiled `{}` -> `{}` ({sz} bytes) in {:.2} ms",
            opts.input.display(),
            out_path.display(),
            t0.elapsed().as_secs_f64() * 1e3
        );
    }

    if opts.run_after {
        if opts.is_lib {
            return Err("cannot `run` a shared library (--lib)".into());
        }
        let exec_path = if out_path.is_relative()
            && !out_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
            && out_path.parent().map(|p| p.as_os_str().is_empty()).unwrap_or(true)
        {
            PathBuf::from(".").join(&out_path)
        } else {
            out_path
        };
        let status = Command::new(&exec_path)
            .status()
            .map_err(|e| format!("failed to execute `{}`: {e}", exec_path.display()))?;
        process::exit(status.code().unwrap_or(1));
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err}");
        process::exit(1);
    }
}
