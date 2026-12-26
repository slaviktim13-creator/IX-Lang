use std::collections::HashSet;
use std::fmt::Write as _;

use crate::ast::{Abi, AssignOp, BinOp, MatchPattern, Type, UnaryOp};
use crate::ir::{IrExpr, IrExprKind, IrFn, IrProgram, IrStmt, SimdPlan};

/// One compilation unit of the split (incremental) C backend.
#[derive(Clone, Debug)]
pub struct CUnit {
    /// Source module the functions in `body` came from.
    pub key: String,
    pub body: String,
}

/// Result of [`CCodegen::generate_units`]: a shared header, the runtime state
/// unit, one unit per source module, and the program entry point.
#[derive(Clone, Debug)]
pub struct CUnits {
    pub header: String,
    pub state: String,
    pub units: Vec<CUnit>,
    pub entry: String,
}

/// When the translation unit is split per module, every IX function needs
/// external linkage and a collision-free name (a user function called `open`
/// must not clash with libc at link time).
static SPLIT_EXTERNAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Names declared `extern "C"` — these keep their real symbol names because the
/// implementation lives outside the generated units (C runtime / Win32 / GPU).
static SPLIT_EXTERN: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);

fn split_external() -> bool {
    SPLIT_EXTERNAL.load(std::sync::atomic::Ordering::Relaxed)
}

fn split_is_extern(name: &str) -> bool {
    SPLIT_EXTERN
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.contains(name)))
        .unwrap_or(false)
}

fn split_set_externs(names: std::collections::HashSet<String>) {
    if let Ok(mut g) = SPLIT_EXTERN.lock() {
        *g = Some(names);
    }
}

pub struct CCodegen {
    out: String,
    helpers: String,
    indent: usize,
    tmp_id: usize,
    fn_id: usize,
    current_vars: std::collections::HashMap<String, Type>,
    /// Type of the call expression currently being emitted (used by `spawn`
    /// to type the generated trampoline's return value).
    cur_call_ty: Type,
    /// Trampoline keys already emitted into `helpers`.
    spawn_tramps: std::collections::HashSet<String>,
}

impl CCodegen {
    pub fn generate(prog: &IrProgram) -> String {
        SPLIT_EXTERNAL.store(false, std::sync::atomic::Ordering::Relaxed);
        split_set_externs(prog.extern_fns.iter().map(|e| e.name.clone()).collect());
        let mut cg = Self {
            out: String::with_capacity(16 * 1024),
            helpers: String::new(),
            indent: 0,
            tmp_id: 0,
            fn_id: 0,
            current_vars: std::collections::HashMap::new(),
            cur_call_ty: Type::Void,
            spawn_tramps: std::collections::HashSet::new(),
        };
        cg.emit_profile_banner(prog);
        cg.emit_runtime();
        cg.out.push_str(&crate::runtime14::emit_c_v14());
        if crate::gpu_rt::uses_gpu(prog) {
            cg.out.push_str(&crate::gpu_rt::emit_c());
        }
        if prog.uses_ixsh {
            cg.out.push_str(&crate::ixsh::emit_ixsh_c_runtime(&prog.embedded_ixsh));
            cg.out.push_str(crate::ixsh::emit_ixsh_c_ix_wrappers());
        }
        cg.emit_types(prog);
        for sc in &prog.ixcfg_schemas {
            cg.out.push_str(&crate::ixcfg::emit_c_runtime(sc));
        }
        cg.emit_externs(prog);
        cg.emit_consts(prog);
        cg.emit_fn_decls(prog);

        let mut bodies = String::new();
        std::mem::swap(&mut cg.out, &mut bodies);
        for f in &prog.fns {
            cg.emit_fn(f, prog);
        }
        std::mem::swap(&mut cg.out, &mut bodies);

        // Helpers (parallel worker functions) must precede function bodies.
        cg.out.push_str(&cg.helpers);
        cg.out.push_str(&bodies);
        cg.emit_entry_wrapper(prog);
        cg.out
    }

