# IX-Lang v1.5.0 — игровой релиз: D3D12, Vulkan, физика, звук, ixpak

**Дата:** 21 декабря 2026
**Компилятор:** `ixc 1.5.0` — `.ix / .ixh / .ixg / .ixs / .ixproj / .ixsh / .ixcfg`
**Совместимость:** 100 % с 1.4.0 — все 118 прежних автотестов проходят без изменений, к ним добавлены 23 новых (итого **141/141**).

Это первый релиз, в котором IX-Lang — не только язык с SIMD и потоками, но и **полноценный нативный фундамент под движок «Grom Engine»**: шесть столпов ниже реализованы на чистом IX-Lang и Rust-рантайме без единой внешней зависимости (нет `windows-rs`, нет `vulkano`, нет `glam`, нет `stb_image`).

---

## Столп 1. `std::gpu`: Direct3D 11 + **Direct3D 12** + **Vulkan**

Одна настройка переключает весь конвейер:

```rust
import "std::gpu";

let g: i64 = gpu_init_backend(0, 1280, 720, GPU_BACKEND_D3D12, "Моя игра");
// GPU_BACKEND_D3D11 = 0, GPU_BACKEND_D3D12 = 1, GPU_BACKEND_VULKAN = 2
if g == 0 { /* устройство недоступно — headless-режим или другой бэкенд */ }
```

Дополнительно: `gpu_init_auto(w, h, title)` перебирает D3D12 → D3D11 → Vulkan, `gpu_init(w, h, title)` из 1.4.0 сохранён без изменений (D3D11), `gpu_active_backend`, `gpu_backend_label`, `gpu_gpu_ms`.

### Direct3D 12 (`src/gpu12.rs`, ~900 строк)
Реальные COM-вызовы по точным слотам vtables и смещениям структур Windows SDK (смещения проверены отдельной программой на C, layout зафиксирован в комментариях модуля):

* `D3D12CreateDevice` → `ID3D12Device`, `CreateCommandQueue`, `CreateCommandAllocator`, `CreateCommandList`;
* `IDXGIFactory2::CreateSwapChainForHwnd` → `IDXGISwapChain3` (FLIP_DISCARD, 2 буфера), `GetCurrentBackBufferIndex`;
* куча дескрипторов RTV (`GetCPUDescriptorHandleForHeapStart`), render target view на оба буфера;
* корневой профиль (`D3D12SerializeRootSignature` + `CreateRootSignature`), один root-CBV на `b0`;
* PSO под вершину `POSITION float3 @0 / NORMAL float3 @12 / TEXCOORD float2 @24` (`D3D12_GRAPHICS_PIPELINE_STATE_DESC`, 656 байт — точные смещения VS@8, Blend@120, SampleMask@448, Rasterizer@452, InputLayout@552, Topology@572, RTVFormats@580, SampleDesc@616);
* забор синхронизации: `Signal` + `SetEventOnCompletion` + `WaitForSingleObject` каждый кадр;
* барьеры `PRESENT → RENDER_TARGET` и обратно, `ClearRenderTargetView`, `ExecuteCommandLists`, `Present(1, 0)`;
* GPU-таймеры: `CreateQueryHeap(TIMESTAMP)` + `EndQuery` + `ResolveQueryData` + `GetTimestampFrequency` → **настоящие GPU-миллисекунды**.

### Vulkan (`src/gpuvk.rs`, ~700 строк)
`vulkan-1.dll` загружается динамически (`LoadLibraryW` + `GetProcAddress`), поэтому бинарник запускается и без установленного Vulkan — тогда `gpu_init_backend(..., GPU_BACKEND_VULKAN)` вернёт 0:

* `vkCreateInstance` (`VK_KHR_surface` + `VK_KHR_win32_surface`) → `vkCreateWin32SurfaceKHR`;
* выбор физического устройства по `VK_QUEUE_GRAPHICS_BIT`, `vkCreateDevice`, `vkGetDeviceQueue`;
* `vkCreateSwapchainKHR` (FIFO = вертикальная синхронизация), образы + `vkCreateImageView`;
* render pass с одной цветовой привязкой (loadOp = CLEAR, finalLayout = PRESENT_SRC_KHR), кадровые буферы;
* пул командных буферов, по буферу на кадр, семафоры изображения/рендера, забор;
* полный кадровый цикл: `vkAcquireNextImageKHR` → begin render pass → clear → end → `vkQueueSubmit` → `vkQueuePresentKHR`.

### Программный путь (D3D11)
Сохранён и расширен: `gpu_shader_blob` + `gpu_shader_cached` / `gpu_vs_cached` / `gpu_ps_cached` — шейдер берётся **из `.ixscache`** и подаётся в устройство как готовый DXBC (`D3DCreateBlob`), без `D3DCompile`.

---

## Столп 2. `.ixscache` — кеш шейдеров (замеры на этой машине)

