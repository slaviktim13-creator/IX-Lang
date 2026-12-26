# Language reference (IX-Lang 1.4.0)

The 1.4.0 language is a superset of 1.3.5: everything documented there still compiles unchanged.
This page is the compact reference; each subsystem has its own page (`threads.md`, `simd.md`,
`math3d.md`, `gpu.md`, `shaders.md`, `packages.md`).

## Program shape

```rust
fn main() -> i32 {
    println("hello");
    return 0;
}
```

* `main` returns `i32` (exit code). `fn main()` without a return type is also accepted.
* Statements end with `;`. `if`/`while`/`for` bodies are blocks `{ … }`.
* Comments: `// line`, `/* block */`.

## Types

| Category | Types |
| --- | --- |
| signed ints | `i8` `i16` `i32` `i64` |
| unsigned ints | `u8` `u16` `u32` `u64` |
| floats | `f32` `f64` |
| other scalars | `bool` `u32` (colour) |
| text | `str` (pointer + length, immutable view) |
| pointers | `*T` (raw pointer to `T`) |
| SIMD | `f32x4` (SSE) · `f32x8` (AVX2) |
| concurrency | `JoinHandle<T>` · `chan<T>` |
| aggregates | `struct`, arrays via pointers + `mem_alloc` |

Numeric literals infer their type from context; `2.5` becomes `f32` when compared or combined with an
`f32`, and integer literals adapt to the peer operand (`i64`, `u32`, …). Casts are explicit:

```rust
let n: i64 = 42;
let f: f32 = n as f32;
let u: u32 = (n as i64) as u32;
let b: u8 = 65;              // byte / char constants are plain integers
```

## Variables

```rust
let x: i64 = 10;        // immutable binding
let mut y: f32 = 0.0;   // mutable
y = y + 1.0;
```

`if` cannot be used as an expression; use `let mut` plus a plain `if`/`else` statement, or the
conditional operator form `if cond { a } else { b }` only inside expressions that return a value
through `return`.

## Control flow

```rust
if x > 0 && x < 10 { … } else if x == 10 { … } else { … }

while i < n { i = i + 1; }
for j in 0..10 { }        // range-for over integers (0,1,…,9)
break; continue; return v;
```

There is no `loop { }`; use `while true { … }`. `if` is a statement, not an expression.

Boolean operators are `&&`, `||`, `!`; `!` also negates. Modulo is `%` (integers only). Bit operators: `& | ^ << >>`. Comparisons: `== != < <= > >=`.

## Functions

```rust
fn add(a: i64, b: i64) -> i64 {
    return a + b;
}

fn log_tag(tag: str, value: f32) {      // no return type
    println(str_concat(tag, float_to_str(value)));
}
```

`pub fn` exports a symbol outside the module (and out of shared libraries when `--lib` is used).
`extern "C"` declares raw ABI imports with optional `asm-label` export prefixes:

```rust
extern "C" fn puts(s: str) -> i32;
extern "C" fn GetTickCount64() -> u64;     // one declaration per line
```

Recursion, forward references inside a module and calls across modules are all supported.

## Structs and methods

```rust
struct Vec2 { x: f32, y: f32 }

impl Vec2 {
    fn new(x: f32, y: f32) -> Vec2 { return Vec2 { x: x, y: y }; }
    fn dot(self, o: Vec2) -> f32 { return self.x * o.x + self.y * o.y; }
    fn scale(self, k: f32) { self.x = self.x * k; self.y = self.y * k; }
}

fn main() -> i32 {
    let v: Vec2 = Vec2::new(1.0, 2.0);
    let mut w: Vec2 = Vec2::new(3.0, 4.0);
    w.scale(2.0);                 // methods mutate through `self`
    let d: f32 = v.dot(w);
    return 0;
}
```

Struct literals use `Name { field: value, … }`. Field access is `.field`; nested access and method
chaining are supported. Static constructors live in the same `impl` block and are called as
`Type::name(…)`.

## Pointers and memory

