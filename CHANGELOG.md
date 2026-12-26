# Журнал изменений IX-Lang
Полная история компилятора `ixc`: от первого рабочего компилятора (1.0.0) до фундамента игрового движка (1.4.0).

## 1.4.0 — Native game-engine foundation (2026-12-25)

Фундамент игрового движка: настоящие потоки ОС и типизированные каналы, AVX2/FMA и библиотека 3D-математики, нативный Direct3D 11 с шейдерами SPIR-V, встроенный сборщик пакетов с инкрементальным кешем объектов.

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

**Расширения файлов:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg`

## 1.3.5 — Конфигурации нулевого копирования (2026-12-23)

Седьмое расширение `.ixcfg` — схемы конфигурации нулевого копирования с проверкой диапазонов и типов, оконные хосты Win32 + Direct2D, `str_from_buf` для двоичных буферов, привязка extern-функций по asm-метке и сборка разделяемых библиотек `--lib`.

### `.ixcfg`
* Схема прямо в файле: `port: int(1024..65535) = 7878`, `gamma: float = 2.2`, `key: color = #203040`.
* Значения читаются из отображённого файла без разбора в куче — нулевое копирование.
* Проверка схемы: `ixc app.ixcfg` → `VALID … (N полей, zero-copy schema OK)`.

### Оконные хосты
* Win32 + Direct2D: окно, двойная буферизация, плавная перерисовка без мерцания.
* Откат на чистый GDI, если Direct2D/DirectWrite недоступны.

### Низкий уровень
* `str_from_buf(ptr, offset, len)` — строка поверх готового буфера, без копирования.
* Привязка extern по asm-метке: `extern "C" { #[link_name] … }` больше не нужна.
* `--lib` / `--shared` / `--dll` — разделяемые библиотеки с C-ABI.

**Расширения файлов:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`, `.ixcfg`

## 1.3.0 — Шестое расширение `.ixsh` (2026-12-21)

Автономный минималистичный шелл `ixsh>` и тихое встраивание скриптов в сборку, секция `[scripts]` с хуками `prebuild`/`postbuild`, сетевые команды (`fetch`, `websearch`, `install node.js`), C-ABI `ixsh_exec()` для `.so`/`.dll`.

### Два режима `.ixsh`
* Интерактивный `ixsh>`: `ixc shell` или бинарник с `--shell`, история в `~/.ixsh_history`.
* Тихий: `import "setup.ixsh";`, секция `[scripts]` или C-ABI `ixsh_exec()` — `silent=true`, на Windows `CREATE_NO_WINDOW`, ни одного всплывающего окна.

### Команды шелла
* `echo`, `fs mkdir/read/write/list/copy/del`, `env`, `exec`, `cd`, `pwd`.
* `fetch <url>`, `websearch <запрос>`, `install node.js`/`three.js`/npm/GitHub-релизов.
* Сборка самого шелла: ELF64 + `libcurl` на Linux, PE32+ + `WinHTTP` на Windows.

### Хуки сборки
* `[scripts] prebuild`, `postbuild`, `silent` в `.ixproj`.
* Приоритет флагов CLI `-O0/-O2/-O3` над значением из `.ixproj` исправлен.
* Расширение VS Code v1.3.0.

**Расширения файлов:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`, `.ixsh`

## 1.2.0 — Пять расширений экосистемы (2026-12-18)

Экосистема из пяти расширений: `.ix`, заголовки `.ixh` с include guard и сверкой прототипов, игровой профиль `.ixg` (`--fast-math`, `align64`, `no-bounds`), кроссплатформенные шейдеры `.ixs` (HLSL SM 5.0/6.0 и GLSL 450) и манифест проекта `.ixproj`.

### `.ixh` — заголовки
* Include guard по каноническому пути + кеш AST: двойного включения не бывает.
* Прототипы `fn f(x: i32) -> i32;` сверяются с реализацией, расхождение — ошибка `file:line:col`.
* Отдельная проверка интерфейса: `ixc header.ixh` без `main()`.

### `.ixg` — игровой профиль
* Автоматически включает `--fast-math`, `IX_ALIGN64` (64-байтовое выравнивание), `no-bounds`.
* `#pragma GCC ivdep` на горячих циклах, `-funroll-loops`, `-march` уровень AVX2.

