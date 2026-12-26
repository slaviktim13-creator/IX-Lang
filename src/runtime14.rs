//! IX-Lang v1.4.0 native runtime: hardware SIMD vectors, OS threads, typed
//! channels, join handles and the `parallel_for` work-stealing loop.
//!
//! The blocks below are appended to the generated translation unit (C11 /
//! POSIX + Win32) and to the generated Windows Rust crate.  Everything is
//! hand-written here — no external crates, no third-party header, no runtime
//! library to ship.

/// C11 runtime block: `__m128`/`__m256` vectors, pthread/Win32 threads,
/// channels and `parallel_for`.
pub fn emit_c_v14() -> String {
    String::from(
        r#"
/* ═══════════════════════════════════════════════════════════════════════
   IX-Lang v1.4.0 native runtime — SIMD vectors, threads, channels, pfor
   ═══════════════════════════════════════════════════════════════════════ */
#include <immintrin.h>
#include <stdatomic.h>

/* ── bit punning between scalar types and the i64 channel/join word ───── */
static inline int64_t ix_f32_to_bits(float v) { int32_t i; memcpy(&i, &v, 4); return (int64_t)i; }
static inline float ix_bits_to_f32(int64_t b) { int32_t i = (int32_t)b; float v; memcpy(&v, &i, 4); return v; }
static inline int64_t ix_f64_to_bits(double v) { int64_t i; memcpy(&i, &v, 8); return i; }
static inline double ix_bits_to_f64(int64_t b) { double v; memcpy(&v, &b, 8); return v; }

/* ── hardware vectors ─────────────────────────────────────────────────── */
typedef __m128 IxV4;
typedef __m256 IxV8;

static inline IxV4 ix_v4(float a, float b, float c, float d) { return _mm_set_ps(d, c, b, a); }
static inline IxV8 ix_v8(float a, float b, float c, float d, float e, float f, float g, float h) {
  return _mm256_set_ps(h, g, f, e, d, c, b, a);
}
static inline IxV4 ix_v4_splat(float x) { return _mm_set1_ps(x); }
static inline IxV8 ix_v8_splat(float x) { return _mm256_set1_ps(x); }
static inline IxV4 ix_v4_add(IxV4 a, IxV4 b) { return _mm_add_ps(a, b); }
static inline IxV4 ix_v4_sub(IxV4 a, IxV4 b) { return _mm_sub_ps(a, b); }
static inline IxV4 ix_v4_mul(IxV4 a, IxV4 b) { return _mm_mul_ps(a, b); }
static inline IxV4 ix_v4_div(IxV4 a, IxV4 b) { return _mm_div_ps(a, b); }
static inline IxV8 ix_v8_add(IxV8 a, IxV8 b) { return _mm256_add_ps(a, b); }
static inline IxV8 ix_v8_sub(IxV8 a, IxV8 b) { return _mm256_sub_ps(a, b); }
static inline IxV8 ix_v8_mul(IxV8 a, IxV8 b) { return _mm256_mul_ps(a, b); }
static inline IxV8 ix_v8_div(IxV8 a, IxV8 b) { return _mm256_div_ps(a, b); }
static inline float ix_v4_hsum(IxV4 v) {
  __m128 s = _mm_hadd_ps(v, v);
  s = _mm_hadd_ps(s, s);
  return _mm_cvtss_f32(s);
}
static inline float ix_v8_hsum(IxV8 v) {
  __m128 lo = _mm256_castps256_ps128(v);
  __m128 hi = _mm256_extractf128_ps(v, 1);
  return ix_v4_hsum(_mm_add_ps(lo, hi));
}
static inline float ix_v4_dot(IxV4 a, IxV4 b) { return ix_v4_hsum(_mm_mul_ps(a, b)); }
static inline float ix_v8_dot(IxV8 a, IxV8 b) { return ix_v8_hsum(_mm256_mul_ps(a, b)); }
static inline IxV4 ix_v4_sqrt(IxV4 v) { return _mm_sqrt_ps(v); }
static inline IxV8 ix_v8_sqrt(IxV8 v) { return _mm256_sqrt_ps(v); }
static inline IxV4 ix_v4_fma(IxV4 a, IxV4 b, IxV4 c) { return _mm_fmadd_ps(a, b, c); }
static inline IxV8 ix_v8_fma(IxV8 a, IxV8 b, IxV8 c) { return _mm256_fmadd_ps(a, b, c); }
static inline IxV4 ix_v4_load(const float* p) { return _mm_loadu_ps(p); }
static inline IxV8 ix_v8_load(const float* p) { return _mm256_loadu_ps(p); }
static inline void ix_v4_store(float* p, IxV4 v) { _mm_storeu_ps(p, v); }
static inline void ix_v8_store(float* p, IxV8 v) { _mm256_storeu_ps(p, v); }
static inline float ix_v4_get(IxV4 v, int32_t i) {
  float t[4]; _mm_storeu_ps(t, v);
  return (i >= 0 && i < 4) ? t[i] : 0.0f;
}
static inline float ix_v8_get(IxV8 v, int32_t i) {
  float t[8]; _mm256_storeu_ps(t, v);
  return (i >= 0 && i < 8) ? t[i] : 0.0f;
}

/* ── join handles (`spawn f(..) -> JoinHandle<T>`) ────────────────────── */
typedef int64_t (*IxSpawnRawFn)(void*);
typedef struct IxJoin {
  int64_t ret;
  int32_t done;
#if defined(_WIN32)
  HANDLE h;
#else
  pthread_t t;
#endif
} IxJoin;

#if defined(_WIN32)
static DWORD WINAPI ix_join_tramp(LPVOID p) {
  IxJoin* j = (IxJoin*)p;
  j->ret = 0;
  return 0;
}
static inline IxJoin* ix_join_new(IxSpawnRawFn fn, void* arg, int64_t* out) {
  IxJoin* j = (IxJoin*)malloc(sizeof(IxJoin));
  j->ret = 0; j->done = 0;
  typedef struct { IxSpawnRawFn fn; void* arg; IxJoin* j; } IxJoinPack;
  IxJoinPack* pk = (IxJoinPack*)malloc(sizeof(IxJoinPack));
  pk->fn = fn; pk->arg = arg; pk->j = j;
  *(IxJoinPack**)out = pk;
  j->h = NULL;
  return j;
}
#else
typedef struct IxJoinPack { IxSpawnRawFn fn; void* arg; IxJoin* j; } IxJoinPack;
static void* ix_join_tramp(void* p) {
  IxJoinPack* pk = (IxJoinPack*)p;
  pk->j->ret = pk->fn(pk->arg);
  pk->j->done = 1;
  return NULL;
}
static inline IxJoin* ix_join_start(IxSpawnRawFn fn, void* arg) {
  IxJoin* j = (IxJoin*)calloc(1, sizeof(IxJoin));
  IxJoinPack* pk = (IxJoinPack*)malloc(sizeof(IxJoinPack));
  pk->fn = fn; pk->arg = arg; pk->j = j;
  pthread_create(&j->t, NULL, ix_join_tramp, pk);
  return j;
}
static inline int64_t ix_join_wait(IxJoin* j) {
  pthread_join(j->t, NULL);
  int64_t r = j->ret;
  free(j);
  return r;
}
#endif

/* ── typed channels `chan<T>` (multi-producer / single-consumer) ───────── */
#define IX_CHAN_CAP 256
typedef struct IxChan {
  int64_t* buf;
  int32_t cap, head, tail, count, closed;
#if defined(_WIN32)
  CRITICAL_SECTION m;
  CONDITION_VARIABLE c;
#else
  pthread_mutex_t m;
  pthread_cond_t c;
#endif
} IxChan;

static inline IxChan* ix_chan_new(int64_t cap) {
  IxChan* ch = (IxChan*)calloc(1, sizeof(IxChan));
  int32_t c = (cap > 0) ? (int32_t)cap : IX_CHAN_CAP;
  ch->cap = c;
  ch->buf = (int64_t*)calloc((size_t)c, sizeof(int64_t));
  ch->head = ch->tail = ch->count = 0;
  ch->closed = 0;
#if defined(_WIN32)
  InitializeCriticalSection(&ch->m);
  InitializeConditionVariable(&ch->c);
#else
  pthread_mutex_init(&ch->m, NULL);
  pthread_cond_init(&ch->c, NULL);
#endif
  return ch;
}
static inline void ix_chan_free(IxChan* ch) {
  if (!ch) return;
  free(ch->buf);
  free(ch);
}
static inline bool ix_chan_send(IxChan* ch, int64_t v) {
  if (!ch) return false;
#if defined(_WIN32)
  EnterCriticalSection(&ch->m);
  while (ch->count == ch->cap && !ch->closed) SleepConditionVariableCS(&ch->c, &ch->m, INFINITE);
  if (ch->closed) { LeaveCriticalSection(&ch->m); return false; }
  ch->buf[ch->tail] = v;
  ch->tail = (ch->tail + 1) % ch->cap;
  ch->count++;
  WakeAllConditionVariable(&ch->c);
  LeaveCriticalSection(&ch->m);
#else
  pthread_mutex_lock(&ch->m);
  while (ch->count == ch->cap && !ch->closed) pthread_cond_wait(&ch->c, &ch->m);
  if (ch->closed) { pthread_mutex_unlock(&ch->m); return false; }
  ch->buf[ch->tail] = v;
  ch->tail = (ch->tail + 1) % ch->cap;
  ch->count++;
  pthread_cond_broadcast(&ch->c);
  pthread_mutex_unlock(&ch->m);
#endif
  return true;
}
static inline int64_t ix_chan_recv(IxChan* ch) {
  if (!ch) return 0;
  int64_t v = 0;
#if defined(_WIN32)
  EnterCriticalSection(&ch->m);
  while (ch->count == 0 && !ch->closed) SleepConditionVariableCS(&ch->c, &ch->m, INFINITE);
  if (ch->count > 0) {
    v = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->count--;
    WakeAllConditionVariable(&ch->c);
  }
  LeaveCriticalSection(&ch->m);
#else
  pthread_mutex_lock(&ch->m);
  while (ch->count == 0 && !ch->closed) pthread_cond_wait(&ch->c, &ch->m);
  if (ch->count > 0) {
    v = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->count--;
    pthread_cond_broadcast(&ch->c);
  }
  pthread_mutex_unlock(&ch->m);
#endif
  return v;
}
static inline void ix_chan_close(IxChan* ch) {
  if (!ch) return;
#if defined(_WIN32)
  EnterCriticalSection(&ch->m); ch->closed = 1; WakeAllConditionVariable(&ch->c); LeaveCriticalSection(&ch->m);
#else
  pthread_mutex_lock(&ch->m); ch->closed = 1; pthread_cond_broadcast(&ch->c); pthread_mutex_unlock(&ch->m);
#endif
}

/* ── atomics ──────────────────────────────────────────────────────────── */
static inline int64_t ix_atomic_add_i64(int64_t* p, int64_t d) { return __atomic_add_fetch(p, d, __ATOMIC_SEQ_CST); }
static inline int64_t ix_atomic_load_i64(int64_t* p) { return __atomic_load_n(p, __ATOMIC_SEQ_CST); }
static inline void ix_atomic_store_i64(int64_t* p, int64_t v) { __atomic_store_n(p, v, __ATOMIC_SEQ_CST); }
static inline void ix_yield_now(void) {
#if defined(_WIN32)
  SwitchToThread();
#else
  sched_yield();
#endif
}

/* ── parallel_for: static+dynamic split across every logical core ─────── */
typedef void (*IxPFn)(int64_t, void*);
typedef struct {
  IxPFn fn;
  void* ctx;
  int64_t start, end, chunk;
  int64_t next;      /* atomic cursor */
} IxPForCtx;

static void ix_pfor_worker(IxPForCtx* c) {
  for (;;) {
    int64_t base = __atomic_fetch_add(&c->next, c->chunk, __ATOMIC_SEQ_CST);
    if (base >= c->end) break;
    int64_t stop = base + c->chunk;
    if (stop > c->end) stop = c->end;
    for (int64_t i = base; i < stop; i++) c->fn(i, c->ctx);
  }
}

static inline void ix_parallel_for(int64_t start, int64_t end, IxPFn fn, void* ctx) {
  int64_t n = end - start;
  if (n <= 0 || !fn) return;
  int32_t nt = ix_num_threads();
  if (nt < 1) nt = 1;
  if (n < 512 || nt == 1) {
    for (int64_t i = start; i < end; i++) fn(i, ctx);
    return;
  }
  IxPForCtx c;
  c.fn = fn; c.ctx = ctx; c.start = start; c.end = end;
  c.next = start;
  c.chunk = n / ((int64_t)nt * 8);
  if (c.chunk < 64) c.chunk = 64;
#if defined(_WIN32)
  HANDLE th[64];
  int32_t created = 0;
  for (int32_t i = 0; i < nt && i < 64; i++) {
    DWORD id = 0;
    HANDLE h = CreateThread(NULL, 0, (LPTHREAD_START_ROUTINE)ix_pfor_worker, &c, 0, &id);
    if (h) th[created++] = h;
  }
  ix_pfor_worker(&c);
  for (int32_t i = 0; i < created; i++) { WaitForSingleObject(th[i], INFINITE); CloseHandle(th[i]); }
#else
  pthread_t th[64];
  int32_t created = 0;
  for (int32_t i = 0; i < nt && i < 64; i++) {
    if (pthread_create(&th[created], NULL, (void* (*)(void*))ix_pfor_worker, &c) == 0) created++;
  }
  ix_pfor_worker(&c);
  for (int32_t i = 0; i < created; i++) pthread_join(th[i], NULL);
#endif
}
"#,
    )
}

