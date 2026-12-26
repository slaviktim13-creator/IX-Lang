# IX-Lang v1.4.0 — Native game-engine foundation

**Дата:** 2026-12-25  ·  **Версия компилятора:** `1.4.0`  ·  **Расширения:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg`

Фундамент игрового движка: настоящие потоки ОС и типизированные каналы, AVX2/FMA и библиотека 3D-математики, нативный Direct3D 11 с шейдерами SPIR-V, встроенный сборщик пакетов с инкрементальным кешем объектов.

---

## Что нового

**Потоки и параллелизм**

* `spawn f(args) -> JoinHandle<T>` и `.join()` на реальных потоках ОС.
* Каналы `chan<T>()`, `send`, `.recv()` — MPMC, без ограничения размера, с проверкой типов.
* `parallel_for(start, end, |i| …)` с кражей работы, пул потоков, атомики, `num_threads`.
* `std::thread`: `thread_count`, `thread_partition`, флаги ожидания.

**SIMD и 3D-математика**

* `f32x4`/`f32x8` с `+ - * /`, `.hsum()`, `.dot()`, `.sqrt()`, `v8_fma` → `vfmadd231ps`.
* `std::math3d`: `Vec3`, `Vec4`, `Quat`, `Mat4` — `perspective`, `look_at`, `rotation_y`.
* Единые соглашения: векторы-столбцы, все матрицы проверены против `Quat`.

**GPU и шейдеры**

* `std::gpu`: D3D11 + DXGI swap chain, буферы, текстуры RGBA8/BC5/BC7, сэмплеры, состояния.
* `D3DCompile` в рантайме через `d3dcompiler_47.dll`.
* `.ixs` → SPIR-V (`--emit spirv`), модули проверены `spirv-val`.

**Пакеты**

* Иерархические импорты `std::gpu`, `lib::net`; корни поиска от файла до зависимостей.
* Кеш объектов по содержимому: неизменённые модули не пересобираются.
* `ixc graph`, `ixc cache status|clear`, версии зависимостей в `.ixproj`.

## Проверено в этом релизе

```
$ ixc --version
ixc 1.4.0 (IX-Lang native compiler: .ix / .ixh / .ixg / .ixs / .ixproj / .ixsh / .ixcfg)
```

Примеров собрано и запущено: **5 из 5**.

| Пример | Результат |
| :--- | :--- |
| `01_d3d11_scene.ix` | ✅ работает |
| `02_parallel_avx2_bench.ix` | ✅ работает |
| `03_native_window.ix` | ✅ работает |
| `scene.ixs` | ✅ работает |
| `04_package/pkg.ixproj` | ✅ работает |

## Установка

```bash
# Windows: распаковать и запустить сборку (нужен Rust)
build.bat

# Linux/macOS
make            # соберёт bin/ixc и напечатает версию
./bin/ixc --version
```

Готовые бинарники уже лежат в архиве:

* `bin/ixc.exe` — Windows x64 (PE32+), SHA-256 `c7d65d6cf1d52dc744e2ce3206b4d4cc305b4326541bd50c510de462e285728b`
* `bin/ixc` — Linux x86-64 (ELF64)

## Пример кода

```rust
import std::math3d;
import std::thread;

fn row_sum(n: i64) -> i64 {
    let mut i: i64 = 0; let mut acc: i64 = 0;
    while i < n { acc = acc + i; i = i + 1; }
    return acc;
}

fn main() -> i32 {
    let h1: JoinHandle<i64> = spawn row_sum(1000000);
    let h2: JoinHandle<i64> = spawn row_sum(10);
    println(str_concat("a=", int_to_str(h1.join())));

    let ch: chan<i64> = chan<i64>();
    send(ch, 42);
    println(str_concat("chan=", int_to_str(ch.recv())));

    let m: Mat4 = Mat4::rotation_y(1.5707963);
    let p: Vec4 = m.mul_vec4(Vec4::new(0.0, 0.0, 1.0, 1.0));
    println(str_concat("x=", float_to_str(p.x)));
    println(str_concat("потоков=", int_to_str(thread_count())));
    return 0;
}
```

## Состав архива

```
IX-Lang_v1.4.0/
├── README.md               описание релиза
├── CHANGELOG.md            история версий
├── RELEASE_NOTES_v1.4.0.md  этот файл
├── ПРОВЕРКА.md             лог сборки и прогонов
├── build.bat               сборка под Windows
├── Makefile                сборка под Linux/macOS
├── Cargo.toml              манифест компилятора
├── src/*.rs                полные исходники компилятора
├── std/                    стандартная библиотека
├── examples/               рабочие примеры этой вехи
└── bin/                    ixc (ELF64) и ixc.exe (PE32+)
```

**Лицензия:** MIT. Компилятор использует только `std` Rust — сторонних библиотек нет.
