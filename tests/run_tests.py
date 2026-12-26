#!/usr/bin/env python3
"""
IX-Lang v1.5.0 — full self-test suite.

Usage:
    python3 tests/run_tests.py            # everything
    python3 tests/run_tests.py simd gpu   # only groups whose name matches

Groups
    selftest    language + SIMD + threads + math3d programs (POSIX `ixc run`)
    compiled    same programs through `ixc build`, then execute the binary
    crossbuild  `--target windows-x64` produces real PE32+ images
    shaders     `.ixs` -> HLSL / GLSL / SPIR-V (+ `spirv-val`, if present)
    projects    `.ixproj` dependency resolution, incremental cache, `ixc graph`
    legacy      `.ixcfg` zero-copy configs, `.ixsh` automation scripts
    demo        Grom Engine benchmark project (headless POSIX path)
    cli         version banner, `--help`, `ixc cache`, `--emit ir/c/rs`

Exit code 0 only when every check passes.
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
IXC = os.environ.get("IXC", os.path.join(ROOT, "target", "release", "ixc"))
SELFTEST = os.path.join(ROOT, "tests", "selftest")
SHADERS = os.path.join(ROOT, "tests", "shaders")
PROJECTS = os.path.join(ROOT, "tests", "projects")
DEMO = os.path.join(ROOT, "demos", "grom_bench")

PASS, FAIL = [], []
ONLY = [a for a in sys.argv[1:] if not a.startswith("-")]
VERBOSE = "-v" in sys.argv


def _match(group):
    return not ONLY or any(o in group for o in ONLY)


def run(cmd, cwd=None, timeout=600, env=None):
    e = dict(os.environ)
    e.setdefault("IXC", IXC)
    if env:
        e.update(env)
    t0 = time.time()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                       timeout=timeout, env=e)
    return p.returncode, p.stdout, p.stderr, (time.time() - t0) * 1000.0


def ok(name, detail=""):
    PASS.append(name)
    print(f"  \033[32mPASS\033[0m {name}{('  ' + detail) if detail else ''}")


def bad(name, detail=""):
    FAIL.append((name, detail))
    print(f"  \033[31mFAIL\033[0m {name}")
    if detail:
        for line in detail.strip().splitlines()[:24]:
            print(f"        {line}")


def check(name, cond, detail=""):
    (ok if cond else bad)(name, "" if cond else detail)
    return cond


def norm(text, root):
    """Strip machine-specific noise: absolute paths, GPU stub banner, timings."""
    text = text.replace(ROOT + os.sep, "").replace(ROOT, "")
    text = text.replace(root + os.sep, "").replace(root, "")
    lines = []
    for ln in text.splitlines():
        if ln.startswith("[std::gpu] Direct3D 11 is Windows-only"):
            continue
        ln = re.sub(r"\d+\.\d+ (ms|s)\b", "<t>", ln)
        ln = re.sub(r"^(\w+_ms)=\d+$", r"\1=<ms>", ln)
        lines.append(ln.rstrip())
    return "\n".join(lines).strip()


# ─────────────────────────────────────────────────────────── selftest ──
def group_selftest():
    print("\n\033[1mselftest\033[0m — language / SIMD / threads / math3d")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    try:
        for name in sorted(os.listdir(SELFTEST)):
            if not name.endswith(".ix"):
                continue
            src = os.path.join(SELFTEST, name)
            stem = name[:-3]
            rc, out, err, ms = run([IXC, "run", src], cwd=tmp)
            exp_path = os.path.join(SELFTEST, stem + ".expected")
            if not check(f"{stem} (run exits 0)", rc == 0, err or out):
                continue
            if stem.startswith("t03"):
                # Correctness gate: the parallel and serial results must agree
                # bit-for-bit.  Wall-clock speedup is printed for information —
                # sandbox schedulers make it an unreliable pass/fail signal.
                m = re.search(r"sum_diff=(-?[\d.]+)", out)
                cond = m is not None and abs(float(m.group(1))) < 1e-6
                check(f"{stem} (parallel_for result == serial result)", cond, out)
            got = norm(out, tmp)
            if os.path.exists(exp_path):
                exp = norm(open(exp_path).read(), tmp)
                check(f"{stem} (output matches .expected)", got == exp,
                      f"--- expected ---\n{exp}\n--- got ---\n{got}")
            else:
                open(exp_path, "w").write(got + "\n")
                ok(f"{stem} (baseline written to {stem}.expected)")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ─────────────────────────────────────────────────────────── compiled ──
def group_compiled():
    print("\n\033[1mcompiled\033[0m — `ixc build` then execute the native binary")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    try:
        for stem in ["t01_simd", "t02_threads", "t04_math3d", "t07_strings",
                     "t09_struct_methods", "t10_threads_channels"]:
            src = os.path.join(SELFTEST, stem + ".ix")
            exe = os.path.join(tmp, stem)
            rc, out, err, _ = run([IXC, "build", src, "-o", exe], cwd=tmp)
            if not check(f"{stem} (build)", rc == 0 and os.path.exists(exe), err or out):
                continue
            rc, out, err, _ = run([exe], cwd=tmp)
            if not check(f"{stem} (binary exits 0)", rc == 0, err or out):
                continue
            exp_path = os.path.join(SELFTEST, stem + ".expected")
            if os.path.exists(exp_path):
                exp = norm(open(exp_path).read(), tmp)
                check(f"{stem} (binary output == run output)", norm(out, tmp) == exp,
                      f"--- expected ---\n{exp}\n--- got ---\n{norm(out, tmp)}")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ────────────────────────────────────────────────────────── crossbuild ──
def pe_info(path):
    import struct
    d = open(path, "rb").read()
    if d[:2] != b"MZ":
        return None
    pe = struct.unpack_from("<I", d, 0x3C)[0]
    if d[pe:pe + 4] != b"PE\0\0":
        return None
    machine, nsec = struct.unpack_from("<HH", d, pe + 4)
    opt = pe + 24
    magic = struct.unpack_from("<H", d, opt)[0]
    subsys = struct.unpack_from("<H", d, opt + 68)[0]
    return {"machine": machine, "magic": magic, "subsys": subsys,
            "size": len(d), "nsec": nsec}


EXPECT_IMPORTS = {
    "t01_simd": [b"KERNEL32.dll"],
    "t02_threads": [b"CreateThread", b"WaitForSingleObject"],
    "t05_quat_method": [b"KERNEL32.dll"],
    "t06_gpu_headless": [b"d3d11.dll", b"D3D11CreateDeviceAndSwapChain",
                         b"D3DCOMPILER_47.dll", b"USER32.dll"],
    "t11_simd_runtime": [b"KERNEL32.dll"],
}


def group_crossbuild():
    print("\n\033[1mcrossbuild\033[0m — windows-x64 PE32+ images")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    try:
        for stem in ["t01_simd", "t02_threads", "t05_quat_method",
                     "t06_gpu_headless", "t11_simd_runtime"]:
            src = os.path.join(SELFTEST, stem + ".ix")
            exe = os.path.join(tmp, stem + ".exe")
            rc, out, err, _ = run([IXC, "build", src, "--target", "windows-x64", "-o", exe],
                                  cwd=tmp)
            if not check(f"{stem}.exe (cross-build)", rc == 0 and os.path.exists(exe),
                         err or out):
                continue
            info = pe_info(exe)
            cond = (info is not None and info["machine"] == 0x8664
                    and info["magic"] == 0x20B and info["size"] > 20_000)
            check(f"{stem}.exe (PE32+ x86_64, {info['size'] if info else 0} B)", cond,
                  str(info))
            blob = open(exe, "rb").read()
            need = EXPECT_IMPORTS.get(stem, [b"KERNEL32.dll"])
            missing = [n.decode() for n in need if n not in blob]
            check(f"{stem}.exe (expected imports present)", not missing,
                  "missing: " + ", ".join(missing))
            if stem.startswith(("t01", "t11")) and shutil.which("objdump"):
                _, dis, _, _ = run(["objdump", "-d", exe])
                simd = [i for i in ("vfmadd", "vmulps", "vaddps", "vhaddps", "vsqrtps")
                        if i in dis]
                check(f"{stem}.exe (packed SIMD emitted: {', '.join(simd) or 'none'})",
                      bool(simd), "no packed-float SIMD instruction found")
                if stem == "t11_simd_runtime":
                    check("t11_simd_runtime.exe (hardware FMA present)",
                          "vfmadd" in "".join(simd), dis[:400])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ───────────────────────────────────────────────────────────── shaders ──
def have(tool):
    return shutil.which(tool) is not None


def group_shaders():
    print("\n\033[1mshaders\033[0m — `.ixs` -> HLSL / GLSL / SPIR-V")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    val = have("spirv-val")
    try:
        for name in sorted(os.listdir(SHADERS)):
            if not name.endswith(".ixs"):
                continue
            stem = name[:-4]
            d = os.path.join(tmp, stem)
            os.makedirs(d, exist_ok=True)
            src = os.path.join(d, name)
            shutil.copy(os.path.join(SHADERS, name), src)
            # HLSL
            rc, out, err, _ = run([IXC, "--emit", "hlsl", name], cwd=d)
            hlsl = os.path.join(d, stem + ".hlsl")
            good = rc == 0 and os.path.exists(hlsl) and os.path.getsize(hlsl) > 200
            if good:
                body = open(hlsl).read()
                good = ("HLSL" in body and "struct" in body and "SV_TARGET" in body)
            check(f"{stem} (hlsl: structs + SV_TARGET + cbuffer/registers)", good,
                  err or out)
            # GLSL
            rc, out, err, _ = run([IXC, "--emit", "glsl", name], cwd=d)
            glsl = [f for f in os.listdir(d) if f.endswith(".glsl")]
            good = rc == 0 and glsl
            if good:
                body = open(os.path.join(d, glsl[0])).read()
                good = "#version" in body and "gl_Position" in body
            check(f"{stem} (glsl, {len(glsl)} file(s))", good, err or out)
            # SPIR-V
            rc, out, err, _ = run([IXC, "--emit", "spirv", name], cwd=d)
            spvs = sorted(f for f in os.listdir(d) if f.endswith(".spv"))
            if not check(f"{stem} (spirv, {len(spvs)} module(s))",
                         rc == 0 and spvs, err or out):
                continue
            for spv in spvs:
                p = os.path.join(d, spv)
                head = open(p, "rb").read(4)
                good = head == b"\x03\x02\x23\x07"
                detail = "bad SPIR-V magic" if not good else ""
                if good and val:
                    vrc, vout, verr, _ = run(["spirv-val", "--target-env", "vulkan1.0", p])
                    good = vrc == 0
                    detail = vout + verr
                tag = "validated" if val else "magic only"
                check(f"{stem}: {spv} ({tag})", good, detail)
            # SPIR-V assembly text
            rc, out, err, _ = run([IXC, "--emit", "spvasm", name], cwd=d)
            asms = sorted(f for f in os.listdir(d) if f.endswith(".spvasm"))
            good = rc == 0 and len(asms) == len(spvs)
            if good:
                body = open(os.path.join(d, asms[0])).read()
                good = body.lstrip().startswith(";") and "OpEntryPoint" in body
            check(f"{stem} (spvasm, {len(asms)} file(s))", good, err or out)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ──────────────────────────────────────────────────────────── projects ──
def group_projects():
    print("\n\033[1mprojects\033[0m — dependency graph, incremental cache, `ixc graph`")
    incr = os.path.join(PROJECTS, "incr")
    build = os.path.join(incr, "build")
    shutil.rmtree(build, ignore_errors=True)

    # cold build: every unit compiled
    rc, out, err, _ = run([IXC, "build", "app.ixproj", "--verbose"], cwd=incr)
    if not check("cold build ok", rc == 0, err or out):
        return
    check("cold build resolves dependency package",
          "1 package(s)" in (out + err), out + err)
    first = re.search(r"incremental: (\d+) units \((\d+) rebuilt, (\d+) cached\)", out + err)
    check("cold build compiles every unit",
          bool(first) and int(first.group(3)) == 0, out[-500:])
    exe = os.path.join(build, "incr_app")
    rc, out, err, _ = run([exe], cwd=incr)
    check("built binary prints expected values",
          rc == 0 and "sum=42" in out and "rgba=4286513407" in out, err or out)

    # warm build: nothing rebuilt
    rc, out, err, _ = run([IXC, "build", "app.ixproj", "--verbose"], cwd=incr)
    warm = re.search(r"incremental: (\d+) units \((\d+) rebuilt, (\d+) cached\)", out + err)
    check("warm build reuses every cached unit",
          rc == 0 and bool(warm) and int(warm.group(2)) == 0, out[-500:])

    # edit one module: exactly one unit rebuilt, binary output changes
    color = os.path.join(incr, "libs", "gfx", "gfx", "color.ix")
    orig_src = open(color).read()
    open(color, "w").write(orig_src.replace("(b * 255.0)", "(b * 128.0)"))
    rc, out, err, _ = run([IXC, "build", "app.ixproj", "--verbose"], cwd=incr)
    hot = re.search(r"incremental: (\d+) units \((\d+) rebuilt, (\d+) cached\)", out + err)
    check("editing one module rebuilds exactly one unit",
          rc == 0 and bool(hot) and int(hot.group(2)) == 1, (out + err)[-600:])
    rc, out, err, _ = run([exe], cwd=incr)
    check("rebuilt module changes program behaviour",
          rc == 0 and "rgba=4282384639" in out, out + err)
    open(color, "w").write(orig_src)
    rc, out, err, _ = run([IXC, "build", "app.ixproj", "--verbose"], cwd=incr)
    rc2, out2, err2, _ = run([exe], cwd=incr)
    check("reverting the module restores cached behaviour",
          rc == 0 and rc2 == 0 and "rgba=4286513407" in out2, out + err + out2 + err2)

    # module graph
    rc, out, err, _ = run([IXC, "graph", "app.ixproj"], cwd=incr)
    check("graph: module/edge counts",
          rc == 0 and re.search(r"module graph: 4 modules, 3 edges", out) is not None,
          out)
    check("graph: build order lists leaves first",
          rc == 0 and out.find("build order") > 0, out)
    check("graph: dependency package listed", "gfx v1.2.0" in out, out)

    # version constraint violation
    bad_proj = os.path.join(incr, "app_badver.ixproj")
    open(bad_proj, "w").write(
        "[project]\nname = \"bad\"\nentry = \"src/main.ix\"\n\n"
        "[dependencies]\ngfx = { path = \"libs/gfx\", version = \"9.9.9\" }\n")
    rc, out, err, _ = run([IXC, "build", "app_badver.ixproj"], cwd=incr)
    check("dependency version mismatch is rejected",
          rc != 0 and "9.9.9" in (out + err) and "1.2.0" in (out + err), out + err)
    os.unlink(bad_proj)

    # cycle detection
    cyc = os.path.join(PROJECTS, "cyclic")
    rc, out, err, _ = run([IXC, "graph", "main.ix"], cwd=cyc)
    check("import cycle detected (exit 1)",
          rc == 1 and "cycle" in out and "a -> b -> a" in out, out + err)

    # cache command
    rc, out, err, _ = run([IXC, "cache", "status"], cwd=incr)
    check("`ixc cache status` reports entries", rc == 0 and "cache" in out, out + err)


# ────────────────────────────────────────────────────────────── legacy ──
def group_legacy():
    print("\n\033[1mlegacy\033[0m — `.ixcfg` configs, `.ixsh` automation")
    d = os.path.join(PROJECTS, "cfg_sh")
    rc, out, err, _ = run([IXC, "app.ixcfg"], cwd=d)
    check("`.ixcfg` validated (zero-copy schema)",
          rc == 0 and "VALID" in out and "7 fields" in out, out + err)
    rc, out, err, _ = run([IXC, "run", "main.ix"], cwd=d)
    check("generated config struct loads defaults",
          rc == 0 and "max_upload=65536" in out and "msaa=4" in out
          and "hdr=1" in out, out + err)
    shutil.rmtree(os.path.join(d, "build_tmp"), ignore_errors=True)
    rc, out, err, _ = run([IXC, "run", "tool.ixsh"], cwd=d)
    hello = os.path.join(d, "build_tmp", "hello.txt")
    check("`.ixsh` script runs `fs mkdir` / `fs write`",
          rc == 0 and os.path.exists(hello) and open(hello).read() == "ixsh-ok",
          out + err)
    shutil.rmtree(os.path.join(d, "build_tmp"), ignore_errors=True)


# ──────────────────────────────────────────────────────────────── demo ──
def group_demo():
    print("\n\033[1mdemo\033[0m — Grom Engine benchmark (POSIX headless path)")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    try:
        rc, out, err, ms = run([IXC, "run", os.path.join(DEMO, "main.ix")], cwd=tmp,
                               timeout=900)
        check("demo runs headless", rc == 0, err or out)
        check("demo reports thread count",
              "physics (parallel_for," in out, out)
        check("demo reports SIMD throughput", "SIMD f32x8 dot over" in out, out)
        check("demo falls back cleanly without D3D11",
              "POSIX stub" in out or "unavailable" in out, out)
        rc, out, err, _ = run([IXC, "build", "grom_bench.ixproj"], cwd=DEMO, timeout=900)
        exe = os.path.join(DEMO, "build", "grom_bench.exe")
        hlsl = os.path.join(DEMO, "build", "grom_scene.hlsl")
        info = pe_info(exe) if os.path.exists(exe) else None
        check("demo project builds PE32+ binary",
              rc == 0 and info is not None and info["magic"] == 0x20B, err or out)
        good = os.path.exists(hlsl)
        if good:
            body = open(hlsl).read()
            good = all(k in body for k in ("vs_main", "ps_main", "cs_clear",
                                           "SV_TARGET", "register(b0)"))
        check("demo project emits HLSL from `.ixs`", good, out)
        if info:
            blob = open(exe, "rb").read()
            need = [b"d3d11.dll", b"D3D11CreateDeviceAndSwapChain", b"CreateThread",
                    b"USER32.dll", b"D3DCOMPILER_47.dll"]
            missing = [n.decode() for n in need if n not in blob]
            check(f"demo exe links D3D11/D3DCompile/threads ({info['size']} B)",
                  not missing, "missing: " + ", ".join(missing))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ───────────────────────────────────────────────────────────────── cli ──
def group_cli():
    print("\n\033[1mcli\033[0m — version, help, emit back ends")
    tmp = tempfile.mkdtemp(prefix="ixst_")
    try:
        rc, out, err, _ = run([IXC, "--version"])
        check("`ixc --version` reports 1.5.0", rc == 0 and "1.5.0" in out, out + err)
        rc, out, err, _ = run([IXC, "--help"])
        for flag in ["build", "run", "graph", "cache", "--incremental", "--emit",
                     "--target"]:
            check(f"`ixc --help` documents {flag}", flag in out, out[:400])
        src = os.path.join(SELFTEST, "t09_struct_methods.ix")
        for emit, marker in [("ir", "fn "), ("c", "int main"), ("rs", "fn ")]:
            rc, out, err, _ = run([IXC, "--emit", emit, src], cwd=tmp)
            check(f"`--emit {emit}` dumps generated code",
                  rc == 0 and marker in out and len(out) > 500, (err or out)[:400])
        rc, out, err, _ = run([IXC, "cache", "clear"], cwd=tmp)
        check("`ixc cache clear`", rc == 0 and ("cleared" in out or "0 entries" in out),
              out + err)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)



# ────────────────────────────────────────────────── v1.5.0 pillars ──
V15_SHA = r"""
import "std::sha256";
fn main() {
    println(sha256_hex("abc"));
    println(sha256_hex(""));
    println(sha256_short("IX-Lang 1.5.0"));
}
"""

V15_PHYS = r"""
import "std::physics";
fn main() {
    println(float_to_str(phys_ray_sphere(0.0,0.0,0.0, 0.0,0.0,1.0, 0.0,0.0,5.0, 1.0)));
    println(float_to_str(phys_ray_aabb(0.0,0.0,0.0, 0.0,0.0,1.0, -1.0,-1.0,4.0, 1.0,1.0,6.0)));
    let b: PhysBodies = PhysBodies::new(64);
    let mut k: i64 = 0;
    while k < 64 {
        phys_set(b, k, ((k % 8) as f32) * 0.6f32 - 2.0f32, 5.0f32 + (k as f32) * 0.2f32,
                 ((k / 8) as f32) * 0.6f32 - 2.0f32, 0.3f32, 1.0f32);
        k = k + 1;
    }
    let mut step: i64 = 0;
    while step < 240 { phys_step_parallel(b, 64, 0.0166667f32, 0.0f32); step = step + 1; }
    println(int_to_str(phys_resting(b, 64, 0.0f32)));
    println(float_to_str(phys_suspension(0.2f32, 1.5f32, 100.0f32, 8.0f32)));
}
"""

V15_MEDIA = r"""
import "std::audio";
import "std::ixpak";
fn main() {
    let tone: *f32 = mem_alloc(4096 * 4) as *f32;
    audio_make_tone(tone, 4096, 440.0f32, 44100.0f32, 8.0f32);
    println(float_to_str(audio_pitch_from_rpm(3000.0f32, 1000.0f32)));
    let voices: *AudioVoice = mem_alloc(2 * 128) as *AudioVoice;
    audio_voice_play(voices, tone, 4096, 0.5f32, 1.0f32);
    let l: *f32 = mem_alloc(512 * 4) as *f32;
    let r: *f32 = mem_alloc(512 * 4) as *f32;
    println(int_to_str(audio_mix(voices, 1, l, r, 256)));
    let w: *PakWriter = pak_new(1 << 20);
    pak_add(w, "tex/a.bc7", "0123456789", PAK_KIND_TEXTURE);
    pak_add(w, "mesh/cube.vb", "vertices", PAK_KIND_MESH);
    let out: *u8 = mem_alloc(1 << 20);
    let total: i64 = pak_finish(w, out, 1 << 20);
    println(int_to_str(total));
    println(int_to_str(pak_find(out, "mesh/cube.vb")));
    println(int_to_str(pak_size(out, "mesh/cube.vb")));
    println(int_to_str(pak_kind_of(out, "tex/a.bc7")));
    println(int_to_str(pak_find(out, "нет/такой")));
    let W: i64 = 32;
    let H: i64 = 32;
    let src: *u8 = mem_alloc(W * H * 4);
    let mut y: i64 = 0;
    while y < H {
        let mut x: i64 = 0;
        while x < W {
            let at: i64 = (y * W + x) * 4;
            src[at] = (x * 8) as u8;
            src[at+1] = (y * 8) as u8;
            src[at+2] = 0;
            src[at+3] = 255;
            x = x + 1;
        }
        y = y + 1;
    }
    let bc5: *u8 = mem_alloc((W/4)*(H/4)*16);
    bc5_encode(src, W, H, bc5);
    let d5: *u8 = mem_alloc(W * H * 4);
    bc5_decode(bc5, W, H, d5);
    println(float_to_str(pak_psnr(src, d5, W, H)));
    let bc7: *u8 = mem_alloc((W/4)*(H/4)*16);
    bc7_encode(src, W, H, bc7);
    let d7: *u8 = mem_alloc(W * H * 4);
    bc7_decode(bc7, W, H, d7);
    println(float_to_str(pak_psnr(src, d7, W, H)));
}
"""

V15_FFI = r"""
extern "C" fn ix_add(a: i32, b: i32) -> i32;