/// Windows Rust runtime block (std threads + `std::arch` intrinsics).
pub fn emit_win_rs_v14() -> String {
    String::from(
        r#"
// ═══════════════════════════════════════════════════════════════════════
// IX-Lang v1.4.0 native runtime — SIMD, threads, channels, parallel_for
// ═══════════════════════════════════════════════════════════════════════
#[allow(unused_imports)]
use std::arch::x86_64::*;

pub type IxV4 = __m128;
pub type IxV8 = __m256;

#[inline] pub fn ix_v4(a: f32, b: f32, c: f32, d: f32) -> __m128 { unsafe { _mm_set_ps(d, c, b, a) } }
#[inline] pub fn ix_v8(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32, g: f32, h: f32) -> __m256 {
    unsafe { _mm256_set_ps(h, g, f, e, d, c, b, a) }
}
#[inline] pub fn ix_v4_splat(x: f32) -> __m128 { unsafe { _mm_set1_ps(x) } }
#[inline] pub fn ix_v8_splat(x: f32) -> __m256 { unsafe { _mm256_set1_ps(x) } }
#[inline] pub fn ix_v4_add(a: __m128, b: __m128) -> __m128 { unsafe { _mm_add_ps(a, b) } }
#[inline] pub fn ix_v4_sub(a: __m128, b: __m128) -> __m128 { unsafe { _mm_sub_ps(a, b) } }
#[inline] pub fn ix_v4_mul(a: __m128, b: __m128) -> __m128 { unsafe { _mm_mul_ps(a, b) } }
#[inline] pub fn ix_v4_div(a: __m128, b: __m128) -> __m128 { unsafe { _mm_div_ps(a, b) } }
#[inline] pub fn ix_v8_add(a: __m256, b: __m256) -> __m256 { unsafe { _mm256_add_ps(a, b) } }
#[inline] pub fn ix_v8_sub(a: __m256, b: __m256) -> __m256 { unsafe { _mm256_sub_ps(a, b) } }
#[inline] pub fn ix_v8_mul(a: __m256, b: __m256) -> __m256 { unsafe { _mm256_mul_ps(a, b) } }
#[inline] pub fn ix_v8_div(a: __m256, b: __m256) -> __m256 { unsafe { _mm256_div_ps(a, b) } }
#[inline] pub fn ix_v4_hsum(v: __m128) -> f32 {
    unsafe { let s = _mm_hadd_ps(v, v); let s = _mm_hadd_ps(s, s); _mm_cvtss_f32(s) }
}
#[inline] pub fn ix_v8_hsum(v: __m256) -> f32 {
    unsafe {
        let lo = _mm256_castps256_ps128(v);
        let hi = _mm256_extractf128_ps(v, 1);
        ix_v4_hsum(_mm_add_ps(lo, hi))
    }
}
#[inline] pub fn ix_v4_dot(a: __m128, b: __m128) -> f32 { unsafe { ix_v4_hsum(_mm_mul_ps(a, b)) } }
#[inline] pub fn ix_v8_dot(a: __m256, b: __m256) -> f32 { unsafe { ix_v8_hsum(_mm256_mul_ps(a, b)) } }
#[inline] pub fn ix_v4_sqrt(v: __m128) -> __m128 { unsafe { _mm_sqrt_ps(v) } }
#[inline] pub fn ix_v8_sqrt(v: __m256) -> __m256 { unsafe { _mm256_sqrt_ps(v) } }
#[inline] pub fn ix_v4_fma(a: __m128, b: __m128, c: __m128) -> __m128 { unsafe { _mm_fmadd_ps(a, b, c) } }
#[inline] pub fn ix_v8_fma(a: __m256, b: __m256, c: __m256) -> __m256 { unsafe { _mm256_fmadd_ps(a, b, c) } }
#[inline] pub fn ix_v4_load(p: *const f32) -> __m128 { unsafe { _mm_loadu_ps(p) } }
#[inline] pub fn ix_v8_load(p: *const f32) -> __m256 { unsafe { _mm256_loadu_ps(p) } }
#[inline] pub fn ix_v4_store(p: *mut f32, v: __m128) { unsafe { _mm_storeu_ps(p, v) } }
#[inline] pub fn ix_v8_store(p: *mut f32, v: __m256) { unsafe { _mm256_storeu_ps(p, v) } }
#[inline] pub fn ix_v4_get(v: __m128, i: i32) -> f32 {
    let mut t = [0.0f32; 4]; unsafe { _mm_storeu_ps(t.as_mut_ptr(), v) };
    if i >= 0 && i < 4 { t[i as usize] } else { 0.0 }
}
#[inline] pub fn ix_v8_get(v: __m256, i: i32) -> f32 {
    let mut t = [0.0f32; 8]; unsafe { _mm256_storeu_ps(t.as_mut_ptr(), v) };
    if i >= 0 && i < 8 { t[i as usize] } else { 0.0 }
}

