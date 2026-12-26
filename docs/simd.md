# Hardware SIMD (`f32x4`, `f32x8`, `std::simd`)

IX-Lang v1.4.0 compiles vector code straight to SSE/AVX2/FMA instructions. Nothing is emulated:
`f32x4` becomes `__m128`, `f32x8` becomes `__m256`, and a 4-wide dot product lowers to a single
`vdpps`-style sequence while an 8-wide multiply-add lowers to `vfmadd231ps`.

## Types

| Type | Backing | Registers |
| --- | --- | --- |
| `f32x4` | `__m128` | SSE (always available on x86-64) |
| `f32x8` | `__m256` | AVX2 (built with `-mavx2 -mfma`) |

The native backend always passes `-mavx2 -mfma -fno-math-errno -fno-trapping-math`; `--simd native`
additionally passes `-march=native` to enable AVX-512 code generation where the host supports it.
`--fast-math` adds `-ffast-math -ftree-vectorize -fvect-cost-model=unlimited -funroll-loops`.

## Constructors and memory

```rust
let a: f32x4 = v4(1.0, 2.0, 3.0, 4.0);
let b: f32x8 = v8(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0);
let z: f32x8 = v8_splat(0.0);          // broadcast
let p: f32x4 = v4_splat(2.5);

let buf: *f32 = mem_alloc(64) as *f32;
p.store(buf);                          // aligned store (32 B for f32x8)
let q: f32x4 = v4_load(buf);           // aligned load
```

`v8_load(p + i)` / `.store(p + i)` accept pointer arithmetic, which makes array kernels read naturally.
Buffers from `mem_alloc` are 32-byte aligned, so unaligned-handling never kicks in.

## Operators

Arithmetic is element-wise and hardware-native:

```rust
let c: f32x8 = (a8 + b8) * 2.0 - a8 / 4.0;   // vector op vector, or vector op scalar broadcast
let d: f32x4 = a4 * k;                       // scalar broadcast multiply
```

Operator support: `+ - * /` (vector⊗vector and vector⊗scalar). `%`, bit operators and comparisons on
vectors are rejected at compile time (`%` is not defined for SIMD vectors).

## Reductions and math

| Call | Result | Lowering |
| --- | --- | --- |
| `v.hsum()` | `f32` | horizontal add chain (`vhaddps` / shuffle tree) |
| `a.dot(b)` | `f32` | multiply + horizontal add (`v4.dot` on `f32x4`, `f32x8` equivalent) |
| `v.sqrt()` | same vector | `vsqrtps` |
| `v8_fma(a, b, c)` | `f32x8` | `c + a*b` in one `vfmadd` |
| `v4_fma(a, b, c)` | `f32x4` | `_mm_fmadd_ps` |
| `v4_sqrt(v)` / `v8_sqrt(v)` | same vector | free-function forms |
| `v4_hsum(v)` / `v8_hsum(v)` / `v4_dot(a,b)` / `v8_dot(a,b)` | `f32` | free-function forms |
| `v4_get(v, i)` / `v8_get(v, i)` | `f32` | extract one lane |

```rust
let mut acc: f32x8 = v8_splat(0.0);
let mut i: i64 = 0;
while i + 8 <= n {
    let va: f32x8 = v8_load(a + i);
    let vb: f32x8 = v8_load(b + i);
    acc = v8_fma(va, vb, acc);       // one vfmadd231ps per 8 elements
    i = i + 8;
}
let dot: f32 = acc.hsum();
```

Note the argument order: `v8_fma(a, b, c)` computes `a * b + c`. Accumulate by passing the accumulator
last (`acc = v8_fma(v, v, acc)`).

## Kernels in `std::simd`

```rust
import std::simd;

let s: f32 = simd_sum8(data, n);            // 8-wide AVX2 sum with scalar tail
let d: f32 = simd_dot8(a, b, n);            // 8-wide FMA dot product
simd_axpy8(x, 2.5, y, out, n);              // out = x*s + y
let len: f32 = simd_len4(p);                // |p[0..4]| in one SSE register
let sum: f32x8 = simd_add8(v1, v2);
let sc: f32x4 = simd_scale4(v, k);
```

Every kernel contains a scalar tail loop, so arbitrary lengths are safe; the vector body handles
`n - (n % 8)` elements.

## Auto-vectorization

Straight scalar loops are also vectorized by the native backend at `-O3` (with `--fast-math` for
aggressive reassociation). `--emit ir` shows the vectorization plan and `--emit c` shows the resulting
`<immintrin.h>` code, e.g.:

```bash
ixc --emit c kernel.ix | grep -m3 'ps'      # emit C11 with _mm256_* intrinsics
objdump -d out.exe | grep -c vfmadd         # confirm the machine code
```

## Precision and determinism

* `f32x8` FMA has a single rounding step, so results differ in the last ulp from `a*b + c` executed
  separately — expected IEEE behaviour, not a compiler bug.
* Reductions accumulate in `f32`; when a test needs a tolerance, compare against an `f64` reference and
  assert a relative error (`tests/selftest/t11_simd_runtime.ix` uses `< 1e-3` for a 8192-element sum
  of squares).
* Determinism: `parallel_for` reductions are summed in a fixed chunk order for a fixed core count.