```rust
let buf: *f32 = mem_alloc(1024 * 4) as *f32;   // bytes → typed pointer
buf[0] = 1.0;
let p: *f32 = buf + 8;                          // element-scaled pointer arithmetic
let v: f32 = (p + 2)[0];
mem_free(buf as *u8);
```

* `mem_alloc(bytes)` / `mem_free(ptr)` are the only allocation primitives (arena-backed, zero runtime deps).
* `&expr` takes an address; `*ptr` dereferences; `ptr[i]` indexes.
* Address-of works on lvalues and on rvalues (a temporary slot is materialised).

## Strings

```rust
let s: str = "hello";
let n: i64 = str_len(s);
let t: str = str_concat(s, " world");
let u: str = str_substr(t, 0, 5);              // (start, length)
let b: u8  = str_byte(t, 0);
let z: str = str_from_buf(raw_ptr, offset, len);   // owned copy of a byte range
let i: str = int_to_str(-42);
let f: str = float_to_str(2.5);
let g: str = float_to_str_p(2.5, 3);           // fixed precision
if str_eq(a, b) { }
```

`str` is a `{ptr, len}` view. `read_file(path)` returns a whole file as `str`;
`write_file(path, s) -> bool` writes it. String comparison is `str_eq(a, b)`; there is no
`bool_to_str` — use `int_to_str(x as i64)` or an `if` branch.

## Print and diagnostics

```rust
println("text");
println(str_concat("value=", int_to_str(42)));
print("no newline");
```

Compile errors carry `file:line:column` spans and a caret line, including Semantic errors such as
"cannot compare `bool` and `i32`" or "struct `App` has no field `hdr`".

## Time and OS helpers

```rust
let ms: f64 = time_ms();
let ns: i64 = time_ns();
let cores: i32 = num_threads();
let exe: str = os_self_exe();
let rss: i64 = os_read_mem_rss();
```

## Math builtins

Scalar `f32`/`f64` methods: `.sqrt() .abs() .floor() .ceil() .min(v) .max(v) .clamp(lo, hi) .pow(e)
.sin() .cos() .tan()`. Free functions: `sqrt(x)`, `sin(x)`, `cos(x)`, `tan(x)`, `floor(x)`,
`ceil(x)`, `abs(x)`, `pow(x, e)`, `min(a, b)`, `max(a, b)`, `clamp(v, lo, hi)`.
(Fused multiply-add is available through the SIMD builtin `v4_fma` / `v8_fma` and is emitted
automatically for `a * b + c` chains at `-O3`.)

## Modules

```rust
import std::math3d;         // standard library module
import util;                // sibling file util.ix
import gfx::color;          // hierarchical: gfx/color.ix, or package gfx with module color
import my_lib::net;
```

Imports are resolved against the current file's directory, then the search roots of the project
(`.ixproj` directory, `<root>/src`, dependency roots). Cycles are rejected at build time:

```
cycles: a -> b -> a
module graph has 1 import cycle(s)
```

See [packages.md](packages.md) for `.ixproj`, `[dependencies]`, version constraints and the cache.

## Compile-time configuration

`.ixcfg` files declare a zero-copy config schema; `config Name from "file.ixcfg";` generates the struct
plus `Name_default()`, `Name_load(path)`, `Name_save(cfg, path)` and accessors for string lists:

```rust
config App from "app.ixcfg";

fn main() -> i32 {
    let cfg: App = App_default();
    println(str_concat("msaa=", int_to_str(cfg.render_msaa as i64)));
    return 0;
}
```

Sections become field prefixes (`[render] msaa` → `render_msaa`). Types: `str`, `int(range)`, `float`,
`bool`, `color` (`#RRGGBB`), `[str]`. `ixc app.ixcfg` validates a schema standalone:

```
[ixcfg] VALID `app.ixcfg` -> struct `App` (7 fields, zero-copy schema OK)
```

See [compatibility.md](compatibility.md) for the rest of the 1.3.5 surface.