// ── typed channels ─────────────────────────────────────────────────────
pub struct IxChan<T> {
    inner: std::sync::Arc<(std::sync::Mutex<std::collections::VecDeque<T>>, std::sync::Condvar)>,
}
impl<T: Send + 'static> IxChan<T> {
    pub fn new() -> Self {
        IxChan { inner: std::sync::Arc::new((std::sync::Mutex::new(std::collections::VecDeque::new()), std::sync::Condvar::new())) }
    }
    pub fn send(&self, v: T) -> bool {
        let (m, c) = &*self.inner;
        let mut g = m.lock().unwrap();
        g.push_back(v);
        c.notify_all();
        true
    }
    pub fn recv(&self) -> T {
        let (m, c) = &*self.inner;
        let mut g = m.lock().unwrap();
        loop {
            if let Some(v) = g.pop_front() { return v; }
            g = c.wait(g).unwrap();
        }
    }
    pub fn len(&self) -> i32 { (self.inner.0.lock().unwrap()).len() as i32 }
    pub fn is_empty(&self) -> bool { (self.inner.0.lock().unwrap()).is_empty() }
}
impl<T: Send + 'static> Default for IxChan<T> { fn default() -> Self { Self::new() } }

#[inline] pub fn ix_chan_new<T: Send + 'static>() -> IxChan<T> { IxChan::new() }
#[inline] pub fn ix_chan_send<T: Send + 'static>(c: &IxChan<T>, v: T) -> bool { c.send(v) }
#[inline] pub fn ix_chan_recv<T: Send + 'static>(c: &IxChan<T>) -> T { c.recv() }

