# `.ixs` — the shader language

A `.ixs` file is one shader source with several entry points. `ixc` compiles it to **HLSL** (for
`D3DCompile` at runtime), **GLSL** 4.50, **SPIR-V** (Vulkan 1.0) or SPIR-V assembly — from a single
description, with no external shader compiler needed.

```bash
ixc --emit hlsl   scene.ixs    # scene.hlsl                      (Shader Model 5.0 / 6.0 with --sm 6.0)
ixc --emit glsl   scene.ixs    # scene.glsl        (+ --split-stages for per-stage files)
ixc --emit spirv  scene.ixs    # scene.vs_main.vert.spv, scene.ps_main.frag.spv, scene.cs.comp.spv
ixc --emit spvasm scene.ixs    # the same modules as readable SPIR-V assembly
```

Generated SPIR-V passes `spirv-val --target-env vulkan1.0`; the test suite asserts this for every
shader under `tests/shaders/`.

## Structure

```rust
cbuffer SceneParams : register(b0) {
    mat4 world_view_proj;
    mat4 world;
    vec3 light_dir;
    float time;
}

texture2d albedo_tex : register(t0);
texture2d normal_tex : register(t1);
rwtexture2d probe_out : register(u0);
sampler linear_smp   : register(s0);

struct VsInput {
    @loc(0) vec3 position : POSITION;
    @loc(1) vec3 normal   : NORMAL;
    @loc(2) vec2 uv       : TEXCOORD0;
}

struct VsOutput {
    @builtin(position) vec4 clip_pos : SV_POSITION;
    @loc(0) vec3 normal : NORMAL;
    @loc(1) vec2 uv     : TEXCOORD0;
}

@vertex
fn vs_main(inp: VsInput) -> VsOutput {
    let mut o: VsOutput;
    o.clip_pos = world_view_proj * vec4(inp.position.x, inp.position.y, inp.position.z, 1.0);
    o.normal = (world * vec4(inp.normal.x, inp.normal.y, inp.normal.z, 0.0)).xyz;
    o.uv = inp.uv;
    return o;
}

@pixel
fn ps_main(inp: VsOutput) -> @loc(0) vec4 : SV_TARGET {
    let albedo = sample_tex(albedo_tex, linear_smp, inp.uv);
    let n = normalize(inp.normal);
    let l = normalize(-light_dir);
    let ndl = saturate(dot(n, l));
    let lit = albedo.xyz * (0.25 + 0.85 * ndl);
    return vec4(lit.x, lit.y, lit.z, 1.0);
}

@compute(16, 16, 1)
fn cs_clear(gid: vec3) {
    store_tex(probe_out, gid.xy, vec4(0.0, 0.0, 0.0, 1.0));
}
```

## Stages

| Attribute | Stage | Notes |
| --- | --- | --- |
| `@vertex` | vertex | HLSL `vs_5_0`, GLSL `gl_Position`, SPIR-V `Vertex` |
| `@pixel` | pixel/fragment | HLSL `ps_5_0`, GLSL `out vec4`, SPIR-V `Fragment` |
| `@compute(x, y, z)` | compute | workgroup size, HLSL `cs_5_0`, SPIR-V `GLCompute` |

## Types

`float`, `int`, `uint`, `bool`, `vec2`, `vec3`, `vec4`, `ivec2/3/4`, `mat3`, `mat4`.
HLSL spellings (`float2`, `float3`, `float4`, `float3x3`, `float4x4`) are accepted and normalised.
Swizzles work on all vectors (`.x .y .z .w`, `.xy .xyz`, `.rgb`, `.rgba`). `float3`-style HLSL names are
accepted on input and normalised to `vec3`.

## Resources

| Declaration | Meaning | Targets |
| --- | --- | --- |
| `cbuffer Name : register(bN) { … }` | constant buffer block | HLSL `cbuffer`, GLSL UBO, SPIR-V uniform block |
| `texture2d name : register(tN)` | sampled texture | HLSL `Texture2D`, GLSL `sampler2D` |
| `rwtexture2d name : register(uN)` | read/write storage image | HLSL `RWTexture2D`, GLSL `image2D` (writeonly), SPIR-V storage image |
| `sampler name : register(sN)` | sampler state | HLSL `SamplerState`, GLSL sampler object |

`store_tex(rw_texture, coords, value)` writes into an `rwtexture2d`. A **sampled** `texture2d` cannot be
written — `spirv-val` rejects `OpImageWrite` into an image declared with `Sampled = 1`, so use a
separate `rwtexture2d` for output (this is enforced by the validator, not a style rule).

## Builtins

| Helper | Meaning |
| --- | --- |
| `sample_tex(tex, smp, uv)` | `Texture2D.Sample` / `texture()` / `OpImageSampleImplicitLod` |
| `store_tex(rw, coord, value)` | `RWTexture2D[...] = value` / `imageStore` |
| `dot`, `cross`, `normalize`, `length`, `lerp`, `mix`, `clamp`, `saturate`, `pow`, `sqrt`, `abs`, `sin`, `cos`, `exp`, `floor`, `frac`, `smoothstep`, `reflect` | mapped per target |
| `mul(a, b)` | matrix product (also `a * b` on matrices) |

Semantic builtins on struct fields:

| Attribute | HLSL | GLSL | SPIR-V builtin |
| --- | --- | --- | --- |
| `@builtin(position)` (vertex output) | `SV_POSITION` | `gl_Position` | `BuiltIn Position` (0) |
| `@builtin(position)` (pixel input) | `SV_POSITION` | `gl_FragCoord` | `BuiltIn FragCoord` (15) |
| `@builtin(front_facing)` | `SV_IsFrontFace` | `gl_FrontFacing` | 17 |
| `@builtin(frag_depth)` | `SV_Depth` | `gl_FragDepth` | 22 |
| `@builtin(group_id)` / `local_id` / `global_id` / `local_index` | `SV_GroupID` … | `gl_WorkGroupID` … | 26 / 27 / 28 / 29 |
| `@builtin(vertex_id)` / `instance_id` | `SV_VertexID` / `SV_InstanceID` | `gl_VertexID` / `gl_InstanceID` | 42 / 43 |
| `@loc(n)` | `TEXCOORDn`-style register | `layout(location = n)` | `Location n` |
| `-> @loc(0) vec4 : SV_TARGET` | render target | fragment output | `Location 0` |

## Matrix conventions

`mat * vec` is emitted as `mul(mat, vec)` in HLSL and `mat * vec` in GLSL — i.e. **column vectors**,
matching `std::math3d`'s `Mat4::mul_vec4`. Build your matrices with `std::math3d` (or the same
convention) and upload them with `Mat4::store`.

## Pipeline integration

```toml
[shaders]
files = ["shaders/scene.ixs"]
targets = ["hlsl"]
hlsl_model = "5.0"
split_stages = false
```

`ixc build project.ixproj` runs the shader compiler before the IX compile and writes
`<output_dir>/<stem>.hlsl`, which the running program loads with `read_file` and feeds to
`gpu_compile`. Because HLSL entry names keep the IX function names (`vs_main`, `ps_main`), pass them
verbatim to `gpu_compile`.

## Diagnostics

Errors are reported with `.ixs` spans, e.g. an unsupported swizzle, a write to a sampled texture, or a
resource bound to an invalid register. `--emit spvasm` gives readable SPIR-V to compare against
`spirv-dis` output when a driver rejects a module.
