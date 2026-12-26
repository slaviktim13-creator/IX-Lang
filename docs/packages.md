# Modules, packages and incremental builds

The 1.4.0 compiler is its own build system: one `ixc build` resolves every import, derives the
dependency graph, compiles only the changed translation units and links the result.

## Imports

```rust
import std::math3d;      // standard library
import util;             // sibling file: ./util.ix
import gfx::color;       // ./gfx/color.ix, or package `gfx`, module `color`
import my_lib::net;      // package `my_lib`, module `net`
```

Resolution order for `a::b::c`:

1. the importing file's directory — `./a/b/c.ix`
2. the project root (the `.ixproj` directory) — `./a/b/c.ix`
3. `<root>/src/a/b/c.ix`
4. every dependency root from the manifest (recursively, up to depth 8)
5. the embedded standard library (`std::…`)

Names may be nested to any depth; `import std::gpu;` and `import gfx::color;` use the same code path.
Cycles are detected before compilation:

```
$ ixc graph main.ix
cycles: a -> b -> a
[ixc] module graph has 1 import cycle(s)
$ echo $?
1
```

## Project manifest (`.ixproj`)

```toml
[project]
name = "my_game"
version = "0.1.0"
entry = "src/main.ix"

[dependencies]
gfx = "libs/gfx"                                   # path shorthand
net = { path = "libs/net", version = "1.4.0" }     # with a version constraint

[shaders]
files = ["shaders/scene.ixs"]
targets = ["hlsl"]
hlsl_model = "5.0"
split_stages = false

[build]
target = "windows-x64"       # native | linux-x64 | windows-x64 | windows
type = "exe"                 # exe | lib
opt = "O3"                   # O0 | O2 | O3
output_dir = "build"
simd = "avx2"                # avx2 | native
fast_math = true
subsystem = "console"        # console | windows (PE subsystem)
lib = false                  # true → shared library instead of an executable
```

A dependency points at a directory containing a manifest (`<name>.ixproj`, `package.ixproj`, or the
single `.ixproj` in that directory). Missing paths are reported by name; version mismatches produce a
readable error:

```
dependency `gfx` requires version `9.9.9` but `./libs/gfx/gfx.ixproj` provides `1.2.0`
```

Supported constraint forms: `1.2.3` (exact), `^1.2.0` (compatible), `~1.2.0` (patch-level),
`>=1.0.0`, and `1.*` / `1.x` wildcards.

## Building

```bash
ixc build app.ixproj                 # build everything the manifest describes
ixc build app.ixproj --verbose       # add phase timings + per-unit cache hits
ixc run   app.ixproj                 # build, then execute
ixc build src/main.ix -o out         # single-file build still works
ixc build src/main.ix --no-incremental   # force one translation unit
```

Typical verbose output:

```
[ixproj] dependencies: 1 package(s), 4 module(s) resolved
[ixproj] building `incr_app` v1.0.0 -> `./build/incr_app` (target=native, type=exe, simd=Avx2)
[ixc] parsed 3.3 ms | sema 0.1 ms | IR+opt 0.2 ms | files=4 (.ixh=0 .ixg=0 .ixsh=0) cache_hits=0/4
[ixc] incremental: 6 units (1 rebuilt, 5 cached), link only (units 12.8 ms, link+cc 12.4 ms, cache ./build/.ixcache/3454c2c574d6f4b8)
[ixproj] OK in 25.6 ms | binary: `./build/incr_app` (16720 bytes)
```

## Incremental cache

* Each module becomes its own C translation unit with a hashed name; the object file is cached under
  `<output_dir>/.ixcache/<profile-hash>/`.
* The cache key covers the module's content, its transitive dependencies and the compile flags. Edit
  one module and exactly one unit is rebuilt; edit nothing and only the link step runs.
* Content-addressed: adding a comment (which the lexer drops) does not invalidate a unit; changing a
  constant does.
* Cross-module symbol handling: user functions get the internal prefix `ixf_<mangled>`, `extern "C"`
  declarations keep their real names, `main` becomes `ixf_ix_user_main`, and shared state lives only in
  `ix_state.c` (so no duplicate symbols across units).
* `--cache <dir>` relocates the cache, `ixc cache status` prints size and entry count,
  `ixc cache clear` removes it.

```
$ ixc cache status
[ixc] cache `./build/.ixcache`: 1 profile(s), 64 file(s), 1204 KiB
$ ixc cache clear
[ixc] cache cleared: 32 entries removed
```

## `ixc graph`

```
$ ixc graph app.ixproj
module graph: 4 modules, 3 edges
search roots:
  .
  ./libs/gfx
  ./libs/gfx/src
packages:
  gfx v1.2.0 @ ./libs/gfx
modules:
  gfx::color  (libs/gfx/gfx/color.ix)  [leaf]
  main  (src/main.ix)
      -> mathlib
      -> util
      -> gfx::color
  mathlib  (src/mathlib.ix)  [leaf]
  util  [leaf]
cycles:
  (none)
build order:
  mathlib, util, gfx::color, main
```

Exit code is 1 when a cycle exists, so the command doubles as a CI check.

## Shader integration

`[shaders]` is compiled before the IX units; emitted files land in `output_dir`. Failures abort the
build with the `.ixs` span. See [shaders.md](shaders.md).

## Reproducible builds

The cache key does not include absolute paths (modules are canonicalised relative to the project root),
so the same sources produce the same binary on any machine — and the object files are reusable across
checkout directories.