// ── join handles ───────────────────────────────────────────────────────
pub struct IxJoin<T> { h: Option<std::thread::JoinHandle<T>> }
impl<T: Send + 'static> IxJoin<T> {
    pub fn spawn<F: FnOnce() -> T + Send + 'static>(f: F) -> Self {
        IxJoin { h: Some(std::thread::spawn(f)) }
    }
    pub fn join(&mut self) -> T {
        match self.h.take() {
            Some(h) => h.join().unwrap(),
            None => panic!("join() called twice on the same handle"),
        }
    }
}
#[inline] pub fn ix_join<T: Send + 'static>(mut h: IxJoin<T>) -> T { h.join() }
#[inline] pub fn ix_join_start<T: Send + 'static, F: FnOnce() -> T + Send + 'static>(f: F) -> IxJoin<T> {
    IxJoin::spawn(f)
}

// ── atomics / yield ────────────────────────────────────────────────────
#[inline] pub fn ix_atomic_add_i64(p: *mut i64, d: i64) -> i64 {
    unsafe { let a = &*(p as *const std::sync::atomic::AtomicI64); a.fetch_add(d, std::sync::atomic::Ordering::SeqCst) + d }
}
#[inline] pub fn ix_atomic_load_i64(p: *mut i64) -> i64 {
    unsafe { let a = &*(p as *const std::sync::atomic::AtomicI64); a.load(std::sync::atomic::Ordering::SeqCst) }
}
#[inline] pub fn ix_atomic_store_i64(p: *mut i64, v: i64) {
    unsafe { let a = &*(p as *const std::sync::atomic::AtomicI64); a.store(v, std::sync::atomic::Ordering::SeqCst) }
}
#[inline] pub fn ix_yield_now() { std::thread::yield_now(); }

// ── parallel_for ───────────────────────────────────────────────────────
pub fn ix_parallel_for<F>(start: i64, end: i64, f: F)
where
    F: Fn(i64) + Sync,
{
    let n = end - start;
    if n <= 0 { return; }
    let nt = ix_num_threads().max(1) as i64;
    if n < 512 || nt == 1 {
        for i in start..end { f(i); }
        return;
    }
    let mut chunk = n / (nt * 8);
    if chunk < 64 { chunk = 64; }
    let cursor = std::sync::atomic::AtomicI64::new(start);
    std::thread::scope(|s| {
        for _ in 0..nt {
            s.spawn(|| loop {
                let base = cursor.fetch_add(chunk, std::sync::atomic::Ordering::SeqCst);
                if base >= end { break; }
                let stop = (base + chunk).min(end);
                for i in base..stop { f(i); }
            });
        }
    });
}
"#,
    )
}
