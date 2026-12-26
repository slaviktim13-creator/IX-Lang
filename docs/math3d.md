# `std::math3d` — Vec3, Vec4, Quat, Mat4

`std::math3d` is written in pure IX-Lang on top of the `f32x4` SIMD type: every operation that touches
four numbers executes on one SSE register, and matrix multiply is a sequence of `f32x4` dot products.

```rust
import std::math3d;
```

## Conventions

* **Column vectors** — `Mat4::mul_vec4(v)` computes `M · v`, identical to HLSL `mul(M, v)` and GLSL
  `M * v`, which is exactly what `ixc` emits for `.ixs` shaders.
* **Row-major storage** — a `Mat4` holds four `f32x4` rows (`r0..r3`, 16 floats in `store` order);
  `get(row, col)` indexes them. Translation lives in the **last column**, so `Mat4::translation(x, y, z)`
  moves a point when multiplied on the left.
* **Right-handed** coordinate system; `Mat4::perspective` produces the Direct3D depth range `0..1` and
  expects a **vertical** field of view in radians and `aspect = width / height`.
* `Mat4::rotation_y(θ)` and `Quat::from_axis_angle(+Y, θ)` agree: both send `(0,0,1)` to `(sin θ, 0, cos θ)`.
* Quaternions are `(x, y, z, w)` with `w` the scalar part; `Quat::from_axis_angle` expects a normalised
  axis and radians.
* Angles are radians everywhere; `ix_deg_to_rad(d)` converts.

## Vec3

| Method | Result |
| --- | --- |
| `Vec3::new(x, y, z)` · `Vec3::zero()` · `Vec3::splat(v)` | constructors |
| `add(o)` · `sub(o)` · `scale(k)` | arithmetic |
| `dot(o)` | `f32` (SSE dot) |
| `cross(o)` | `Vec3` |
| `length()` · `length_sq()` · `normalize()` | magnitude |
| `lerp(o, t)` | interpolation |
| `Vec3::dot4(a: f32x4, b: f32x4)` | raw SIMD dot |

```rust
let n: Vec3 = Vec3::new(0.0, 1.0, 0.0);
let d: Vec3 = Vec3::new(1.0, 2.0, 3.0);
let l: f32 = d.normalize().dot(n);
let c: Vec3 = d.cross(n);
```

## Vec4

| Method | Result |
| --- | --- |
| `Vec4::new(x, y, z, w)` · `Vec4::zero()` · `Vec4::from_vec3(v, w)` | constructors |
| `add` · `sub` · `scale` | arithmetic |
| `dot(o)` · `length()` · `normalize()` | magnitude |
| `to_vec3()` | drops `w` |
| `to_simd()` | `f32x4` for direct register math |

## Quat

| Method | Result |
| --- | --- |
| `Quat::identity()` · `Quat::new(x, y, z, w)` | constructors |
| `Quat::from_axis_angle(axis, radians)` | rotation quaternion |
| `mul(o)` | Hamilton product (compose rotations) |
| `length()` · `normalize()` | magnitude |
| `rotate_vec3(v)` | rotate a vector (SIMD path) |
| `to_mat4()` | rotation matrix |

```rust
let q: Quat = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 1.5707963);
let v: Vec3 = q.rotate_vec3(Vec3::new(1.0, 0.0, 0.0));   // ≈ (0, 0, -1)
```

`tests/selftest/t05_quat_method.ix` pins this path (rotating `(0,0,1)` by 90° about Y yields `(1,0,0)`).

## Mat4

| Method | Result |
| --- | --- |
| `Mat4::identity()` | identity |
| `Mat4::translation(x, y, z)` · `Mat4::scaling(x, y, z)` · `Mat4::rotation_y(rad)` | build |
| `mul(o)` | matrix × matrix (SIMD dot products) |
| `mul_vec4(v)` | matrix × vector |
| `Mat4::perspective(fov_y_rad, aspect, znear, zfar)` | projection |
| `Mat4::orthographic(width, height, znear, zfar)` | projection |
| `Mat4::look_at(eye, target, up)` | view matrix |
| `get(row, col)` | element access |
| `store(out: *f32)` | write 16 floats row-major (constant-buffer layout) |

```rust
import std::math3d;

fn main() -> i32 {
    let eye: Vec3 = Vec3::new(0.0, 2.0, -6.0);
    let view: Mat4 = Mat4::look_at(eye, Vec3::zero(), Vec3::new(0.0, 1.0, 0.0));
    let proj: Mat4 = Mat4::perspective(1.0472, 16.0 / 9.0, 0.1, 100.0);
    let world: Mat4 = Mat4::rotation_y(0.7);
    let wvp: Mat4 = proj.mul(view).mul(world);          // apply world, then view, then proj

    let clip: Vec4 = wvp.mul_vec4(Vec4::new(0.0, 0.0, 0.0, 1.0));
    println(str_concat("ndc_x=", float_to_str(clip.x / clip.w)));
    println(str_concat("depth=", float_to_str(clip.z / clip.w)));   // 0..1 (Direct3D)

    // upload to a D3D11 constant buffer: 16 floats, row-major
    let cb: *f32 = mem_alloc(64) as *f32;
    wvp.store(cb);
    mem_free(cb as *u8);
    return 0;
}
```

## Helpers

```rust
fn ix_deg_to_rad(d: f32) -> f32
fn ix_max_f32(a: f32, b: f32) -> f32
fn ix_min_f32(a: f32, b: f32) -> f32
fn ix_clamp_f32(v: f32, lo: f32, hi: f32) -> f32
```

Constants: `IX_PI`, `IX_TAU`, `IX_DEG2RAD`.

## Using it with the GPU layer

The Grom Engine demo builds its matrices exactly this way and uploads them as one 64-byte block per
matrix into the `SceneParams` constant buffer:

```rust
let world: *f32 = mem_alloc(64) as *f32;
Mat4::rotation_y(phase).store(world);
let view: *f32 = mem_alloc(64) as *f32;
Mat4::look_at(cam, Vec3::zero(), Vec3::new(0.0, 1.0, 0.0)).store(view);
// … multiply into a 256-byte cbuffer, then gpu_cb_update(h, cb, cbuf, 256)
```