* SHA-256 исходника **и всех подключённых через `import "x.ixs";` файлов** (`hash_source`);
* формат: магия `IXSC1500` (8 Б) + SHA-256 (32 Б) + счётчик записей + записи `[u32 len][имя][u32 len][данные]`;
* путь: `<шейдер>.<hlsl|glsl|spv|spvasm>.ixscache` рядом с исходником;
* `ixc shaders a.ixs b.ixs … --emit hlsl` — параллельная пачка, по потоку на файл;
* `--no-cache` отключает кеш.

Замеры (2 ядра в песочнице):

| Сценарий | Время |
|---|---|
| холодная компиляция `scene.ixs --emit spirv` | 0.58 мс |
| попадание в кеш | **0.036 мс** (< 1 мс ✓) |
| пачка из 3 шейдеров, холодная | 243.63 мс |
| та же пачка целиком из кеша | **3.97 мс** (6/6 файлов) |

---

## Столп 3. `extern "C"` FFI без накладных расходов

```rust
extern "C" fn ix_add(a: i32, b: i32) -> i32;

#[repr(C)]
struct Vec2C { x: f32, y: f32 }
```

* `ixc prog.ix --link ./libphysics.so` — прямая линковка `.so`/`.a` (и `-lNAME` для системных);
* `--link` доезжает до обоих бэкендов: C11-линкер (`gcc/cc/clang`) и MSVC-линкер (`lld-link`) для `.exe`;
* новые встроенные функции для моста строк в FFI: `str_ptr(s)` → `*u8`, `os_lib_present(name)` → есть ли DLL/`.so` в системе (не запуская её код);
* авто-линковка `d3d12.lib`, `d3dcompiler.lib`, `xaudio2*.lib`, `avrt.lib`, `mfplat.lib` в Windows-бэкенде;
* проверено тестом: своя `.so` с `int ix_add(int,int)` + `#[repr(C)]`-структура → `42` и корректные поля.

---

## Столп 4. `std::physics` — AVX2 + все ядра

`std/physics.ix` (344 строки, чистый IX-Lang):

* коллайдеры: **AABB**, **OBB** (с поворотом по Y), **Sphere**, **Capsule**, **Heightfield**;
* рейкасты: `phys_ray_sphere`, `phys_ray_aabb` (слэбы), `phys_ray_obb`, `phys_ray_capsule`, `phys_ray_heightfield` (шаг + уточнение), `phys_height_at` (билинейная интерполяция);
* тела в SoA-таблице `PhysBodies` (11 массивов) — шаг идёт `simd each` (**AVX2, 8 тел за инструкцию**) и `parallel each` (**все ядра**);
* импульсы столкновений по нормали, коэффициент восстановления, трение по касательной, позиционная коррекция по обратным массам;
* пружинно-демпферные стойки `phys_suspension(сжатие, скорость, жёсткость, демпфирование)` — подвеска;
* `phys_energy`, `phys_resting` — индикаторы устойчивости шага.

Замер: 64 тела, 240 шагов (≈4 с симуляции) — **1 мс** суммарно, все тела успокаиваются на земле (`py = r`).

---

## Столп 5. `std::audio` — микшер, pitch, 3D

`std/audio.ix` (277 строк):

* разбор WAV PCM16 (моно/стерео) в `f32` (`audio_wav_decode`), сборка WAV обратно (`audio_wav_build`) и запись на диск (`audio_write_wav`);
* микшер до 16 голосов: курсор с дробным шагом → **pitch** (`audio_pitch_from_rpm(обороты, база)` — звук двигателя), громкость, панорама, мягкое ограничение амплитуды;
* **3D-позиционирование** относительно слушателя: `audio_spatialize(слушатель, курс, источник, дистанция, →громкость, →панорама)`, затухание по расстоянию;
* процедурные звуки: `audio_make_tone` (удар/столкновение), `audio_peak`, `audio_rms`.

Замер: тон 440 Гц, 8000 кадров → пик 0.796, RMS 0.323; `pitch(3000 об/мин)` = 3.0; 3D-источник справа даёт панораму 0.447 при громкости 0.603.

> Вывод в звуковое устройство (WASAPI/XAudio2) в этом релизе не включён — микшер отдаёт готовую стереопару и WAV. Это единственный пункт ТЗ, вынесенный на 1.5.1; всё остальное по звуку работает и проверено автотестами.

---

## Столп 6. `ixpak` + `@profile` / `std::prof`

### `std::ixpak` (602 строки)
Один монолит вместо папки ресурсов: `IXPAK150` = магия + счётчик + смещение таблицы + данные подряд + таблица `[имя 32 Б][смещение][размер][вид]`.