    /// Split the generated translation unit into a shared header plus one unit
    /// per source module, so `ixc` can cache object files per file and rebuild
    /// only what changed (v1.4.0 incremental build).
    pub fn generate_units(prog: &IrProgram) -> Result<CUnits, String> {
        SPLIT_EXTERNAL.store(true, std::sync::atomic::Ordering::Relaxed);
        split_set_externs(prog.extern_fns.iter().map(|e| e.name.clone()).collect());
        let mut cg = Self {
            out: String::with_capacity(32 * 1024),
            helpers: String::new(),
            indent: 0,
            tmp_id: 0,
            fn_id: 0,
            current_vars: std::collections::HashMap::new(),
            cur_call_ty: Type::Void,
            spawn_tramps: std::collections::HashSet::new(),
        };
        cg.emit_profile_banner(prog);
        cg.emit_runtime();
        cg.out.push_str(&crate::runtime14::emit_c_v14());
        if crate::gpu_rt::uses_gpu(prog) {
            cg.out.push_str(&crate::gpu_rt::emit_c());
        }
        if prog.uses_ixsh {
            cg.out.push_str(&crate::ixsh::emit_ixsh_c_runtime(&prog.embedded_ixsh));
            cg.out.push_str(&crate::ixsh::emit_ixsh_c_ix_wrappers());
        }
        cg.emit_types(prog);
        for sc in &prog.ixcfg_schemas {
            cg.out.push_str(&crate::ixcfg::emit_c_runtime(sc));
        }
        cg.emit_externs(prog);
        cg.emit_consts(prog);
        cg.emit_fn_decls(prog);

        let mut head = String::new();
        std::mem::swap(&mut cg.out, &mut head);

        // ── shared header ────────────────────────────────────────────
        // File-scope mutable state lives in exactly one unit; everything else
        // is `static inline`, so the header can be included many times.
        const ARGV_DEF: &str = "static int g_ix_argc = 0;\nstatic char** g_ix_argv = NULL;";
        const POOL_DEF: &str = "static IxParPool g_ix_pool = {0};";
        if !head.contains(ARGV_DEF) || !head.contains(POOL_DEF) {
            return Err(
                "incremental backend: runtime state markers changed (codegen_c::emit_runtime)"
                    .into(),
            );
        }
        let head = head
            .replace(ARGV_DEF, "extern int g_ix_argc;\nextern char** g_ix_argv;")
            .replace(POOL_DEF, "extern IxParPool g_ix_pool;");
        let mut header = String::with_capacity(head.len() + 128);
        header.push_str("#ifndef IX_PRELUDE_H\n#define IX_PRELUDE_H\n");
        header.push_str(&head);
        header.push_str("\n#endif /* IX_PRELUDE_H */\n");

        let mut state = String::with_capacity(256);
        state.push_str("#include \"ix_prelude.h\"\n\n");
        state.push_str("int g_ix_argc = 0;\nchar** g_ix_argv = NULL;\nIxParPool g_ix_pool;
");
        state.push_str("void ix_state_touch(void) { (void)g_ix_argc; (void)g_ix_argv; }\n");

        // ── per-module units ─────────────────────────────────────────
        let mut units: Vec<CUnit> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for f in &prog.fns {
            let hmark = cg.helpers.len();
            cg.out.clear();
            cg.emit_fn(f, prog);
            let mut body = String::new();
            std::mem::swap(&mut cg.out, &mut body);
            let helpers = cg.helpers[hmark..].to_string();
            let key = f
                .origin
                .clone()
                .unwrap_or_else(|| "<unit>".to_string());
            let slot = *index.entry(key.clone()).or_insert_with(|| {
                units.push(CUnit {
                    key: key.clone(),
                    body: String::new(),
                });
                units.len() - 1
            });
            units[slot].body.push_str(&helpers);
            units[slot].body.push_str(&body);
        }
        for u in &mut units {
            let mut text = String::with_capacity(u.body.len() + 64);
            text.push_str("#include \"ix_prelude.h\"\n\n");
            text.push_str(&u.body);
            u.body = text;
        }

        // ── entry unit ───────────────────────────────────────────────
        cg.out.clear();
        cg.emit_entry_wrapper(prog);
        let mut entry = String::new();
        std::mem::swap(&mut cg.out, &mut entry);
        let mut entry_text = String::from("#include \"ix_prelude.h\"\n\n");
        entry_text.push_str(&entry);
        if !entry.is_empty() {
            entry_text.push_str("\n/* keep the state unit referenced */\n");
            entry_text.push_str("void ix_state_touch(void);\n");
            entry_text.push_str("static void (*const ix_state_ref)(void) = ix_state_touch;\n");
        }

        Ok(CUnits {
            header,
            state,
            units,
            entry: entry_text,
        })
    }

    fn next_tmp(&mut self) -> usize {
        self.tmp_id += 1;
        self.tmp_id
    }

    fn next_fn(&mut self) -> usize {
        self.fn_id += 1;
        self.fn_id
    }

    fn pad(&self) -> String {
        "  ".repeat(self.indent)
    }

    /// C/POSIX names that the generated translation unit already inherits from
    /// the system headers.  Declaring `extern int32_t open(uint8_t*, ...)` next
    /// to `<fcntl.h>` is a hard error, so such names are emitted under an
    /// `ix_ext_` prefix and re-attached to the real symbol with a GNU asm
    /// label.  Mangle and declaration use the same table, so call sites stay
    /// consistent for both `extern fn` declarations and user definitions.
    fn c_conflicting_sym(name: &str) -> bool {
        matches!(
            name,
            "open" | "close" | "read" | "write" | "lseek" | "pread" | "pwrite"
                | "rename" | "remove" | "mkdir" | "rmdir" | "stat" | "fstat" | "lstat"
                | "chmod" | "chown" | "unlink" | "truncate" | "link" | "symlink" | "readlink"
                | "opendir" | "closedir" | "readdir" | "realpath" | "getcwd" | "chdir"
                | "gettimeofday" | "clock_gettime" | "time" | "clock" | "sleep" | "usleep"
                | "nanosleep" | "localtime" | "gmtime" | "strftime" | "mktime"
                | "socket" | "bind" | "listen" | "accept" | "connect" | "send" | "recv"
                | "sendto" | "recvfrom" | "shutdown" | "setsockopt" | "getsockopt"
                | "select" | "poll" | "inet_addr" | "inet_ntoa" | "htons" | "ntohs"
                | "htonl" | "ntohl" | "gethostbyname" | "getaddrinfo" | "freeaddrinfo"
                | "getenv" | "setenv" | "putenv" | "system" | "popen" | "pclose"
                | "fork" | "exec" | "execl" | "execlp" | "execv" | "execvp"
                | "wait" | "waitpid" | "kill" | "signal" | "getpid" | "getppid"
                | "getuid" | "geteuid" | "mmap" | "munmap" | "msync" | "mprotect"
                | "memcpy" | "memmove" | "memset" | "memcmp" | "memchr"
                | "strlen" | "strcmp" | "strncmp" | "strcpy" | "strncpy" | "strcat"
                | "strncat" | "strstr" | "strchr" | "strrchr" | "strdup" | "strtok"
                | "strtol" | "strtoul" | "strtod" | "strtof" | "atoi" | "atol" | "atof"
                | "sprintf" | "snprintf" | "vsnprintf" | "sscanf" | "printf" | "fprintf"
                | "puts" | "putchar" | "fopen" | "fclose" | "fread" | "fwrite"
                | "fseek" | "ftell" | "fseeko" | "ftello" | "fflush" | "fgets" | "fputs"
                | "feof" | "ferror" | "perror" | "rewind" | "tmpfile" | "tmpnam"
                | "malloc" | "calloc" | "realloc" | "free" | "aligned_alloc"
                | "exit" | "abort" | "atexit" | "qsort" | "bsearch"
                | "abs" | "labs" | "llabs" | "sqrt" | "sqrtf" | "pow" | "powf"
                | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2"
                | "floor" | "ceil" | "round" | "trunc" | "fmod" | "exp" | "log" | "log2"
                | "log10" | "fabs" | "fmin" | "fmax" | "isnan" | "isinf"
                | "toupper" | "tolower" | "isdigit" | "isalpha" | "isspace" | "isalnum"
        )
    }

    fn mangle_fn(name: &str) -> String {
        let m = if name == "main" {
            "ix_user_main".to_string()
        } else {
            let base = name.replace("::", "__");
            if Self::c_conflicting_sym(name) {
                format!("ix_ext_{base}")
            } else {
                base
            }
        };
        if split_external() && !split_is_extern(name) {
            format!("ixf_{m}")
        } else {
            m
        }
    }

    fn c_type(ty: &Type) -> String {
        match ty {
            Type::I8 => "int8_t".into(),
            Type::I16 => "int16_t".into(),
            Type::I32 => "int32_t".into(),
            Type::I64 => "int64_t".into(),
            Type::U8 => "uint8_t".into(),
            Type::U16 => "uint16_t".into(),
            Type::U32 => "uint32_t".into(),
            Type::U64 => "uint64_t".into(),
            Type::F32 => "float".into(),
            Type::F64 => "double".into(),
            Type::F32x4 => "IxV4".into(),
            Type::F32x8 => "IxV8".into(),
            Type::Chan(_) => "IxChan*".into(),
            Type::Handle(_) => "IxJoin*".into(),
            Type::Bool => "bool".into(),
            Type::Str => "IxStr".into(),
            Type::Void => "void".into(),
            Type::Ptr(inner) => format!("{}*", Self::c_type(inner)),
            Type::Array(inner) => format!("{}*", Self::c_type(inner)),
            Type::Struct(n) => format!("IxStruct_{n}"),
            Type::Soa(n) => format!("IxSoa_{n}"),
            Type::Arena => "IxArena".into(),
            Type::Unknown => "int64_t".into(),
        }
    }

    fn c_align(ty: &Type) -> usize {
        match ty {
            Type::I8 | Type::U8 | Type::Bool => 1,
            Type::I16 | Type::U16 => 2,
            Type::I32 | Type::U32 | Type::F32 => 4,
            _ => 8,
        }
    }

    fn escape_c_str(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\0' => out.push_str("\\0"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn emit_runtime(&mut self) {
        self.out.push_str(
            r#"/* Generated by IX-Lang compiler (ixc) v1.0.0 */
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#if defined(__AVX2__)
#include <immintrin.h>
#endif

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <malloc.h>
#define IX_EXPORT __declspec(dllexport)
#define IX_STDCALL __stdcall
#else
#include <time.h>
#include <unistd.h>
#include <pthread.h>
#include <sched.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <dirent.h>
#include <fcntl.h>
#include <errno.h>
#define IX_EXPORT __attribute__((visibility("default")))
#define IX_STDCALL
#endif

static int g_ix_argc = 0;
static char** g_ix_argv = NULL;

typedef struct {
  const char* ptr;
  int64_t len;
} IxStr;

static inline IxStr ix_str_lit(const char* s, int64_t n) {
  IxStr r; r.ptr = s; r.len = n; return r;
}
static inline IxStr ix_str_from_c(const char* s) {
  if (!s) return ix_str_lit("", 0);
  return ix_str_lit(s, (int64_t)strlen(s));
}
static inline const char* ix_cstr(IxStr s) {
  char* b = (char*)malloc((size_t)s.len + 1);
  if (s.len > 0) memcpy(b, s.ptr, (size_t)s.len);
  b[s.len] = '\0';
  return b;
}

static inline void ix_print_str(IxStr s) { fwrite(s.ptr, 1, (size_t)s.len, stdout); }
static inline void ix_println_str(IxStr s) { fwrite(s.ptr, 1, (size_t)s.len, stdout); fputc('\n', stdout); }
static inline void ix_eprintln_str(IxStr s) { fwrite(s.ptr, 1, (size_t)s.len, stderr); fputc('\n', stderr); }
static inline void ix_print_i64(int64_t v) { printf("%lld", (long long)v); }
static inline void ix_println_i64(int64_t v) { printf("%lld\n", (long long)v); }
static inline void ix_eprintln_i64(int64_t v) { fprintf(stderr, "%lld\n", (long long)v); }
static inline void ix_print_u64(uint64_t v) { printf("%llu", (unsigned long long)v); }
static inline void ix_println_u64(uint64_t v) { printf("%llu\n", (unsigned long long)v); }
static inline void ix_print_f64(double v) { printf("%.6f", v); }
static inline void ix_println_f64(double v) { printf("%.6f\n", v); }
static inline void ix_print_bool(bool v) { fputs(v ? "true" : "false", stdout); }
static inline void ix_println_bool(bool v) { fputs(v ? "true\n" : "false\n", stdout); }

static inline IxStr ix_read_line(void) {
  size_t cap = 256, len = 0;
  char* buf = (char*)malloc(cap);
  int c;
  while ((c = fgetc(stdin)) != EOF && c != '\n') {
    if (len + 1 >= cap) { cap *= 2; buf = (char*)realloc(buf, cap); }
    buf[len++] = (char)c;
  }
  if (len > 0 && buf[len - 1] == '\r') len--;
  buf[len] = '\0';
  return ix_str_lit(buf, (int64_t)len);
}

static inline IxStr ix_read_file(IxStr path) {
  char* p = (char*)ix_cstr(path);
  FILE* f = fopen(p, "rb");
  free(p);
  if (!f) return ix_str_lit("", 0);
  fseek(f, 0, SEEK_END);
  long sz = ftell(f);
  fseek(f, 0, SEEK_SET);
  if (sz < 0) { fclose(f); return ix_str_lit("", 0); }
  char* buf = (char*)malloc((size_t)sz + 1);
  size_t rd = fread(buf, 1, (size_t)sz, f);
  fclose(f);
  buf[rd] = '\0';
  return ix_str_lit(buf, (int64_t)rd);
}

static inline bool ix_write_file(IxStr path, IxStr data) {
  char* p = (char*)ix_cstr(path);
  FILE* f = fopen(p, "wb");
  free(p);
  if (!f) return false;
  size_t wr = data.len > 0 ? fwrite(data.ptr, 1, (size_t)data.len, f) : 0;
  fclose(f);
  return wr == (size_t)data.len;
}

static inline bool ix_file_exists(IxStr path) {
  char* p = (char*)ix_cstr(path);
  FILE* f = fopen(p, "rb");
  free(p);
  if (f) { fclose(f); return true; }
  return false;
}

static inline IxStr ix_str_concat(IxStr a, IxStr b) {
  int64_t total = a.len + b.len;
  char* buf = (char*)malloc((size_t)total + 1);
  if (a.len > 0) memcpy(buf, a.ptr, (size_t)a.len);
  if (b.len > 0) memcpy(buf + a.len, b.ptr, (size_t)b.len);
  buf[total] = '\0';
  return ix_str_lit(buf, total);
}

static inline bool ix_str_eq(IxStr a, IxStr b) {
  return a.len == b.len && (a.len == 0 || memcmp(a.ptr, b.ptr, (size_t)a.len) == 0);
}

static inline bool ix_str_contains(IxStr hay, IxStr needle) {
  if (needle.len == 0) return true;
  if (needle.len > hay.len) return false;
  for (int64_t i = 0; i <= hay.len - needle.len; i++) {
    if (memcmp(hay.ptr + i, needle.ptr, (size_t)needle.len) == 0) return true;
  }
  return false;
}

static inline IxStr ix_str_substr(IxStr s, int64_t start, int64_t len) {
  if (start < 0) start = 0;
  if (start >= s.len || len <= 0) return ix_str_lit("", 0);
  if (start + len > s.len) len = s.len - start;
  char* buf = (char*)malloc((size_t)len + 1);
  memcpy(buf, s.ptr + start, (size_t)len);
  buf[len] = '\0';
  return ix_str_lit(buf, len);
}

static inline IxStr ix_int_to_str(int64_t v) {
  char* buf = (char*)malloc(32);
  int n = snprintf(buf, 32, "%lld", (long long)v);
  return ix_str_lit(buf, (int64_t)n);
}

static inline IxStr ix_float_to_str(double v) {
  char* buf = (char*)malloc(64);
  int n = snprintf(buf, 64, "%.6f", v);
  return ix_str_lit(buf, (int64_t)n);
}

static inline int64_t ix_str_to_int(IxStr s) {
  char* c = (char*)ix_cstr(s);
  int64_t v = strtoll(c, NULL, 10);
  free(c);
  return v;
}

static inline double ix_str_to_float(IxStr s) {
  char* c = (char*)ix_cstr(s);
  double v = strtod(c, NULL);
  free(c);
  return v;
}

static inline int64_t ix_time_ns(void) {
#if defined(_WIN32)
  LARGE_INTEGER freq, cnt;
  QueryPerformanceFrequency(&freq);
  QueryPerformanceCounter(&cnt);
  return (int64_t)((double)cnt.QuadPart * 1e9 / (double)freq.QuadPart);
#else
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
#endif
}
static inline double ix_time_ms(void) { return (double)ix_time_ns() * 1e-6; }
static inline void ix_sleep_ms(int64_t ms) {
#if defined(_WIN32)
  Sleep((DWORD)ms);
#else
  struct timespec ts;
  ts.tv_sec = ms / 1000;
  ts.tv_nsec = (ms % 1000) * 1000000L;
  nanosleep(&ts, NULL);
#endif
}

static inline int32_t ix_num_threads(void) {
#if defined(_WIN32)
  SYSTEM_INFO si; GetSystemInfo(&si);
  return (int32_t)(si.dwNumberOfProcessors > 0 ? si.dwNumberOfProcessors : 1);
#else
  long n = sysconf(_SC_NPROCESSORS_ONLN);
  return (int32_t)(n > 0 ? n : 1);
#endif
}

typedef int64_t (*IxThreadFn)(int64_t);
typedef struct {
  IxThreadFn fn;
  int64_t arg;
  int64_t ret;
#if defined(_WIN32)
  HANDLE handle;
#else
  pthread_t tid;
#endif
} IxThreadTask;

#if defined(_WIN32)
static DWORD WINAPI ix_thread_trampoline(LPVOID p) {
  IxThreadTask* t = (IxThreadTask*)p;
  t->ret = t->fn(t->arg);
  return 0;
}
static inline int64_t ix_thread_spawn(IxThreadFn fn, int64_t arg) {
  IxThreadTask* t = (IxThreadTask*)malloc(sizeof(IxThreadTask));
  t->fn = fn; t->arg = arg; t->ret = 0;
  t->handle = CreateThread(NULL, 0, ix_thread_trampoline, t, 0, NULL);
  return (int64_t)(uintptr_t)t;
}
static inline int64_t ix_thread_join(int64_t h) {
  IxThreadTask* t = (IxThreadTask*)(uintptr_t)h;
  WaitForSingleObject(t->handle, INFINITE);
  CloseHandle(t->handle);
  int64_t r = t->ret; free(t); return r;
}
#else
static void* ix_thread_trampoline(void* p) {
  IxThreadTask* t = (IxThreadTask*)p;
  t->ret = t->fn(t->arg);
  return NULL;
}
static inline int64_t ix_thread_spawn(IxThreadFn fn, int64_t arg) {
  IxThreadTask* t = (IxThreadTask*)malloc(sizeof(IxThreadTask));
  t->fn = fn; t->arg = arg; t->ret = 0;
  pthread_create(&t->tid, NULL, ix_thread_trampoline, t);
  return (int64_t)(uintptr_t)t;
}
static inline int64_t ix_thread_join(int64_t h) {
  IxThreadTask* t = (IxThreadTask*)(uintptr_t)h;
  pthread_join(t->tid, NULL);
  int64_t r = t->ret; free(t); return r;
}

typedef void (*IxParWorkFn)(void*);
typedef struct {
  volatile uint64_t gen;
  volatile int32_t remaining;
  volatile int32_t shutdown;
  volatile IxParWorkFn fn;
  void* volatile args[16];
  int32_t active_threads;
  pthread_t workers[15];
  int32_t started;
} IxParPool;
static IxParPool g_ix_pool = {0};

static void* ix_pool_worker(void* p) {
  int32_t slot = (int32_t)(intptr_t)p;
  uint64_t my_gen = 0;
  for (;;) {
    int spins = 0;
    while (__atomic_load_n(&g_ix_pool.gen, __ATOMIC_ACQUIRE) == my_gen) {
      if (__atomic_load_n(&g_ix_pool.shutdown, __ATOMIC_ACQUIRE)) return NULL;
      if (++spins < 20000) {
#if defined(__x86_64__)
        __asm__ volatile("pause" ::: "memory");
#endif
      } else {
        sched_yield();
      }
    }
    my_gen = __atomic_load_n(&g_ix_pool.gen, __ATOMIC_ACQUIRE);
    if (slot < __atomic_load_n(&g_ix_pool.active_threads, __ATOMIC_ACQUIRE)) {
      IxParWorkFn fn = g_ix_pool.fn;
      void* arg = g_ix_pool.args[slot];
      fn(arg);
      __atomic_sub_fetch(&g_ix_pool.remaining, 1, __ATOMIC_RELEASE);
    }
  }
}

static void ix_pool_ensure(int32_t nt) {
  if (g_ix_pool.started >= nt - 1) return;
  for (int32_t i = g_ix_pool.started; i < nt - 1; i++) {
    pthread_create(&g_ix_pool.workers[i], NULL, ix_pool_worker, (void*)(intptr_t)(i + 1));
  }
  g_ix_pool.started = nt - 1;
}

static inline void ix_pool_dispatch(IxParWorkFn fn, void** ctx_ptrs, int32_t used) {
  if (used <= 1) { if (used == 1) fn(ctx_ptrs[0]); return; }
  ix_pool_ensure(used);
  g_ix_pool.fn = fn;
  for (int32_t i = 0; i < used; i++) g_ix_pool.args[i] = ctx_ptrs[i];
  __atomic_store_n(&g_ix_pool.active_threads, used, __ATOMIC_RELEASE);
  __atomic_store_n(&g_ix_pool.remaining, used - 1, __ATOMIC_RELEASE);
  __atomic_add_fetch(&g_ix_pool.gen, 1, __ATOMIC_RELEASE);
  fn(ctx_ptrs[0]);
  int spins = 0;
  while (__atomic_load_n(&g_ix_pool.remaining, __ATOMIC_ACQUIRE) > 0) {
    if (++spins < 20000) {
#if defined(__x86_64__)
      __asm__ volatile("pause" ::: "memory");
#endif
    } else {
      sched_yield();
    }
  }
}
#endif

static inline void* ix_aligned_alloc(size_t align, size_t bytes) {
  size_t sz = (bytes + align - 1) & ~(align - 1);
  if (sz == 0) sz = align;
#if defined(_WIN32)
  return _aligned_malloc(sz, align);
#else
  void* p = NULL;
  if (posix_memalign(&p, align, sz) != 0) return NULL;
  memset(p, 0, sz);
  return p;
#endif
}
static inline void ix_aligned_free(void* p) {
#if defined(_WIN32)
  _aligned_free(p);
#else
  free(p);
#endif
}

typedef struct {
  uint8_t* base;
  size_t cap;
  size_t offset;
} IxArena;

static inline IxArena ix_arena_new(int64_t cap) {
  IxArena a;
  a.cap = cap > 0 ? (size_t)cap : 64;
  a.base = (uint8_t*)ix_aligned_alloc(64, a.cap);
  a.offset = 0;
  return a;
}
static inline void* ix_arena_alloc(IxArena* a, size_t bytes, size_t align) {
  size_t off = (a->offset + (align - 1)) & ~(align - 1);
#if !defined(IX_NO_BOUNDS_CHECK)
  if (off + bytes > a->cap) {
    fprintf(stderr, "[ix runtime] arena overflow: need %zu, cap %zu\\n", off + bytes, a->cap);
    abort();
  }
#endif
  void* p = a->base + off;
  a->offset = off + bytes;
  return p;
}
static inline void ix_arena_reset(IxArena* a) { a->offset = 0; }

#if defined(__AVX2__)
static inline float ix_hsum256(__m256 v) {
  __m128 hi = _mm256_extractf128_ps(v, 1);
  __m128 lo = _mm256_castps256_ps128(v);
  __m128 s = _mm_add_ps(lo, hi);
  __m128 sh = _mm_movehdup_ps(s);
  __m128 s2 = _mm_add_ps(s, sh);
  sh = _mm_movehl_ps(sh, s2);
  s2 = _mm_add_ss(s2, sh);
  return _mm_cvtss_f32(s2);
}
static inline __m256 ix_abs256(__m256 v) {
  return _mm256_andnot_ps(_mm256_set1_ps(-0.0f), v);
}
static inline __m256 ix_neg256(__m256 v) {
  return _mm256_xor_ps(v, _mm256_set1_ps(-0.0f));
}
static inline __m256 ix_not256(__m256 v) {
  return _mm256_xor_ps(v, _mm256_castsi256_ps(_mm256_set1_epi32(-1)));
}
#endif

static inline int32_t ix_arg_count(void) { return g_ix_argc; }
static inline IxStr ix_arg_at(int64_t i) {
  if (i < 0 || i >= g_ix_argc || !g_ix_argv) return ix_str_lit("", 0);
  return ix_str_from_c(g_ix_argv[i]);
}
static inline uint8_t* ix_mem_alloc(int64_t n) {
  return (uint8_t*)ix_aligned_alloc(64, n > 0 ? (size_t)n : 64);
}
static inline void ix_mem_free(void* p) { if (p) ix_aligned_free(p); }
static inline void ix_mem_zero(void* p, int64_t n) { if (p && n > 0) memset(p, 0, (size_t)n); }
static inline void ix_mem_copy(void* dst, const void* src, int64_t n) {
  if (dst && src && n > 0) memcpy(dst, src, (size_t)n);
}
static inline uint16_t ix_read_u16_le(const uint8_t* p, int64_t off) {
  uint16_t v; memcpy(&v, p + off, 2); return v;
}
static inline uint32_t ix_read_u32_le(const uint8_t* p, int64_t off) {
  uint32_t v; memcpy(&v, p + off, 4); return v;
}
static inline int32_t ix_read_i32_le(const uint8_t* p, int64_t off) {
  int32_t v; memcpy(&v, p + off, 4); return v;
}
static inline uint64_t ix_read_u64_le(const uint8_t* p, int64_t off) {
  uint64_t v; memcpy(&v, p + off, 8); return v;
}
static inline void ix_write_u16_le(uint8_t* p, int64_t off, uint16_t v) { memcpy(p + off, &v, 2); }
static inline void ix_write_u32_le(uint8_t* p, int64_t off, uint32_t v) { memcpy(p + off, &v, 4); }
static inline void ix_write_u64_le(uint8_t* p, int64_t off, uint64_t v) { memcpy(p + off, &v, 8); }
static inline IxStr ix_str_from_buf(const uint8_t* p, int64_t off, int64_t len) {
  if (!p || len <= 0) return ix_str_lit("", 0);
  /* Owned snapshot: the resulting `str` stays valid after the source buffer is
     mutated or released with mem_free().  Buffers are transient in practice, so
     a view would dangle. */
  char* ix_sfb = (char*)malloc((size_t)len + 1);
  if (!ix_sfb) return ix_str_lit("", 0);
  memcpy(ix_sfb, p + off, (size_t)len);
  ix_sfb[len] = '\0';
  return ix_str_lit(ix_sfb, len);
}
static inline uint8_t ix_str_byte(IxStr s, int64_t i) {
  if (!s.ptr || i < 0 || i >= s.len) return 0;
  return (uint8_t)s.ptr[i];
}
static inline IxStr ix_utf16_to_str(const uint8_t* p, int64_t chars) {
  if (!p || chars <= 0) return ix_str_lit("", 0);
  if (chars > 1024) chars = 1024;
  char* out = (char*)malloc((size_t)chars * 3 + 1);
  int64_t k = 0;
  for (int64_t i = 0; i < chars; i++) {
    uint16_t c; memcpy(&c, p + i * 2, 2);
    if (c < 0x80) { out[k++] = (char)c; }
    else if (c < 0x800) {
      out[k++] = (char)(0xC0 | (c >> 6));
      out[k++] = (char)(0x80 | (c & 0x3F));
    } else {
      out[k++] = (char)(0xE0 | (c >> 12));
      out[k++] = (char)(0x80 | ((c >> 6) & 0x3F));
      out[k++] = (char)(0x80 | (c & 0x3F));
    }
  }
  out[k] = '\0';
  return ix_str_lit(out, k);
}
static inline bool ix_str_eq_ci_sub(IxStr hay, IxStr needle) {
  if (needle.len == 0) return true;
  if (needle.len > hay.len) return false;
  for (int64_t i = 0; i <= hay.len - needle.len; i++) {
    int ok = 1;
    for (int64_t j = 0; j < needle.len; j++) {
      unsigned char a = (unsigned char)hay.ptr[i + j];
      unsigned char b = (unsigned char)needle.ptr[j];
      if (a >= 'A' && a <= 'Z') a += 32;
      if (b >= 'A' && b <= 'Z') b += 32;
      if (a != b) { ok = 0; break; }
    }
    if (ok) return true;
  }
  return false;
}
static inline IxStr ix_float_to_str_p(double v, int64_t prec) {
  char fmt[16], *buf = (char*)malloc(64);
  if (prec < 0) prec = 0;
  if (prec > 9) prec = 9;
  snprintf(fmt, sizeof(fmt), "%%.%lldf", (long long)prec);
  int n = snprintf(buf, 64, fmt, v);
  return ix_str_lit(buf, (int64_t)n);
}
static inline bool ix_os_append_file(IxStr path, IxStr data) {
  char* p = (char*)ix_cstr(path);
  FILE* f = fopen(p, "ab");
  free(p);
  if (!f) return false;
  size_t wr = data.len > 0 ? fwrite(data.ptr, 1, (size_t)data.len, f) : 0;
  fclose(f);
  return wr == (size_t)data.len;
}
static inline bool ix_os_is_windows(void) {
#if defined(_WIN32)
  return true;
#else
  return false;
#endif
}

#if !defined(_WIN32)
static inline IxStr ix_os_self_exe(void) {
  char* buf = (char*)malloc(4096);
  ssize_t n = readlink("/proc/self/exe", buf, 4095);
  if (n <= 0) { free(buf); return ix_str_lit("", 0); }
  buf[n] = '\0';
  return ix_str_lit(buf, (int64_t)n);
}
static inline int64_t ix_read_proc_status_kb(const char* key) {
  FILE* f = fopen("/proc/self/status", "r");
  if (!f) return 0;
  char line[256];
  size_t klen = strlen(key);
  int64_t val = 0;
  while (fgets(line, sizeof(line), f)) {
    if (strncmp(line, key, klen) == 0) {
      val = strtoll(line + klen, NULL, 10) * 1024LL;
      break;
    }
  }
  fclose(f);
  return val;
}
static inline int64_t ix_os_read_mem_rss(void) { return ix_read_proc_status_kb("VmRSS:"); }
static inline int64_t ix_os_read_mem_anon(void) { return ix_read_proc_status_kb("RssAnon:"); }
static inline int64_t ix_os_read_mem_hwm(void) { return ix_read_proc_status_kb("VmHWM:"); }
static inline int64_t ix_os_read_fd_count(void) {
  DIR* d = opendir("/proc/self/fd");
  if (!d) return 0;
  int64_t cnt = 0;
  struct dirent* e;
  while ((e = readdir(d)) != NULL) {
    if (e->d_name[0] != '.') cnt++;
  }
  closedir(d);
  return cnt;
}
static inline int64_t ix_os_dir_open(IxStr path) {
  char pbuf[512];
  size_t n = path.len < 511 ? (size_t)path.len : 511;
  memcpy(pbuf, path.ptr, n); pbuf[n] = '\0';
  return (int64_t)(uintptr_t)opendir(pbuf);
}
static inline IxStr ix_os_dir_next(int64_t h) {
  if (!h) return ix_str_lit("", 0);
  struct dirent* e = readdir((DIR*)(uintptr_t)h);
  if (!e) return ix_str_lit("", 0);
  return ix_str_from_c(e->d_name);
}
static inline void ix_os_dir_close(int64_t h) {
  if (h) closedir((DIR*)(uintptr_t)h);
}
static inline IxStr ix_os_read_link(IxStr path) {
  char pbuf[512];
  size_t n = path.len < 511 ? (size_t)path.len : 511;
  memcpy(pbuf, path.ptr, n); pbuf[n] = '\0';
  char out[512];
  ssize_t r = readlink(pbuf, out, sizeof(out) - 1);
  if (r <= 0) return ix_str_lit("", 0);
  char* heap = (char*)malloc((size_t)r + 1);
  memcpy(heap, out, (size_t)r);
  heap[r] = '\0';
  return ix_str_lit(heap, (int64_t)r);
}
static inline int64_t ix_os_file_read_into(IxStr path, uint8_t* buf, int64_t cap) {
  char pbuf[512];
  size_t n = path.len < 511 ? (size_t)path.len : 511;
  memcpy(pbuf, path.ptr, n); pbuf[n] = '\0';
  int fd = open(pbuf, O_RDONLY);
  if (fd < 0) return -1;
  int64_t total = 0;
  while (total < cap - 1) {
    ssize_t r = read(fd, buf + total, (size_t)(cap - 1 - total));
    if (r <= 0) break;
    total += (int64_t)r;
  }
  close(fd);
  buf[total] = '\0';
  return total;
}
static inline bool ix_os_access_exists(IxStr path) {
  char pbuf[128];
  size_t n = path.len < 127 ? (size_t)path.len : 127;
  memcpy(pbuf, path.ptr, n); pbuf[n] = '\0';
  return access(pbuf, F_OK) == 0;
}
static inline double ix_os_spawn_wait_ms(IxStr cmd, IxStr a1, IxStr a2) {
  char* c = (char*)ix_cstr(cmd);
  char* s1 = a1.len > 0 ? (char*)ix_cstr(a1) : NULL;
  char* s2 = a2.len > 0 ? (char*)ix_cstr(a2) : NULL;
  int64_t t0 = ix_time_ns();
  pid_t pid = fork();
  if (pid == 0) {
    int devnull = open("/dev/null", O_WRONLY);
    if (devnull >= 0) { dup2(devnull, 1); dup2(devnull, 2); close(devnull); }
    char* argv_c[4];
    argv_c[0] = c;
    int k = 1;
    if (s1) argv_c[k++] = s1;
    if (s2) argv_c[k++] = s2;
    argv_c[k] = NULL;
    execv(c, argv_c);
    _exit(127);
  }
  int status = 0;
  if (pid > 0) waitpid(pid, &status, 0);
  int64_t t1 = ix_time_ns();
  free(c); if (s1) free(s1); if (s2) free(s2);
  return (double)(t1 - t0) * 1e-6;
}
#else
static inline IxStr ix_os_self_exe(void) { return ix_str_lit("", 0); }
static inline int64_t ix_os_read_mem_rss(void) { return 0; }
static inline int64_t ix_os_read_mem_anon(void) { return 0; }
static inline int64_t ix_os_read_mem_hwm(void) { return 0; }
static inline int64_t ix_os_read_fd_count(void) { return 0; }
static inline int64_t ix_os_dir_open(IxStr p) { (void)p; return 0; }
static inline IxStr ix_os_dir_next(int64_t h) { (void)h; return ix_str_lit("", 0); }
static inline void ix_os_dir_close(int64_t h) { (void)h; }
static inline IxStr ix_os_read_link(IxStr p) { (void)p; return ix_str_lit("", 0); }
static inline int64_t ix_os_file_read_into(IxStr p, uint8_t* b, int64_t c) { (void)p; (void)b; (void)c; return -1; }
static inline bool ix_os_access_exists(IxStr p) { (void)p; return false; }
static inline double ix_os_spawn_wait_ms(IxStr c, IxStr a1, IxStr a2) { (void)c; (void)a1; (void)a2; return 0.0; }
#endif

static inline void ix_simd_fill_u32(uint32_t* dst, int64_t count, uint32_t val) {
  if (!dst || count <= 0) return;
#if defined(__AVX2__)
  __m256i v = _mm256_set1_epi32((int32_t)val);
  int64_t i = 0;
  for (; i + 32 <= count; i += 32) {
    _mm256_storeu_si256((__m256i*)(dst + i), v);
    _mm256_storeu_si256((__m256i*)(dst + i + 8), v);
    _mm256_storeu_si256((__m256i*)(dst + i + 16), v);
    _mm256_storeu_si256((__m256i*)(dst + i + 24), v);
  }
  for (; i + 8 <= count; i += 8) {
    _mm256_storeu_si256((__m256i*)(dst + i), v);
  }
  for (; i < count; i++) dst[i] = val;
#else
  for (int64_t i = 0; i < count; i++) dst[i] = val;
#endif
}

static inline void ix_simd_fill_span_u32(uint32_t* dst, int64_t off, int64_t count, uint32_t val) {
  ix_simd_fill_u32(dst + off, count, val);
}

static inline void ix_simd_blend_row_u32(uint32_t* dst, int64_t off, int64_t count, uint32_t src, float alpha) {
  if (!dst || count <= 0 || alpha <= 0.002f) return;
  uint32_t* p = dst + off;
  if (alpha >= 0.998f) { ix_simd_fill_u32(p, count, src); return; }
  float sr = (float)((src >> 16) & 0xFF);
  float sg = (float)((src >> 8) & 0xFF);
  float sb = (float)(src & 0xFF);
  float inv = 1.0f - alpha;
  int64_t i = 0;
#if defined(__AVX2__)
  __m256 vsr = _mm256_set1_ps(sr * alpha + 0.5f);
  __m256 vsg = _mm256_set1_ps(sg * alpha + 0.5f);
  __m256 vsb = _mm256_set1_ps(sb * alpha + 0.5f);
  __m256 vinv = _mm256_set1_ps(inv);
  __m256i vmask = _mm256_set1_epi32(0xFF);
  __m256i vamask = _mm256_set1_epi32((int32_t)0xFF000000U);
  for (; i + 8 <= count; i += 8) {
    __m256i d = _mm256_loadu_si256((const __m256i*)(p + i));
    __m256 dr = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(d, 16), vmask));
    __m256 dg = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(d, 8), vmask));
    __m256 db = _mm256_cvtepi32_ps(_mm256_and_si256(d, vmask));
    __m256i rr = _mm256_cvttps_epi32(_mm256_fmadd_ps(dr, vinv, vsr));
    __m256i gg = _mm256_cvttps_epi32(_mm256_fmadd_ps(dg, vinv, vsg));
    __m256i bb = _mm256_cvttps_epi32(_mm256_fmadd_ps(db, vinv, vsb));
    __m256i res = _mm256_or_si256(vamask, _mm256_or_si256(_mm256_slli_epi32(rr, 16), _mm256_or_si256(_mm256_slli_epi32(gg, 8), bb)));
    _mm256_storeu_si256((__m256i*)(p + i), res);
  }
#endif
  for (; i < count; i++) {
    uint32_t dv = p[i];
    uint32_t rr = (uint32_t)(sr * alpha + (float)((dv >> 16) & 0xFF) * inv + 0.5f);
    uint32_t gg = (uint32_t)(sg * alpha + (float)((dv >> 8) & 0xFF) * inv + 0.5f);
    uint32_t bb = (uint32_t)(sb * alpha + (float)(dv & 0xFF) * inv + 0.5f);
    p[i] = 0xFF000000U | (rr << 16) | (gg << 8) | bb;
  }
}

