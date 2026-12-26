# Демо-бенчмарк Grom Engine

`demos/grom_bench/` — сквозное доказательство для 1.4.0: нативное окно с 3D-сценой, 60 000 частиц
на всех ядрах, ядро AVX2 для замера пропускной способности и живой вывод FPS/ГФЛОП/с в заголовке
окна. Всё на чистом IX-Lang, без движка, без сторонних библиотек и без системы сборки кроме самого `ixc`.

```
demos/grom_bench/
├── grom_bench.ixproj     манифест проекта ([shaders] + [build] target=windows-x64)
├── grom_scene.ixs        вершинный / пиксельный / вычислительный шейдеры (→ HLSL при сборке)
└── main.ix               окно, сцена D3D11, физика, SIMD-ядро, HUD
```

## Сборка и запуск

```bash
ixc build demos/grom_bench/grom_bench.ixproj
# [ixs]    emitted demos/grom_bench/build/grom_scene.hlsl (hlsl)
# [ixproj] OK in 1.1 s | binary: demos/grom_bench/build/grom_bench.exe (347136 bytes)

cd demos/grom_bench && ./build/grom_bench.exe      # Windows x64: открывается окно
```

На Linux/macOS тот же исходник собирается и выполняет CPU-половину бенчмарка (GPU-путь сообщает,
что D3D11 недоступен):

```bash
ixc run demos/grom_bench/main.ix
# Grom Engine bench — IX-Lang v1.4.0 | logical cores: 2
# physics (parallel_for, 2 cores): 0.31 ms  7.8 GFLOP/s effective
# SIMD f32x8 dot over 180000 floats: 0.029 ms  12.4 GFLOP/s  energy=811169.312500
# GPU: Direct3D 11 unavailable on this host (POSIX stub) — CPU benchmark only
```

## Что происходит в кадре (сборка под Windows)

1. **Физика на всех ядрах** — `parallel_for(0, 60000, |i| …)` интегрирует позицию/скорость с
   гравитацией, отскоком от пола и стен, записывая результат через указатели. Время меряется
   `time_ms()`.
2. **Пропускная способность SIMD** — `simd_dot8` по 180 000 чисел (3 компоненты × 60 000 частиц) на
   `f32x8` с FMA; результат пересчитывается в ГФЛОП/с и попадает в заголовок окна.
3. **Камера и матрицы** — `std::math3d`: `Mat4::translation(…).mul(Mat4::rotation_y(phase))`,
   `Mat4::look_at` для камеры по орбите, `Mat4::perspective`, `proj.mul(view).mul(world)`, загрузка в
   константный буфер через `Mat4::store`.
4. **Отправка на GPU** — `gpu_clear` → `gpu_cb_update` (256-байтный `SceneParams`) →
   `gpu_draw_indexed` (36 индексов, 6 граней) → `gpu_present`. Текстуры: процедурная шахматная
   RGBA8-карта альбедо и BC5-атлас нормалей, привязка `gpu_bind` (t0) и `gpu_bind_slot(…, 1)` (t1).
5. **HUD** — сглаженный FPS, число потоков и ГФЛОП/с выставляются в заголовок окна через `gpu_title`
   каждые 10 кадров.

Сама сцена: освещённый вращающийся куб с картой нормалей и светом сверху-слева, отрисованный
шейдерами `.ixs`, которые `ixc` превращает в HLSL, а рантайм отдаёт в `D3DCompile`.

## Шейдер (`grom_scene.ixs`)

Три точки входа в одном файле:

| Вход | Стадия | Работа |
| --- | --- | --- |
| `vs_main` | `vs_5_0` | преобразует позицию/нормаль матрицами WVP и world, передаёт UV |
| `ps_main` | `ps_5_0` | выборка альбедо и BC5-нормали, Ламберт + rim-подсветка, оттенок |
| `cs_clear` | `cs_5_0` | очищает `rwtexture2d`-цель группами 16×16×1 |

Проверенные выходы:

```bash
ixc --emit hlsl demos/grom_bench/grom_scene.ixs     # build/grom_scene.hlsl, Shader Model 5.0
ixc --emit spirv demos/grom_bench/grom_scene.ixs    # 3 модуля, все проходят spirv-val
```

## Факты о бинарнике (проверяются автотестом)

```
tests/run_tests.py demo
  PASS demo runs headless
  PASS demo reports thread count
  PASS demo reports SIMD throughput
  PASS demo project builds PE32+ binary
  PASS demo project emits HLSL from `.ixs`
  PASS demo exe links D3D11/D3DCompile/threads (347136 B)
```

`build/grom_bench.exe` — образ PE32+ x86_64, импортирует `d3d11.dll`
(`D3D11CreateDeviceAndSwapChain`), `D3DCOMPILER_47.dll` (`D3DCompile`), `USER32.dll` (окно) и
`KERNEL32.dll` (`CreateThread`, `WaitForSingleObject`). На целевой машине больше ничего не нужно.

## Числа

Замеры в песочнице на 2 ядрах (CPU-половина бенчмарка):

| Показатель | Значение |
| --- | --- |
| частиц | 60 000 |
| шаг физики (parallel_for, 2 потока) | 0.31 мс → ≈7.8 ГФЛОП/с |
| SIMD f32x8 dot по 180 000 чисел | 0.029 мс → ≈12.4 ГФЛОП/с |
| сборка (шейдер + 5 единиц + линковка) | 1.1 с «с нуля», 25 мс из кэша |

Стоимость кадра на CPU далеко ниже бюджета 16.6 мс даже на двух ядрах; на 12-поточном десктопе
шаг физики и SIMD-проход сокращаются пропорционально числу ядер.

## Как адаптировать

* `N_PART` (60 000) — масштаб симуляции.
* Замените `grom_scene.ixs` своим шейдером: манифест `[shaders] files` подхватит его автоматически,
  в `main.ix` нужно поменять только путь к HLSL и имена точек входа.
* Уберите `physics_step` / `simd_energy` — останется обычное 3D-окно, из которого можно растить
  рендерер.
