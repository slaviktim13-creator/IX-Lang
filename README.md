# IX-Lang v1.4.0 — Native Systems & Game Engine Language

<p align="center">
  <strong>Self-hosting native compiler · real OS threads · hardware AVX2/FMA SIMD · Direct3D 11/12 · in-compiler package builder</strong><br>
  <strong>Компилятор с нативным бэкендом: реальные потоки ОС, аппаратный SIMD, Direct3D 11/12 и встроенный менеджер пакетов</strong>
</p>

<p align="center">
  <code>ixc 1.4.0</code> · zero runtime dependencies · zero external crates · PE32+/ELF output
</p>

---

## What's new in 1.4.0

| Pillar | Delivered |
| --- | --- |
| **1. Real parallelism** | `spawn f(x) -> JoinHandle<T>`, `.join()`, typed `chan<T>()` / `send` / `.recv()`, builtin `parallel_for(start, end, |i| { … })` that fans out across every logical core, worker pool, `num_threads()`, atomics (`atomic_load_i64` / `atomic_store_i64` / `atomic_add_i64` / CAS), `yield_now()`, `time_ms()` / `time_ns()`. Lowers to `CreateThread` + `SRWLOCK` + `LOCK XADD` on Windows and `pthread_create` + `pthread_mutex` on POSIX. |
| **2. Hardware SIMD + 3D math** | `f32x4` (SSE) and `f32x8` (AVX2): `+ - * /`, `hsum()`, `dot()`, `.sqrt()`, `v4()` / `v8()` / `v4_load` / `v8_load` / `v4_splat` / `v8_splat` / `v8_fma`, `.store()`. `std::math3d`: `Vec3`, `Vec4`, `Quat`, `Mat4` with `perspective`, `orthographic`, `look_at`, `rotation_y`, quaternion rotation and SIMD matrix multiply. |
| **3. Native 3D / GPU** | `std::gpu`: D3D11 device + swap chain on a native Win32 window, vertex/index/constant buffers, RGBA8 / BC5 / BC7 textures, SRV binding to `t0`/`t1`, linear-wrap sampler, solid/cull-none rasterizer state, `D3DCompile` from HLSL. `d3d11.lib`, `dxgi.lib`, `d3dcompiler.lib`, `user32.lib`, `gdi32.lib` are autolinked — no build system files. `.ixs` shaders compile from one source to **HLSL**, **GLSL**, **SPIR-V** and SPIR-V assembly. |
| **4. In-compiler package builder** | Hierarchical `import std::gpu;` / `import my_lib::net;`, dependency-graph resolution with cycle detection, per-translation-unit object caching (rebuild only changed files), `.ixproj [dependencies]` with semver constraints, `ixc build project.ixproj`, `ixc graph`, `ixc cache`. |

Everything from 1.3.5 is preserved: `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg` (zero-copy configs), Win32 + Direct2D GUI hosts, `str_from_buf`, `asm-label` extern prefixes, `--lib` shared libraries.

---

## Quick start

```bash
# 1. build the compiler (pure Rust stdlib, no crates)
cargo build --release            # → target/release/ixc

# 2. hello world
cat > hello.ix <<'EOF'
fn main() -> i32 {
    println("hello from IX-Lang 1.4.0");
    return 0;
}
EOF
./target/release/ixc run hello.ix

# 3. the full self-test suite (118 checks: language, SIMD, threads, shaders, packages)
python3 tests/run_tests.py
```

```bash
# 4. a multi-file project with a local dependency, built incrementally
ixc build demos/grom_bench/grom_bench.ixproj      # emits build/grom_scene.hlsl + build/grom_bench.exe
ixc graph demos/grom_bench/grom_bench.ixproj      # resolved module graph + build order
ixc cache status
```

Cross compilation to Windows x64 is one flag away (`--target windows-x64`); see [docs/build.md](docs/build.md).

---

## Feature tour

### Real threads

```rust
import std::thread;

fn row_sum(n: i64) -> i64 {
    let mut i: i64 = 0;
    let mut acc: i64 = 0;
    while i < n { acc = acc + i; i = i + 1; }
    return acc;
}

fn main() -> i32 {
    println(str_concat("cores=", int_to_str(num_threads())));

    let h: JoinHandle<i64> = spawn row_sum(100000);
    let v: i64 = h.join();                       // blocks on the OS thread handle
    println(str_concat("sum=", int_to_str(v)));

    let ch: chan<i64> = chan<i64>();             // typed channel, MPMC
    send(ch, 4242);
    println(str_concat("recv=", int_to_str(ch.recv())));

    // builtin data-parallel loop over every core
    let n: i64 = 20000000;
    let buf: *f64 = mem_alloc(n * 8) as *f64;
    parallel_for(0, n, |j| { buf[j] = (j as f64) * 0.5; });
    mem_free(buf as *u8);
    return 0;
}
```