static inline void ix_simd_blend_rect_u32(uint32_t* dst, int64_t buf_w, int64_t x0, int64_t y0, int64_t x1, int64_t y1, uint32_t src, float alpha) {
  int64_t span = x1 - x0;
  if (span <= 0 || alpha <= 0.002f) return;
  if (alpha >= 0.998f) {
    for (int64_t y = y0; y < y1; y++) ix_simd_fill_u32(dst + y * buf_w + x0, span, src);
  } else {
    for (int64_t y = y0; y < y1; y++) ix_simd_blend_row_u32(dst, y * buf_w + x0, span, src, alpha);
  }
}

"#,
        );
    }

    fn emit_profile_banner(&mut self, prog: &IrProgram) {
        let p = &prog.profile;
        let _ = writeln!(
            self.out,
            "// Generated by ixc 1.4.0 | profile={} fast_math={} no_bounds_check={} align64={}",
            if p.game_mode { "ixg-game" } else { "ix-standard" },
            if p.fast_math { 1 } else { 0 },
            if p.no_bounds_checks { 1 } else { 0 },
            if p.align64 { 1 } else { 0 },
        );
        if p.game_mode {
            let _ = writeln!(self.out, "#define IX_GAME_PROFILE 1");
        }
        if p.no_bounds_checks {
            let _ = writeln!(self.out, "#define IX_NO_BOUNDS_CHECK 1");
        }
        if p.align64 {
            let _ = writeln!(self.out, "#define IX_ALIGN64 1");
        }
    }

    fn emit_types(&mut self, prog: &IrProgram) {
        let st_align = if prog.profile.align64 {
            "__attribute__((aligned(64))) "
        } else {
            ""
        };
        for st in &prog.structs {
            let _ = writeln!(self.out, "typedef struct {st_align}IxStruct_{} {{", st.name);
            for f in &st.fields {
                let _ = writeln!(self.out, "  {} {};", Self::c_type(&f.ty), f.name);
            }
            let _ = writeln!(self.out, "}} IxStruct_{};\n", st.name);
        }
        for soa in &prog.soas {
            let _ = writeln!(
                self.out,
                "typedef struct __attribute__((aligned(64))) IxSoa_{} {{",
                soa.name
            );
            for f in &soa.fields {
                let _ = writeln!(
                    self.out,
                    "  {}* __restrict__ {};",
                    Self::c_type(&f.ty),
                    f.name
                );
            }
            let _ = writeln!(self.out, "  int64_t len;\n  int64_t cap;");
            let _ = writeln!(self.out, "}} IxSoa_{};", soa.name);

            let _ = writeln!(
                self.out,
                "static inline IxSoa_{0} IxSoa_{0}_new(int64_t n) {{",
                soa.name
            );
            let _ = writeln!(self.out, "  IxSoa_{} t;", soa.name);
            let _ = writeln!(self.out, "  int64_t cap = (n + 15) & ~15LL;");
            let _ = writeln!(self.out, "  t.len = n; t.cap = cap;");
            for f in &soa.fields {
                let _ = writeln!(
                    self.out,
                    "  t.{0} = ({1}*)ix_aligned_alloc(64, (size_t)cap * sizeof({1}));",
                    f.name,
                    Self::c_type(&f.ty)
                );
            }
            let _ = writeln!(self.out, "  return t;\n}}");

            let _ = writeln!(
                self.out,
                "static inline void IxSoa_{0}_free(IxSoa_{0}* t) {{",
                soa.name
            );
            for f in &soa.fields {
                let _ = writeln!(
                    self.out,
                    "  ix_aligned_free(t->{0}); t->{0} = NULL;",
                    f.name
                );
            }
            let _ = writeln!(self.out, "  t->len = 0; t->cap = 0;\n}}\n");
        }
    }

    fn emit_externs(&mut self, prog: &IrProgram) {
        for ef in &prog.extern_fns {
            let is_ixcfg_fn = prog.ixcfg_schemas.iter().any(|sc| {
                ef.name == format!("{}_default", sc.struct_name)
                    || ef.name == format!("{}_load", sc.struct_name)
                    || ef.name == format!("{}_save", sc.struct_name)
                    || ef.name.starts_with(&format!("{}_get_", sc.struct_name))
            });
            if is_ixcfg_fn { continue; }
            if ef.name.starts_with("gpu_") { continue; }
            let callconv = match ef.abi {
                Abi::System => "IX_STDCALL ",
                _ => "",
            };
            let params: Vec<String> = ef
                .params
                .iter()
                .map(|p| format!("{} {}", Self::c_type(&p.ty), p.name))
                .collect();
            let sym = Self::mangle_fn(&ef.name);
            // Renamed externs keep the original linker symbol through a GNU
            // asm label (`ix_ext_open` -> `open`), so system headers and our
            // declarations never clash.
            let asm_label = if sym != ef.name {
                format!(" __asm__(\"{}\");", ef.name)
            } else {
                ";".to_string()
            };
            let _ = writeln!(
                self.out,
                "extern {} {}{}({}){}",
                Self::c_type(&ef.ret_ty),
                callconv,
                sym,
                if params.is_empty() {
                    "void".into()
                } else {
                    params.join(", ")
                },
                asm_label
            );
        }
        if !prog.extern_fns.is_empty() {
            self.out.push('\n');
        }
    }

    fn emit_consts(&mut self, prog: &IrProgram) {
        for c in &prog.consts {
            // `str` constants must be file-scope constant expressions, so use a
            // plain aggregate initialiser instead of the ix_str_lit() helper.
            if matches!(c.ty, Type::Str) {
                if let crate::sema::TExprKind::StrLit(s) = &c.value.kind {
                    let _ = writeln!(
                        self.out,
                        "static const IxStr ix_const_{} = {{ {}, {}LL }};",
                        c.name,
                        Self::escape_c_str(s),
                        s.len()
                    );
                    continue;
                }
            }
            let _ = writeln!(
                self.out,
                "static const {} ix_const_{} = {};",
                Self::c_type(&c.ty),
                c.name,
                self.render_texpr_const(&c.value)
            );
        }
        if !prog.consts.is_empty() {
            self.out.push('\n');
        }
    }

    fn render_texpr_const(&self, e: &crate::sema::TExpr) -> String {
        use crate::sema::TExprKind;
        match &e.kind {
            TExprKind::IntLit(v) => format!("{v}LL"),
            TExprKind::FloatLit(v) => {
                if e.ty == Type::F32 {
                    format!("{v:.9}f")
                } else {
                    format!("{v:.17}")
                }
            }
            TExprKind::BoolLit(b) => b.to_string(),
            TExprKind::StrLit(s) => format!("ix_str_lit({}, {}LL)", Self::escape_c_str(s), s.len()),
            TExprKind::Unary { op: UnaryOp::Neg, expr } => {
                format!("(-{})", self.render_texpr_const(expr))
            }
            TExprKind::Binary { op, left, right } => {
                let op_s = Self::bin_op_str(*op);
                format!(
                    "({} {op_s} {})",
                    self.render_texpr_const(left),
                    self.render_texpr_const(right)
                )
            }
            _ => "0".into(),
        }
    }

    fn emit_fn_decls(&mut self, prog: &IrProgram) {
        for f in &prog.fns {
            let (prefix, callconv, fname) = self.fn_sig_parts(f);
            let params: Vec<String> = f
                .params
                .iter()
                .map(|(n, t, _)| format!("{} {n}", Self::c_type(t)))
                .collect();
            let _ = writeln!(
                self.out,
                "{prefix}{} {callconv}{fname}({});",
                Self::c_type(&f.ret_ty),
                if params.is_empty() {
                    "void".into()
                } else {
                    params.join(", ")
                }
            );
        }
        self.out.push('\n');
    }

    fn fn_sig_parts(&self, f: &IrFn) -> (&'static str, &'static str, String) {
        let prefix = if f.is_pub && matches!(f.abi, Abi::C | Abi::System) {
            "IX_EXPORT "
        } else if split_external() {
            // cross-unit symbol in the incremental backend
            ""
        } else {
            "static "
        };
        let callconv = if f.abi == Abi::System {
            "IX_STDCALL "
        } else {
            ""
        };
        let fname = if matches!(f.abi, Abi::C | Abi::System) && f.name != "main" {
            f.name.clone()
        } else {
            Self::mangle_fn(&f.name)
        };
        (prefix, callconv, fname)
    }

    fn emit_fn(&mut self, f: &IrFn, prog: &IrProgram) {
        self.current_vars.clear();
        // NOTE: module-level constants are NOT locals — they are emitted as
        // `ix_const_<name>` at file scope, and `Ident` maps to that spelling.
        for (pn, pt, _) in &f.params {
            self.current_vars.insert(pn.clone(), pt.clone());
        }
        let (prefix, callconv, fname) = self.fn_sig_parts(f);
        let params: Vec<String> = f
            .params
            .iter()
            .map(|(n, t, _)| format!("{} {n}", Self::c_type(t)))
            .collect();
        let _ = writeln!(
            self.out,
            "{prefix}{} {callconv}{fname}({}) {{",
            Self::c_type(&f.ret_ty),
            if params.is_empty() {
                "void".into()
            } else {
                params.join(", ")
            }
        );
        self.indent = 1;
        self.emit_block(&f.body, prog);
        self.indent = 0;
        self.out.push_str("}\n\n");
    }

    fn emit_entry_wrapper(&mut self, prog: &IrProgram) {
        if let Some(m) = prog.fns.iter().find(|f| f.name == "main") {
            let entry = Self::mangle_fn("main");
            self.out.push_str("int main(int argc, char** argv) {\n");
            self.out.push_str("  g_ix_argc = argc; g_ix_argv = argv;\n");
            if m.ret_ty == Type::Void {
                let _ = writeln!(self.out, "  {entry}();\n  return 0;");
            } else {
                let _ = writeln!(self.out, "  return (int){entry}();");
            }
            self.out.push_str("}\n");
        }
    }

    fn emit_block(&mut self, stmts: &[IrStmt], prog: &IrProgram) {
        for s in stmts {
            self.emit_stmt(s, prog);
        }
    }

    fn emit_stmt(&mut self, s: &IrStmt, prog: &IrProgram) {
        let p = self.pad();
        match s {
            IrStmt::Let { name, ty, init, .. } => {
                self.current_vars.insert(name.clone(), ty.clone());
                let val = self.emit_expr(init);
                let _ = writeln!(self.out, "{p}{} {name} = {val};", Self::c_type(ty));
            }
            IrStmt::ArenaDecl { name, capacity } => {
                self.current_vars.insert(name.clone(), Type::Arena);
                let cap = self.emit_expr(capacity);
                let _ = writeln!(self.out, "{p}IxArena {name} = ix_arena_new((int64_t)({cap}));");
            }
            IrStmt::Assign { target, op, value } => {
                let lhs = self.emit_expr(target);
                let rhs = self.emit_expr(value);
                let ops = match op {
                    AssignOp::Eq => "=",
                    AssignOp::PlusEq => "+=",
                    AssignOp::MinusEq => "-=",
                    AssignOp::StarEq => "*=",
                    AssignOp::SlashEq => "/=",
                };
                let _ = writeln!(self.out, "{p}{lhs} {ops} {rhs};");
            }
            IrStmt::Expr(e) => {
                let es = self.emit_expr(e);
                let _ = writeln!(self.out, "{p}{es};");
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.emit_expr(cond);
                let _ = writeln!(self.out, "{p}if ({c}) {{");
                self.indent += 1;
                self.emit_block(then_body, prog);
                self.indent -= 1;
                if !else_body.is_empty() {
                    let _ = writeln!(self.out, "{p}}} else {{");
                    self.indent += 1;
                    self.emit_block(else_body, prog);
                    self.indent -= 1;
                }
                let _ = writeln!(self.out, "{p}}}");
            }
            IrStmt::While { cond, body } => {
                let c = self.emit_expr(cond);
                let _ = writeln!(self.out, "{p}while ({c}) {{");
                self.indent += 1;
                self.emit_block(body, prog);
                self.indent -= 1;
                let _ = writeln!(self.out, "{p}}}");
            }
            IrStmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let st = self.emit_expr(start);
                let en = self.emit_expr(end);
                if prog.profile.game_mode {
                    let _ = writeln!(self.out, "{p}#pragma GCC ivdep");
                }
                let _ = writeln!(
                    self.out,
                    "{p}for (int64_t {var} = (int64_t)({st}); {var} < (int64_t)({en}); {var}++) {{"
                );
                self.current_vars.insert(var.clone(), Type::I64);
                self.indent += 1;
                self.emit_block(body, prog);
                self.indent -= 1;
                let _ = writeln!(self.out, "{p}}}");
            }
            IrStmt::Match { expr, arms } => {
                let tmp = format!("_ix_m{}", self.next_tmp());
                let es = self.emit_expr(expr);
                let _ = writeln!(self.out, "{p}{} {tmp} = {es};", Self::c_type(&expr.ty));
                let mut first = true;
                for arm in arms {
                    let kw = if first { "if" } else { "else if" };
                    match &arm.pattern {
                        MatchPattern::Wildcard => {
                            if first {
                                let _ = writeln!(self.out, "{p}{{");
                            } else {
                                let _ = writeln!(self.out, "{p}else {{");
                            }
                        }
                        MatchPattern::Int(v) => {
                            let _ = writeln!(self.out, "{p}{kw} ({tmp} == ({v}LL)) {{");
                        }
                        MatchPattern::Bool(b) => {
                            let _ = writeln!(self.out, "{p}{kw} ({tmp} == {b}) {{");
                        }
                        MatchPattern::Str(s) => {
                            let _ = writeln!(
                                self.out,
                                "{p}{kw} (ix_str_eq({tmp}, ix_str_lit({}, {}LL))) {{",
                                Self::escape_c_str(s),
                                s.len()
                            );
                        }
                    }
                    first = false;
                    self.indent += 1;
                    self.emit_block(&arm.body, prog);
                    self.indent -= 1;
                    let _ = writeln!(self.out, "{p}}}");
                }
            }
            IrStmt::SimdEach {
                parallel,
                var,
                table,
                soa_type,
                body,
                plan,
            } => {
                if plan.eligible {
                    if *parallel {
                        self.emit_simd_parallel(var, table, soa_type, body, plan, prog);
                    } else {
                        self.emit_simd_serial(var, table, soa_type, body, plan, prog);
                    }
                } else {
                    self.emit_simd_scalar_fallback(var, table, soa_type, body, prog);
                }
            }
            IrStmt::Return(Some(e)) => {
                let es = self.emit_expr(e);
                let _ = writeln!(self.out, "{p}return {es};");
            }
            IrStmt::Return(None) => {
                let _ = writeln!(self.out, "{p}return;");
            }
            IrStmt::Break => {
                let _ = writeln!(self.out, "{p}break;");
            }
            IrStmt::Continue => {
                let _ = writeln!(self.out, "{p}continue;");
            }
        }
    }

    fn emit_simd_scalar_fallback(
        &mut self,
        var: &str,
        table: &str,
        soa_type: &str,
        body: &[IrStmt],
        prog: &IrProgram,
    ) {
        let p = self.pad();
        let idx = format!("_ix_i{}", self.next_tmp());
        let _ = writeln!(
            self.out,
            "{p}/* scalar fallback for simd each {var} in {table} */"
        );
        let _ = writeln!(
            self.out,
            "{p}for (int64_t {idx} = 0; {idx} < {table}.len; {idx}++) {{"
        );
        self.indent += 1;
        let _ = prog;
        let _ = soa_type;
        for s in body {
            self.emit_stmt_soa_row(s, var, table, &idx);
        }
        self.indent -= 1;
        let _ = writeln!(self.out, "{p}}}");
    }

    fn emit_stmt_soa_row(&mut self, s: &IrStmt, var: &str, table: &str, idx: &str) {
        let p = self.pad();
        match s {
            IrStmt::Let { name, ty, init, .. } => {
                let val = self.emit_expr_soa_row(init, var, table, idx);
                self.current_vars.insert(name.clone(), ty.clone());
                let _ = writeln!(self.out, "{p}{} {name} = {val};", Self::c_type(ty));
            }
            IrStmt::Assign { target, op, value } => {
                let l = self.emit_expr_soa_row(target, var, table, idx);
                let r = self.emit_expr_soa_row(value, var, table, idx);
                let ops = match op {
                    AssignOp::Eq => "=",
                    AssignOp::PlusEq => "+=",
                    AssignOp::MinusEq => "-=",
                    AssignOp::StarEq => "*=",
                    AssignOp::SlashEq => "/=",
                };
                let _ = writeln!(self.out, "{p}{l} {ops} {r};");
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.emit_expr_soa_row(cond, var, table, idx);
                let _ = writeln!(self.out, "{p}if ({c}) {{");
                self.indent += 1;
                for ts in then_body {
                    self.emit_stmt_soa_row(ts, var, table, idx);
                }
                self.indent -= 1;
                if !else_body.is_empty() {
                    let _ = writeln!(self.out, "{p}}} else {{");
                    self.indent += 1;
                    for es in else_body {
                        self.emit_stmt_soa_row(es, var, table, idx);
                    }
                    self.indent -= 1;
                }
                let _ = writeln!(self.out, "{p}}}");
            }
            IrStmt::Expr(e) => {
                let es = self.emit_expr_soa_row(e, var, table, idx);
                let _ = writeln!(self.out, "{p}{es};");
            }
            _ => {}
        }
    }

    fn emit_expr_soa_row(&mut self, e: &IrExpr, var: &str, table: &str, idx: &str) -> String {
        match &e.kind {
            IrExprKind::FieldAccess {
                object,
                field,
                is_soa_field: true,
            } if matches!(&object.kind, IrExprKind::Ident(n) if n == var) => {
                format!("{table}.{field}[{idx}]")
            }
            IrExprKind::Binary { op, left, right } => {
                let l = self.emit_expr_soa_row(left, var, table, idx);
                let r = self.emit_expr_soa_row(right, var, table, idx);
                format!("({l} {} {r})", Self::bin_op_str(*op))
            }
            IrExprKind::Fma {
                a,
                b,
                c,
                neg_ab,
                neg_c,
            } => {
                let sa = self.emit_expr_soa_row(a, var, table, idx);
                let sb = self.emit_expr_soa_row(b, var, table, idx);
                let sc = self.emit_expr_soa_row(c, var, table, idx);
                let fn_name = if e.ty == Type::F32 { "fmaf" } else { "fma" };
                match (neg_ab, neg_c) {
                    (false, false) => format!("{fn_name}({sa}, {sb}, {sc})"),
                    (false, true) => format!("{fn_name}({sa}, {sb}, -({sc}))"),
                    (true, false) => format!("{fn_name}(-({sa}), {sb}, {sc})"),
                    (true, true) => format!("{fn_name}(-({sa}), {sb}, -({sc}))"),
                }
            }
            IrExprKind::Unary { op, expr } => {
                let s = self.emit_expr_soa_row(expr, var, table, idx);
                let os = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    UnaryOp::Deref => "*",
                    UnaryOp::AddrOf => "&",
                };
                format!("({os}({s}))")
            }
            IrExprKind::Call { callee, args, is_builtin } => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr_soa_row(a, var, table, idx))
                    .collect();
                if *is_builtin {
                    self.cur_call_ty = e.ty.clone();
                    self.render_builtin(callee, &rendered, args)
                } else {
                    format!("{}({})", Self::mangle_fn(callee), rendered.join(", "))
                }
            }
            _ => self.emit_expr(e),
        }
    }

    fn collect_simd_outer_scalars(
        stmts: &[IrStmt],
        row_var: &str,
        locals: &mut HashSet<String>,
        reductions: &[String],
        out: &mut Vec<String>,
    ) {
        for s in stmts {
            match s {
                IrStmt::Let { name, init, .. } => {
                    Self::collect_simd_outer_expr(init, row_var, locals, reductions, out);
                    locals.insert(name.clone());
                }
                IrStmt::Assign { target, value, .. } => {
                    Self::collect_simd_outer_expr(value, row_var, locals, reductions, out);
                    if let IrExprKind::Ident(n) = &target.kind {
                        if !locals.contains(n) && !reductions.contains(n) && !out.contains(n) {
                            out.push(n.clone());
                        }
                    }
                }
                IrStmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    Self::collect_simd_outer_expr(cond, row_var, locals, reductions, out);
                    Self::collect_simd_outer_scalars(then_body, row_var, locals, reductions, out);
                    Self::collect_simd_outer_scalars(else_body, row_var, locals, reductions, out);
                }
                _ => {}
            }
        }
    }

    fn collect_simd_outer_expr(
        e: &IrExpr,
        row_var: &str,
        locals: &HashSet<String>,
        reductions: &[String],
        out: &mut Vec<String>,
    ) {
        match &e.kind {
            IrExprKind::Ident(n) => {
                if !locals.contains(n) && !reductions.contains(n) && !out.contains(n) {
                    out.push(n.clone());
                }
            }
            IrExprKind::Binary { left, right, .. } => {
                Self::collect_simd_outer_expr(left, row_var, locals, reductions, out);
                Self::collect_simd_outer_expr(right, row_var, locals, reductions, out);
            }
            IrExprKind::Fma { a, b, c, .. } => {
                Self::collect_simd_outer_expr(a, row_var, locals, reductions, out);
                Self::collect_simd_outer_expr(b, row_var, locals, reductions, out);
                Self::collect_simd_outer_expr(c, row_var, locals, reductions, out);
            }
            IrExprKind::Unary { expr, .. } => {
                Self::collect_simd_outer_expr(expr, row_var, locals, reductions, out);
            }
            IrExprKind::Call { args, .. } => {
                for a in args {
                    Self::collect_simd_outer_expr(a, row_var, locals, reductions, out);
                }
            }
            _ => {}
        }
    }

    fn emit_simd_serial(
        &mut self,
        var: &str,
        table: &str,
        _soa_type: &str,
        body: &[IrStmt],
        plan: &SimdPlan,
        _prog: &IrProgram,
    ) {
        let p = self.pad();
        let all_fields = Self::merge_fields(&plan.read_fields, &plan.write_fields);
        let mut locals = HashSet::new();
        let mut outer_scalars = Vec::new();
        Self::collect_simd_outer_scalars(body, var, &mut locals, &plan.reductions, &mut outer_scalars);

        let _ = writeln!(self.out, "{p}{{ /* IX-Lang AVX2/FMA kernel (8x f32/tick) */");
        self.indent += 1;
        let ip = self.pad();
        let _ = writeln!(self.out, "{ip}const int64_t _ix_n = {table}.len;");
        for f in &all_fields {
            let _ = writeln!(
                self.out,
                "{ip}float* __restrict__ _p_{f} = {table}.{f};"
            );
        }
        let _ = writeln!(self.out, "#if defined(__AVX2__)");
        let _ = writeln!(self.out, "{ip}const int64_t _ix_vn = _ix_n & ~7LL;");
        for sc in &outer_scalars {
            if matches!(self.current_vars.get(sc), Some(Type::Bool)) {
                let _ = writeln!(
                    self.out,
                    "{ip}const __m256 _vb_{sc} = {sc} ? _mm256_castsi256_ps(_mm256_set1_epi32(-1)) : _mm256_setzero_ps();"
                );
            } else {
                let _ = writeln!(
                    self.out,
                    "{ip}const __m256 _vb_{sc} = _mm256_set1_ps({sc});"
                );
            }
        }
        for red in &plan.reductions {
            let _ = writeln!(self.out, "{ip}__m256 _vr_{red} = _mm256_setzero_ps();");
        }
        let _ = writeln!(self.out, "{ip}for (int64_t _ix_i = 0; _ix_i < _ix_vn; _ix_i += 8) {{");
        self.indent += 1;
        self.emit_avx2_loop_body(var, body, plan, &all_fields, &outer_scalars);
        self.indent -= 1;
        let _ = writeln!(self.out, "{ip}}}");
        for red in &plan.reductions {
            let _ = writeln!(self.out, "{ip}{red} += ix_hsum256(_vr_{red});");
        }
        // Scalar tail for lengths not divisible by 8.
        let _ = writeln!(self.out, "{ip}for (int64_t _ix_t = _ix_vn; _ix_t < _ix_n; _ix_t++) {{");
        self.indent += 1;
        for s in body {
            self.emit_stmt_soa_row(s, var, table, "_ix_t");
        }
        self.indent -= 1;
        let _ = writeln!(self.out, "{ip}}}");
        let _ = writeln!(self.out, "#else");
        let _ = writeln!(self.out, "{ip}for (int64_t _ix_t = 0; _ix_t < _ix_n; _ix_t++) {{");
        self.indent += 1;
        for s in body {
            self.emit_stmt_soa_row(s, var, table, "_ix_t");
        }
        self.indent -= 1;
        let _ = writeln!(self.out, "{ip}}}");
        let _ = writeln!(self.out, "#endif");
        self.indent -= 1;
        let _ = writeln!(self.out, "{p}}}");
    }

    fn emit_simd_parallel(
        &mut self,
        var: &str,
        table: &str,
        soa_type: &str,
        body: &[IrStmt],
        plan: &SimdPlan,
        _prog: &IrProgram,
    ) {
        let all_fields = Self::merge_fields(&plan.read_fields, &plan.write_fields);
        let mut locals = HashSet::new();
        let mut outer_scalars = Vec::new();
        Self::collect_simd_outer_scalars(body, var, &mut locals, &plan.reductions, &mut outer_scalars);

        let id = self.next_fn();
        let ctx_name = format!("IxParCtx_{id}");
        let worker_name = format!("ix_par_worker_{id}");

        // Emit worker context and pthread/Win32 entry in `self.helpers`.
        let mut h = String::new();
        let _ = writeln!(h, "typedef struct {{");
        for f in &all_fields {
            let _ = writeln!(h, "  float* __restrict__ p_{f};");
        }
        for sc in &outer_scalars {
            let cty = self
                .current_vars
                .get(sc)
                .map(Self::c_type)
                .unwrap_or_else(|| "float".into());
            let _ = writeln!(h, "  {cty} sc_{sc};");
        }
        for red in &plan.reductions {
            let _ = writeln!(h, "  float red_{red};");
        }
        let _ = writeln!(h, "  int64_t start;\n  int64_t end;\n}} {ctx_name};");
        let _ = writeln!(h, "#if defined(_WIN32)\nstatic DWORD WINAPI {worker_name}(LPVOID _arg) {{");
        let _ = writeln!(h, "#else\nstatic void* {worker_name}(void* _arg) {{\n#endif");
        let _ = writeln!(h, "  {ctx_name}* _c = ({ctx_name}*)_arg;");
        for f in &all_fields {
            let _ = writeln!(h, "  float* __restrict__ _p_{f} = _c->p_{f};");
        }
        for sc in &outer_scalars {
            let cty = self
                .current_vars
                .get(sc)
                .map(Self::c_type)
                .unwrap_or_else(|| "float".into());
            let _ = writeln!(h, "  {cty} {sc} = _c->sc_{sc};");
        }
        for red in &plan.reductions {
            let _ = writeln!(h, "  float {red} = 0.0f;");
        }
        let _ = writeln!(h, "  const int64_t _ix_start = _c->start;");
        let _ = writeln!(h, "  const int64_t _ix_end = _c->end;");
        let _ = writeln!(h, "#if defined(__AVX2__)");
        let _ = writeln!(h, "  const int64_t _ix_vn = _ix_start + ((_ix_end - _ix_start) & ~7LL);");
        for sc in &outer_scalars {
            if matches!(self.current_vars.get(sc), Some(Type::Bool)) {
                let _ = writeln!(
                    h,
                    "  const __m256 _vb_{sc} = {sc} ? _mm256_castsi256_ps(_mm256_set1_epi32(-1)) : _mm256_setzero_ps();"
                );
            } else {
                let _ = writeln!(h, "  const __m256 _vb_{sc} = _mm256_set1_ps({sc});");
            }
        }
        for red in &plan.reductions {
            let _ = writeln!(h, "  __m256 _vr_{red} = _mm256_setzero_ps();");
        }
        let _ = writeln!(h, "  for (int64_t _ix_i = _ix_start; _ix_i < _ix_vn; _ix_i += 8) {{");

        let mut saved_out = String::new();
        let saved_indent = self.indent;
        std::mem::swap(&mut self.out, &mut saved_out);
        self.indent = 2;
        self.emit_avx2_loop_body(var, body, plan, &all_fields, &outer_scalars);
        std::mem::swap(&mut self.out, &mut saved_out);
        self.indent = saved_indent;
        h.push_str(&saved_out);

        let _ = writeln!(h, "  }}");
        for red in &plan.reductions {
            let _ = writeln!(h, "  {red} += ix_hsum256(_vr_{red});");
        }
        let _ = writeln!(h, "  for (int64_t _ix_t = _ix_vn; _ix_t < _ix_end; _ix_t++) {{");
        let mut tail_out = String::new();
        std::mem::swap(&mut self.out, &mut tail_out);
        self.indent = 2;
        for s in body {
            self.emit_stmt_soa_row_ptrs(s, var, "_p_", "_ix_t");
        }
        std::mem::swap(&mut self.out, &mut tail_out);
        self.indent = saved_indent;
        h.push_str(&tail_out);
        let _ = writeln!(h, "  }}");
        let _ = writeln!(h, "#else");
        let _ = writeln!(h, "  for (int64_t _ix_t = _ix_start; _ix_t < _ix_end; _ix_t++) {{");
        h.push_str(&tail_out);
        let _ = writeln!(h, "  }}\n#endif");
        for red in &plan.reductions {
            let _ = writeln!(h, "  _c->red_{red} = {red};");
        }
        let _ = writeln!(h, "#if defined(_WIN32)\n  return 0;\n#else\n  return NULL;\n#endif\n}}");
        let _ = writeln!(h, "#if !defined(_WIN32)\nstatic void {worker_name}_thunk(void* _arg) {{ {worker_name}(_arg); }}\n#endif\n");
        let _ = soa_type;
        self.helpers.push_str(&h);

        // Emit dispatcher at call site.
        let p = self.pad();
        let _ = writeln!(self.out, "{p}{{ /* IX-Lang parallel each AVX2/FMA */");
        let _ = writeln!(self.out, "{p}  int32_t _nt = ix_num_threads();");
        let _ = writeln!(self.out, "{p}  if (_nt > 16) _nt = 16;");
        let _ = writeln!(self.out, "{p}  if ({table}.len < 1024 || _nt < 2) _nt = 1;");
        let _ = writeln!(self.out, "{p}  {ctx_name} _ctxs[16];");
        let _ = writeln!(self.out, "{p}  int64_t _chunk = (({table}.len + _nt - 1) / _nt + 7) & ~7LL;");
        let _ = writeln!(self.out, "{p}  int32_t _used = 0;");
        let _ = writeln!(self.out, "{p}  for (int32_t _k = 0; _k < _nt; _k++) {{");
        let _ = writeln!(self.out, "{p}    int64_t _s = (int64_t)_k * _chunk;");
        let _ = writeln!(self.out, "{p}    if (_s >= {table}.len) break;");
        let _ = writeln!(self.out, "{p}    int64_t _e = _s + _chunk; if (_e > {table}.len) _e = {table}.len;");
        for f in &all_fields {
            let _ = writeln!(self.out, "{p}    _ctxs[_used].p_{f} = {table}.{f};");
        }
        for sc in &outer_scalars {
            let _ = writeln!(self.out, "{p}    _ctxs[_used].sc_{sc} = {sc};");
        }
        for red in &plan.reductions {
            let _ = writeln!(self.out, "{p}    _ctxs[_used].red_{red} = 0.0f;");
        }
        let _ = writeln!(self.out, "{p}    _ctxs[_used].start = _s; _ctxs[_used].end = _e; _used++;");
        let _ = writeln!(self.out, "{p}  }}");
        let _ = writeln!(self.out, "#if defined(_WIN32)");
        let _ = writeln!(self.out, "{p}  HANDLE _th[16];");
        let _ = writeln!(self.out, "{p}  for (int32_t _k = 1; _k < _used; _k++) _th[_k] = CreateThread(NULL, 0, {worker_name}, &_ctxs[_k], 0, NULL);");
        let _ = writeln!(self.out, "{p}  if (_used > 0) {worker_name}(&_ctxs[0]);");
        let _ = writeln!(self.out, "{p}  for (int32_t _k = 1; _k < _used; _k++) {{ WaitForSingleObject(_th[_k], INFINITE); CloseHandle(_th[_k]); }}");
        let _ = writeln!(self.out, "#else");
        let _ = writeln!(self.out, "{p}  void* _ptrs[16];");
        let _ = writeln!(self.out, "{p}  for (int32_t _k = 0; _k < _used; _k++) _ptrs[_k] = &_ctxs[_k];");
        let _ = writeln!(self.out, "{p}  ix_pool_dispatch({worker_name}_thunk, _ptrs, _used);");
        let _ = writeln!(self.out, "#endif");
        for red in &plan.reductions {
            let _ = writeln!(self.out, "{p}  for (int32_t _k = 0; _k < _used; _k++) {red} += _ctxs[_k].red_{red};");
        }
        let _ = writeln!(self.out, "{p}}}");
    }

    fn emit_stmt_soa_row_ptrs(&mut self, s: &IrStmt, var: &str, pfx: &str, idx: &str) {
        let p = self.pad();
        match s {
            IrStmt::Let { name, ty, init, .. } => {
                let v = self.emit_expr_soa_row_ptrs(init, var, pfx, idx);
                self.current_vars.insert(name.clone(), ty.clone());
                let _ = writeln!(self.out, "{p}{} {name} = {v};", Self::c_type(ty));
            }
            IrStmt::Assign { target, op, value } => {
                let l = self.emit_expr_soa_row_ptrs(target, var, pfx, idx);
                let r = self.emit_expr_soa_row_ptrs(value, var, pfx, idx);
                let ops = match op {
                    AssignOp::Eq => "=",
                    AssignOp::PlusEq => "+=",
                    AssignOp::MinusEq => "-=",
                    AssignOp::StarEq => "*=",
                    AssignOp::SlashEq => "/=",
                };
                let _ = writeln!(self.out, "{p}{l} {ops} {r};");
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.emit_expr_soa_row_ptrs(cond, var, pfx, idx);
                let _ = writeln!(self.out, "{p}if ({c}) {{");
                self.indent += 1;
                for ts in then_body {
                    self.emit_stmt_soa_row_ptrs(ts, var, pfx, idx);
                }
                self.indent -= 1;
                if !else_body.is_empty() {
                    let _ = writeln!(self.out, "{p}}} else {{");
                    self.indent += 1;
                    for es in else_body {
                        self.emit_stmt_soa_row_ptrs(es, var, pfx, idx);
                    }
                    self.indent -= 1;
                }
                let _ = writeln!(self.out, "{p}}}");
            }
            _ => {}
        }
    }

    fn emit_expr_soa_row_ptrs(&mut self, e: &IrExpr, var: &str, pfx: &str, idx: &str) -> String {
        match &e.kind {
            IrExprKind::FieldAccess {
                object,
                field,
                is_soa_field: true,
            } if matches!(&object.kind, IrExprKind::Ident(n) if n == var) => {
                format!("{pfx}{field}[{idx}]")
            }
            IrExprKind::Binary { op, left, right } => {
                let l = self.emit_expr_soa_row_ptrs(left, var, pfx, idx);
                let r = self.emit_expr_soa_row_ptrs(right, var, pfx, idx);
                format!("({l} {} {r})", Self::bin_op_str(*op))
            }
            IrExprKind::Fma {
                a,
                b,
                c,
                neg_ab,
                neg_c,
            } => {
                let sa = self.emit_expr_soa_row_ptrs(a, var, pfx, idx);
                let sb = self.emit_expr_soa_row_ptrs(b, var, pfx, idx);
                let sc = self.emit_expr_soa_row_ptrs(c, var, pfx, idx);
                match (neg_ab, neg_c) {
                    (false, false) => format!("fmaf({sa}, {sb}, {sc})"),
                    (false, true) => format!("fmaf({sa}, {sb}, -({sc}))"),
                    (true, false) => format!("fmaf(-({sa}), {sb}, {sc})"),
                    (true, true) => format!("fmaf(-({sa}), {sb}, -({sc}))"),
                }
            }
            IrExprKind::Unary { op, expr } => {
                let s = self.emit_expr_soa_row_ptrs(expr, var, pfx, idx);
                let os = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    _ => "",
                };
                format!("({os}({s}))")
            }
            IrExprKind::Call { callee, args, is_builtin } => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr_soa_row_ptrs(a, var, pfx, idx))
                    .collect();
                if *is_builtin {
                    self.cur_call_ty = e.ty.clone();
                    self.render_builtin(callee, &rendered, args)
                } else {
                    format!("{}({})", Self::mangle_fn(callee), rendered.join(", "))
                }
            }
            _ => self.emit_expr(e),
        }
    }

    fn merge_fields(reads: &[String], writes: &[String]) -> Vec<String> {
        let mut all = reads.to_vec();
        for w in writes {
            if !all.contains(w) {
                all.push(w.clone());
            }
        }
        all
    }

    fn emit_avx2_loop_body(
        &mut self,
        var: &str,
        body: &[IrStmt],
        plan: &SimdPlan,
        all_fields: &[String],
        outer_scalars: &[String],
    ) {
        let ip = self.pad();
        // Load all accessed fields into 256-bit YMM registers (aligned 64-byte base + 32-byte stride).
        for f in all_fields {
            let _ = writeln!(self.out, "{ip}__m256 _vf_{f} = _mm256_load_ps(_p_{f} + _ix_i);");
        }
        let mut locals = Vec::<String>::new();
        self.emit_avx2_stmts(var, body, plan, all_fields, outer_scalars, &mut locals, None);
        // Store only written fields.
        for f in &plan.write_fields {
            let _ = writeln!(self.out, "{ip}_mm256_store_ps(_p_{f} + _ix_i, _vf_{f});");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_avx2_stmts(
        &mut self,
        var: &str,
        stmts: &[IrStmt],
        plan: &SimdPlan,
        all_fields: &[String],
        outer_scalars: &[String],
        locals: &mut Vec<String>,
        active_mask: Option<&str>,
    ) {
        let ip = self.pad();
        for s in stmts {
            match s {
                IrStmt::Let { name, init, .. } => {
                    let v = self.emit_avx2_expr(init, var, locals, outer_scalars);
                    let _ = writeln!(self.out, "{ip}__m256 _vl_{name} = {v};");
                    if !locals.contains(name) {
                        locals.push(name.clone());
                    }
                }
                IrStmt::Assign { target, op, value } => {
                    let rhs = self.emit_avx2_expr(value, var, locals, outer_scalars);
                    match &target.kind {
                        IrExprKind::FieldAccess {
                            object,
                            field,
                            is_soa_field: true,
                        } if matches!(&object.kind, IrExprKind::Ident(n) if n == var) => {
                            let reg = format!("_vf_{field}");
                            let new_v = Self::avx2_apply_op(&reg, op, &rhs);
                            if let Some(m) = active_mask {
                                let _ = writeln!(
                                    self.out,
                                    "{ip}{reg} = _mm256_blendv_ps({reg}, {new_v}, {m});"
                                );
                            } else {
                                let _ = writeln!(self.out, "{ip}{reg} = {new_v};");
                            }
                        }
                        IrExprKind::Ident(n) if locals.contains(n) => {
                            let reg = format!("_vl_{n}");
                            let new_v = Self::avx2_apply_op(&reg, op, &rhs);
                            if let Some(m) = active_mask {
                                let _ = writeln!(
                                    self.out,
                                    "{ip}{reg} = _mm256_blendv_ps({reg}, {new_v}, {m});"
                                );
                            } else {
                                let _ = writeln!(self.out, "{ip}{reg} = {new_v};");
                            }
                        }
                        IrExprKind::Ident(n) if plan.reductions.contains(n) => {
                            let masked = match active_mask {
                                Some(m) => format!("_mm256_and_ps({rhs}, {m})"),
                                None => rhs,
                            };
                            let intr = if matches!(op, AssignOp::MinusEq) {
                                "_mm256_sub_ps"
                            } else {
                                "_mm256_add_ps"
                            };
                            let _ = writeln!(
                                self.out,
                                "{ip}_vr_{n} = {intr}(_vr_{n}, {masked});"
                            );
                        }
                        _ => {}
                    }
                }
                IrStmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    let cid = self.next_tmp();
                    let cmask_raw = format!("_mraw_{cid}");
                    let tmask = format!("_mt_{cid}");
                    let cv = self.emit_avx2_expr(cond, var, locals, outer_scalars);
                    let _ = writeln!(self.out, "{ip}__m256 {cmask_raw} = {cv};");
                    match active_mask {
                        Some(pm) => {
                            let _ = writeln!(
                                self.out,
                                "{ip}__m256 {tmask} = _mm256_and_ps({pm}, {cmask_raw});"
                            );
                        }
                        None => {
                            let _ = writeln!(self.out, "{ip}__m256 {tmask} = {cmask_raw};");
                        }
                    }
                    let mut locals_then = locals.clone();
                    self.emit_avx2_stmts(
                        var,
                        then_body,
                        plan,
                        all_fields,
                        outer_scalars,
                        &mut locals_then,
                        Some(&tmask),
                    );
                    if !else_body.is_empty() {
                        let emask = format!("_me_{cid}");
                        match active_mask {
                            Some(pm) => {
                                let _ = writeln!(
                                    self.out,
                                    "{ip}__m256 {emask} = _mm256_andnot_ps({cmask_raw}, {pm});"
                                );
                            }
                            None => {
                                let _ = writeln!(
                                    self.out,
                                    "{ip}__m256 {emask} = ix_not256({cmask_raw});"
                                );
                            }
                        }
                        let mut locals_else = locals.clone();
                        self.emit_avx2_stmts(
                            var,
                            else_body,
                            plan,
                            all_fields,
                            outer_scalars,
                            &mut locals_else,
                            Some(&emask),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn avx2_apply_op(reg: &str, op: &AssignOp, rhs: &str) -> String {
        match op {
            AssignOp::Eq => rhs.to_string(),
            AssignOp::PlusEq => format!("_mm256_add_ps({reg}, {rhs})"),
            AssignOp::MinusEq => format!("_mm256_sub_ps({reg}, {rhs})"),
            AssignOp::StarEq => format!("_mm256_mul_ps({reg}, {rhs})"),
            AssignOp::SlashEq => format!("_mm256_div_ps({reg}, {rhs})"),
        }
    }

    fn emit_avx2_expr(
        &mut self,
        e: &IrExpr,
        var: &str,
        locals: &[String],
        outer_scalars: &[String],
    ) -> String {
        match &e.kind {
            IrExprKind::FloatLit(v) => format!("_mm256_set1_ps({v:.9}f)"),
            IrExprKind::BoolLit(true) => "_mm256_castsi256_ps(_mm256_set1_epi32(-1))".into(),
            IrExprKind::BoolLit(false) => "_mm256_setzero_ps()".into(),
            IrExprKind::Ident(n) => {
                if locals.contains(n) {
                    format!("_vl_{n}")
                } else if outer_scalars.contains(n) {
                    format!("_vb_{n}")
                } else {
                    format!("_mm256_set1_ps({n})")
                }
            }
            IrExprKind::FieldAccess {
                object,
                field,
                is_soa_field: true,
            } if matches!(&object.kind, IrExprKind::Ident(n) if n == var) => {
                format!("_vf_{field}")
            }
            IrExprKind::Fma {
                a,
                b,
                c,
                neg_ab,
                neg_c,
            } => {
                let sa = self.emit_avx2_expr(a, var, locals, outer_scalars);
                let sb = self.emit_avx2_expr(b, var, locals, outer_scalars);
                let sc = self.emit_avx2_expr(c, var, locals, outer_scalars);
                let intr = match (neg_ab, neg_c) {
                    (false, false) => "_mm256_fmadd_ps",
                    (false, true) => "_mm256_fmsub_ps",
                    (true, false) => "_mm256_fnmadd_ps",
                    (true, true) => "_mm256_fnmsub_ps",
                };
                format!("{intr}({sa}, {sb}, {sc})")
            }
            IrExprKind::Binary { op, left, right } => {
                let l = self.emit_avx2_expr(left, var, locals, outer_scalars);
                let r = self.emit_avx2_expr(right, var, locals, outer_scalars);
                match op {
                    BinOp::Add => format!("_mm256_add_ps({l}, {r})"),
                    BinOp::Sub => format!("_mm256_sub_ps({l}, {r})"),
                    BinOp::Mul => format!("_mm256_mul_ps({l}, {r})"),
                    BinOp::Div => format!("_mm256_div_ps({l}, {r})"),
                    BinOp::Lt => format!("_mm256_cmp_ps({l}, {r}, _CMP_LT_OQ)"),
                    BinOp::Le => format!("_mm256_cmp_ps({l}, {r}, _CMP_LE_OQ)"),
                    BinOp::Gt => format!("_mm256_cmp_ps({l}, {r}, _CMP_GT_OQ)"),
                    BinOp::Ge => format!("_mm256_cmp_ps({l}, {r}, _CMP_GE_OQ)"),
                    BinOp::Eq => format!("_mm256_cmp_ps({l}, {r}, _CMP_EQ_OQ)"),
                    BinOp::Ne => format!("_mm256_cmp_ps({l}, {r}, _CMP_NEQ_OQ)"),
                    BinOp::And => format!("_mm256_and_ps({l}, {r})"),
                    BinOp::Or => format!("_mm256_or_ps({l}, {r})"),
                    _ => "_mm256_setzero_ps()".into(),
                }
            }
            IrExprKind::Unary { op: UnaryOp::Neg, expr } => {
                let s = self.emit_avx2_expr(expr, var, locals, outer_scalars);
                format!("ix_neg256({s})")
            }
            IrExprKind::Unary { op: UnaryOp::Not, expr } => {
                let s = self.emit_avx2_expr(expr, var, locals, outer_scalars);
                format!("ix_not256({s})")
            }
            IrExprKind::Call { callee, args, .. } => {
                let a: Vec<String> = args
                    .iter()
                    .map(|x| self.emit_avx2_expr(x, var, locals, outer_scalars))
                    .collect();
                match callee.as_str() {
                    "sqrt" => format!("_mm256_sqrt_ps({})", a[0]),
                    "abs" => format!("ix_abs256({})", a[0]),
                    "min" => format!("_mm256_min_ps({}, {})", a[0], a[1]),
                    "max" => format!("_mm256_max_ps({}, {})", a[0], a[1]),
                    "clamp" => format!("_mm256_min_ps(_mm256_max_ps({}, {}), {})", a[0], a[1], a[2]),
                    "floor" => format!("_mm256_floor_ps({})", a[0]),
                    "ceil" => format!("_mm256_ceil_ps({})", a[0]),
                    _ => "_mm256_setzero_ps()".into(),
                }
            }
            _ => "_mm256_setzero_ps()".into(),
        }
    }

    fn bin_op_str(op: BinOp) -> &'static str {
        match op {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }

    fn emit_expr(&mut self, e: &IrExpr) -> String {
        match &e.kind {
            IrExprKind::IntLit(v) => match e.ty {
                Type::U64 => format!("{v}ULL"),
                Type::U32 => format!("{v}U"),
                Type::I64 => format!("{v}LL"),
                _ => format!("{v}"),
            },
            IrExprKind::FloatLit(v) => {
                if e.ty == Type::F32 {
                    format!("{v:.9}f")
                } else {
                    format!("{v:.17}")
                }
            }
            IrExprKind::BoolLit(b) => b.to_string(),
            IrExprKind::StrLit(s) => {
                format!("ix_str_lit({}, {}LL)", Self::escape_c_str(s), s.len())
            }
            IrExprKind::Null => "NULL".into(),
            IrExprKind::Ident(n) => {
                // Const lookup check
                if self.current_vars.contains_key(n) {
                    n.clone()
                } else {
                    format!("ix_const_{n}")
                }
            }
            IrExprKind::FnRef(n) => Self::mangle_fn(n),
            IrExprKind::Binary { op, left, right } => {
                // ── SIMD vector arithmetic (v1.4.0) ─────────────────────
                if left.ty.is_vector() || right.ty.is_vector() {
                    let (vt, lanes) = if left.ty.is_vector() {
                        (left.ty.clone(), left.ty.lanes())
                    } else {
                        (right.ty.clone(), right.ty.lanes())
                    };
                    let opn = match op {
                        BinOp::Add => "add",
                        BinOp::Sub => "sub",
                        BinOp::Mul => "mul",
                        BinOp::Div => "div",
                        _ => "add",
                    };
                    let pre = if lanes == 4 { "ix_v4" } else { "ix_v8" };
                    let splat = if lanes == 4 { "ix_v4_splat" } else { "ix_v8_splat" };
                    let l = if left.ty.is_vector() {
                        self.emit_expr(left)
                    } else {
                        format!("{splat}((float)({}))", self.emit_expr(left))
                    };
                    let r = if right.ty.is_vector() {
                        self.emit_expr(right)
                    } else {
                        format!("{splat}((float)({}))", self.emit_expr(right))
                    };
                    let _ = vt;
                    format!("{pre}_{opn}({l}, {r})")
                } else if *op == BinOp::Eq && left.ty == Type::Str {
                    format!("ix_str_eq({}, {})", self.emit_expr(left), self.emit_expr(right))
                } else if *op == BinOp::Ne && left.ty == Type::Str {
                    format!("(!ix_str_eq({}, {}))", self.emit_expr(left), self.emit_expr(right))
                } else {
                    format!(
                        "({} {} {})",
                        self.emit_expr(left),
                        Self::bin_op_str(*op),
                        self.emit_expr(right)
                    )
                }
            }
            IrExprKind::Fma {
                a,
                b,
                c,
                neg_ab,
                neg_c,
            } => {
                let sa = self.emit_expr(a);
                let sb = self.emit_expr(b);
                let sc = self.emit_expr(c);
                let fn_name = if e.ty == Type::F32 { "fmaf" } else { "fma" };
                match (neg_ab, neg_c) {
                    (false, false) => format!("{fn_name}({sa}, {sb}, {sc})"),
                    (false, true) => format!("{fn_name}({sa}, {sb}, -({sc}))"),
                    (true, false) => format!("{fn_name}(-({sa}), {sb}, {sc})"),
                    (true, true) => format!("{fn_name}(-({sa}), {sb}, -({sc}))"),
                }
            }
            IrExprKind::Unary { op, expr } => {
                let s = self.emit_expr(expr);
                match op {
                    UnaryOp::Neg => format!("(-({s}))"),
                    UnaryOp::Not => format!("(!({s}))"),
                    UnaryOp::Deref => format!("(*({s}))"),
                    // `&` needs an lvalue: a method receiver such as
                    // `q.cross(v)` is an rvalue, so park it in a statement
                    // expression that survives for the whole statement.
                    UnaryOp::AddrOf => {
                        if Self::is_lvalue(expr) {
                            format!("(&({s}))")
                        } else {
                            // C99 array compound literal: its storage lives for
                            // the whole enclosing block, so the pointer stays
                            // valid (unlike a statement-expression temp).
                            let ty = Self::c_type(&expr.ty);
                            let val = self.emit_expr(expr);
                            format!("(&(({ty}[]){{ {val} }})[0])")
                        }
                    }
                }
            }
            IrExprKind::Cast { expr, ty } => {
                format!("(({})({}))", Self::c_type(ty), self.emit_expr(expr))
            }
            IrExprKind::Call {
                callee,
                args,
                is_builtin,
            } => {
                let rendered: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
                if *is_builtin {
                    self.cur_call_ty = e.ty.clone();
                    self.render_builtin(callee, &rendered, args)
                } else {
                    format!("{}({})", Self::mangle_fn(callee), rendered.join(", "))
                }
            }
            IrExprKind::FieldAccess { object, field, .. } => {
                let obj = self.emit_expr(object);
                if matches!(object.ty, Type::Ptr(_)) {
                    format!("({obj})->{field}")
                } else {
                    format!("({obj}).{field}")
                }
            }
            IrExprKind::Index { object, index } => {
                format!("{}[{}]", self.emit_expr(object), self.emit_expr(index))
            }
            IrExprKind::StructInit { name, fields } => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(fnm, fv)| format!(".{fnm} = {}", self.emit_expr(fv)))
                    .collect();
                format!("(IxStruct_{name}){{ {} }}", parts.join(", "))
            }
            IrExprKind::SoaNew { table, count } => {
                format!("IxSoa_{table}_new((int64_t)({}))", self.emit_expr(count))
            }
            IrExprKind::SoaLen { table } => format!("({}).len", self.emit_expr(table)),
            IrExprKind::SoaFree { table } => {
                format!("IxSoa_{}_free(&({}))", match &table.ty { Type::Soa(n) => n.as_str(), _ => "" }, self.emit_expr(table))
            }
            IrExprKind::ArenaAlloc { arena, ty, count } => {
                let ct = Self::c_type(ty);
                let align = Self::c_align(ty);
                format!(
                    "(({ct}*)ix_arena_alloc(&{arena}, (size_t)({}) * sizeof({ct}), {align}))",
                    self.emit_expr(count)
                )
            }
            IrExprKind::ArenaReset { arena } => format!("ix_arena_reset(&{arena})"),
            IrExprKind::ArenaUsed { arena } => format!("((int64_t){arena}.offset)"),
            IrExprKind::ArenaCap { arena } => format!("((int64_t){arena}.cap)"),
            IrExprKind::ArrayLit(es) => {
                let elem_ty = match &e.ty {
                    Type::Array(t) => Self::c_type(t),
                    _ => "int64_t".into(),
                };
                let parts: Vec<String> = es.iter().map(|x| self.emit_expr(x)).collect();
                format!("(({elem_ty}[]){{ {} }})", parts.join(", "))
            }
        }
    }

    /// Can this expression be used as the operand of `&` in C?
    fn is_lvalue(e: &IrExpr) -> bool {
        matches!(
            &e.kind,
            IrExprKind::Ident(_)
                | IrExprKind::FieldAccess { .. }
                | IrExprKind::Index { .. }
                | IrExprKind::Unary { op: UnaryOp::Deref, .. }
        )
    }

    /// Pack a scalar into the 64-bit word used by channels and join handles.
    fn pack_word(elem: &Type, s: &str) -> String {
        match elem {
            Type::F32 => format!("ix_f32_to_bits({s})"),
            Type::F64 => format!("ix_f64_to_bits({s})"),
            Type::Bool => format!("((int64_t)(({s}) ? 1 : 0))"),
            _ => format!("((int64_t)({s}))"),
        }
    }

    /// Unpack a 64-bit word back into the typed scalar.
    fn unpack_word(elem: &Type, raw: &str) -> String {
        match elem {
            Type::F32 => format!("ix_bits_to_f32({raw})"),
            Type::F64 => format!("ix_bits_to_f64({raw})"),
            Type::Bool => format!("({raw} != 0)"),
            other => format!("(({})({raw}))", Self::c_type(other)),
        }
    }

    /// Emit (once) the typed trampoline used by `spawn f(args)`.
    fn spawn_trampoline(&mut self, callee: &str, argtys: &[Type], ret: &Type) -> String {
        let mut key = String::new();
        for t in argtys {
            key.push('_');
            key.push_str(&Self::c_type(t).replace(['*', ' '], "p"));
        }
        let key = format!("{}_{}", callee.replace("::", "_"), if key.is_empty() { "noarg".to_string() } else { key });
        if self.spawn_tramps.insert(key.clone()) {
            let tyname = format!("IxSpawnArgs_{key}");
            let mut flds = String::new();
            let mut call_args: Vec<String> = Vec::new();
            for (i, t) in argtys.iter().enumerate() {
                flds.push_str(&format!("  {} a{i};\n", Self::c_type(t)));
                call_args.push(format!("({})(s->a{i})", Self::c_type(t)));
            }
            let call = format!("{}({})", Self::mangle_fn(callee), call_args.join(", "));
            let body = match ret {
                Type::Void => format!("  {call};\n  return 0;\n"),
                other => format!(
                    "  {} r = {call};\n  return {};\n",
                    Self::c_type(other),
                    Self::pack_word(other, "r")
                ),
            };
            let mut t = String::new();
            let _ = writeln!(t, "typedef struct {{\n{flds}}} {tyname};");
            let _ = writeln!(t, "static int64_t ix_spawn_tramp_{key}(void* p) {{\n  {tyname}* s = ({tyname}*)p;\n{body}}}");
            self.helpers.push_str(&t);
        }
        key
    }

    fn render_builtin(&mut self, callee: &str, a: &[String], orig: &[IrExpr]) -> String {
        let f32_sfx = orig.first().map(|e| e.ty == Type::F32).unwrap_or(false);
        match callee {
            "print" | "println" | "eprintln" => {
                if a.is_empty() {
                    return "ix_println_str(ix_str_lit(\"\", 0))".into();
                }
                let pfx = match callee {
                    "print" => "ix_print",
                    "eprintln" => "ix_eprintln",
                    _ => "ix_println",
                };
                match &orig[0].ty {
                    Type::Str => format!("{pfx}_str({})", a[0]),
                    Type::Bool if callee != "eprintln" => format!("{pfx}_bool({})", a[0]),
                    Type::F32 | Type::F64 if callee != "eprintln" => format!("{pfx}_f64((double)({}))", a[0]),
                    Type::U64 if callee != "eprintln" => format!("{pfx}_u64((uint64_t)({}))", a[0]),
                    _ => format!("{pfx}_i64((int64_t)({}))", a[0]),
                }
            }
            "read_line" => "ix_read_line()".into(),
            "read_file" => format!("ix_read_file({})", a[0]),
            "write_file" => format!("ix_write_file({}, {})", a[0], a[1]),
            "file_exists" => format!("ix_file_exists({})", a[0]),
            "ixsh_exec" => format!("ix_ixsh_exec_str({})", a[0]),
            "ixsh_exec_code" => format!("ix_ixsh_exec_code({})", a[0]),
            "ixsh_exec_file" => format!("ix_ixsh_exec_file_str({})", a[0]),
            "ixsh_run_embedded" => format!("ix_ixsh_run_embedded({})", a[0]),
            "ixsh_install" => format!("ix_ixsh_install({}, {})", a[0], a[1]),
            "ixsh_fetch" => format!("ix_ixsh_fetch({}, {})", a[0], a[1]),
            "ixsh_websearch" => format!("ix_ixsh_websearch({})", a[0]),
            "ixsh_last_output" => "ix_ixsh_last_output()".into(),
            "ixsh_last_error" => "ix_ixsh_last_error()".into(),
            "str_len" => format!("({}).len", a[0]),
            "str_concat" => format!("ix_str_concat({}, {})", a[0], a[1]),
            "str_eq" => format!("ix_str_eq({}, {})", a[0], a[1]),
            "str_contains" => format!("ix_str_contains({}, {})", a[0], a[1]),
            "str_substr" => format!("ix_str_substr({}, (int64_t)({}), (int64_t)({}))", a[0], a[1], a[2]),
            "int_to_str" => format!("ix_int_to_str((int64_t)({}))", a[0]),
            "float_to_str" => format!("ix_float_to_str((double)({}))", a[0]),
            "str_to_int" => format!("ix_str_to_int({})", a[0]),
            "str_to_float" => format!("ix_str_to_float({})", a[0]),
            "cstr" => format!("((uint8_t*)ix_cstr({}))", a[0]),
            "sin" => format!("{s}({})", a[0], s = if f32_sfx { "sinf" } else { "sin" }),
            "cos" => format!("{s}({})", a[0], s = if f32_sfx { "cosf" } else { "cos" }),
            "tan" => format!("{s}({})", a[0], s = if f32_sfx { "tanf" } else { "tan" }),
            "sqrt" => format!("{s}({})", a[0], s = if f32_sfx { "sqrtf" } else { "sqrt" }),
            "floor" => format!("{s}({})", a[0], s = if f32_sfx { "floorf" } else { "floor" }),
            "ceil" => format!("{s}({})", a[0], s = if f32_sfx { "ceilf" } else { "ceil" }),
            "pow" => format!("{s}({}, {})", a[0], a[1], s = if f32_sfx { "powf" } else { "pow" }),
            "abs" => {
                if orig[0].ty.is_float() {
                    format!("{s}({})", a[0], s = if f32_sfx { "fabsf" } else { "fabs" })
                } else {
                    format!("((({}) < 0) ? -({}) : ({}))", a[0], a[0], a[0])
                }
            }
            "min" => format!("(({0}) < ({1}) ? ({0}) : ({1}))", a[0], a[1]),
            "max" => format!("(({0}) > ({1}) ? ({0}) : ({1}))", a[0], a[1]),
            "clamp" => format!(
                "(({0}) < ({1}) ? ({1}) : (({0}) > ({2}) ? ({2}) : ({0})))",
                a[0], a[1], a[2]
            ),
            // ── v1.4.0 SIMD vectors ─────────────────────────────────────
            "v4" => format!("ix_v4({}, {}, {}, {})", a[0], a[1], a[2], a[3]),
            "v8" => format!("ix_v8({}, {}, {}, {}, {}, {}, {}, {})", a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]),
            "v4_splat" => format!("ix_v4_splat({})", a[0]),
            "v8_splat" => format!("ix_v8_splat({})", a[0]),
            "v4_hsum" => format!("ix_v4_hsum({})", a[0]),
            "v8_hsum" => format!("ix_v8_hsum({})", a[0]),
            "v4_dot" => format!("ix_v4_dot({}, {})", a[0], a[1]),
            "v8_dot" => format!("ix_v8_dot({}, {})", a[0], a[1]),
            "v4_sqrt" => format!("ix_v4_sqrt({})", a[0]),
            "v8_sqrt" => format!("ix_v8_sqrt({})", a[0]),
            "v4_fma" => format!("ix_v4_fma({}, {}, {})", a[0], a[1], a[2]),
            "v8_fma" => format!("ix_v8_fma({}, {}, {})", a[0], a[1], a[2]),
            "v4_load" => format!("ix_v4_load((const float*)({}))", a[0]),
            "v8_load" => format!("ix_v8_load((const float*)({}))", a[0]),
            "v4_store" => format!("ix_v4_store((float*)({}), {})", a[0], a[1]),
            "v8_store" => format!("ix_v8_store((float*)({}), {})", a[0], a[1]),
            "v4_get" => format!("ix_v4_get({}, (int32_t)({}))", a[0], a[1]),
            "v8_get" => format!("ix_v8_get({}, (int32_t)({}))", a[0], a[1]),
            // ── v1.4.0 channels / join handles / atomics ────────────────
            "send" => {
                let elem = match orig.first().map(|e| &e.ty) {
                    Some(Type::Chan(t)) => (**t).clone(),
                    _ => Type::I64,
                };
                let packed = Self::pack_word(&elem, &a[1]);
                format!("ix_chan_send((IxChan*)({}), {})", a[0], packed)
            }
            "recv" => {
                let elem = match orig.first().map(|e| &e.ty) {
                    Some(Type::Chan(t)) => (**t).clone(),
                    _ => Type::I64,
                };
                let raw = format!("ix_chan_recv((IxChan*)({}))", a[0]);
                Self::unpack_word(&elem, &raw)
            }
            "join" => {
                let ret = match orig.first().map(|e| &e.ty) {
                    Some(Type::Handle(t)) => (**t).clone(),
                    _ => Type::I64,
                };
                let raw = format!("ix_join_wait((IxJoin*)({}))", a[0]);
                Self::unpack_word(&ret, &raw)
            }
            "chan_cap" => format!("ix_chan_new((int64_t)({}))", a[0]),
            _ if callee.starts_with("chan::") => "ix_chan_new(0)".into(),
            _ if callee.starts_with("spawn::") => {
                let fname = &callee["spawn::".len()..];
                let argtys: Vec<Type> = orig.iter().map(|e| e.ty.clone()).collect();
                let ret = match &self.cur_call_ty {
                    Type::Handle(t) => (**t).clone(),
                    other => other.clone(),
                };
                let key = self.spawn_trampoline(fname, &argtys, &ret);
                let mut pack = String::new();
                pack.push_str(&format!("&(IxSpawnArgs_{key}){{"));
                for (i, s) in a.iter().enumerate() {
                    if i > 0 {
                        pack.push_str(", ");
                    }
                    pack.push_str(&Self::pack_word(&argtys[i], s));
                }
                pack.push('}');
                format!("ix_join_start(ix_spawn_tramp_{key}, {pack})")
            }
            _ if callee.starts_with("parallel_for::") => {
                let fname = &callee["parallel_for::".len()..];
                let caps: Vec<Type> = orig.iter().skip(2).map(|e| e.ty.clone()).collect();
                let mut key = fname.replace("::", "_");
                for t in &caps {
                    key.push('_');
                    key.push_str(&Self::c_type(t).replace(['*', ' '], "p"));
                }
                let tyname = format!("IxPForArgs_{key}");
                if self.spawn_tramps.insert(format!("pfor_{key}")) {
                    let mut flds = String::new();
                    let mut call = format!("{}", Self::mangle_fn(fname));
                    let mut cargs = String::from("i");
                    for (i, t) in caps.iter().enumerate() {
                        flds.push_str(&format!("  {} c{i};\n", Self::c_type(t)));
                        cargs.push_str(&format!(", s->c{i}"));
                    }
                    let mut t = String::new();
                    let _ = writeln!(t, "typedef struct {{\n{flds}}} {tyname};");
                    let _ = writeln!(
                        t,
                        "static void ix_pfor_tramp_{key}(int64_t i, void* p) {{\n  {tyname}* s = ({tyname}*)p;\n  {call}({cargs});\n}}"
                    );
                    self.helpers.push_str(&t);
                }
                let mut pack = format!("&({tyname}){{");
                for (i, s) in a.iter().skip(2).enumerate() {
                    if i > 0 {
                        pack.push_str(", ");
                    }
                    pack.push_str(s);
                }
                pack.push('}');
                format!(
                    "ix_parallel_for((int64_t)({}), (int64_t)({}), ix_pfor_tramp_{key}, {pack})",
                    a[0], a[1]
                )
            }
            "yield_now" => "ix_yield_now()".into(),
            "atomic_add_i64" => format!("ix_atomic_add_i64((int64_t*)({}), (int64_t)({}))", a[0], a[1]),
            "atomic_load_i64" => format!("ix_atomic_load_i64((int64_t*)({}))", a[0]),
            "atomic_store_i64" => format!("ix_atomic_store_i64((int64_t*)({}), (int64_t)({}))", a[0], a[1]),
            "time_ns" => "ix_time_ns()".into(),
            "time_ms" => "ix_time_ms()".into(),
            "sleep_ms" => format!("ix_sleep_ms((int64_t)({}))", a[0]),
            "num_threads" => "ix_num_threads()".into(),
            "thread_spawn" => format!("ix_thread_spawn({}, (int64_t)({}))", a[0], a[1]),
            "thread_join" => format!("ix_thread_join((int64_t)({}))", a[0]),
            "exit" => format!("exit((int)({}))", a[0]),
            "ptr_is_null" => format!("(({}) == NULL)", a[0]),
            "arg_count" => "ix_arg_count()".into(),
            "arg_at" => format!("ix_arg_at((int64_t)({}))", a[0]),
            "mem_alloc" => format!("ix_mem_alloc((int64_t)({}))", a[0]),
            "mem_free" => format!("ix_mem_free({})", a[0]),
            "mem_zero" => format!("ix_mem_zero({}, (int64_t)({}))", a[0], a[1]),
            "mem_copy" => format!("ix_mem_copy({}, {}, (int64_t)({}))", a[0], a[1], a[2]),
            "read_u16_le" => format!("ix_read_u16_le((const uint8_t*)({}), (int64_t)({}))", a[0], a[1]),
            "read_u32_le" => format!("ix_read_u32_le((const uint8_t*)({}), (int64_t)({}))", a[0], a[1]),
            "read_i32_le" => format!("ix_read_i32_le((const uint8_t*)({}), (int64_t)({}))", a[0], a[1]),
            "read_u64_le" => format!("ix_read_u64_le((const uint8_t*)({}), (int64_t)({}))", a[0], a[1]),
            "write_u16_le" => format!("ix_write_u16_le((uint8_t*)({}), (int64_t)({}), (uint16_t)({}))", a[0], a[1], a[2]),
            "write_u32_le" => format!("ix_write_u32_le((uint8_t*)({}), (int64_t)({}), (uint32_t)({}))", a[0], a[1], a[2]),
            "write_u64_le" => format!("ix_write_u64_le((uint8_t*)({}), (int64_t)({}), (uint64_t)({}))", a[0], a[1], a[2]),
            "ptr_to_u64" => format!("((uint64_t)(uintptr_t)({}))", a[0]),
            "u64_to_ptr" => format!("((uint8_t*)(uintptr_t)({}))", a[0]),
            "utf16_to_str" => format!("ix_utf16_to_str((const uint8_t*)({}), (int64_t)({}))", a[0], a[1]),
            "str_from_buf" => format!("ix_str_from_buf((const uint8_t*)({}), (int64_t)({}), (int64_t)({}))", a[0], a[1], a[2]),
            "str_byte" => format!("ix_str_byte({}, (int64_t)({}))", a[0], a[1]),
            "str_eq_ci_sub" => format!("ix_str_eq_ci_sub({}, {})", a[0], a[1]),
            "float_to_str_p" => format!("ix_float_to_str_p((double)({}), (int64_t)({}))", a[0], a[1]),
            "os_self_exe" => "ix_os_self_exe()".into(),
            "os_read_mem_rss" => "ix_os_read_mem_rss()".into(),
            "os_read_mem_anon" => "ix_os_read_mem_anon()".into(),
            "os_read_mem_hwm" => "ix_os_read_mem_hwm()".into(),
            "os_read_fd_count" => "ix_os_read_fd_count()".into(),
            "os_dir_open" => format!("ix_os_dir_open({})", a[0]),
            "os_dir_next" => format!("ix_os_dir_next((int64_t)({}))", a[0]),
            "os_dir_close" => format!("ix_os_dir_close((int64_t)({}))", a[0]),
            "os_read_link" => format!("ix_os_read_link({})", a[0]),
            "os_file_read_into" => format!("ix_os_file_read_into({}, (uint8_t*)({}), (int64_t)({}))", a[0], a[1], a[2]),
            "os_access_exists" => format!("ix_os_access_exists({})", a[0]),
            "os_spawn_wait_ms" => format!("ix_os_spawn_wait_ms({}, {}, {})", a[0], a[1], a[2]),
            "os_is_windows" => "ix_os_is_windows()".into(),
            "os_append_file" => format!("ix_os_append_file({}, {})", a[0], a[1]),
            "simd_fill_u32" => format!("ix_simd_fill_u32((uint32_t*)({}), (int64_t)({}), (uint32_t)({}))", a[0], a[1], a[2]),
            "simd_fill_span_u32" => format!("ix_simd_fill_span_u32((uint32_t*)({}), (int64_t)({}), (int64_t)({}), (uint32_t)({}))", a[0], a[1], a[2], a[3]),
            "simd_blend_row_u32" => format!("ix_simd_blend_row_u32((uint32_t*)({}), (int64_t)({}), (int64_t)({}), (uint32_t)({}), (float)({}))", a[0], a[1], a[2], a[3], a[4]),
            "simd_blend_rect_u32" => format!("ix_simd_blend_rect_u32((uint32_t*)({}), (int64_t)({}), (int64_t)({}), (int64_t)({}), (int64_t)({}), (int64_t)({}), (uint32_t)({}), (float)({}))", a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]),
            _ => format!("{callee}({})", a.join(", ")),
        }
    }
}
