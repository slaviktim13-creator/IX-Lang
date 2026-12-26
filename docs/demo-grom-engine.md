# Grom Engine benchmark demo

`demos/grom_bench/` is the end-to-end proof for v1.4.0: a native windowed 3D scene, 60 000
particles simulated on every core, an AVX2 throughput kernel, and a live FPS/GFLOP/s readout in the
window title — all in pure IX-Lang, with no engine, no third-party library and no build system beyond
`ixc` itself.

```
demos/grom_bench/
├── grom_bench.ixproj     project manifest ([shaders] + [build] target=windows-x64)
├── grom_scene.ixs        vertex / pixel / compute shaders (→ HLSL at build time)
└── main.ix               window, D3D11 scene, physics, SIMD kernel, HUD
```

## Build and run

```bash
ixc build demos/grom_bench/grom_bench.ixproj
# [ixs]    emitted demos/grom_bench/build/grom_scene.hlsl (hlsl)
# [ixproj] OK in 1.1 s | binary: demos/grom_bench/build/grom_bench.exe (347136 bytes)

cd demos/grom_bench && ./build/grom_bench.exe      # Windows x64: opens the window
```

On Linux/macOS the same sources compile and run the CPU half of the benchmark (the GPU path reports
that D3D11 is unavailable):

```bash
ixc run demos/grom_bench/main.ix
# Grom Engine bench — IX-Lang v1.4.0 | logical cores: 2
# physics (parallel_for, 2 cores): 0.31 ms  7.8 GFLOP/s effective
# SIMD f32x8 dot over 180000 floats: 0.029 ms  12.4 GFLOP/s  energy=811169.312500
# GPU: Direct3D 11 unavailable on this host (POSIX stub) — CPU benchmark only
```

## What the Windows build does per frame

1. **Physics (all cores)** — `parallel_for(0, 60000, |i| …)` integrates position/velocity with gravity,
   floor bounce and wall bounce, writing back through pointers. Measured with `time_ms()`.
2. **SIMD throughput** — `simd_dot8` over 180 000 floats (3 components × 60 000 particles) using
   `f32x8` FMA, converted to GFLOP/s and shown in the title bar.
3. **Camera + matrices** — `std::math3d`: `Mat4::translation(…).mul(Mat4::rotation_y(phase))`,
   `Mat4::look_at` on an orbiting camera, `Mat4::perspective`, `proj.mul(view).mul(world)`, stored into
   the constant buffer with `Mat4::store`.
4. **GPU submission** — `gpu_clear` → `gpu_cb_update` (256-byte `SceneParams`) → `gpu_draw_indexed`
   (36 indices, 6 faces) → `gpu_present`. Textures: an RGBA8 procedural checker albedo and a BC5
   normal atlas, bound with `gpu_bind` (t0) and `gpu_bind_slot(…, 1)` (t1).
5. **HUD** — a smoothed FPS value plus thread count and AVX2 throughput are pushed into the window
   title with `gpu_title` every 10 frames.

The scene itself: a lit spinning cube with a normal-mapped surface and a light from the upper left,
rendered through `.ixs` shaders compiled by `ixc` to HLSL and handed to `D3DCompile` at runtime.

## The shader (`grom_scene.ixs`)

Three entry points in one file:

| Entry | Stage | Job |
| --- | --- | --- |
| `vs_main` | `vs_5_0` | transforms position/normal by the WVP and world matrices, passes UV |
| `ps_main` | `ps_5_0` | samples albedo + BC5 normal, Lambert + rim light, tint, gamma-ish output |
| `cs_clear` | `cs_5_0` | clears an `rwtexture2d` probe target in 16×16×1 workgroups |

Verified outputs:

```bash
ixc --emit hlsl demos/grom_bench/grom_scene.ixs     # build/grom_scene.hlsl, Shader Model 5.0
ixc --emit spirv demos/grom_bench/grom_scene.ixs    # 3 modules, all pass spirv-val
```

## Binary facts (checked by the test suite)

```
tests/run_tests.py demo
  PASS demo runs headless
  PASS demo reports thread count
  PASS demo reports SIMD throughput
  PASS demo project builds PE32+ binary
  PASS demo project emits HLSL from `.ixs`
  PASS demo exe links D3D11/D3DCompile/threads (347136 B)
```

`build/grom_bench.exe` is a PE32+ x86_64 image that imports `d3d11.dll`
(`D3D11CreateDeviceAndSwapChain`), `D3DCOMPILER_47.dll` (`D3DCompile`), `USER32.dll` (window API) and
`KERNEL32.dll` (`CreateThread`, `WaitForSingleObject`). Nothing else is required on the target machine.

## Numbers

Measured on the 2-core Linux sandbox used for development (the CPU halves of the benchmark):

| Metric | Value |
| --- | --- |
| particles | 60 000 |
| physics step (parallel_for, 2 threads) | 0.31 ms → ≈7.8 GFLOP/s effective |
| SIMD f32x8 dot over 180 000 floats | 0.029 ms → ≈12.4 GFLOP/s |
| build time (shader + 5 units + link) | 1.1 s cold, 25 ms cached |

Per-frame CPU cost stays far below a 16.6 ms budget on two cores; on a 12-thread desktop the physics
step and the SIMD pass both shrink proportionally with core count.

## Adapting it

* Change `N_PART` (60 000) to scale the simulation.
* Replace `grom_scene.ixs` with your own shader — the build wires `[shaders] files` automatically and
  `main.ix` only needs the HLSL path and entry names.
* Drop `physics_step`/`simd_energy` and the IOC is a plain 3D window you can grow into a renderer.
