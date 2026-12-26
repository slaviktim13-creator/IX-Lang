# IX-Lang v1.4.0 — Native game-engine foundation

> **IX-Lang** — нативный компилирующий язык программирования: статическая типизация, SoA-структуры, AVX2/FMA из коробки, потоки ОС и ноль внешних зависимостей. Компилятор `ixc` написан на чистом Rust (`std` + ничего больше).

**Версия:** `1.4.0`  ·  **Дата:** 2026-12-25  ·  **Расширения:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg`  ·  **Происхождение сборки:** оригинальная веха (полный релиз)

## Что это за релиз

Фундамент игрового движка: настоящие потоки ОС и типизированные каналы, AVX2/FMA и библиотека 3D-математики, нативный Direct3D 11 с шейдерами SPIR-V, встроенный сборщик пакетов с инкрементальным кешем объектов.

## Возможности

### Потоки и параллелизм

* `spawn f(args) -> JoinHandle<T>` и `.join()` на реальных потоках ОС.
* Каналы `chan<T>()`, `send`, `.recv()` — MPMC, без ограничения размера, с проверкой типов.
* `parallel_for(start, end, |i| …)` с кражей работы, пул потоков, атомики, `num_threads`.
* `std::thread`: `thread_count`, `thread_partition`, флаги ожидания.

### SIMD и 3D-математика

* `f32x4`/`f32x8` с `+ - * /`, `.hsum()`, `.dot()`, `.sqrt()`, `v8_fma` → `vfmadd231ps`.
* `std::math3d`: `Vec3`, `Vec4`, `Quat`, `Mat4` — `perspective`, `look_at`, `rotation_y`.
* Единые соглашения: векторы-столбцы, все матрицы проверены против `Quat`.

### GPU и шейдеры

* `std::gpu`: D3D11 + DXGI swap chain, буферы, текстуры RGBA8/BC5/BC7, сэмплеры, состояния.
* `D3DCompile` в рантайме через `d3dcompiler_47.dll`.
* `.ixs` → SPIR-V (`--emit spirv`), модули проверены `spirv-val`.

### Пакеты

* Иерархические импорты `std::gpu`, `lib::net`; корни поиска от файла до зависимостей.
* Кеш объектов по содержимому: неизменённые модули не пересобираются.
* `ixc graph`, `ixc cache status|clear`, версии зависимостей в `.ixproj`.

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

## Сборка и запуск

### Готовые бинарники из архива

```bash
./bin/ixc --version        # Linux x86-64 (ELF64)
.\bin\ixc.exe --version     # Windows x86-64 (PE32+)
```

Проверенная строка версии:

```
ixc 1.4.0 (IX-Lang native compiler: .ix / .ixh / .ixg / .ixs / .ixproj / .ixsh / .ixcfg)
```

### Примеры

* `examples/01_d3d11_scene.ix + scene.ixs` — Нативная 3D-сцена: окно Win32 + Direct3D 11, встроенный шейдер, вращающийся куб, матрицы `Mat4`.
* `examples/02_parallel_avx2_bench.ix` — Бенчмарк 64 млн элементов: скаляр → AVX2 (`v8_fma`) → `parallel_for` по всем ядрам.
* `examples/03_native_window.ix` — Нативное окно и цикл кадров без Electron: `gpu_init`, `gpu_clear`, `gpu_present`, `gpu_title`.
* `examples/04_package/` — Пакет из двух модулей: `ixc build pkg.ixproj` с инкрементальным кешем объектов.

```bash
cd examples
ixc 01_d3d11_scene.ix -o demo
./demo
```

### Компилятор из исходников

```bat
cd IX-Lang_v1.4.0
build.bat                        & rem Windows: cargo + копия в bin\ixc.exe
```

```bash
make                             # Linux/macOS: сборка и печать версии
cargo build --release            # или напрямую, зависимостей нет
target/release/ixc --version
```

Требования: Rust 1.80+ для сборки самого компилятора, `cc`/`gcc`/`clang` (C11) — для нативного бэкенда Linux, `rustc` + `lld-link` — для кросс-сборки под Windows x64.

## Стандартная библиотека и расширения

| Расширение | Назначение |
| :--- | :--- |
| `.ix` | основные программы и системные утилиты |
| `.ixh` | интерфейсы и заголовки с проверкой прототипов |
| `.ixg` | игровые/симуляционные модули с профилем `--fast-math` |
| `.ixs` | кроссплатформенные шейдеры: HLSL, GLSL, SPIR-V |
| `.ixproj` | манифест проекта (аналог `Cargo.toml`) |
| `.ixsh` | автоматизация, шелл `ixsh>` и хуки сборки |
| `.ixcfg` | конфигурации нулевого копирования с проверкой схемы |

Стандартная библиотека: `std/thread.ix`, `std/simd.ix`, `std/math3d.ix`, `std/gpu.ix` (подключается через `import std::thread;` и т. д.).

## Проверка

Каждый архив собран и проверен на этой машине: бинарники запущены, примеры скомпилированы. Полный лог — в файле `ПРОВЕРКА.md`.

| Файл | Размер |
| :--- | ---: |
| `bin/ixc` | 2,505,296 Б |
| `bin/ixc.exe` | 1,817,600 Б |

## Состав архива

```
IX-Lang_v1.4.0/
├── README.md               этот файл
├── CHANGELOG.md            история версий
├── RELEASE_NOTES_v1.4.0.md  текст для страницы релиза на GitHub
├── ПРОВЕРКА.md             лог сборки и прогонов
├── build.bat               сборка из исходников под Windows
├── Makefile                сборка из исходников под Linux/macOS
├── Cargo.toml              манифест компилятора (версия внутри)
├── src/*.rs                полные исходники компилятора
├── std/                    стандартная библиотека этой вехи
├── examples/               рабочие примеры этой вехи
└── bin/                    ixc (Linux ELF64) и ixc.exe (Windows PE32+)
```

## Лицензия

MIT. Компилятор использует только `std` Rust, сторонних библиотек нет.
