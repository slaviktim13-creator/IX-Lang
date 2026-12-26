# Compatibility with 1.3.5 (and earlier)

v1.4.0 is a superset: every file type, flag and construct from 1.3.5 still compiles, and the old
binaries' behaviour is unchanged unless it depended on now-fixed bugs. This page lists the carried-over
surface and how it is exercised in the test suite.

## File types

| Extension | Status in 1.4.0 | Test |
| --- | --- | --- |
| `.ix` | unchanged | `tests/selftest/*.ix` |
| `.ixh` | header modules merged into every unit | `tests/projects/incr` (has none; build reports `.ixh=0`) |
| `.ixg` | game/simulation profile modules | `ixc build --game` |
| `.ixs` | extended with SPIR-V / GLSL / spvasm targets, HLSL unchanged | `tests/shaders/*` |
| `.ixproj` | extended with `[dependencies]`, `[shaders]`, version constraints | `tests/projects/incr` |
| `.ixsh` | unchanged command set | `tests/projects/cfg_sh/tool.ixsh` |
| `.ixcfg` | unchanged zero-copy schema | `tests/projects/cfg_sh/app.ixcfg` |

## `.ixcfg` — zero-copy configuration

```rust
config App from "app.ixcfg";        // → struct App + App_default() / App_load() / App_save()

fn main() -> i32 {
    let cfg: App = App_default();
    println(str_concat("msaa=", int_to_str(cfg.render_msaa as i64)));
    return 0;
}
```

Schema:

```toml
workspace_root: str = "/tmp/ix_ws"
max_upload_bytes: int(1024..1048576) = 65536
gamma: float = 2.2
verbose: bool = false

[render]
msaa: int(1..8) = 4
hdr: bool = true
clear_color: color = #203040
```

* Types: `str`, `int(min..max)`, `float`, `bool`, `color` (`#RRGGBB`, unquoted), `[str]` string lists.
* Section names prefix the generated field (`[render] msaa` → `render_msaa`).
* `ixc app.ixcfg` validates a schema on its own:
  `[ixcfg] VALID `app.ixcfg` -> struct `App` (7 fields, zero-copy schema OK)`
* Strings live in static backing buffers — loading a config performs **zero heap allocations**, and the
  emitted accessors return views into those buffers.

## `.ixsh` — automation scripts

```text
# tool.ixsh
echo "ixsh: building"
fs mkdir build_tmp
fs write build_tmp/hello.txt "ixsh-ok"
echo "ixsh: done"
```

```bash
ixc run tool.ixsh        # or: ixc build tool.ixsh, or the interactive `ixc shell`
```

Commands available: `echo`, `print`, `println`, `exec`, `env`, `get`, `set`, `exists`, `exit`, `fs …`
(`mkdir`, `rm`, `write`, `read`, `cp`, `mv`, `ls`, `extract`), `install`, `fetch`, `websearch`,
`history`, `clear`, `help`, `quit`, `silent`, `on_output`, plus `$VAR` expansion. `ixsh` scripts can be
compiled into a binary (`ixsh_exec`) and exported from a `--lib` build.

## `str_from_buf` and string helpers

```rust
let raw: *u8 = mem_alloc(16);
// … fill bytes …
let s: str = str_from_buf(raw, 0, 6);     // (ptr, offset, len) — owns a copy
println(str_concat("len=", int_to_str(str_len(s))));
```

Other 1.3.5 string builtins still present: `str_len`, `str_concat`, `str_substr`, `str_byte`,
`str_eq`, `str_eq_ci_sub`, `str_to_int`, `str_to_float`, `int_to_str`, `float_to_str`,
`float_to_str_p`, `cstr`, `read_file`, `write_file`, `utf16_to_str`, `os_self_exe`.

## Extern declarations and `asm-label` symbol pinning

Raw foreign calls keep the 1.3.5 form:

```rust
extern "C" fn GetTickCount64() -> u64;
extern "C" fn open(path: *u8, flags: i32) -> i32;
```

The backend mangles user symbols, so every `extern "C"` declaration is emitted with a GNU assembly
label pinned to the **real** linker symbol (`ix_ext_open` → `__asm__("open")`). That is the
"asm-label" mechanism carried over from 1.3.5: libc/libm/Win32 imports keep their exact names, so system
headers and IX declarations never clash. Calling conventions follow the ABI keyword (`"C"` → cdecl,
`"system"` → `IX_STDCALL` on Windows).

## Win32 + Direct2D GUI hosts

```bash
ixc build app.ix --win-host gui_host.ix --target windows-x64 --subsystem windows -o app.exe
```

* `--win-host` attaches a native GUI entry module (`WinMain`-style loop, Direct2D/DirectWrite rendering).
* `--subsystem windows` emits a PE with the GUI subsystem (no console window).
* `user32`, `gdi32`, `gdiplus`, `dwrite`, `d2d1`, `dwmapi`, `uxtheme`, `comctl32` are autolinked when the
  sysroot provides them.

## Shared libraries

```bash
ixc build plugin.ix --lib -o ix_plugin.dll      # exports pub extern + ixsh_exec
```

Used by the IX-MCP Hub desktop bridge and by `ix_plugin` in this repo; unchanged from 1.3.5.

## Behaviour changes worth knowing

| Area | 1.3.5 | 1.4.0 |
| --- | --- | --- |
| `time_ms()` | returns `f64` | unchanged (`f64`) — `thread_wait_flag` was corrected to use `f64` arithmetic |
| numeric literals | widened silently | a literal compared/combined with an `f32` operand is retyped `f32`, so `x < -4.0` type-checks in the Windows backend too |
| `std::math3d` matrices | row-vector layout (inconsistent with `mul_vec4`) | column-vector layout consistent with `mul_vec4`, `Quat::to_mat4` and the `.ixs` emitter (`mul(M, v)`) |
| `std::math3d::rotation_y` | rotated the opposite way from `Quat::from_axis_angle` | matches the quaternion |
| module-less builds | single TU | per-unit compilation with a cache, same output |

## Regression coverage

```
tests/run_tests.py legacy     # .ixcfg + .ixsh
tests/run_tests.py projects   # .ixproj, dependencies, cache, graph
tests/run_tests.py compiled   # native binaries produce identical output to `ixc run`
tests/run_tests.py crossbuild # Windows PE32+ images, import tables, AVX2/FMA instructions
```