`parallel_for` closures capture by value; mutate shared data through pointers. The loop body runs on a persistent worker pool sized to the logical core count.

### Hardware SIMD

```rust
fn main() -> i32 {
    let a: f32x4 = v4(1.0, 2.0, 3.0, 4.0);
    let b: f32x4 = v4(10.0, 20.0, 30.0, 40.0);
    let c: f32x4 = a + b;
    println(str_concat("hsum=", float_to_str(c.hsum())));
    println(str_concat("dot=",  float_to_str(a.dot(b))));

    let mut acc: f32x8 = v8_splat(0.0);
    let v: f32x8 = v8(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0);
    acc = v8_fma(v, v, acc);            // acc = v*v + acc — one vfmadd per 8 lanes
    println(str_concat("fma=", float_to_str(acc.hsum())));
    return 0;
}
```

Native codegen emits `vaddps` / `vmulps` / `vfmadd231ps` / `vhaddps`; verify with `objdump -d` on any built binary.

### 3D math

```rust
import std::math3d;

fn main() -> i32 {
    let eye: Vec3 = Vec3::new(0.0, 0.0, -5.0);
    let view: Mat4 = Mat4::look_at(eye, Vec3::zero(), Vec3::new(0.0, 1.0, 0.0));
    let proj: Mat4 = Mat4::perspective(1.0472, 16.0 / 9.0, 0.1, 100.0);
    let vp: Mat4 = proj.mul(view);
    let rot: Quat = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.5);
    let n: Vec3 = rot.rotate_vec3(Vec3::new(1.0, 0.0, 0.0));
    return 0;
}
```

### Native GPU + shaders

```rust
import std::gpu;

fn main() -> i32 {
    let h: i64 = gpu_init(1280, 720, "IX 1.4.0 — D3D11");
    if h == 0 { println("no D3D11 adapter"); return 1; }

    let hlsl: str = read_file("build/scene.hlsl");          // produced by `ixc` from scene.ixs
    let vs: i64 = gpu_vs(h, gpu_compile(h, hlsl, "vs_main", "vs_5_0"));
    let ps: i64 = gpu_ps(h, gpu_compile(h, hlsl, "ps_main", "ps_5_0"));

    let vb: i64 = gpu_vb(h, verts, bytes, 32);
    let ib: i64 = gpu_ib(h, indices, index_bytes);
    let cb: i64 = gpu_cb(h, 256);
    let tex: i64 = gpu_texture(h, 1024, 1024, GPU_FMT_BC7_UNORM, data, data_bytes);
    let _ = gpu_bind(h, tex);                                // t0/s0
    let _ = gpu_bind_slot(h, normal_map, 1);                 // t1

    let mut alive: bool = gpu_alive(h);
    while alive {
        gpu_clear(h, 0.05, 0.06, 0.08, 1.0);
        gpu_cb_update(h, cb, frame_params, 256);
        gpu_draw_indexed(h, vb, ib, cb, 32, index_count);
        gpu_present(h);
        alive = gpu_alive(h);
    }
    gpu_close(h);
    return 0;
}
```

`.ixs` shader source (one file → HLSL / GLSL / SPIR-V):

```rust
cbuffer SceneParams : register(b0) {
    mat4 world_view_proj;
    vec4 tint;
}

struct VsIn  { @loc(0) vec3 position : POSITION; @loc(1) vec2 uv : TEXCOORD0; }
struct VsOut { @builtin(position) vec4 clip_pos : SV_POSITION; @loc(0) vec2 uv : TEXCOORD0; }

@vertex
fn vs_main(inp: VsIn) -> VsOut {
    let mut o: VsOut;
    o.clip_pos = world_view_proj * vec4(inp.position.x, inp.position.y, inp.position.z, 1.0);
    o.uv = inp.uv;
    return o;
}

@pixel
fn ps_main(inp: VsOut) -> @loc(0) vec4 : SV_TARGET {
    return vec4(tint.x * inp.uv.x, tint.y * inp.uv.y, tint.z, 1.0);
}
```

```bash
ixc --emit hlsl   scene.ixs     # → scene.hlsl  (Shader Model 5.0, fed to D3DCompile at runtime)
ixc --emit glsl   scene.ixs     # → scene.glsl  (GLSL 4.50)
ixc --emit spirv  scene.ixs     # → scene.vs_main.vert.spv, scene.ps_main.frag.spv  (Vulkan 1.0, spirv-val clean)
ixc --emit spvasm scene.ixs     # → human-readable SPIR-V assembly
```

### Packages, modules, incremental builds

```toml
# app.ixproj
[project]
name = "my_game"
version = "0.1.0"
entry = "src/main.ix"

[dependencies]
gfx = { path = "libs/gfx", version = "1.2.0" }
net = "libs/net"

[shaders]
files  = ["shaders/scene.ixs"]
targets = ["hlsl"]
hlsl_model = "5.0"

[build]
target = "windows-x64"
opt = "O3"
simd = "avx2"
fast_math = true
output_dir = "build"
```