### `.ixs` — шейдеры
* Один исходник → HLSL SM 5.0/6.0 (`--emit hlsl --sm 6.0`) и GLSL 450 (`--emit glsl`).
* `cbuffer : register(bN)`, `texture2d`/`sampler`, `@vertex`, `@pixel`, `@compute(x,y,z)`, `@loc(N)`.
* `--split-stages` делит вывод на `.vert.glsl` / `.frag.glsl` с уникальными биндингами.

### `.ixproj` — манифест
* Секции `[project]`, `[sources]`, `[shaders]`, `[build]`, `[simd]`.
* `ixc build project.ixproj` собирает мультифайловый проект и все шейдеры разом.
* Расширение VS Code v1.2.0: подсветка, задачи сборки, диагностика.

**Расширения файлов:** `.ix`, `.ixh`, `.ixg`, `.ixs`, `.ixproj`

## 1.1.0 — Рендер-примитивы и системный слой (2026-12-16)

Векторные 32bpp примитивы рендера (`fill`/`blend` по строкам и прямоугольникам), парсеры памяти с явным порядком байт, системные вызовы `os_*`, `str.len`, `let _ = …`, `#[derive(Clone, Copy)]` для SoA и графическая сборка `--subsystem windows` / `--win-host`.

### Рендер
* Векторная заливка 32bpp и альфа-смешение строк/прямоугольников: AVX2 на 8 пикселей за шаг.
* На этом слое построен `IX-TaskManager v2.0` — полноценное окно на IX-Lang.

### Системный слой
* `os_is_windows`, `os_access_exists`, `os_self_exe`, `os_file_read_into`, `os_dir_open/next/close`, `os_read_mem_rss/hwm`, `os_spawn_wait_ms`.
* `str_len`, `str_substr`, `str_byte`, `str_to_int`, `str_to_float` — работа со строками без копий.
* `let _ = expr;` — явно «результат не нужен».

### Сборка под Windows
* `--subsystem windows` — GUI-бинарник без консольного окна.
* `--win-host` — готовый оконный хост Win32 с двойной буферизацией.

**Расширения файлов:** `.ix`

## 1.0.0 — Первый компилятор (2026-12-14)

Базовый компилятор `ixc` на чистом Rust без внешних зависимостей: SoA-структуры, арены памяти, `simd each` на AVX2/FMA, `parallel each` на постоянном пуле потоков, бэкенды C11 и Windows MSVC, разделяемые библиотеки `.so`/`.dll`.

### Основы языка
* `fn main() -> i32`, `let`/`let mut`, `if`/`else`, `while`, `for i in 0..n`, `match`.
* Типы `i8…i64`, `u8…u64`, `f32`, `f64`, `bool`, `str`, `*T`, `f32x4`, `f32x8`.
* Структуры, `impl` с методами `self`, статические конструкторы `Type::new`.

### Производительность
* `soa` — структуры массивов с 64-байтовым выравниванием.
* `simd each q in tab { … }` — восемь элементов за инструкцию AVX2/FMA.
* `parallel each q in tab { … }` и `parallel_for(a, b, |i| …)` — все ядра, пул `IxParPool`.
* `mem_alloc` / `mem_free` — арена, ни сборки мусора, ни рантайма.

### Сборка
* Linux: `gcc -std=c11 -mavx2 -mfma` → ELF64.
* Windows: `rustc` + `lld-link` → PE32+ (MSVC CRT).
* `--lib` → `.so` / `.dll` с C-ABI.

**Расширения файлов:** `.ix`

---

## Дорожная карта

| Версия | Содержание | Состояние |
| :--- | :--- | :--- |
| `1.5.0` | Менеджер пакетов `.ixpkg`, реестр модулей, `ixc add`/`ixc publish` | в работе |
| `1.6.0` | Vulkan-бэкенд `.ixs` в рантайме, горячая перезагрузка шейдеров, отладчик в VS Code | план |
| `1.7.0` | Кросс-компиляция под Linux/ARM64 и macOS, единый `ixc build --target all` | план |
| `1.7.2` | LTS-ветка: стабилизация ABI, только исправления | план |
