# IX-Lang v1.5.0 — нативная база для игрового движка

**Игровой релиз.** Direct3D 12 и Vulkan рядом с D3D11, кеш шейдеров `.ixscache`,
FFI без накладных расходов, физика на AVX2 и всех ядрах, звуковой микшер с 3D,
упаковщик ресурсов `ixpak` и профайлер с GPU-таймерами.
Внешних зависимостей нет: один `ixc`, один бинарник, PE32+ или ELF.

<p align="center">
  <strong>Собственный нативный компилятор · реальные потоки ОС · аппаратный AVX2/FMA SIMD · Direct3D 11/12 · встроенный сборщик пакетов</strong>
</p>

<p align="center">
  <code>ixc 1.5.0</code> · ноль внешних зависимостей · ноль библиотек в рантайме · PE32+/ELF
</p>

---

## Что вошло в 1.4.0

| Столп | Что сделано |
| --- | --- |
| **1. Реальная многопоточность** | `spawn f(x) -> JoinHandle<T>`, `.join()`, типизированные каналы `chan<T>()` / `send` / `.recv()`, встроенный `parallel_for(start, end, \|i\| { … })` на все логические ядра, пул воркеров, `num_threads()`, атомики (`atomic_load_i64` / `atomic_store_i64` / `atomic_add_i64`), `yield_now()`, `time_ms()` / `time_ns()`. На Windows — `CreateThread` + `WaitForSingleObject` + `LOCK XADD`, на POSIX — `pthread_create`. |
| **2. Аппаратный SIMD + 3D-математика** | `f32x4` (SSE) и `f32x8` (AVX2): `+ - * /`, `hsum()`, `dot()`, `.sqrt()`, `v4()` / `v8()` / `v4_load` / `v8_load` / `v4_splat` / `v8_splat` / `v8_fma`, `.store()`. `std::math3d`: `Vec3`, `Vec4`, `Quat`, `Mat4` — `perspective`, `orthographic`, `look_at`, `rotation_y`, SIMD-умножение матриц. |
| **3. Нативный 3D / GPU** | `std::gpu`: устройство D3D11 + swap chain на нативном окне Win32, вершинные/индексные/константные буферы, текстуры RGBA8 / BC5 / BC7, привязка SRV в `t0`/`t1`, сэмплер linear/wrap, растеризатор solid/cull-none, `D3DCompile` из HLSL. Библиотеки `d3d11`, `dxgi`, `d3dcompiler`, `user32`, `gdi32` линкуются автоматически — никаких файлов сборки. `.ixs` компилируется из одного исходника в **HLSL**, **GLSL**, **SPIR-V** и ассемблер SPIR-V. |
| **4. Сборщик пакетов внутри компилятора** | Иерархические импорты `import std::gpu;` / `import my_lib::net;`, разрешение графа зависимостей с поиском циклов, кэш объектных модулей по каждому файлу (пересобирается только изменённое), `.ixproj [dependencies]` с версионными ограничениями, `ixc build проект.ixproj`, `ixc graph`, `ixc cache`. |

Всё из 1.3.5 сохранено: `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg` (конфиги без копирования), Win32 + Direct2D GUI-хосты, `str_from_buf`, pin-символы через `asm-label`, сборка `--lib` (DLL/SO).

---

## Быстрый старт

```bash
# 1. собрать компилятор (чистый Rust, только stdlib, без крейтов)
cargo build --release            # → target/release/ixc

# 2. первая программа
cat > hello.ix <<'EOF'
fn main() -> i32 {
    println("привет из IX-Lang 1.4.0");
    return 0;
}
EOF
./target/release/ixc run hello.ix

# 3. весь набор автотестов (118 проверок: язык, SIMD, потоки, шейдеры, пакеты)
python3 tests/run_tests.py
```

Если компилятор уже собран (в архиве есть `bin/ixc` и `bin/ixc.exe`), cargo не нужен:

```bash
IXC=bin/ixc python3 tests/run_tests.py
```

