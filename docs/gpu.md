# `std::gpu` — native Direct3D 11

`std::gpu` talks to `d3d11.dll` / `dxgi.dll` / `d3dcompiler_47.dll` directly through COM vtables —
no wrapper layer, no third-party engine, no runtime DLLs to ship. The Windows libraries are autolinked
by the compiler; on non-Windows hosts every entry point exists as a stub that returns 0 so the same
source still compiles and runs headless (useful for CI).

```rust
import std::gpu;
```

## Window + device

| Function | Returns | Behaviour |
| --- | --- | --- |
| `gpu_init(width, height, title)` | handle | registers a Win32 window class, creates the window, then `D3D11CreateDeviceAndSwapChain` (hardware driver, feature levels 11.1 → 10.0, `R8G8B8A8_UNORM`, 2 buffers, `DXGI_SWAP_EFFECT_DISCARD`) |
| `gpu_alive(handle)` | `bool` | pumps the Win32 message queue; `false` after `WM_CLOSE` |
| `gpu_close(handle)` | `i32` | releases every COM object and the window |
| `gpu_title(handle, text)` | — | `SetWindowTextW` (UTF-16 conversion inside the runtime) |
| `gpu_clear(h, r, g, b, a)` | `i32` | begins a frame and clears the render target |
| `gpu_present(h)` | `i32` | `IDXGISwapChain::Present(1, 0)` |

A handle is 0 when no adapter/window could be created — always branch on it:

```rust
let h: i64 = gpu_init(1280, 720, "Grom Engine");
if h == 0 {
    println("no Direct3D 11 adapter — headless build");
    return 1;
}
```

## Shaders

| Function | Purpose |
| --- | --- |
| `gpu_compile(h, hlsl_src, entry, target)` | `D3DCompile` → code blob (e.g. entry `"vs_main"`, target `"vs_5_0"` / `"ps_5_0"` / `"cs_5_0"`); 0 on failure |
| `gpu_vs(h, code)` | `CreateVertexShader` + builds the input layout (POSITION@0, NORMAL@12, TEXCOORD@24 — `R32G32B32_FLOAT`, `R32G32B32_FLOAT`, `R32G32_FLOAT`) |
| `gpu_ps(h, code)` | `CreatePixelShader` |

The HLSL text usually comes from an `.ixs` file compiled by `ixc` (see [shaders.md](shaders.md)):

```rust
let hlsl: str = read_file("build/grom_scene.hlsl");
let vs: i64 = gpu_vs(h, gpu_compile(h, hlsl, "vs_main", "vs_5_0"));
let ps: i64 = gpu_ps(h, gpu_compile(h, hlsl, "ps_main", "ps_5_0"));
```

## Buffers

| Function | Purpose |
| --- | --- |
| `gpu_vb(h, data, bytes, stride)` | vertex buffer (`D3D11_USAGE_DEFAULT`), stride in bytes |
| `gpu_ib(h, data, bytes)` | 32-bit index buffer (`DXGI_FORMAT_R32_UINT`, indices are `i64`/`u32`) |
| `gpu_cb(h, bytes)` | constant buffer (dynamic, CPU-write) |
| `gpu_cb_update(h, cb, data, bytes)` | `Map`/`memcpy`/`Unmap` a constant buffer |

`std::math3d` matrices upload directly: `Mat4::store(ptr)` writes 16 row-major floats, matching the
`float4x4` layout of an HLSL `cbuffer`.

```rust
const CB_BYTES: i64 = 256;
let cb: i64 = gpu_cb(h, CB_BYTES);
let cbuf: *f32 = mem_alloc(CB_BYTES) as *f32;

// per frame
wvp.store(cbuf);                 // c0-c3
world.store(cbuf + 16);          // c4-c7
cbuf[32] = light_x; cbuf[33] = light_y; cbuf[34] = light_z; cbuf[35] = time;
let _ = gpu_cb_update(h, cb, cbuf as *u8, CB_BYTES);
```

The cbuffer must be at least as large as the largest `cbuffer` block the shader declares; the demo
uses a 256-byte block (2 matrices + light/time + camera/fps + tint/particles).