```bash
ixc build app.ixproj --verbose
# [ixproj] dependencies: 1 package(s), 4 module(s) resolved
# [ixc] incremental: 6 units (6 rebuilt, 0 cached) (units 2393.2 ms, link+cc 2393.0 ms, cache ./build/.ixcache/3454c2c574d6f4b8)
# edit one module → [ixc] incremental: 6 units (1 rebuilt, 5 cached)
ixc graph app.ixproj
# module graph: 4 modules, 3 edges
# build order: mathlib, util, gfx::color, main
```

---

## Repository layout

```
ix-lang/
├── src/                compiler (pure Rust stdlib)
│   ├── lexer.rs parser.rs ast.rs sema.rs ir.rs
│   ├── codegen_c.rs    C11 native backend (AVX2/FMA, per-unit split for caching)
│   ├── codegen_win_rs.rs  Windows x64 backend
│   ├── runtime14.rs    threads / channels / SIMD / atomics runtime
│   ├── gpu_rt.rs       D3D11 device, swap chain, D3DCompile, states
│   ├── shader.rs + shader/spirv.rs   .ixs → HLSL / GLSL / SPIR-V
│   ├── project.rs modgraph.rs build_cache.rs ixcfg.rs ixsh.rs
│   └── main.rs         CLI (build / run / graph / cache / emit)
├── std/                math3d.ix · thread.ix · simd.ix · gpu.ix
├── demos/grom_bench/   live 3D + threads + SIMD benchmark (pure IX-Lang)
├── tests/              114-check self-test suite + fixtures
├── docs/               language & subsystem reference
└── examples/           small programs
```

## Documentation

Русская документация: **[README_RU.md](README_RU.md)** (полный обзор), **[docs/ru/справочник.md](docs/ru/справочник.md)**
(справочник по всему языку и подсистемам), **[docs/ru/демо-grom-engine.md](docs/ru/демо-grom-engine.md)** (бенчмарк).

| Document | Contents |
| --- | --- |
| [docs/getting-started.md](docs/getting-started.md) | install, first program, CLI reference, targets |
| [docs/language.md](docs/language.md) | syntax reference: types, functions, structs, `impl`, pointers, casts, strings |
| [docs/threads.md](docs/threads.md) | `spawn`/`join`, channels, `parallel_for`, worker pool, atomics, `std::thread` |
| [docs/simd.md](docs/simd.md) | `f32x4`/`f32x8`, FMA, reductions, `std::simd` kernels |
| [docs/math3d.md](docs/math3d.md) | `Vec3`, `Vec4`, `Quat`, `Mat4`, conventions |
| [docs/gpu.md](docs/gpu.md) | `std::gpu` API, D3D11 objects, textures, states, binding |
| [docs/shaders.md](docs/shaders.md) | `.ixs` language, targets, cbuffers, resources, builtins |
| [docs/packages.md](docs/packages.md) | imports, `.ixproj`, `[dependencies]`, version constraints, cache, `graph` |
| [docs/demo-grom-engine.md](docs/demo-grom-engine.md) | the benchmark demo, how it works, measured numbers |
| [docs/compatibility.md](docs/compatibility.md) | everything carried over from 1.3.5 (`.ixcfg`, `.ixsh`, `.ixh`, `.ixg`, Win32/Direct2D) |

## Test status

```
$ python3 tests/run_tests.py
checks: 118   passed: 118   failed: 0
ALL CHECKS PASSED
```

Run it against a prebuilt compiler with `IXC=bin/ixc python3 tests/run_tests.py` (the release archive
ships `bin/ixc` for Linux x86-64 and `bin/ixc.exe` for Windows x86-64, so no `cargo` is needed to use
or test it).

Groups: `selftest` (13 programs) · `compiled` (native binaries) · `crossbuild` (PE32+ images, import tables, AVX2/FMA disassembly) · `shaders` (HLSL/GLSL/SPIR-V + `spirv-val`) · `projects` (dependency resolution, incremental cache, cycle detection) · `legacy` (`.ixcfg`, `.ixsh`) · `demo` · `cli`.

## Design guarantees

* **No external crates.** `Cargo.toml` lists no dependencies; the compiler uses only `std`.
* **No runtime dependencies** in produced binaries: libc/pthread/m on POSIX, kernel32/d3d11/dxgi/d3dcompiler/user32 on Windows.
* **Genuine hardware paths.** Threads are OS threads, SIMD is SSE/AVX2/FMA, GPU is D3D11 through raw vtables, `.ixs` emits real HLSL/GLSL/SPIR-V (validated with `spirv-val`).
* **Backwards compatible.** Every 1.3.5 file type, flag and extension still compiles and runs.

## License

Released with the IX-Lang toolchain sources in this repository.