```bash
# 4. многофайловый проект с локальной зависимостью, инкрементальная сборка
ixc build demos/grom_bench/grom_bench.ixproj      # создаёт build/grom_scene.hlsl и build/grom_bench.exe
ixc graph demos/grom_bench/grom_bench.ixproj      # граф модулей + порядок сборки
ixc cache status
```

Кросс-сборка под Windows x64 — один флаг `--target windows-x64`.

---

## Обзор возможностей

### Реальные потоки

```rust
import std::thread;

fn row_sum(n: i64) -> i64 {
    let mut i: i64 = 0;
    let mut acc: i64 = 0;
    while i < n { acc = acc + i; i = i + 1; }
    return acc;
}

fn main() -> i32 {
    println(str_concat("ядер=", int_to_str(num_threads())));

    let h: JoinHandle<i64> = spawn row_sum(100000);
    let v: i64 = h.join();                       // ждёт поток ОС
    println(str_concat("сумма=", int_to_str(v)));

    let ch: chan<i64> = chan<i64>();             // типизированный канал
    send(ch, 4242);
    println(str_concat("принято=", int_to_str(ch.recv())));

    // параллельный цикл по всем ядрам
    let n: i64 = 20000000;
    let buf: *f64 = mem_alloc(n * 8) as *f64;
    parallel_for(0, n, |j| { buf[j] = (j as f64) * 0.5; });
    mem_free(buf as *u8);
    return 0;
}
```

Замыкание `parallel_for` захватывает значения по копии; общие данные меняются через указатели.
Диапазон делится на куски `n / (ядра * 8)` и потоки разбирают их атомарным инкрементом кур­сора —
нагрузка балансируется сама. Меньше 512 итераций — выполняется в вызывающем потоке.

### Аппаратный SIMD

```rust
fn main() -> i32 {
    let a: f32x4 = v4(1.0, 2.0, 3.0, 4.0);
    let b: f32x4 = v4(10.0, 20.0, 30.0, 40.0);
    let c: f32x4 = a + b;
    println(str_concat("hsum=", float_to_str(c.hsum())));
    println(str_concat("dot=",  float_to_str(a.dot(b))));

    let mut acc: f32x8 = v8_splat(0.0);
    let v: f32x8 = v8(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0);
    acc = v8_fma(v, v, acc);            // acc = v*v + acc — один vfmadd на 8 чисел
    println(str_concat("fma=", float_to_str(acc.hsum())));
    return 0;
}
```

В машинном коде появляются настоящие `vaddps` / `vmulps` / `vfmadd231ps` / `vhaddps` — проверить
можно так: `objdump -d программа.exe | grep vfmadd`.

### 3D-математика

```rust
import std::math3d;

fn main() -> i32 {
    let eye: Vec3 = Vec3::new(0.0, 2.0, -6.0);
    let view: Mat4 = Mat4::look_at(eye, Vec3::zero(), Vec3::new(0.0, 1.0, 0.0));
    let proj: Mat4 = Mat4::perspective(1.0472, 16.0 / 9.0, 0.1, 100.0);
    let wvp: Mat4 = proj.mul(view).mul(Mat4::rotation_y(0.7));

    let clip: Vec4 = wvp.mul_vec4(Vec4::new(0.0, 0.0, 0.0, 1.0));
    println(str_concat("ndc_x=", float_to_str(clip.x / clip.w)));
    println(str_concat("depth=", float_to_str(clip.z / clip.w)));   // 0..1, как в D3D
    return 0;
}
```

Соглашения: векторы-столбцы (`M · v`, как `mul(M, v)` в HLSL и `M * v` в GLSL), хранение по строкам,
правая система координат, глубина D3D `0..1`. `Mat4::rotation_y(θ)` и `Quat::from_axis_angle(+Y, θ)`
дают одинаковый результат.

### Нативный GPU и шейдеры