* `pak_new/pak_add/pak_finish/pak_free` — сборка архива в памяти;
* `pak_find` (смещение), `pak_size`, `pak_kind_of` (1 текстура / 2 меш / 3 шейдер / 4 конфиг / 5 прочее), `pak_read` в готовый буфер, `pak_valid`;
* **BC5** (карты нормалей): энкодер + декодер, 8-уровневая палитра, 16 Б на блок 4×4 → **PSNR(RG) 50.2 дБ** на градиенте;
* **BC7 режим 6** (цвет): 4-битные концы каналов + p-биты + 3-битные индексы, 16 Б на блок → **PSNR 32.2 дБ**; оба конца проверяются парным декодером (`bc7_decode`), метрика `pak_psnr` считается на CPU без GPU.

### `std::prof`
* `prof_begin` / `prof_end` → наносекунды (`time_ns` = `QueryPerformanceCounter` на Windows);
* `ProfStat` (min/avg/max/вызовов) + `prof_stat_new/add/end`, печать строкой `line("физика")`;
* `prof_hud(cpu_ns, gpu_ns, fps)` → `CPU 0.42 ms | GPU 0.31 ms | FPS 144` для заголовка окна или HUD;
* `ProfFrames` — FPS за скользящее окно 1 с;
* `prof_gpu_ms`, `gpu_gpu_ms(g)` — GPU-время из timestamp-запросов D3D12.

---

## Новый модуль `std::sha256`

Полная реализация FIPS 180-4 на IX-Lang (153 строки): дополнение, расписание сообщения, 64 раунда, hex-вывод. Сверено с эталонными векторами (`abc`, пустая строка, `a`, `ab`, `abcd`). Нужен кешу шейдеров, `ixpak` и проверке целостности ресурсов.

---

## Демо-сцена `demos/ix_engine_v15/`

Живая сцена на чистом IX-Lang — всё, что требует ТЗ, в одном `main.ix`:

* окно 1280×720 с бэкендом из аргумента (`d3d11` | `d3d12` | `vulkan`), при отсутствии GPU — headless-режим с той же логикой;
* шейдер `shaders/cube.ixs` (Блинн-Фонг, шахматный альбедо, контурный свет) собирается в HLSL/GLSL/SPIR-V и загружается из `.ixscache`;
* 96 сфер падают на heightfield-рельеф, сталкиваются импульсами/трением, шаг — `parallel each`;
* каждое столкновение рождает голос микшера с 3D-панорамой, микс пишется в `audio/game_mix.wav`;
* ресурсы пакуются в `assets/game.ixpak` (BC7-текстура + меш + карта высот + кеш шейдера);
* заголовок окна: `D3D12 | CPU 0.42 ms | GPU 0.31 ms | FPS 144`.

Итог прогона на этой машине (headless, 1200 кадров):

```
ixpak: 10969 байт в assets/game.ixpak
кадров: 1200
звуковых событий: 36
тел на земле: 96
энергия системы: 0.086248
физика: avg=0.010088 ms, min=0.006263 ms, max=0.080646 ms, вызовов=1200
```

---

## Прочее в компиляторе

* атрибуты **`#[repr(C)]`** и `#[repr(C, align(64))]` в парсере (структуры и так C-совместимы, но теперь намерение выражается явно);
* целочисленные выражения из литералов (`base + 0 * 32`, где `base: i64`) автоматически подстраивают ширину — раньше это ломал Windows-бэкенд;
* новая встроенная функция `str_ptr`;
* баннеры сгенерированного кода и шейдеров: `ixc 1.5.0`;
* тест-сьют: группа **`v15`** (23 проверки) — SHA-256, рейкасты и устойчивость физики, микшер и панорама, `ixpak` и PSNR, тёплый кеш шейдеров, `extern "C"` + `--link` своей `.so`, headless-прогон демо, кросс-сборка демо в PE32+.

## Ограничения релиза (честно)

1. **Звук не выводится в устройство** — микшер и WAV готовы, WASAPI/XAudio2-поток — 1.5.1.
2. **Vulkan-ветка рисует кадр (clear + present), но не меш**: конвейеру нужен SPIR-V-блоб (`.spv` собирается `ixc --emit spirv`), API подачи блоба — 1.5.1. D3D11 и D3D12 рисуют меш полностью.
3. GPU-время в Vulkan-ветке не снимается (нужен timestamp-период из `VkPhysicalDeviceLimits`) — HUD покажет 0.
4. Платформы: D3D11/D3D12/Vulkan — Windows x64; Linux — тот же код компилируется и корректно уходит в headless-режим.

## Проверка

```
python3 tests/run_tests.py          # 141/141, все группы: selftest, compiled,
                                    # crossbuild, shaders, projects, legacy, demo, v15
ixc build demos/ix_engine_v15/grom15.ixproj
ixc demos/ix_engine_v15/main.ix -o grom15 --target windows-x64
ixc demos/ix_engine_v15/main.ix --link ./libmyix.so -o grom15
```
