# Getting started — IX-Lang 1.4.0

## 1. Build the compiler

`ixc` is written in Rust using only the standard library (no crates, no build script).

```bash
cd ix-lang
cargo build --release
./target/release/ixc --version      # ixc 1.4.0
```

Requirements for the native backend: a C11 compiler (`cc`/`gcc`/`clang`) and `-lm -pthread` (both standard).
Cross-compiling to Windows x64 additionally needs the MSVC target with `lld-link` — see §6.

## 2. First program

```rust
// hello.ix
fn main() -> i32 {
    let name: str = "world";
    println(str_concat("hello, ", name));
    return 0;
}
```

```bash
ixc run hello.ix        # compile to a temp binary and execute
ixc build hello.ix -o hello
./hello
```

## 3. Project layout that scales

```
my_game/
├── my_game.ixproj
├── src/main.ix
├── src/render.ix
├── shaders/scene.ixs
└── libs/gfx/            (local package: gfx.ixproj + gfx/*.ix)
```

```bash
ixc build my_game.ixproj [--verbose]     # resolve imports, compile changed units, link
ixc run   my_game.ixproj
ixc graph my_game.ixproj                 # module graph, search roots, packages, build order
ixc cache status | clear                 # inspect / drop the object cache
```

Incremental behaviour is on by default: each module becomes its own translation unit and `.o` file under
`<output_dir>/.ixcache/<profile-hash>/`. `--no-incremental` forces a single-TU build; `--cache <dir>` relocates the cache.

## 4. CLI reference

```
ixc [options] <input.ix|.ixg|.ixh|.ixs|.ixproj|.ixsh|.ixcfg>
ixc build [options] <input>
ixc run   [options] <input>
ixc shell                     interactive `ixsh>` shell
ixc graph <input.ix|.ixproj>  resolved module dependency graph
ixc cache [status|clear]      incremental object cache
```

| Option | Meaning |
| --- | --- |
| `-o <path>` | output path (ELF, `.so`, `.exe`, `.dll`, `.hlsl`, `.glsl`, IR, C) |
| `--target <t>` | `native` \| `linux` \| `windows` \| `linux-x64` \| `windows-x64` |
| `--subsystem <k>` | `console` (default) \| `windows` (PE GUI subsystem) |
| `--win-host <path>` | attach a native Win32 GUI host entry module |
| `--lib` | emit a shared library exporting `pub extern` / `ixsh_exec` |
| `--emit <fmt>` | `hlsl` \| `glsl` \| `spirv` \| `spvasm` \| `ir` \| `c` \| `rs` |
| `--sm <model>` | HLSL shader model, `5.0` (default) or `6.0` |
| `--split-stages` | one `.vert.glsl` / `.frag.glsl` / `.comp.glsl` per stage |
| `--simd <mode>` | `avx2` (default) \| `native` (`-march=native`) |
| `--game` | aggressive `.ixg` game/simulation profile |
| `--fast-math` | `-ffast-math` plus unlimited-cost vectorization |
| `--no-bounds-checks` | drop runtime bounds checks in arena/buffer helpers |
| `--incremental` / `--no-incremental` | per-unit object cache on (default) / single TU |
| `--cache <dir>` | cache root (default `<out>/.ixcache`) |
| `-O0` / `-O2` / `-O3` | native backend optimization level (default `-O3`) |
| `-v, --verbose` | phase timings, AST cache hits, IR stats, cache hit/miss per unit |

## 5. File types

| Extension | Purpose |
| --- | --- |
| `.ix` | IX-Lang source module |
| `.ixh` | header module (declarations shared by many units) |
| `.ixg` | game/simulation module (enables the `.ixg` profile) |
| `.ixs` | shader source: one file → HLSL / GLSL / SPIR-V |
| `.ixproj` | project manifest: entry, dependencies, shaders, build options |
| `.ixsh` | IX shell automation script (build/deploy glue) |
| `.ixcfg` | zero-copy configuration schema → generated struct + loader |

## 6. Cross-compiling to Windows x64

```bash
ixc build app.ixproj --target windows-x64 -o app.exe
```

The Windows backend emits Rust-ABI-free code that links against the MSVC CRT and imports only
`kernel32`, `user32`, `d3d11`, `dxgi`, `d3dcompiler_47` (the Direct3D libraries are autolinked when
`std::gpu` is used). Binaries are PE32+ / x86_64 with the console subsystem by default; add
`--subsystem windows` for a GUI build.

Toolchain lookup: the backend looks for a Windows Rust toolchain under
`$HOME/.cache/winbuild/` — `official-root/bin/rustc`, `bin/lld-link` and the MSVC/xwin sysroot in
`xwin-sysroot/` (`crt/lib/x86_64`, `sdk/lib/ucrt/x86_64`, `sdk/lib/um/x86_64`). When that directory is
absent it falls back to `rustc` from `PATH` and the target's default linker. Every user-mode library
present in the sysroot (`user32`, `gdi32`, `d3d11`, `dxgi`, `d2d1`, `dwrite`, `shell32`, …) is added as
`-l <lib>`; `lld-link` pulls only the objects actually referenced, so extra libraries cost nothing.

## 7. Verifying a build

```bash
python3 tests/run_tests.py              # everything (≈40 s on 2 cores)
python3 tests/run_tests.py shaders      # one group
export PATH=/path/to/spirv-tools:$PATH  # enables spirv-val on generated modules
```
