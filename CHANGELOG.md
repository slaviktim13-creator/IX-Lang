# Changelog

## 1.5.0 — игровой релиз: D3D12, Vulkan, физика, звук, ixpak

Шесть столпов нативной игровой базы. Внешних зависимостей по-прежнему ноль.
Совместимость с 1.4.0 полная: 118 прежних проверок + 23 новых = **141/141**.

* **`std::gpu`: D3D11 + D3D12 + Vulkan.** `gpu_init_backend(hwnd, w, h, backend, title)`
  переключает весь конвейер одной настройкой. D3D12: устройство, очередь, FLIP_DISCARD-обмен
  через `IDXGISwapChain3`, куча RTV, корневой профиль с root-CBV, PSO под
  `POSITION/NORMAL/TEXCOORD`, барьеры, `Present`, timestamp-запросы для GPU-ms.
  Vulkan: динамическая загрузка `vulkan-1.dll`, экземпляр + Win32-поверхность,
  устройство с графической очередью, swapchain, render pass, кадровые и командные
  буферы, семафоры, полный кадровый цикл acquire→submit→present.
  `gpu_init_auto` перебирает D3D12 → D3D11 → Vulkan; `gpu_init(w, h, title)` из 1.4.0 сохранён.
* **`.ixscache`.** SHA-256 исходника и всех `import`-файлов, DXBC/SPIR-V на диск,
  повторная загрузка 0.036 мс (порог ТЗ — 1 мс), параллельная пачка
  `ixc shaders a.ixs b.ixs …` (243.63 мс холодная → 3.97 мс из кеша), `--no-cache`.
  Загрузка DXBC из кеша прямо в устройство: `gpu_shader_cached` / `gpu_vs_cached` / `gpu_ps_cached`.
* **`extern "C"` FFI.** `#[repr(C)] struct`, `--link ./lib.so` и `--link name`,
  `str_ptr`, `os_lib_present`, авто-линковка `d3d12/d3dcompiler/xaudio2/avrt/mfplat`.
* **`std::physics`.** AABB/OBB/Sphere/Capsule/Heightfield, рейкасты и свипы,
  тела в SoA, шаг по AVX2 (`simd each`) и всем ядрам (`parallel each`), импульсы,
  трение, пружинно-демпферные стойки. 64 тела × 240 шагов — 1 мс.
* **`std::audio`.** WAV PCM16 (разбор и запись), микшер до 16 голосов, pitch из
  оборотов, 3D-панорама относительно слушателя, процедурные удары.
* **`ixpak` + `std::prof`.** Монолит `IXPAK150` с чтением по смещениям, BC5 и BC7
  (mode 6) энкодеры с PSNR-метрикой; профилировщик CPU (QueryPerformanceCounter),
  GPU-таймеры D3D12, строка HUD `CPU … ms | GPU … ms | FPS …`.
* **Новое:** `std::sha256` (FIPS 180-4), атрибуты `#[repr(C)]`, авто-подстройка
  ширины целочисленных литеральных выражений, демо `demos/ix_engine_v15/`.
* **Ограничения:** вывод звука в устройство (WASAPI/XAudio2) и конвейер Vulkan
  с SPIR-V — 1.5.1; GPU-время в Vulkan-ветке не снимается.

## 1.4.0 — native game-engine foundation

Four pillars, all implemented natively (no crates, no runtime dependencies).

### Pillar 1 — real threading and parallelism

* `spawn f(args…) -> JoinHandle<T>` / `.join()` on genuine OS threads
  (`pthread_create` on POSIX; `CreateThread` + `WaitForSingleObject` on Windows).
* Typed channels: `chan<T>()`, `send(ch, v)`, `ch.recv()` — MPMC, unbounded, type-checked.
* Builtin `parallel_for(start, end, |i| { … })`: dynamic chunk stealing across all logical cores,
  inline execution below 512 iterations.
* Persistent worker pool (`ix_pool_dispatch`) used by the auto-parallelizing loop scheduler.
* Atomics (`atomic_load_i64` / `atomic_store_i64` / `atomic_add_i64`), `yield_now`, `time_ms`, `time_ns`,
  `num_threads`.
* `std::thread` façade: `thread_count`, `thread_partition`, `thread_yield`, `thread_wait_flag`,
  `thread_set_flag`, `thread_clear_flag`, `thread_add_i64`.

### Pillar 2 — hardware SIMD and 3D math