```rust
import std::gpu;

fn main() -> i32 {
    let h: i64 = gpu_init(1280, 720, "IX 1.4.0 — D3D11");
    if h == 0 { println("нет адаптера D3D11"); return 1; }

    let hlsl: str = read_file("build/scene.hlsl");          // создан ixc из scene.ixs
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

Шейдер `.ixs` (один файл → HLSL / GLSL / SPIR-V):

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
ixc --emit hlsl   scene.ixs     # → scene.hlsl  (Shader Model 5.0, уходит в D3DCompile)
ixc --emit glsl   scene.ixs     # → scene.glsl  (GLSL 4.50)
ixc --emit spirv  scene.ixs     # → scene.vs_main.vert.spv, scene.ps_main.frag.spv (Vulkan 1.0)
ixc --emit spvasm scene.ixs     # → читаемый ассемблер SPIR-V
```

Все сгенерированные SPIR-V модули проходят `spirv-val --target-env vulkan1.0`.

### Пакеты, модули, инкрементальная сборка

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
# правим один модуль → [ixc] incremental: 6 units (1 rebuilt, 5 cached)
ixc graph app.ixproj
# module graph: 4 modules, 3 edges
# build order: mathlib, util, gfx::color, main
```

Несовпадение версии зависимости — понятная ошибка:

```
dependency `gfx` requires version `9.9.9` but `./libs/gfx/gfx.ixproj` provides `1.2.0`
```

---

## Структура репозитория

```
ix-lang/
├── src/                компилятор (чистый Rust, только stdlib)
│   ├── lexer.rs parser.rs ast.rs sema.rs ir.rs
│   ├── codegen_c.rs    нативный бэкенд C11 (AVX2/FMA, разбиение на единицы для кэша)
│   ├── codegen_win_rs.rs  бэкенд Windows x64
│   ├── runtime14.rs    рантайм: потоки, каналы, SIMD, атомики
│   ├── gpu_rt.rs       устройство D3D11, swap chain, D3DCompile, состояния
│   ├── shader.rs + shader/spirv.rs   .ixs → HLSL / GLSL / SPIR-V
│   ├── project.rs modgraph.rs build_cache.rs ixcfg.rs ixsh.rs
│   └── main.rs         CLI (build / run / graph / cache / emit)
├── std/                math3d.ix · thread.ix · simd.ix · gpu.ix
├── demos/grom_bench/   живой бенчмарк 3D + потоки + SIMD (чистый IX-Lang)
├── tests/              118 автотестов + фикстуры проектов
├── docs/               справочники (англ.), docs/ru/ — по-русски
└── examples/           небольшие примеры
```

## Документация

**По-русски:**
- [docs/ru/справочник.md](docs/ru/справочник.md) — полный справочник: язык, потоки, SIMD, math3d, GPU, шейдеры, пакеты, совместимость
- [docs/ru/демо-grom-engine.md](docs/ru/демо-grom-engine.md) — как устроен бенчмарк и что он показывает

**English:** `docs/getting-started.md`, `docs/language.md`, `docs/threads.md`, `docs/simd.md`,
`docs/math3d.md`, `docs/gpu.md`, `docs/shaders.md`, `docs/packages.md`,
`docs/demo-grom-engine.md`, `docs/compatibility.md`.

## Автотесты

```
$ python3 tests/run_tests.py
checks: 118   passed: 118   failed: 0
ALL CHECKS PASSED
```

Группы: `selftest` (13 программ языка/SIMD/потоков) · `compiled` (нативные бинарники) ·
`crossbuild` (образы PE32+, таблицы импорта, наличие AVX2/FMA в дизассемблере) · `shaders`
(HLSL/GLSL/SPIR-V + `spirv-val`) · `projects` (разрешение зависимостей, кэш, поиск циклов) ·
`legacy` (`.ixcfg`, `.ixsh`) · `demo` · `cli`.

## Гарантии

* **Никаких внешних крейтов.** `Cargo.toml` без зависимостей, только `std`.
* **Никаких зависимостей у готовых бинарников**: libc/pthread/m на POSIX, kernel32/d3d11/dxgi/d3dcompiler/user32 на Windows.
* **Всё аппаратное, без эмуляции.** Потоки — потоки ОС, SIMD — SSE/AVX2/FMA, GPU — D3D11 через прямые vtable, `.ixs` даёт настоящие HLSL/GLSL/SPIR-V (проверено валидатором).
* **Обратная совместимость.** Все типы файлов, флаги и расширения 1.3.5 собираются и работают.