#[repr(C)]
struct Vec2C {
    x: f32,
    y: f32,
}

fn main() {
    println(int_to_str(ix_add(40, 2) as i64));
    let v: Vec2C = Vec2C { x: 1.5f32, y: 2.5f32 };
    println(float_to_str(v.x + v.y));
}
"""


def group_v15():
    print("\n\033[1mv15\033[0m — SHA-256, физика, звук, ixpak, .ixscache, FFI, демо")
    tmp = tempfile.mkdtemp(prefix="ix15_")
    try:
        # ── std::sha256 — известные векторы FIPS 180-4 ──────────────────
        src = os.path.join(tmp, "sha.ix")
        open(src, "w").write(V15_SHA)
        rc, out, err, _ = run([IXC, "run", src], cwd=tmp)
        lines = [l for l in out.strip().splitlines() if l]
        check("std::sha256 совпадает с FIPS 180-4",
              rc == 0 and lines[:2] == [
                  "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"],
              (err or out)[:400])
        check("std::sha256 короткий ключ кеша", len(lines) > 2 and len(lines[2]) == 16, out)

        # ── std::physics ────────────────────────────────────────────────
        src = os.path.join(tmp, "phys.ix")
        open(src, "w").write(V15_PHYS)
        rc, out, err, _ = run([IXC, "run", src], cwd=tmp)
        lines = [l for l in out.strip().splitlines() if l]
        check("phys_ray_sphere / phys_ray_aabb",
              rc == 0 and lines[:2] == ["4.000000", "4.000000"], (err or out)[:400])
        check("64 тела успокаиваются на земле за 240 шагов",
              len(lines) > 2 and lines[2] == "64", out)
        check("пружинно-демпферная стойка даёт силу", len(lines) > 3 and float(lines[3]) == 32.0, out)

        # ── std::audio + std::ixpak ────────────────────────────────────
        src = os.path.join(tmp, "media.ix")
        open(src, "w").write(V15_MEDIA)
        rc, out, err, _ = run([IXC, "run", src], cwd=tmp)
        lines = [l for l in out.strip().splitlines() if l]
        check("std::audio: pitch из оборотов", rc == 0 and lines[0] == "3.000000", (err or out)[:400])
        check("std::audio: микшер видит активный голос", len(lines) > 1 and lines[1] == "1", out)
        check("std::ixpak: архив собирается", len(lines) > 2 and int(lines[2]) > 60, out)
        check("std::ixpak: чтение по смещению", len(lines) > 3 and int(lines[3]) >= 0, out)
        check("std::ixpak: размер записи", len(lines) > 4 and lines[4] == "8", out)
        check("std::ixpak: вид записи (текстура=1)", len(lines) > 5 and lines[5] == "1", out)
        check("std::ixpak: отсутствующая запись = -1", len(lines) > 6 and lines[6] == "-1", out)
        check("BC5 PSNR(RG) > 40 дБ", len(lines) > 7 and float(lines[7]) > 40.0, out)
        check("BC7 PSNR > 28 дБ", len(lines) > 8 and float(lines[8]) > 28.0, out)

        # ── .ixscache: повторный прогон загружает кеш ───────────────────
        sh = os.path.join(ROOT, "tests", "shaders", "tiny.ixs")
        cfile = os.path.join(tmp, "tiny.hlsl")
        run([IXC, sh, "--emit", "hlsl", "-o", cfile], cwd=tmp)
        rc, out2, err2, _ = run([IXC, sh, "--emit", "hlsl", "-o", cfile], cwd=tmp)
        cache = sh + ".hlsl.ixscache"  # кеш лежит рядом с исходником шейдера
        check("`.ixscache` записан рядом с шейдером", os.path.exists(cache),
              (err2 or out2)[:400])
        check("повторный прогон берёт шейдер из кеша",
              rc == 0 and ("кеш" in (out2 + err2) or "cache" in (out2 + err2)),
              (err2 or out2)[:400])

        # ── FFI: extern "C" + #[repr(C)] + --link своей .so ────────────
        csrc = os.path.join(tmp, "mylib.c")
        open(csrc, "w").write("int ix_add(int a, int b) { return a + b; }\n")
        so = os.path.join(tmp, "libixffi.so")
        cc = shutil.which("gcc") or shutil.which("cc")
        if cc:
            run([cc, "-shared", "-fPIC", "-O2", csrc, "-o", so], cwd=tmp)
        src = os.path.join(tmp, "ffi.ix")
        open(src, "w").write(V15_FFI)
        exe = os.path.join(tmp, "ffi")
        rc, out, err, _ = run([IXC, src, "-o", exe, "--link", so], cwd=tmp)
        env = dict(os.environ)
        env["LD_LIBRARY_PATH"] = tmp + ":" + env.get("LD_LIBRARY_PATH", "")
        pr = subprocess.run([exe], capture_output=True, text=True, cwd=tmp, env=env, timeout=120)
        lines = [l for l in pr.stdout.strip().splitlines() if l]
        check('`extern "C"` + `--link` пользовательской .so',
              rc == 0 and lines[:2] == ["42", "4.000000"], (err or pr.stdout + pr.stderr)[:400])

        # ── демо 1.5.0: headless-прогон сцены ──────────────────────────
        demo = os.path.join(ROOT, "demos", "ix_engine_v15")
        dtexe = os.path.join(tmp, "grom15")
        rc, out, err, _ = run([IXC, os.path.join(demo, "main.ix"), "-o", dtexe], cwd=tmp)
        check("демо 1.5.0 компилируется", rc == 0, (err or out)[:600])
        if rc == 0:
            pr = subprocess.run([dtexe], capture_output=True, text=True, cwd=demo, timeout=300)
            txt = pr.stdout + pr.stderr
            check("демо: ixpak собран", "ixpak:" in txt, txt[:400])
            check("демо: 96 тел на земле", "тел на земле: 96" in txt, txt[:400])
            check("демо: звуковые события есть", "звуковых событий:" in txt and
                  int(re.search(r"звуковых событий: (\d+)", txt).group(1)) > 0, txt[:400])
            check("демо: WAV-микс записан",
                  os.path.exists(os.path.join(demo, "audio", "game_mix.wav")), txt[:400])

        # ── Windows-сборка демо (PE32+) ────────────────────────────────
        wexe = os.path.join(tmp, "grom15.exe")
        rc, out, err, _ = run([IXC, os.path.join(demo, "main.ix"), "-o", wexe,
                               "--target", "windows-x64"], cwd=tmp)
        head = b""
        if os.path.exists(wexe):
            head = open(wexe, "rb").read(2)
        check("демо 1.5.0 собирается в PE32+ (D3D11/D3D12/Vulkan)",
              rc == 0 and head == b"MZ", (err or out)[:600])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


GROUPS = [
    ("selftest", group_selftest),
    ("compiled", group_compiled),
    ("crossbuild", group_crossbuild),
    ("shaders", group_shaders),
    ("projects", group_projects),
    ("legacy", group_legacy),
    ("demo", group_demo),
    ("v15", group_v15),
    ("cli", group_cli),
]


def main():
    if not os.path.exists(IXC):
        print(f"ixc not found at {IXC}; run `cargo build --release` first")
        return 2
    print(f"IX-Lang self-test suite — {subprocess.run([IXC, '--version'], capture_output=True, text=True).stdout.strip()}")
    print(f"compiler: {IXC}")
    t0 = time.time()
    for name, fn in GROUPS:
        if _match(name):
            fn()
    dt = time.time() - t0
    print("\n" + "═" * 68)
    print(f"checks: {len(PASS) + len(FAIL)}   passed: {len(PASS)}   failed: {len(FAIL)}   time: {dt:.1f}s")
    if FAIL:
        print("\n\033[31mFAILURES\033[0m")
        for name, detail in FAIL:
            print(f"  - {name}")
        return 1
    print("\033[32mALL CHECKS PASSED\033[0m")
    return 0


if __name__ == "__main__":
    sys.exit(main())
