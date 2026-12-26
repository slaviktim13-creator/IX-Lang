# Threads and parallelism (`std::thread`, builtins)

IX-Lang v1.4.0 threads are **real OS threads**: `pthread_create` on POSIX, `CreateThread` (plus
`WaitForSingleObject`, `SRWLOCK`, `LOCK XADD`) on Windows. Nothing is simulated with coroutines.

Imports:

```rust
import std::thread;
```

## Builtins

| Builtin | Signature | Notes |
| --- | --- | --- |
| `spawn` | `spawn f(args…) -> JoinHandle<T>` | Runs `f` on a new OS thread; `T` is `f`'s return type |
| `.join()` | `handle.join() -> T` | Blocks until completion, returns the value |
| `chan<T>()` | `chan<i64>() -> chan<T>` | Typed MPMC channel with an unbounded queue |
| `send` | `send(ch, value)` | Enqueues a value (element type propagates into `value`) |
| `.recv()` | `ch.recv() -> T` | Blocks until a value is available |
| `parallel_for` | `parallel_for(start, end, \|i\| { … })` | Fans `[start, end)` out over all logical cores using the worker pool |
| `num_threads()` | `-> i32` | Logical core count |
| `yield_now()` | `-> void` | Cooperative yield (`sched_yield` / `SwitchToThread`) |
| `atomic_load_i64` | `(*i64) -> i64` | Acquire load |
| `atomic_store_i64` | `(*i64, i64)` | Release store |
| `atomic_add_i64` | `(*i64, i64) -> i64` | `LOCK XADD` / `lock add` |
| `sleep_ms` | `(ms)` | Sleep the calling thread |
| `time_ms()` | `-> f64` | Monotonic milliseconds (float) |
| `time_ns()` | `-> i64` | Monotonic nanoseconds |

### spawn / join

```rust
fn row_sum(n: i64) -> i64 {
    let mut i: i64 = 0;
    let mut acc: i64 = 0;
    while i < n { acc = acc + i; i = i + 1; }
    return acc;
}

fn main() -> i32 {
    let h1: JoinHandle<i64> = spawn row_sum(100000);
    let h2: JoinHandle<i64> = spawn row_sum(50);
    let a: i64 = h1.join();
    let b: i64 = h2.join();
    println(str_concat("a=", int_to_str(a)));
    println(str_concat("b=", int_to_str(b)));
    return 0;
}
```

Return types are inferred: `JoinHandle<T>` is checked by sema, so `let v: f32 = h.join();` on a
function returning `i64` is a compile error.

### Channels

```rust
let ch: chan<i64> = chan<i64>();
let cf: chan<f32> = chan<f32>();
send(ch, 1234);
send(cf, 2.5);
println(str_concat("i=", int_to_str(ch.recv())));
println(str_concat("f=", float_to_str(cf.recv())));
```

Channels are typed at creation; `send(ch, "text")` into a `chan<i64>` fails type checking.

### parallel_for

```rust
let n: i64 = 20000000;
let buf: *f64 = mem_alloc(n * 8) as *f64;

parallel_for(0, n, |j| {
    buf[j] = (j as f64) * 0.5;
});
```

Rules:

* The closure captures **by value**. To mutate shared state, capture a pointer and write through it.
* The loop body must not `return` a value; use early-exit flags through pointers if needed.
* `start`/`end` are `i64`; the range is half-open.
* Work is split into contiguous chunks — one per worker — to keep false sharing low.

Per-thread accumulators over a pointer work well:

```rust
let partial: *f64 = mem_alloc(cores * 8) as *f64;
parallel_for(0, cores, |t| {
    let lo: i64 = thread_partition(0, n, cores, t);
    let hi: i64 = thread_partition(0, n, cores, t + 1);
    let mut acc: f64 = 0.0;
    let mut i: i64 = lo;
    while i < hi { acc = acc + buf[i]; i = i + 1; }
    partial[t] = acc;
});
```

### Atomics and flags

```rust
let flag: *i64 = mem_alloc(8) as *i64;
atomic_store_i64(flag, 0);

// worker thread
atomic_add_i64(flag, 1);

// main thread
let _ = thread_wait_flag(flag, 2000);   // busy-wait with timeout, returns bool
```

`std::thread` adds convenience helpers on top of the builtins:

| Helper | Purpose |
| --- | --- |
| `thread_count()` | logical cores |
| `thread_partition(start, end, parts, i)` | boundary of chunk `i` (balanced remainder) |
| `thread_yield()` | `yield_now()` |
| `thread_wait_flag(flag, timeout_ms) -> bool` | spin with timeout (uses `time_ms()` as `f64`) |
| `thread_set_flag(flag)` / `thread_clear_flag(flag)` | store `1` / `0` |
| `thread_add_i64(cell, delta) -> i64` | atomic fetch-add |

## Scheduling model

`parallel_for` uses **dynamic chunk stealing**: the range is divided into chunks of
`n / (cores * 8)` (minimum 64) and every thread claims the next chunk with an atomic fetch-add on a
shared cursor, so an uneven workload balances itself. On POSIX the calling thread plus `cores - 1`
`pthread`s do the work; on Windows the same shape uses `CreateThread` + `WaitForSingleObject`.
Ranges shorter than 512 iterations run inline — below that the thread-creation cost dominates.

The `for … each` auto-parallelizer (used by the `.ixg`/`--game` profile) has a second scheduler: a
**persistent pool** (`ix_pool_dispatch`) with one long-lived worker per core and a generation counter,
reused across loop invocations so steady-state overhead is one atomic increment per dispatch.
Per-thread partial reductions are summed after the barrier, which keeps floating-point results
deterministic for a fixed core count.

Threads are bounded at 16 (main + 15) to keep the pool array static with zero heap allocation.

`tests/selftest/t03_parallel_for.ix` compares a 20 M-element serial fill/scan with the parallel
version and asserts the results are bit-identical.

## Performance notes

* Per-call overhead of `parallel_for` is a few microseconds; below ~10 k iterations per chunk the
  serial loop wins. The Grom Engine demo processes 60 000 particles per frame well inside a frame budget.
* Measure with `time_ns()` and print with `int_to_str((t1 - t0) / 1000000)` for milliseconds.
* `tests/selftest/t03_parallel_for.ix` compares a 20 M-element serial fill/scan with the parallel
  version and asserts the results are bit-identical.