## Textures

| Function | Purpose |
| --- | --- |
| `gpu_texture(h, width, height, format, data, bytes)` | creates a 2D texture + SRV from CPU data |

Format constants:

| Constant | Value | Use |
| --- | --- | --- |
| `GPU_FMT_RGBA8` | 28 (`DXGI_FORMAT_R8G8B8A8_UNORM`) | albedo, UI, probe output |
| `GPU_FMT_BC7_UNORM` | 98 | block-compressed colour |
| `GPU_FMT_BC5_UNORM` | 83 | two-channel normal maps (BC5 reconstructs Z) |

BC formats expect block-compressed data (`width/4 * height/4 * 16` bytes for BC5); the demo builds a
BC5 normal atlas procedurally in `build_normal_bc5`.

## Binding and drawing

| Function | Purpose |
| --- | --- |
| `gpu_bind(h, srv)` | binds an SRV to pixel-shader slot 0 and the linear/wrap sampler to `s0` |
| `gpu_bind_slot(h, srv, slot)` | binds to `t<slot>` (1 = normal map, 2 = …, up to 7) |
| `gpu_draw_indexed(h, vb, ib, cb, stride, index_count)` | `IASetVertexBuffers` + `IASetIndexBuffer` + `IASetPrimitiveTopology(TRIANGLELIST)` + `DrawIndexed` |
| `gpu_draw_strip(h, vb, ib, cb, stride, index_count)` | same with `TRIANGLESTRIP` |

Primitive topology constants: `GPU_TRIANGLELIST = 4`, `GPU_TRIANGLESTRIP = 5`.

The device is created with a **linear/wrap sampler** (`FILTER_MIN_MAG_MIP_LINEAR`, `AddressU/V/W = WRAP`,
`MaxLOD = f32::MAX`) and a **solid, cull-none rasterizer state**, so a first triangle renders without
any extra setup. `CULL_NONE` keeps hand-built geometry (either winding) visible.

## Minimal frame loop

```rust
import std::gpu;

fn main() -> i32 {
    let h: i64 = gpu_init(1280, 720, "IX 1.4.0");
    if h == 0 { return 1; }
    let hlsl: str = read_file("build/scene.hlsl");
    let _ = gpu_vs(h, gpu_compile(h, hlsl, "vs_main", "vs_5_0"));
    let _ = gpu_ps(h, gpu_compile(h, hlsl, "ps_main", "ps_5_0"));

    let cb: i64 = gpu_cb(h, 256);
    let cbuf: *f32 = mem_alloc(256) as *f32;

    let mut alive: bool = gpu_alive(h);
    while alive {
        let _ = gpu_clear(h, 0.05, 0.06, 0.09, 1.0);
        let _ = gpu_cb_update(h, cb, cbuf as *u8, 256);
        let _ = gpu_draw_indexed(h, vb, ib, cb, 32, index_count);
        let _ = gpu_present(h);
        alive = gpu_alive(h);        // pumps WM_*; false after WM_CLOSE
    }
    gpu_close(h);
    mem_free(cbuf as *u8);
    return 0;
}
```

## Object model / limits

* Every handle is an opaque `i64` pointing at a Rust-side `IxGpu` or a COM object.
* All COM calls go through verified vtable indices (documented at the top of `src/gpu_rt.rs`), so the
  interface works without the `windows` crate.
* Index buffers are 32-bit; vertex stride is passed per draw, so several meshes can share one GPU buffer.
* Textures are immutable after creation (upload once, sample many). Re-create for streaming.
* The window procedure answers `WM_CLOSE` by flagging the window as closed (everything else falls
  through to `DefWindowProcW`); `gpu_alive` is the single pump point, so no separate message loop is
  needed. Resizing the swap chain is not automatic — call `gpu_close`/`gpu_init` or add a
  `ResizeBuffers` path if you need it.

## POSIX behaviour

On Linux/macOS `std::gpu` compiles to stubs: `gpu_init` returns 0, `gpu_alive` returns `false`, all
other calls return 0. That lets one code base build everywhere; branch on the handle to run a
CPU-only path (the Grom Engine demo does exactly this).