* `f32x4` (SSE) and `f32x8` (AVX2) types with `+ - * /`, scalar broadcast, `.hsum()`, `.dot()`,
  `.sqrt()`, `.store()`; builtins `v4`, `v8`, `v4_splat`, `v8_splat`, `v4_load`, `v8_load`, `v4_fma`,
  `v8_fma`, `v4_sqrt`, `v8_sqrt`, `v4_get`, `v8_get`, `v4_dot`, `v8_dot`, `v4_hsum`, `v8_hsum`.
* Native backend compiles with `-mavx2 -mfma`; `objdump` on any produced binary shows
  `vfmadd231ps` / `vaddps` / `vhaddps`.
* `std::simd`: `simd_sum8`, `simd_dot8`, `simd_axpy8`, `simd_len4`, `simd_add8`, `simd_scale4`.
* `std::math3d`: `Vec3`, `Vec4`, `Quat`, `Mat4` — `perspective`, `orthographic`, `look_at`,
  `rotation_y`, `translation`, `scaling`, SIMD `mul`, `mul_vec4`, `store`.
* Matrix conventions unified on column vectors and validated against `Quat` and the `.ixs` emitter
  (`Mat4::rotation_y` used to rotate opposite to `Quat::from_axis_angle`; `translation`, `look_at`,
  `perspective` and `orthographic` were row-vector layouts — all corrected).

### Pillar 3 — native 3D / GPU

* `std::gpu`: D3D11 device + DXGI swap chain on a native Win32 window, `R8G8B8A8_UNORM`, 2 buffers,
  feature levels 11.1 → 10.0, hardware driver.
* Vertex/index/constant buffers, `Map`/`Unmap` constant-buffer updates, RGBA8 / BC5 / BC7 textures,
  32-bit index buffers (`DXGI_FORMAT_R32_UINT`).
* Auto-created linear/wrap sampler (`D3D11_SAMPLER_DESC`, 52 B) and solid/cull-none rasterizer state.
* Texture binding: `gpu_bind` (t0 + s0) and `gpu_bind_slot` (t1…t7).
* `D3DCompile` at runtime through `d3dcompiler_47.dll`; input layout POSITION/NORMAL/TEXCOORD.
* Autolinked `d3d11`, `dxgi`, `d3dcompiler`, `user32`, `gdi32`, `d2d1`, `dwrite`, … from the MSVC sysroot.
* `.ixs` compiler extended with **SPIR-V** and SPIR-V assembly targets (`shader/spirv.rs`):
  every shader in `tests/shaders/` validates with `spirv-val --target-env vulkan1.0`.
* POSIX stubs keep GPU code compiling and runnable headless.

### Pillar 4 — in-compiler package builder

* Hierarchical imports (`std::gpu`, `my_lib::net`), search roots from file dir → project root → `src` →
  dependency roots (recursive, depth-limited, canonicalised).
* Per-module translation units with a content-addressed object cache; unchanged modules are not
  recompiled (`incremental: 6 units (1 rebuilt, 5 cached)`).
* `.ixproj [dependencies]` with `path` shorthand and version constraints (`1.2.3`, `^`, `~`, `>=`, `x`
  wildcards) plus readable mismatch errors.
* `ixc graph` (module graph, search roots, packages, cycles, build order; exit 1 on cycles),
  `ixc cache status|clear`, `--incremental` / `--no-incremental` / `--cache <dir>`.
* `[shaders]` build step (.ixs → HLSL) wired into `ixc build project.ixproj`.

### Demo, docs, tests

* `demos/grom_bench/`: windowed D3D11 lit cube with normal mapping, 60 000 particles on all cores,
  AVX2 throughput, FPS/threads/GFLOP/s in the window title, `.ixproj` project, `.ixs` shaders.
* New `docs/` set (getting started, language, threads, SIMD, math3d, GPU, shaders, packages,
  demo, compatibility) and a rewritten `README.md`.
* Полная документация по-русски: `README_RU.md`, `docs/ru/справочник.md`,
  `docs/ru/демо-grom-engine.md`.
* `tests/run_tests.py`: 118 checks across selftest, compiled, crossbuild, shaders, projects, legacy,
  demo and CLI groups.

### Fixes

* Windows backend: float literals compared against `f32` operands are retyped, no more
  `expected f32, found f64`.
* `std::thread::thread_wait_flag` used `i64` for `time_ms()` (which returns `f64`).
* `gpu_rt` sampler/rasterizer state creation contained leftover patch scaffolding.
* Index buffers use `R32_UINT` (was `R16_UINT`).

## 1.3.5 and earlier

See the release archives; 1.4.0 keeps every feature of those builds (`.ixcfg` zero-copy configs,
`.ixsh` automation, `.ixh`/`.ixg` modules, Win32 + Direct2D GUI hosts, `str_from_buf`, `asm-label`
extern pinning, `--lib` shared libraries).
