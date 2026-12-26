use std::collections::HashMap;

use crate::ast::*;
use crate::lexer::{get_source_line, CompileError, Span};

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct FnSig {
    pub params: Vec<Type>,
    pub ret: Type,
    pub abi: Abi,
    pub is_extern: bool,
    pub is_pub: bool,
}

#[derive(Clone, Debug)]
pub struct CheckedProgram {
    pub consts: Vec<CheckedConst>,
    pub structs: Vec<StructDecl>,
    pub soas: Vec<SoaDecl>,
    pub struct_map: HashMap<String, Vec<FieldDecl>>,
    pub soa_map: HashMap<String, Vec<FieldDecl>>,
    pub extern_fns: Vec<ExternFnDecl>,
    pub fns: Vec<CheckedFn>,
    pub fn_sigs: HashMap<String, FnSig>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CheckedConst {
    pub name: String,
    pub ty: Type,
    pub value: TExpr,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CheckedFn {
    pub name: String,
    pub params: Vec<(String, Type, bool)>,
    pub ret_ty: Type,
    pub body: Vec<TStmt>,
    pub abi: Abi,
    pub is_pub: bool,
    pub is_method_of: Option<String>,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum TStmt {
    Let {
        name: String,
        is_mut: bool,
        ty: Type,
        init: TExpr,
        span: Span,
    },
    ArenaDecl {
        name: String,
        capacity: TExpr,
        span: Span,
    },
    Assign {
        target: TExpr,
        op: AssignOp,
        value: TExpr,
        span: Span,
    },
    Expr(TExpr),
    If {
        cond: TExpr,
        then_body: Vec<TStmt>,
        else_body: Vec<TStmt>,
        span: Span,
    },
    While {
        cond: TExpr,
        body: Vec<TStmt>,
        span: Span,
    },
    ForRange {
        var: String,
        start: TExpr,
        end: TExpr,
        body: Vec<TStmt>,
        span: Span,
    },
    SimdEach {
        parallel: bool,
        var: String,
        table: String,
        soa_type: String,
        body: Vec<TStmt>,
        span: Span,
    },
    Match {
        expr: TExpr,
        arms: Vec<TMatchArm>,
        span: Span,
    },
    Return {
        value: Option<TExpr>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TMatchArm {
    pub pattern: MatchPattern,
    pub body: Vec<TStmt>,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TExpr {
    pub kind: TExprKind,
    pub ty: Type,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TExprKind {
    IntLit(i128),
    FloatLit(f64),
    BoolLit(bool),
    StrLit(String),
    Null,
    Ident(String),
    Binary {
        op: BinOp,
        left: Box<TExpr>,
        right: Box<TExpr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<TExpr>,
    },
    Cast {
        expr: Box<TExpr>,
        ty: Type,
    },
    Call {
        callee: String,
        args: Vec<TExpr>,
        is_builtin: bool,
    },
    FieldAccess {
        object: Box<TExpr>,
        field: String,
        is_soa_field: bool,
    },
    Index {
        object: Box<TExpr>,
        index: Box<TExpr>,
    },
    StructInit {
        name: String,
        fields: Vec<(String, TExpr)>,
    },
    SoaNew {
        table: String,
        count: Box<TExpr>,
    },
    SoaLen {
        table: Box<TExpr>,
    },
    SoaFree {
        table: Box<TExpr>,
    },
    ArenaAlloc {
        arena: String,
        ty: Type,
        count: Box<TExpr>,
    },
    ArenaReset {
        arena: String,
    },
    ArenaUsed {
        arena: String,
    },
    ArenaCap {
        arena: String,
    },
    ArrayLit(Vec<TExpr>),
    FnRef(String),
}

struct Analyzer<'a> {
    sources: &'a HashMap<String, String>,
    struct_map: HashMap<String, Vec<FieldDecl>>,
    soa_map: HashMap<String, Vec<FieldDecl>>,
    fn_sigs: HashMap<String, FnSig>,
    scopes: Vec<HashMap<String, (Type, bool)>>,
    consts_types: HashMap<String, Type>,
    current_ret: Type,
    in_loop: usize,
    in_simd_var: Option<(String, String)>, // (var_name, soa_type)
    /// v1.4.0: functions synthesized from non-capturing closures.
    extra_fns: Vec<CheckedFn>,
    lambda_seq: usize,
}

impl<'a> Analyzer<'a> {
    fn err(&self, span: &Span, msg: impl Into<String>) -> CompileError {
        let line = self
            .sources
            .get(&span.file)
            .and_then(|s| get_source_line(s, span.line));
        CompileError::new(span.clone(), msg, line)
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn define(&mut self, name: String, ty: Type, is_mut: bool) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name, (ty, is_mut));
        }
    }

    fn lookup(&self, name: &str) -> Option<(Type, bool)> {
        for s in self.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v.clone());
            }
        }
        if let Some(t) = self.consts_types.get(name) {
            return Some((t.clone(), false));
        }
        None
    }

    fn normalize_type(&self, ty: &Type, span: &Span) -> Result<Type, CompileError> {
        match ty {
            Type::Struct(n) if self.soa_map.contains_key(n) => Ok(Type::Soa(n.clone())),
            Type::Struct(n) if !self.struct_map.contains_key(n) => Err(self.err(
                span,
                format!("unknown type `{n}`"),
            )),
            Type::Ptr(inner) => Ok(Type::Ptr(Box::new(self.normalize_type(inner, span)?))),
            Type::Array(inner) => Ok(Type::Array(Box::new(self.normalize_type(inner, span)?))),
            other => Ok(other.clone()),
        }
    }

    fn types_compatible(expected: &Type, actual: &Type) -> bool {
        if expected == actual {
            return true;
        }
        if *expected == Type::Unknown || *actual == Type::Unknown {
            return true;
        }
        // Allow null pointer literal to match any pointer type.
        if matches!(expected, Type::Ptr(_)) && matches!(actual, Type::Ptr(inner) if **inner == Type::Void) {
            return true;
        }
        if matches!(expected, Type::Ptr(inner) if **inner == Type::Void) && matches!(actual, Type::Ptr(_)) {
            return true;
        }
        // Allow implicit widening between signed/unsigned int literals handled in coercion.
        false
    }

    fn is_builtin(name: &str) -> bool {
        matches!(
            name,
            "print"
                | "println"
                | "eprintln"
                | "read_line"
                | "read_file"
                | "write_file"
                | "file_exists"
                | "ixsh_exec"
                | "ixsh_exec_code"
                | "ixsh_exec_file"
                | "ixsh_run_embedded"
                | "ixsh_install"
                | "ixsh_fetch"
                | "ixsh_websearch"
                | "ixsh_last_output"
                | "ixsh_last_error"
                | "str_len"
                | "str_concat"
                | "str_eq"
                | "str_contains"
                | "str_substr"
                | "int_to_str"
                | "float_to_str"
                | "str_to_int"
                | "str_to_float"
                | "cstr"
                | "sin"
                | "cos"
                | "tan"
                | "sqrt"
                | "abs"
                | "floor"
                | "ceil"
                | "pow"
                | "min"
                | "max"
                | "clamp"
                | "time_ns"
                | "time_ms"
                | "sleep_ms"
                | "num_threads"
                | "thread_spawn"
                | "thread_join"
                | "exit"
                | "ptr_is_null"
                | "soa_new"
                | "arg_count"
                | "arg_at"
                | "mem_alloc"
                | "mem_free"
                | "mem_zero"
                | "mem_copy"
                | "read_u16_le"
                | "read_u32_le"
                | "read_i32_le"
                | "read_u64_le"
                | "write_u16_le"
                | "write_u32_le"
                | "write_u64_le"
                | "ptr_to_u64"
                | "u64_to_ptr"
                | "utf16_to_str"
                | "str_from_buf"
                | "str_byte"
                | "str_eq_ci_sub"
                | "os_self_exe"
                | "os_read_mem_rss"
                | "os_read_mem_anon"
                | "os_read_mem_hwm"
                | "os_read_fd_count"
                | "os_dir_open"
                | "os_dir_next"
                | "os_dir_close"
                | "os_read_link"
                | "os_file_read_into"
                | "os_access_exists"
                | "os_spawn_wait_ms"
                | "os_is_windows"
                | "os_append_file"
                | "simd_fill_u32"
                | "simd_blend_rect_u32"
                | "simd_blend_row_u32"
                | "simd_fill_span_u32"
                | "float_to_str_p"
                | "v4"
                | "v8"
                | "v4_splat"
                | "v8_splat"
                | "v4_hsum"
                | "v8_hsum"
                | "v4_dot"
                | "v8_dot"
                | "v4_sqrt"
                | "v8_sqrt"
                | "v4_fma"
                | "v8_fma"
                | "v4_load"
                | "v8_load"
                | "v4_store"
                | "v8_store"
                | "v4_get"
                | "v8_get"
                | "send"
                | "recv"
                | "join"
                | "chan_cap"
                | "yield_now"
                | "atomic_add_i64"
                | "atomic_load_i64"
                | "atomic_store_i64"
        )
    }

    fn check_builtin(
        &mut self,
        name: &str,
        args: &[Expr],
        span: &Span,
    ) -> Result<(Vec<TExpr>, Type), CompileError> {
        // `send(ch, value)` propagates the channel element type into the value,
        // so numeric literals pick the right scalar width.
        let chan_elem_hint: Option<Type> = if name == "send" && args.len() == 2 {
            match self.probe_type(&args[0]) {
                Some(Type::Chan(t)) => Some(*t),
                _ => None,
            }
        } else {
            None
        };
        let mut targs = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            let hint = if i == 1 { chan_elem_hint.as_ref() } else { None };
            targs.push(self.check_expr(a, hint)?);
        }
        let check_arity = |expected: usize, got: usize| -> Result<(), CompileError> {
            if expected != got {
                Err(self.err(
                    span,
                    format!("builtin `{name}` expects {expected} argument(s), got {got}"),
                ))
            } else {
                Ok(())
            }
        };
        let ret = match name {
            // ── v1.4.0 hardware SIMD vectors ─────────────────────────────
            "v4" => {
                check_arity(4, targs.len())?;
                for a in &targs {
                    if !a.ty.is_float() && !a.ty.is_int() {
                        return Err(self.err(span, "`v4` lanes must be numeric"));
                    }
                }
                Type::F32x4
            }
            "v8" => {
                check_arity(8, targs.len())?;
                for a in &targs {
                    if !a.ty.is_float() && !a.ty.is_int() {
                        return Err(self.err(span, "`v8` lanes must be numeric"));
                    }
                }
                Type::F32x8
            }
            "v4_splat" | "v8_splat" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_float() && !targs[0].ty.is_int() {
                    return Err(self.err(span, "splat value must be numeric"));
                }
                if name == "v4_splat" { Type::F32x4 } else { Type::F32x8 }
            }
            "v4_hsum" | "v4_dot" => {
                check_arity(if name == "v4_dot" { 2 } else { 1 }, targs.len())?;
                for a in &targs {
                    self.expect_type(&Type::F32x4, a, span)?;
                }
                Type::F32
            }
            "v8_hsum" | "v8_dot" => {
                check_arity(if name == "v8_dot" { 2 } else { 1 }, targs.len())?;
                for a in &targs {
                    self.expect_type(&Type::F32x8, a, span)?;
                }
                Type::F32
            }
            "v4_sqrt" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::F32x4, &targs[0], span)?;
                Type::F32x4
            }
            "v8_sqrt" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::F32x8, &targs[0], span)?;
                Type::F32x8
            }
            "v4_fma" => {
                check_arity(3, targs.len())?;
                for a in &targs {
                    self.expect_type(&Type::F32x4, a, span)?;
                }
                Type::F32x4
            }
            "v8_fma" => {
                check_arity(3, targs.len())?;
                for a in &targs {
                    self.expect_type(&Type::F32x8, a, span)?;
                }
                Type::F32x8
            }
            "v4_load" | "v8_load" => {
                check_arity(1, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_) | Type::Array(_)) {
                    return Err(self.err(span, "`v4_load`/`v8_load` expect a `*f32` pointer"));
                }
                if name == "v4_load" { Type::F32x4 } else { Type::F32x8 }
            }
            "v4_store" | "v8_store" => {
                check_arity(2, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_) | Type::Array(_)) {
                    return Err(self.err(span, "`v4_store`/`v8_store` expect a `*f32` pointer"));
                }
                if name == "v4_store" {
                    self.expect_type(&Type::F32x4, &targs[1], span)?;
                } else {
                    self.expect_type(&Type::F32x8, &targs[1], span)?;
                }
                Type::Void
            }
            "v4_get" | "v8_get" => {
                check_arity(2, targs.len())?;
                if name == "v4_get" {
                    self.expect_type(&Type::F32x4, &targs[0], span)?;
                } else {
                    self.expect_type(&Type::F32x8, &targs[0], span)?;
                }
                if !targs[1].ty.is_int() {
                    return Err(self.err(span, "vector lane index must be an integer"));
                }
                Type::F32
            }
            // ── v1.4.0 channels / join handles ───────────────────────────
            "send" => {
                check_arity(2, targs.len())?;
                let inner = match &targs[0].ty {
                    Type::Chan(t) => (**t).clone(),
                    other => {
                        return Err(self.err(
                            span,
                            format!("`send` expects a channel, found `{}`", other.display_name()),
                        ))
                    }
                };
                if !Self::types_compatible(&inner, &targs[1].ty) && !(inner.is_int() && targs[1].ty.is_int()) {
                    return Err(self.err(
                        span,
                        format!(
                            "channel carries `{}`, cannot send `{}`",
                            inner.display_name(),
                            targs[1].ty.display_name()
                        ),
                    ));
                }
                Type::Bool
            }
            "recv" => {
                check_arity(1, targs.len())?;
                match &targs[0].ty {
                    Type::Chan(t) => (**t).clone(),
                    other => {
                        return Err(self.err(
                            span,
                            format!("`recv` expects a channel, found `{}`", other.display_name()),
                        ))
                    }
                }
            }
            "join" => {
                check_arity(1, targs.len())?;
                match &targs[0].ty {
                    Type::Handle(t) => (**t).clone(),
                    other => {
                        return Err(self.err(
                            span,
                            format!("`join` expects a JoinHandle, found `{}`", other.display_name()),
                        ))
                    }
                }
            }
            "chan_cap" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`chan_cap` expects an integer capacity"));
                }
                Type::Void
            }
            "yield_now" => {
                check_arity(0, targs.len())?;
                Type::Void
            }
            "atomic_add_i64" => {
                check_arity(2, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_)) || !targs[1].ty.is_int() {
                    return Err(self.err(span, "`atomic_add_i64(*i64, delta)` expects a pointer and an integer"));
                }
                Type::I64
            }
            "atomic_load_i64" => {
                check_arity(1, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_)) {
                    return Err(self.err(span, "`atomic_load_i64(*i64)` expects a pointer"));
                }
                Type::I64
            }
            "atomic_store_i64" => {
                check_arity(2, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_)) || !targs[1].ty.is_int() {
                    return Err(self.err(span, "`atomic_store_i64(*i64, v)` expects a pointer and an integer"));
                }
                Type::Void
            }
            "print" | "println" | "eprintln" => {
                if targs.is_empty() && name == "println" {
                    // allow empty println()
                } else if targs.len() != 1 {
                    return Err(self.err(
                        span,
                        format!("`{name}` expects 1 argument (str/int/float/bool)"),
                    ));
                }
                Type::Void
            }
            "read_line" => {
                check_arity(0, targs.len())?;
                Type::Str
            }
            "read_file" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Str
            }
            "write_file" => {
                check_arity(2, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                self.expect_type(&Type::Str, &targs[1], span)?;
                Type::Bool
            }
            "file_exists" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Bool
            }
            "ixsh_exec" | "ixsh_exec_file" | "ixsh_run_embedded" | "ixsh_websearch" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Str
            }
            "ixsh_exec_code" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::I32
            }
            "ixsh_install" | "ixsh_fetch" => {
                check_arity(2, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                self.expect_type(&Type::Str, &targs[1], span)?;
                Type::I32
            }
            "ixsh_last_output" | "ixsh_last_error" => {
                check_arity(0, targs.len())?;
                Type::Str
            }
            "str_len" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::I64
            }
            "str_concat" => {
                check_arity(2, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                self.expect_type(&Type::Str, &targs[1], span)?;
                Type::Str
            }
            "str_eq" | "str_contains" => {
                check_arity(2, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                self.expect_type(&Type::Str, &targs[1], span)?;
                Type::Bool
            }
            "str_substr" => {
                check_arity(3, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                if !targs[1].ty.is_int() || !targs[2].ty.is_int() {
                    return Err(self.err(span, "`str_substr` expects integer start and len"));
                }
                Type::Str
            }
            "int_to_str" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() && targs[0].ty != Type::Bool {
                    return Err(self.err(span, "`int_to_str` expects an integer"));
                }
                Type::Str
            }
            "float_to_str" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_float() && !targs[0].ty.is_int() {
                    return Err(self.err(span, "`float_to_str` expects a number"));
                }
                Type::Str
            }
            "str_to_int" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::I64
            }
            "str_to_float" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::F64
            }
            "cstr" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Ptr(Box::new(Type::U8))
            }
            "sin" | "cos" | "tan" | "sqrt" | "floor" | "ceil" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_float() {
                    return Err(self.err(
                        span,
                        format!("math builtin `{name}` expects f32 or f64, got `{}`", targs[0].ty.display_name()),
                    ));
                }
                targs[0].ty.clone()
            }
            "abs" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_numeric() {
                    return Err(self.err(span, "`abs` expects a numeric type"));
                }
                targs[0].ty.clone()
            }
            "pow" | "min" | "max" => {
                check_arity(2, targs.len())?;
                let ty = self.unify_numeric(&targs[0].ty, &targs[1].ty, span)?;
                ty
            }
            "clamp" => {
                check_arity(3, targs.len())?;
                let t0 = self.unify_numeric(&targs[0].ty, &targs[1].ty, span)?;
                self.unify_numeric(&t0, &targs[2].ty, span)?
            }
            "time_ns" => {
                check_arity(0, targs.len())?;
                Type::I64
            }
            "time_ms" => {
                check_arity(0, targs.len())?;
                Type::F64
            }
            "sleep_ms" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`sleep_ms` expects an integer"));
                }
                Type::Void
            }
            "num_threads" => {
                check_arity(0, targs.len())?;
                Type::I32
            }
            "thread_spawn" => {
                check_arity(2, targs.len())?;
                // First argument must be a function name `fn(i64) -> i64`.
                if let TExprKind::FnRef(ref fn_name) = targs[0].kind {
                    let sig = self
                        .fn_sigs
                        .get(fn_name)
                        .cloned()
                        .ok_or_else(|| self.err(span, format!("unknown thread entry `{fn_name}`")))?;
                    if sig.params.len() != 1 || sig.params[0] != Type::I64 || sig.ret != Type::I64 {
                        return Err(self.err(
                            span,
                            format!("thread entry `{fn_name}` must have signature `fn(i64) -> i64`"),
                        ));
                    }
                } else {
                    return Err(self.err(span, "`thread_spawn` first argument must be a function name"));
                }
                if !targs[1].ty.is_int() {
                    return Err(self.err(span, "`thread_spawn` second argument must be i64"));
                }
                Type::I64
            }
            "thread_join" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`thread_join` expects thread handle (i64)"));
                }
                Type::I64
            }
            "exit" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`exit` expects an integer code"));
                }
                Type::Void
            }
            "ptr_is_null" => {
                check_arity(1, targs.len())?;
                if !matches!(targs[0].ty, Type::Ptr(_)) {
                    return Err(self.err(span, "`ptr_is_null` expects a pointer"));
                }
                Type::Bool
            }
            "arg_count" => {
                check_arity(0, targs.len())?;
                Type::I32
            }
            "arg_at" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`arg_at` expects integer index"));
                }
                Type::Str
            }
            "mem_alloc" => {
                check_arity(1, targs.len())?;
                if !targs[0].ty.is_int() {
                    return Err(self.err(span, "`mem_alloc` expects byte count"));
                }
                Type::Ptr(Box::new(Type::U8))
            }
            "mem_free" => {
                check_arity(1, targs.len())?;
                Type::Void
            }
            "mem_zero" => {
                check_arity(2, targs.len())?;
                Type::Void
            }
            "mem_copy" => {
                check_arity(3, targs.len())?;
                Type::Void
            }
            "read_u16_le" => {
                check_arity(2, targs.len())?;
                Type::U16
            }
            "read_u32_le" => {
                check_arity(2, targs.len())?;
                Type::U32
            }
            "read_i32_le" => {
                check_arity(2, targs.len())?;
                Type::I32
            }
            "read_u64_le" => {
                check_arity(2, targs.len())?;
                Type::U64
            }
            "write_u16_le" | "write_u32_le" | "write_u64_le" => {
                check_arity(3, targs.len())?;
                Type::Void
            }
            "ptr_to_u64" => {
                check_arity(1, targs.len())?;
                Type::U64
            }
            "u64_to_ptr" => {
                check_arity(1, targs.len())?;
                Type::Ptr(Box::new(Type::U8))
            }
            "utf16_to_str" => {
                check_arity(2, targs.len())?;
                Type::Str
            }
            "str_from_buf" => {
                check_arity(3, targs.len())?;
                Type::Str
            }
            "str_byte" => {
                check_arity(2, targs.len())?;
                Type::U8
            }
            "str_eq_ci_sub" => {
                check_arity(2, targs.len())?;
                Type::Bool
            }
            "os_self_exe" => {
                check_arity(0, targs.len())?;
                Type::Str
            }
            "os_read_mem_rss" | "os_read_mem_anon" | "os_read_mem_hwm" | "os_read_fd_count" => {
                check_arity(0, targs.len())?;
                Type::I64
            }
            "os_dir_open" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::I64
            }
            "os_dir_next" => {
                check_arity(1, targs.len())?;
                Type::Str
            }
            "os_dir_close" => {
                check_arity(1, targs.len())?;
                Type::Void
            }
            "os_read_link" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Str
            }
            "os_file_read_into" => {
                check_arity(3, targs.len())?;
                Type::I64
            }
            "os_access_exists" => {
                check_arity(1, targs.len())?;
                self.expect_type(&Type::Str, &targs[0], span)?;
                Type::Bool
            }
            "os_spawn_wait_ms" => {
                check_arity(3, targs.len())?;
                Type::F64
            }
            "os_is_windows" => {
                check_arity(0, targs.len())?;
                Type::Bool
            }
            "os_append_file" => {
                check_arity(2, targs.len())?;
                Type::Bool
            }
            "simd_fill_u32" => {
                check_arity(3, targs.len())?;
                Type::Void
            }
            "simd_fill_span_u32" => {
                check_arity(4, targs.len())?;
                Type::Void
            }
            "simd_blend_row_u32" => {
                check_arity(5, targs.len())?;
                Type::Void
            }
            "simd_blend_rect_u32" => {
                check_arity(8, targs.len())?;
                Type::Void
            }
            "float_to_str_p" => {
                check_arity(2, targs.len())?;
                Type::Str
            }
            _ => return Err(self.err(span, format!("unknown builtin `{name}`"))),
        };
        Ok((targs, ret))
    }

    fn expect_type(&self, expected: &Type, expr: &TExpr, span: &Span) -> Result<(), CompileError> {
        if Self::types_compatible(expected, &expr.ty) {
            Ok(())
        } else {
            Err(self.err(
                span,
                format!(
                    "type mismatch: expected `{}`, found `{}`",
                    expected.display_name(),
                    expr.ty.display_name()
                ),
            ))
        }
    }

    fn simd_bin_type(
        &self,
        op: &BinOp,
        lt: &Type,
        rt: &Type,
        span: &Span,
    ) -> Result<Type, CompileError> {
        if matches!(op, BinOp::Mod) {
            return Err(self.err(span, "`%` is not defined for SIMD vectors"));
        }
        let vt = if lt.is_vector() { lt.clone() } else { rt.clone() };
        let ok = |t: &Type| t == &vt || *t == Type::F32 || *t == Type::F64;
        if !ok(lt) || !ok(rt) {
            return Err(self.err(
                span,
                format!(
                    "cannot mix `{}` and `{}` in SIMD arithmetic",
                    lt.display_name(),
                    rt.display_name()
                ),
            ));
        }
        Ok(vt)
    }

    /// True when the expression is a numeric literal (possibly negated):
    /// `Some(true)` = float literal, `Some(false)` = integer literal.
    fn literal_kind(e: &Expr) -> Option<bool> {
        match &e.kind {
            ExprKind::FloatLit(_, _) => Some(true),
            ExprKind::IntLit(_, _) => Some(false),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr,
            } => Self::literal_kind(expr),
            _ => None,
        }
    }

    fn unify_numeric(&self, a: &Type, b: &Type, span: &Span) -> Result<Type, CompileError> {
        if a == b && a.is_numeric() {
            return Ok(a.clone());
        }
        if a.is_float() && b.is_float() {
            return Ok(if *a == Type::F64 || *b == Type::F64 {
                Type::F64
            } else {
                Type::F32
            });
        }
        if a.is_int() && b.is_int() {
            // Prefer wider integer when combining literals/vars.
            let rank = |t: &Type| match t {
                Type::I8 | Type::U8 => 1,
                Type::I16 | Type::U16 => 2,
                Type::I32 | Type::U32 => 3,
                Type::I64 | Type::U64 => 4,
                _ => 0,
            };
            return Ok(if rank(a) >= rank(b) { a.clone() } else { b.clone() });
        }
        Err(self.err(
            span,
            format!(
                "incompatible operand types `{}` and `{}`",
                a.display_name(),
                b.display_name()
            ),
        ))
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Result<TStmt, CompileError> {
        match stmt {
            Stmt::Let {
                name,
                is_mut,
                ty,
                init,
                span,
            } => {
                let norm_ty = match ty {
                    Some(t) => Some(self.normalize_type(t, span)?),
                    None => None,
                };
                let tinit = self.check_expr(init, norm_ty.as_ref())?;
                let final_ty = match norm_ty {
                    Some(t) => {
                        if !Self::types_compatible(&t, &tinit.ty) {
                            return Err(self.err(
                                span,
                                format!(
                                    "cannot assign `{}` to variable `{name}` of type `{}`",
                                    tinit.ty.display_name(),
                                    t.display_name()
                                ),
                            ));
                        }
                        t
                    }
                    None => {
                        if tinit.ty == Type::Void {
                            return Err(self.err(span, format!("cannot bind `void` value to `{name}`")));
                        }
                        tinit.ty.clone()
                    }
                };
                self.define(name.clone(), final_ty.clone(), *is_mut);
                Ok(TStmt::Let {
                    name: name.clone(),
                    is_mut: *is_mut,
                    ty: final_ty,
                    init: tinit,
                    span: span.clone(),
                })
            }
            Stmt::ArenaDecl {
                name,
                capacity,
                span,
            } => {
                let tcap = self.check_expr(capacity, Some(&Type::I64))?;
                if !tcap.ty.is_int() {
                    return Err(self.err(span, "arena capacity must be an integer byte count"));
                }
                self.define(name.clone(), Type::Arena, true);
                Ok(TStmt::ArenaDecl {
                    name: name.clone(),
                    capacity: tcap,
                    span: span.clone(),
                })
            }
            Stmt::Assign {
                target,
                op,
                value,
                span,
            } => {
                let ttarget = self.check_expr(target, None)?;
                // Check mutability for plain variable assignment.
                if let TExprKind::Ident(ref vname) = ttarget.kind {
                    if let Some((_, is_mut)) = self.lookup(vname) {
                        if !is_mut {
                            return Err(self.err(
                                span,
                                format!("cannot assign to immutable variable `{vname}` (declare with `let mut`)"),
                            ));
                        }
                    }
                }
                let tval = self.check_expr(value, Some(&ttarget.ty))?;
                if !Self::types_compatible(&ttarget.ty, &tval.ty)
                    && !(ttarget.ty.is_int() && tval.ty.is_int())
                {
                    return Err(self.err(
                        span,
                        format!(
                            "cannot assign `{}` to target of type `{}`",
                            tval.ty.display_name(),
                            ttarget.ty.display_name()
                        ),
                    ));
                }
                Ok(TStmt::Assign {
                    target: ttarget,
                    op: op.clone(),
                    value: tval,
                    span: span.clone(),
                })
            }
            Stmt::Expr(e) => Ok(TStmt::Expr(self.check_expr(e, None)?)),
            Stmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                let tcond = self.check_expr(cond, Some(&Type::Bool))?;
                self.expect_type(&Type::Bool, &tcond, span)?;
                self.push_scope();
                let mut tthen = Vec::new();
                for s in then_body {
                    tthen.push(self.check_stmt(s)?);
                }
                self.pop_scope();
                self.push_scope();
                let mut telse = Vec::new();
                for s in else_body {
                    telse.push(self.check_stmt(s)?);
                }
                self.pop_scope();
                Ok(TStmt::If {
                    cond: tcond,
                    then_body: tthen,
                    else_body: telse,
                    span: span.clone(),
                })
            }
            Stmt::While { cond, body, span } => {
                if self.in_simd_var.is_some() {
                    return Err(self.err(span, "`while` loops are not allowed inside `simd each` kernels"));
                }
                let tcond = self.check_expr(cond, Some(&Type::Bool))?;
                self.expect_type(&Type::Bool, &tcond, span)?;
                self.in_loop += 1;
                self.push_scope();
                let mut tbody = Vec::new();
                for s in body {
                    tbody.push(self.check_stmt(s)?);
                }
                self.pop_scope();
                self.in_loop -= 1;
                Ok(TStmt::While {
                    cond: tcond,
                    body: tbody,
                    span: span.clone(),
                })
            }
            Stmt::ForRange {
                var,
                start,
                end,
                body,
                span,
            } => {
                if self.in_simd_var.is_some() {
                    return Err(self.err(span, "`for` loops are not allowed inside `simd each` kernels"));
                }
                let tstart = self.check_expr(start, Some(&Type::I64))?;
                let tend = self.check_expr(end, Some(&Type::I64))?;
                if !tstart.ty.is_int() || !tend.ty.is_int() {
                    return Err(self.err(span, "`for` range bounds must be integers"));
                }
                self.in_loop += 1;
                self.push_scope();
                self.define(var.clone(), Type::I64, false);
                let mut tbody = Vec::new();
                for s in body {
                    tbody.push(self.check_stmt(s)?);
                }
                self.pop_scope();
                self.in_loop -= 1;
                Ok(TStmt::ForRange {
                    var: var.clone(),
                    start: tstart,
                    end: tend,
                    body: tbody,
                    span: span.clone(),
                })
            }
            Stmt::SimdEach {
                parallel,
                var,
                table,
                body,
                span,
            } => {
                if self.in_simd_var.is_some() {
                    return Err(self.err(span, "nested `simd each` blocks are not supported"));
                }
                let (tbl_ty, _) = self.lookup(table).ok_or_else(|| {
                    self.err(span, format!("unknown SoA table `{table}` in `simd each`"))
                })?;
                let soa_name = match tbl_ty {
                    Type::Soa(n) => n,
                    other => {
                        return Err(self.err(
                            span,
                            format!(
                                "`simd each` requires a `soa` table, but `{table}` has type `{}`",
                                other.display_name()
                            ),
                        ))
                    }
                };
                self.push_scope();
                self.define(var.clone(), Type::Soa(soa_name.clone()), true);
                let prev = self.in_simd_var.replace((var.clone(), soa_name.clone()));
                let mut tbody = Vec::new();
                for s in body {
                    tbody.push(self.check_stmt(s)?);
                }
                self.in_simd_var = prev;
                self.pop_scope();
                Ok(TStmt::SimdEach {
                    parallel: *parallel,
                    var: var.clone(),
                    table: table.clone(),
                    soa_type: soa_name,
                    body: tbody,
                    span: span.clone(),
                })
            }
            Stmt::Match { expr, arms, span } => {
                let texpr = self.check_expr(expr, None)?;
                let mut tarms = Vec::new();
                for arm in arms {
                    match (&texpr.ty, &arm.pattern) {
                        (_, MatchPattern::Wildcard) => {}
                        (t, MatchPattern::Int(_)) if t.is_int() => {}
                        (Type::Bool, MatchPattern::Bool(_)) => {}
                        (Type::Str, MatchPattern::Str(_)) => {}
                        _ => {
                            return Err(self.err(
                                &arm.span,
                                format!("match pattern does not match type `{}`", texpr.ty.display_name()),
                            ))
                        }
                    }
                    self.push_scope();
                    let mut abody = Vec::new();
                    for s in &arm.body {
                        abody.push(self.check_stmt(s)?);
                    }
                    self.pop_scope();
                    tarms.push(TMatchArm {
                        pattern: arm.pattern.clone(),
                        body: abody,
                        span: arm.span.clone(),
                    });
                }
                Ok(TStmt::Match {
                    expr: texpr,
                    arms: tarms,
                    span: span.clone(),
                })
            }
            Stmt::Return { value, span } => {
                let ret = self.current_ret.clone();
                let tval = match value {
                    Some(e) => {
                        let te = self.check_expr(e, Some(&ret))?;
                        self.expect_type(&ret, &te, span)?;
                        Some(te)
                    }
                    None => {
                        if ret != Type::Void {
                            return Err(self.err(
                                span,
                                format!("function must return `{}`", ret.display_name()),
                            ));
                        }
                        None
                    }
                };
                Ok(TStmt::Return {
                    value: tval,
                    span: span.clone(),
                })
            }
            Stmt::Break(sp) => {
                if self.in_loop == 0 {
                    return Err(self.err(sp, "`break` outside of loop"));
                }
                Ok(TStmt::Break(sp.clone()))
            }
            Stmt::Continue(sp) => {
                if self.in_loop == 0 {
                    return Err(self.err(sp, "`continue` outside of loop"));
                }
                Ok(TStmt::Continue(sp.clone()))
            }
        }
    }

    /// Best-effort static type of an expression *without* emitting checks.
    /// Used to recognise SIMD / channel / handle method receivers such as
    /// `(a * b).sqrt()` or `v4(..).dot(x)` before the full check pass.
    fn probe_type(&self, e: &Expr) -> Option<Type> {
        match &e.kind {
            ExprKind::Ident(n) => self.lookup(n).map(|(t, _)| t.clone()),
            ExprKind::IntLit(_, t) => Some(if *t == Type::Unknown { Type::I32 } else { t.clone() }),
            ExprKind::FloatLit(_, t) => Some(if *t == Type::Unknown { Type::F32 } else { t.clone() }),
            ExprKind::BoolLit(_) => Some(Type::Bool),
            ExprKind::StrLit(_) => Some(Type::Str),
            ExprKind::Cast { ty, .. } => Some(ty.clone()),
            ExprKind::Unary { op, expr } => match op {
                UnaryOp::Deref => match self.probe_type(expr) {
                    Some(Type::Ptr(i)) => Some(*i),
                    _ => None,
                },
                UnaryOp::Not => Some(Type::Bool),
                _ => self.probe_type(expr),
            },
            ExprKind::Index { object, .. } => match self.probe_type(object) {
                Some(Type::Ptr(i)) | Some(Type::Array(i)) => Some(*i),
                _ => None,
            },
            ExprKind::Binary { op, left, right } => {
                let lt = self.probe_type(left);
                let rt = self.probe_type(right);
                match (lt, rt) {
                    (Some(a), Some(b)) => {
                        if a.is_vector() {
                            Some(a)
                        } else if b.is_vector() {
                            Some(b)
                        } else if matches!(
                            op,
                            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                                | BinOp::And | BinOp::Or
                        ) {
                            Some(Type::Bool)
                        } else if a.is_float() || b.is_float() {
                            Some(if a == Type::F64 || b == Type::F64 { Type::F64 } else { Type::F32 })
                        } else {
                            Some(a)
                        }
                    }
                    _ => None,
                }
            }
            ExprKind::Call { callee, args } => {
                if let Some(tag) = callee.strip_prefix("chan::") {
                    return parse_type_tag(tag).map(|t| Type::Chan(Box::new(t)));
                }
                if let Some(f) = callee.strip_prefix("spawn::") {
                    return self.fn_sigs.get(f).map(|s| Type::Handle(Box::new(s.ret.clone())));
                }
                Some(match callee.as_str() {
                    "v4" | "v4_splat" | "v4_sqrt" | "v4_fma" | "v4_load" => Type::F32x4,
                    "v8" | "v8_splat" | "v8_sqrt" | "v8_fma" | "v8_load" => Type::F32x8,
                    "v4_hsum" | "v8_hsum" | "v4_dot" | "v8_dot" | "v4_get" | "v8_get" | "sqrt"
                    | "sin" | "cos" | "tan" | "floor" | "ceil" | "pow" | "min" | "max"
                    | "clamp" | "abs" => Type::F32,
                    "num_threads" | "arg_count" => Type::I32,
                    "recv" => match self.probe_type(&args[0]) {
                        Some(Type::Chan(t)) => *t,
                        _ => return None,
                    },
                    "join" => match self.probe_type(&args[0]) {
                        Some(Type::Handle(t)) => *t,
                        _ => return None,
                    },
                    _ => return self.fn_sigs.get(callee).map(|s| s.ret.clone()),
                })
            }
            ExprKind::MethodCall { receiver, method, .. } => {
                let rt = self.probe_type(receiver)?;
                Some(match method.as_str() {
                    "hsum" | "dot" | "get" => Type::F32,
                    "sqrt" | "fma" | "store" if rt.is_vector() => rt,
                    "store" => Type::Void,
                    "send" => Type::Bool,
                    "recv" => match rt {
                        Type::Chan(t) => *t,
                        _ => return None,
                    },
                    "join" => match rt {
                        Type::Handle(t) => *t,
                        _ => return None,
                    },
                    _ => return None,
                })
            }
            ExprKind::FieldAccess { object, field } => {
                let ot = self.probe_type(object)?;
                let sname = match &ot {
                    Type::Struct(n) | Type::Soa(n) => n.clone(),
                    Type::Ptr(i) => match &**i {
                        Type::Struct(n) => n.clone(),
                        _ => return None,
                    },
                    _ => return None,
                };
                self.struct_map
                    .get(&sname)
                    .and_then(|fs| fs.iter().find(|f| &f.name == field).map(|f| f.ty.clone()))
            }
            _ => None,
        }
    }

    /// Synthesize a top-level function from a non-capturing closure so that
    /// `parallel_for(start, end, |i| { ... })` is a real native function.
    fn synth_lambda(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        ret_ty: Option<&Type>,
        span: &Span,
    ) -> Result<(String, Type, Vec<(String, Type)>), CompileError> {
        // Collect captures: outer locals referenced by the body are passed as
        // extra by-value parameters (same semantics as a C capture-by-value
        // struct; pointers copy the pointer itself).
        let mut used: Vec<String> = Vec::new();
        collect_idents_stmts(body, &mut used);
        let pnames: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let mut captures: Vec<(String, Type)> = Vec::new();
        for u in &used {
            if pnames.contains(&u.as_str()) {
                continue;
            }
            if self.fn_sigs.contains_key(u) || Self::is_builtin(u) {
                continue;
            }
            if self.consts_types.contains_key(u) {
                continue;
            }
            if captures.iter().any(|(n, _)| n == u) {
                continue;
            }
            if let Some((ty, _)) = self.lookup(u) {
                if !matches!(ty, Type::Arena | Type::Soa(_)) {
                    captures.push((u.clone(), ty));
                }
            }
        }
        self.lambda_seq += 1;
        let name = format!("__ix_lambda_{}", self.lambda_seq);
        let ret = ret_ty.cloned().unwrap_or(Type::Void);
        // Captures become trailing parameters of the synthesized function.
        let mut all_params: Vec<Param> = params.to_vec();
        for (cname, cty) in &captures {
            all_params.push(Param {
                name: cname.clone(),
                ty: cty.clone(),
                is_mut: true,
                span: span.clone(),
            });
        }
        let decl = FnDecl {
            name: name.clone(),
            params: all_params.clone(),
            ret_ty: ret.clone(),
            body: body.to_vec(),
            abi: Abi::Ix,
            is_pub: false,
            span: span.clone(),
        };
        self.fn_sigs.insert(
            name.clone(),
            FnSig {
                params: all_params.iter().map(|p| p.ty.clone()).collect(),
                ret: ret.clone(),
                abi: Abi::Ix,
                is_extern: false,
                is_pub: false,
            },
        );
        // `check_fn` resets the analyzer scope stack, so the enclosing
        // function's state is preserved across the nested check.
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_ret = self.current_ret.clone();
        let saved_loop = self.in_loop;
        let saved_simd = self.in_simd_var.clone();
        let checked = check_fn(self, &decl, None);
        self.scopes = saved_scopes;
        self.current_ret = saved_ret;
        self.in_loop = saved_loop;
        self.in_simd_var = saved_simd;
        let checked = checked?;
        self.extra_fns.push(checked);
        Ok((name, ret, captures))
    }

    fn check_expr(&mut self, expr: &Expr, hint: Option<&Type>) -> Result<TExpr, CompileError> {
        let span = expr.span.clone();
        match &expr.kind {
            ExprKind::IntLit(v, explicit) => {
                let ty = if *explicit != Type::Unknown {
                    explicit.clone()
                } else if let Some(h) = hint {
                    if h.is_int() {
                        h.clone()
                    } else if *h == Type::I64 {
                        Type::I64
                    } else {
                        Type::I32
                    }
                } else if *v > i32::MAX as i128 || *v < i32::MIN as i128 {
                    Type::I64
                } else {
                    Type::I32
                };
                Ok(TExpr {
                    kind: TExprKind::IntLit(*v),
                    ty,
                    span,
                })
            }
            ExprKind::FloatLit(v, explicit) => {
                let ty = if *explicit != Type::Unknown {
                    explicit.clone()
                } else if let Some(h) = hint {
                    if h.is_float() {
                        h.clone()
                    } else {
                        Type::F64
                    }
                } else {
                    Type::F64
                };
                Ok(TExpr {
                    kind: TExprKind::FloatLit(*v),
                    ty,
                    span,
                })
            }
            ExprKind::BoolLit(b) => Ok(TExpr {
                kind: TExprKind::BoolLit(*b),
                ty: Type::Bool,
                span,
            }),
            ExprKind::StrLit(s) => Ok(TExpr {
                kind: TExprKind::StrLit(s.clone()),
                ty: Type::Str,
                span,
            }),
            ExprKind::Null => {
                let ty = match hint {
                    Some(Type::Ptr(inner)) => Type::Ptr(inner.clone()),
                    _ => Type::Ptr(Box::new(Type::Void)),
                };
                Ok(TExpr {
                    kind: TExprKind::Null,
                    ty,
                    span,
                })
            }
            ExprKind::Ident(name) => {
                if let Some((ty, _)) = self.lookup(name) {
                    Ok(TExpr {
                        kind: TExprKind::Ident(name.clone()),
                        ty,
                        span,
                    })
                } else if self.fn_sigs.contains_key(name) {
                    Ok(TExpr {
                        kind: TExprKind::FnRef(name.clone()),
                        ty: Type::Unknown,
                        span,
                    })
                } else {
                    Err(self.err(&span, format!("undefined identifier `{name}`")))
                }
            }
            ExprKind::Binary { op, left, right } => {
                // Propagate hint between operands so `x * 0.99` with `x: f32` infers `0.99` as `f32`.
                let tl_prelim = self.check_expr(left, hint);
                let (tl, tr) = match tl_prelim {
                    Ok(tl) => {
                        let r_hint = if matches!(op, BinOp::And | BinOp::Or) {
                            Some(Type::Bool)
                        } else if tl.ty.is_numeric() {
                            // Prefer literal precision matching the peer operand
                            // (also for negated literals: `x < -4.0`).
                            match Self::literal_kind(right) {
                                Some(true) if tl.ty.is_float() => Some(tl.ty.clone()),
                                Some(false) if tl.ty.is_int() => Some(tl.ty.clone()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let tr = self.check_expr(right, r_hint.as_ref())?;
                        // If left was an untyped literal and right is typed numeric, recheck left with right's type.
                        let tl = if matches!(
                            left.kind,
                            ExprKind::FloatLit(_, Type::Unknown) | ExprKind::IntLit(_, Type::Unknown)
                        ) && tr.ty.is_numeric()
                            && tl.ty != tr.ty
                        {
                            self.check_expr(left, Some(&tr.ty))?
                        } else {
                            tl
                        };
                        // Symmetric retyping: `i64 < 4.0` style mixes are
                        // rejected later, but `f32 < 4.0` must become f32/f32.
                        let tr = match Self::literal_kind(right) {
                            Some(true) if tl.ty.is_float() && tr.ty != tl.ty => {
                                self.check_expr(right, Some(&tl.ty))?
                            }
                            Some(false) if tl.ty.is_int() && tr.ty != tl.ty => {
                                self.check_expr(right, Some(&tl.ty))?
                            }
                            _ => tr,
                        };
                        (tl, tr)
                    }
                    Err(e) => return Err(e),
                };

                let ty = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                        // Pointer arithmetic: `ptr + n`, `ptr - n`, `n + ptr`.
                        if matches!(op, BinOp::Add | BinOp::Sub) {
                            if let Type::Ptr(_) = tl.ty {
                                if tr.ty.is_int() {
                                    tl.ty.clone()
                                } else if tr.ty.is_vector() {
                                    tl.ty.clone()
                                } else {
                                    tl.ty.clone()
                                }
                            } else if let Type::Ptr(_) = tr.ty {
                                if *op == BinOp::Add && tl.ty.is_int() {
                                    tr.ty.clone()
                                } else {
                                    return Err(self.err(&span, "invalid pointer arithmetic"));
                                }
                            } else if tl.ty.is_vector() || tr.ty.is_vector() {
                                self.simd_bin_type(op, &tl.ty, &tr.ty, &span)?
                            } else {
                                self.unify_numeric(&tl.ty, &tr.ty, &span)?
                            }
                        } else if tl.ty.is_vector() || tr.ty.is_vector() {
                            // f32x4 / f32x8 arithmetic: vector op vector, or
                            // vector op scalar f32 broadcast.
                            if matches!(op, BinOp::Mod) {
                                return Err(self.err(&span, "`%` is not defined for SIMD vectors"));
                            }
                            let vt = if tl.ty.is_vector() {
                                tl.ty.clone()
                            } else {
                                tr.ty.clone()
                            };
                            let ok = |t: &Type| t == &vt || *t == Type::F32 || *t == Type::F64;
                            if !ok(&tl.ty) || !ok(&tr.ty) {
                                return Err(self.err(
                                    &span,
                                    format!(
                                        "cannot mix `{}` and `{}` in SIMD arithmetic",
                                        tl.ty.display_name(),
                                        tr.ty.display_name()
                                    ),
                                ));
                            }
                            vt
                        } else {
                            self.unify_numeric(&tl.ty, &tr.ty, &span)?
                        }
                    }
                    BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr => {
                        if !tl.ty.is_int() || !tr.ty.is_int() {
                            return Err(self.err(&span, "bitwise operator requires integer operands"));
                        }
                        tl.ty.clone()
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        if tl.ty.is_numeric() && tr.ty.is_numeric() {
                            let _ = self.unify_numeric(&tl.ty, &tr.ty, &span)?;
                        } else if !Self::types_compatible(&tl.ty, &tr.ty) {
                            return Err(self.err(
                                &span,
                                format!(
                                    "cannot compare `{}` and `{}`",
                                    tl.ty.display_name(),
                                    tr.ty.display_name()
                                ),
                            ));
                        }
                        Type::Bool
                    }
                    BinOp::And | BinOp::Or => {
                        self.expect_type(&Type::Bool, &tl, &span)?;
                        self.expect_type(&Type::Bool, &tr, &span)?;
                        Type::Bool
                    }
                };
                Ok(TExpr {
                    kind: TExprKind::Binary {
                        op: *op,
                        left: Box::new(tl),
                        right: Box::new(tr),
                    },
                    ty,
                    span,
                })
            }
            ExprKind::Unary { op, expr: inner } => {
                let ti = self.check_expr(inner, hint)?;
                let ty = match op {
                    UnaryOp::Neg => {
                        if !ti.ty.is_numeric() {
                            return Err(self.err(&span, "unary `-` requires numeric operand"));
                        }
                        ti.ty.clone()
                    }
                    UnaryOp::Not => {
                        if ti.ty != Type::Bool && !ti.ty.is_int() {
                            return Err(self.err(&span, "unary `!` requires bool or integer operand"));
                        }
                        ti.ty.clone()
                    }
                    UnaryOp::Deref => match &ti.ty {
                        Type::Ptr(elem) => (**elem).clone(),
                        other => {
                            return Err(self.err(
                                &span,
                                format!("cannot dereference non-pointer type `{}`", other.display_name()),
                            ))
                        }
                    },
                    UnaryOp::AddrOf => Type::Ptr(Box::new(ti.ty.clone())),
                };
                Ok(TExpr {
                    kind: TExprKind::Unary {
                        op: *op,
                        expr: Box::new(ti),
                    },
                    ty,
                    span,
                })
            }
            ExprKind::Cast { expr: inner, ty } => {
                let target_ty = self.normalize_type(ty, &span)?;
                let ti = self.check_expr(inner, None)?;
                Ok(TExpr {
                    kind: TExprKind::Cast {
                        expr: Box::new(ti),
                        ty: target_ty.clone(),
                    },
                    ty: target_ty,
                    span,
                })
            }
            ExprKind::Lambda { .. } => Err(self.err(
                &span,
                "a closure can only be passed to `parallel_for(start, end, |i| { ... })`",
            )),
            ExprKind::Call { callee, args } => {
                // `Agents::new(count)` for SoA tables
                if let Some((type_name, member)) = callee.split_once("::") {
                    if member == "new" && self.soa_map.contains_key(type_name) {
                        if args.len() != 1 {
                            return Err(self.err(
                                &span,
                                format!("`{type_name}::new` expects 1 argument (element count)"),
                            ));
                        }
                        let tcnt = self.check_expr(&args[0], Some(&Type::I64))?;
                        if !tcnt.ty.is_int() {
                            return Err(self.err(&span, "SoA element count must be an integer"));
                        }
                        return Ok(TExpr {
                            kind: TExprKind::SoaNew {
                                table: type_name.to_string(),
                                count: Box::new(tcnt),
                            },
                            ty: Type::Soa(type_name.to_string()),
                            span,
                        });
                    }
                }
                // ── v1.4.0: typed threads, channels, parallel loops ──────
                if let Some(fname) = callee.strip_prefix("spawn::") {
                    let sig = match self.fn_sigs.get(fname).cloned() {
                        Some(s) => s,
                        None => {
                            return Err(self.err(&span, format!("`spawn` target `{fname}` is not a function")))
                        }
                    };
                    if sig.params.len() != args.len() {
                        return Err(self.err(
                            &span,
                            format!("`spawn {fname}` expects {} argument(s), got {}", sig.params.len(), args.len()),
                        ));
                    }
                    let mut targs = Vec::with_capacity(args.len());
                    for (a, pty) in args.iter().zip(sig.params.iter()) {
                        let ta = self.check_expr(a, Some(pty))?;
                        if !Self::types_compatible(pty, &ta.ty) && !(pty.is_int() && ta.ty.is_int()) {
                            return Err(self.err(
                                &a.span,
                                format!(
                                    "argument mismatch in `spawn {fname}`: expected `{}`, found `{}`",
                                    pty.display_name(),
                                    ta.ty.display_name()
                                ),
                            ));
                        }
                        targs.push(ta);
                    }
                    if matches!(sig.ret, Type::Struct(_) | Type::Soa(_) | Type::Str) {
                        return Err(self.err(
                            &span,
                            format!("`spawn` requires a scalar or pointer return type, found `{}`", sig.ret.display_name()),
                        ));
                    }
                    return Ok(TExpr {
                        kind: TExprKind::Call {
                            callee: callee.clone(),
                            args: targs,
                            is_builtin: true,
                        },
                        ty: Type::Handle(Box::new(sig.ret)),
                        span,
                    });
                }
                if let Some(tag) = callee.strip_prefix("chan::") {
                    if !args.is_empty() {
                        return Err(self.err(&span, format!("`chan<{tag}>` takes no arguments")));
                    }
                    let elem = match parse_type_tag(tag) {
                        Some(t) => t,
                        None => return Err(self.err(&span, format!("unknown channel element type `{tag}`"))),
                    };
                    if matches!(elem, Type::Struct(_) | Type::Soa(_) | Type::Arena | Type::Void) {
                        return Err(self.err(
                            &span,
                            format!("channels currently carry scalar types, not `{}`", elem.display_name()),
                        ));
                    }
                    return Ok(TExpr {
                        kind: TExprKind::Call {
                            callee: callee.clone(),
                            args: Vec::new(),
                            is_builtin: true,
                        },
                        ty: Type::Chan(Box::new(elem)),
                        span,
                    });
                }
                if callee == "parallel_for" {
                    if args.len() != 3 {
                        return Err(self.err(
                            &span,
                            "`parallel_for(start, end, body)` expects 3 arguments",
                        ));
                    }
                    let t0 = self.check_expr(&args[0], Some(&Type::I64))?;
                    let t1 = self.check_expr(&args[1], Some(&Type::I64))?;
                    if !t0.ty.is_int() || !t1.ty.is_int() {
                        return Err(self.err(&span, "`parallel_for` bounds must be integers"));
                    }
                    let mut captures: Vec<(String, Type)> = Vec::new();
                    let fname = match &args[2].kind {
                        ExprKind::Lambda { params, body, ret_ty } => {
                            let (n, _, caps) = self.synth_lambda(params, body, ret_ty.as_ref(), &args[2].span)?;
                            captures = caps;
                            n
                        }
                        ExprKind::Ident(n) => {
                            match self.fn_sigs.get(n) {
                                Some(sig) => {
                                    if sig.params.len() != 1 || !sig.params[0].is_int() {
                                        return Err(self.err(
                                            &args[2].span,
                                            format!("`parallel_for` body `{n}` must take a single integer index"),
                                        ));
                                    }
                                }
                                None => {
                                    return Err(self.err(
                                        &args[2].span,
                                        format!("`parallel_for` body `{n}` is not a function"),
                                    ))
                                }
                            }
                            n.clone()
                        }
                        _ => {
                            return Err(self.err(
                                &args[2].span,
                                "`parallel_for` body must be a closure `|i| { ... }` or a function name",
                            ))
                        }
                    };
                    let mut call_args = vec![t0, t1];
                    for (cname, cty) in &captures {
                        call_args.push(TExpr {
                            kind: TExprKind::Ident(cname.clone()),
                            ty: cty.clone(),
                            span: span.clone(),
                        });
                    }
                    return Ok(TExpr {
                        kind: TExprKind::Call {
                            callee: format!("parallel_for::{fname}"),
                            args: call_args,
                            is_builtin: true,
                        },
                        ty: Type::Void,
                        span,
                    });
                }
                if callee == "soa_new" {
                    if args.len() != 2 {
                        return Err(self.err(&span, "`soa_new(Table, count)` expects 2 arguments"));
                    }
                    let tbl = match &args[0].kind {
                        ExprKind::Ident(n) if self.soa_map.contains_key(n) => n.clone(),
                        _ => return Err(self.err(&span, "first arg to `soa_new` must be a `soa` type name")),
                    };
                    let tcnt = self.check_expr(&args[1], Some(&Type::I64))?;
                    return Ok(TExpr {
                        kind: TExprKind::SoaNew {
                            table: tbl.clone(),
                            count: Box::new(tcnt),
                        },
                        ty: Type::Soa(tbl),
                        span,
                    });
                }
                if let Some(sig) = self.fn_sigs.get(callee).cloned() {
                    if sig.params.len() != args.len() {
                        return Err(self.err(
                            &span,
                            format!(
                                "function `{callee}` expects {} argument(s), got {}",
                                sig.params.len(),
                                args.len()
                            ),
                        ));
                    }
                    let mut targs = Vec::with_capacity(args.len());
                    for (a, pty) in args.iter().zip(sig.params.iter()) {
                        let ta = self.check_expr(a, Some(pty))?;
                        if !Self::types_compatible(pty, &ta.ty)
                            && !(pty.is_int() && ta.ty.is_int())
                        {
                            return Err(self.err(
                                &a.span,
                                format!(
                                    "argument mismatch calling `{callee}`: expected `{}`, found `{}`",
                                    pty.display_name(),
                                    ta.ty.display_name()
                                ),
                            ));
                        }
                        targs.push(ta);
                    }
                    return Ok(TExpr {
                        kind: TExprKind::Call {
                            callee: callee.clone(),
                            args: targs,
                            is_builtin: false,
                        },
                        ty: sig.ret,
                        span,
                    });
                }
                if Self::is_builtin(callee) {
                    let (targs, ret) = self.check_builtin(callee, args, &span)?;
                    return Ok(TExpr {
                        kind: TExprKind::Call {
                            callee: callee.clone(),
                            args: targs,
                            is_builtin: true,
                        },
                        ty: ret,
                        span,
                    });
                }
                Err(self.err(&span, format!("unknown function `{callee}`")))
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                // ── v1.4.0: SIMD vector / channel / join-handle methods ──
                if let Some(rty) = self.probe_type(receiver) {
                    {
                        // Scalar float math methods: `x.sqrt()`, `x.abs()`, ...
                        if rty.is_float() && !rty.is_vector() {
                            let base: Option<&str> = match method.as_str() {
                                "sqrt" => Some("sqrt"),
                                "abs" => Some("abs"),
                                "sin" => Some("sin"),
                                "cos" => Some("cos"),
                                "tan" => Some("tan"),
                                "floor" => Some("floor"),
                                "ceil" => Some("ceil"),
                                "pow" => Some("pow"),
                                "min" => Some("min"),
                                "max" => Some("max"),
                                "clamp" => Some("clamp"),
                                _ => None,
                            };
                            if let Some(b) = base {
                                let mut call_args: Vec<Expr> = Vec::with_capacity(args.len() + 1);
                                call_args.push((**receiver).clone());
                                call_args.extend(args.iter().cloned());
                                let (targs, ret) = self.check_builtin(b, &call_args, &span)?;
                                return Ok(TExpr {
                                    kind: TExprKind::Call {
                                        callee: b.to_string(),
                                        args: targs,
                                        is_builtin: true,
                                    },
                                    ty: ret,
                                    span,
                                });
                            }
                        }
                        if rty.is_vector() || matches!(rty, Type::Chan(_) | Type::Handle(_)) {
                            let base: String = match (method.as_str(), &rty) {
                                ("hsum", Type::F32x4) => "v4_hsum".into(),
                                ("hsum", Type::F32x8) => "v8_hsum".into(),
                                ("dot", Type::F32x4) => "v4_dot".into(),
                                ("dot", Type::F32x8) => "v8_dot".into(),
                                ("sqrt", Type::F32x4) => "v4_sqrt".into(),
                                ("sqrt", Type::F32x8) => "v8_sqrt".into(),
                                ("fma", Type::F32x4) => "v4_fma".into(),
                                ("fma", Type::F32x8) => "v8_fma".into(),
                                ("get", Type::F32x4) => "v4_get".into(),
                                ("get", Type::F32x8) => "v8_get".into(),
                                ("store", Type::F32x4) => "v4_store".into(),
                                ("store", Type::F32x8) => "v8_store".into(),
                                ("send", Type::Chan(_)) => "send".into(),
                                ("recv", Type::Chan(_)) => "recv".into(),
                                ("join", Type::Handle(_)) => "join".into(),
                                _ => String::new(),
                            };
                            if !base.is_empty() {
                                let mut call_args: Vec<Expr> = Vec::with_capacity(args.len() + 1);
                                if base.ends_with("_store") {
                                    // `v.store(ptr)` == `v8_store(ptr, v)`
                                    call_args.extend(args.iter().cloned());
                                    call_args.push((**receiver).clone());
                                } else {
                                    call_args.push((**receiver).clone());
                                    call_args.extend(args.iter().cloned());
                                }
                                let (targs, ret) = self.check_builtin(&base, &call_args, &span)?;
                                return Ok(TExpr {
                                    kind: TExprKind::Call {
                                        callee: base,
                                        args: targs,
                                        is_builtin: true,
                                    },
                                    ty: ret,
                                    span,
                                });
                            }
                            return Err(self.err(
                                &span,
                                format!("`{}` has no method `{method}`", rty.display_name()),
                            ));
                        }
                    }
                }
                // Arena methods: reset(), used(), cap()
                if let ExprKind::Ident(rname) = &receiver.kind {
                    if let Some((Type::Arena, _)) = self.lookup(rname) {
                        return match method.as_str() {
                            "reset" => Ok(TExpr {
                                kind: TExprKind::ArenaReset {
                                    arena: rname.clone(),
                                },
                                ty: Type::Void,
                                span,
                            }),
                            "used" => Ok(TExpr {
                                kind: TExprKind::ArenaUsed {
                                    arena: rname.clone(),
                                },
                                ty: Type::I64,
                                span,
                            }),
                            "cap" => Ok(TExpr {
                                kind: TExprKind::ArenaCap {
                                    arena: rname.clone(),
                                },
                                ty: Type::I64,
                                span,
                            }),
                            other => Err(self.err(&span, format!("unknown arena method `{other}`"))),
                        };
                    }
                }

                let trecv = self.check_expr(receiver, None)?;
                match &trecv.ty {
                    Type::Soa(_) => match method.as_str() {
                        "len" => Ok(TExpr {
                            kind: TExprKind::SoaLen {
                                table: Box::new(trecv),
                            },
                            ty: Type::I64,
                            span,
                        }),
                        "free" => Ok(TExpr {
                            kind: TExprKind::SoaFree {
                                table: Box::new(trecv),
                            },
                            ty: Type::Void,
                            span,
                        }),
                        other => Err(self.err(&span, format!("unknown SoA method `{other}`"))),
                    },
                    Type::Str => match method.as_str() {
                        "len" => Ok(TExpr {
                            kind: TExprKind::Call {
                                callee: "str_len".into(),
                                args: vec![trecv],
                                is_builtin: true,
                            },
                            ty: Type::I64,
                            span,
                        }),
                        "contains" if args.len() == 1 => {
                            let a0 = self.check_expr(&args[0], Some(&Type::Str))?;
                            Ok(TExpr {
                                kind: TExprKind::Call {
                                    callee: "str_contains".into(),
                                    args: vec![trecv, a0],
                                    is_builtin: true,
                                },
                                ty: Type::Bool,
                                span,
                            })
                        }
                        other => Err(self.err(&span, format!("unknown str method `{other}`"))),
                    },
                    Type::Struct(_) | Type::Ptr(_) if matches!(&trecv.ty, Type::Struct(_)) || matches!(&trecv.ty, Type::Ptr(inner) if matches!(**inner, Type::Struct(_))) => {
                        let (sname, is_ptr) = match &trecv.ty {
                            Type::Struct(n) => (n.clone(), false),
                            Type::Ptr(inner) => match &**inner {
                                Type::Struct(n) => (n.clone(), true),
                                _ => unreachable!(),
                            },
                            _ => unreachable!(),
                        };
                        let mname = format!("{sname}::{method}");
                        let sig = self.fn_sigs.get(&mname).cloned().ok_or_else(|| {
                            self.err(&span, format!("struct `{sname}` has no method `{method}`"))
                        })?;
                        if sig.params.len() != args.len() + 1 {
                            return Err(self.err(
                                &span,
                                format!(
                                    "method `{mname}` expects {} argument(s), got {}",
                                    sig.params.len().saturating_sub(1),
                                    args.len()
                                ),
                            ));
                        }
                        let mut full_args = Vec::with_capacity(args.len() + 1);
                        let expects_ptr = matches!(&sig.params[0], Type::Ptr(inner) if **inner == Type::Struct(sname.clone()));
                        if expects_ptr && !is_ptr {
                            full_args.push(TExpr {
                                kind: TExprKind::Unary {
                                    op: UnaryOp::AddrOf,
                                    expr: Box::new(trecv),
                                },
                                ty: sig.params[0].clone(),
                                span: span.clone(),
                            });
                        } else if !expects_ptr && is_ptr {
                            full_args.push(TExpr {
                                kind: TExprKind::Unary {
                                    op: UnaryOp::Deref,
                                    expr: Box::new(trecv),
                                },
                                ty: sig.params[0].clone(),
                                span: span.clone(),
                            });
                        } else {
                            full_args.push(trecv);
                        }
                        for (a, pty) in args.iter().zip(sig.params.iter().skip(1)) {
                            let ta = self.check_expr(a, Some(pty))?;
                            self.expect_type(pty, &ta, &a.span)?;
                            full_args.push(ta);
                        }
                        Ok(TExpr {
                            kind: TExprKind::Call {
                                callee: mname,
                                args: full_args,
                                is_builtin: false,
                            },
                            ty: sig.ret,
                            span,
                        })
                    }
                    other => Err(self.err(
                        &span,
                        format!("cannot call method `{method}` on type `{}`", other.display_name()),
                    )),
                }
            }
            ExprKind::FieldAccess { object, field } => {
                let tobj = self.check_expr(object, None)?;
                let base_ty = match &tobj.ty {
                    Type::Ptr(inner) => (**inner).clone(),
                    other => other.clone(),
                };
                match base_ty {
                    Type::Struct(sname) => {
                        let fields = self.struct_map.get(&sname).ok_or_else(|| {
                            self.err(&span, format!("unknown struct `{sname}`"))
                        })?;
                        let fd = fields.iter().find(|f| f.name == *field).ok_or_else(|| {
                            self.err(&span, format!("struct `{sname}` has no field `{field}`"))
                        })?;
                        Ok(TExpr {
                            kind: TExprKind::FieldAccess {
                                object: Box::new(tobj),
                                field: field.clone(),
                                is_soa_field: false,
                            },
                            ty: fd.ty.clone(),
                            span,
                        })
                    }
                    Type::Soa(sname) => {
                        if field == "len" {
                            return Ok(TExpr {
                                kind: TExprKind::SoaLen {
                                    table: Box::new(tobj),
                                },
                                ty: Type::I64,
                                span,
                            });
                        }
                        let fields = self.soa_map.get(&sname).ok_or_else(|| {
                            self.err(&span, format!("unknown soa `{sname}`"))
                        })?;
                        let fd = fields.iter().find(|f| f.name == *field).ok_or_else(|| {
                            self.err(&span, format!("soa `{sname}` has no field `{field}`"))
                        })?;
                        let is_simd_elem = matches!(
                            (&self.in_simd_var, &tobj.kind),
                            (Some((v, _)), TExprKind::Ident(name)) if name == v
                        );
                        let ty = if is_simd_elem {
                            fd.ty.clone()
                        } else {
                            Type::Ptr(Box::new(fd.ty.clone()))
                        };
                        Ok(TExpr {
                            kind: TExprKind::FieldAccess {
                                object: Box::new(tobj),
                                field: field.clone(),
                                is_soa_field: true,
                            },
                            ty,
                            span,
                        })
                    }
                    Type::Str => {
                        if field == "len" {
                            return Ok(TExpr {
                                kind: TExprKind::Call {
                                    callee: "str_len".into(),
                                    args: vec![tobj],
                                    is_builtin: true,
                                },
                                ty: Type::I64,
                                span,
                            });
                        }
                        Err(self.err(
                            &span,
                            format!("type `str` has no field `{field}`"),
                        ))
                    }
                    other => Err(self.err(
                        &span,
                        format!("cannot access field `{field}` on type `{}`", other.display_name()),
                    )),
                }
            }
            ExprKind::Index { object, index } => {
                let tobj = self.check_expr(object, None)?;
                let tidx = self.check_expr(index, Some(&Type::I64))?;
                if !tidx.ty.is_int() {
                    return Err(self.err(&span, "array/pointer index must be an integer"));
                }
                let elem_ty = match &tobj.ty {
                    Type::Ptr(t) | Type::Array(t) => (**t).clone(),
                    other => {
                        return Err(self.err(
                            &span,
                            format!("cannot index into non-array type `{}`", other.display_name()),
                        ))
                    }
                };
                Ok(TExpr {
                    kind: TExprKind::Index {
                        object: Box::new(tobj),
                        index: Box::new(tidx),
                    },
                    ty: elem_ty,
                    span,
                })
            }
            ExprKind::StructInit { name, fields } => {
                let decl_fields = self
                    .struct_map
                    .get(name)
                    .cloned()
                    .ok_or_else(|| self.err(&span, format!("unknown struct `{name}`")))?;
                let mut tfields = Vec::with_capacity(fields.len());
                for (fname, fexpr) in fields {
                    let fd = decl_fields.iter().find(|f| f.name == *fname).ok_or_else(|| {
                        self.err(&span, format!("struct `{name}` has no field `{fname}`"))
                    })?;
                    let tf = self.check_expr(fexpr, Some(&fd.ty))?;
                    self.expect_type(&fd.ty, &tf, &fexpr.span)?;
                    tfields.push((fname.clone(), tf));
                }
                if tfields.len() != decl_fields.len() {
                    return Err(self.err(
                        &span,
                        format!(
                            "struct `{name}` initializer expects {} field(s), got {}",
                            decl_fields.len(),
                            tfields.len()
                        ),
                    ));
                }
                Ok(TExpr {
                    kind: TExprKind::StructInit {
                        name: name.clone(),
                        fields: tfields,
                    },
                    ty: Type::Struct(name.clone()),
                    span,
                })
            }
            ExprKind::SoaNew { table, count } => {
                if !self.soa_map.contains_key(table) {
                    return Err(self.err(&span, format!("unknown soa `{table}`")));
                }
                let tcnt = self.check_expr(count, Some(&Type::I64))?;
                Ok(TExpr {
                    kind: TExprKind::SoaNew {
                        table: table.clone(),
                        count: Box::new(tcnt),
                    },
                    ty: Type::Soa(table.clone()),
                    span,
                })
            }
            ExprKind::ArenaAlloc { arena, ty, count } => {
                match self.lookup(arena) {
                    Some((Type::Arena, _)) => {}
                    _ => return Err(self.err(&span, format!("`{arena}` is not an arena"))),
                }
                let elem = self.normalize_type(ty, &span)?;
                let tcnt = self.check_expr(count, Some(&Type::I64))?;
                if !tcnt.ty.is_int() {
                    return Err(self.err(&span, "arena alloc count must be an integer"));
                }
                Ok(TExpr {
                    kind: TExprKind::ArenaAlloc {
                        arena: arena.clone(),
                        ty: elem.clone(),
                        count: Box::new(tcnt),
                    },
                    ty: Type::Ptr(Box::new(elem)),
                    span,
                })
            }
            ExprKind::ArrayLit(elems) => {
                if elems.is_empty() {
                    return Err(self.err(&span, "empty array literal requires element type"));
                }
                let first = self.check_expr(&elems[0], None)?;
                let elem_ty = first.ty.clone();
                let mut telems = vec![first];
                for e in elems.iter().skip(1) {
                    let te = self.check_expr(e, Some(&elem_ty))?;
                    self.expect_type(&elem_ty, &te, &e.span)?;
                    telems.push(te);
                }
                Ok(TExpr {
                    kind: TExprKind::ArrayLit(telems),
                    ty: Type::Array(Box::new(elem_ty)),
                    span,
                })
            }
        }
    }
}

#[allow(dead_code)]
pub fn check_program(
    prog: &Program,
    sources: &HashMap<String, String>,
) -> Result<CheckedProgram, CompileError> {
    check_program_opts(prog, sources, false)
}

pub fn check_program_opts(
    prog: &Program,
    sources: &HashMap<String, String>,
    allow_unresolved_protos: bool,
) -> Result<CheckedProgram, CompileError> {
    let mut struct_map: HashMap<String, Vec<FieldDecl>> = HashMap::new();
    let mut soa_map: HashMap<String, Vec<FieldDecl>> = HashMap::new();
    let mut structs = Vec::new();
    let mut soas = Vec::new();
    let mut extern_fns = Vec::new();
    let mut fn_sigs: HashMap<String, FnSig> = HashMap::new();

    // Pass 1: collect struct / soa declarations
    for item in &prog.items {
        match item {
            Item::Struct(s) => {
                struct_map.insert(s.name.clone(), s.fields.clone());
                structs.push(s.clone());
            }
            Item::Soa(s) => {
                soa_map.insert(s.name.clone(), s.fields.clone());
                soas.push(s.clone());
            }
            _ => {}
        }
    }

    let mut analyzer = Analyzer {
        sources,
        struct_map,
        soa_map,
        fn_sigs,
        scopes: vec![HashMap::new()],
        consts_types: HashMap::new(),
        current_ret: Type::Void,
        in_loop: 0,
        in_simd_var: None,
        extra_fns: Vec::new(),
        lambda_seq: 0,
    };

    // Normalize struct/soa field types
    for s in &mut structs {
        for f in &mut s.fields {
            f.ty = analyzer.normalize_type(&f.ty, &f.span)?;
        }
        analyzer.struct_map.insert(s.name.clone(), s.fields.clone());
    }
    for s in &mut soas {
        for f in &mut s.fields {
            f.ty = analyzer.normalize_type(&f.ty, &f.span)?;
        }
        analyzer.soa_map.insert(s.name.clone(), s.fields.clone());
    }

    // Pass 2: collect function, header prototype & extern signatures
    let mut protos: Vec<(String, Vec<Type>, Type, Span)> = Vec::new();
    for item in &prog.items {
        match item {
            Item::FnProto(fp) => {
                let mut params = Vec::new();
                for p in &fp.params {
                    params.push(analyzer.normalize_type(&p.ty, &p.span)?);
                }
                let ret = analyzer.normalize_type(&fp.ret_ty, &fp.span)?;
                if let Some(prev) = analyzer.fn_sigs.get(&fp.name) {
                    if prev.params != params || prev.ret != ret {
                        return Err(analyzer.err(
                            &fp.span,
                            format!(
                                "header prototype `{}` conflicts with existing declaration",
                                fp.name
                            ),
                        ));
                    }
                } else {
                    analyzer.fn_sigs.insert(
                        fp.name.clone(),
                        FnSig {
                            params: params.clone(),
                            ret: ret.clone(),
                            abi: fp.abi,
                            is_extern: false,
                            is_pub: fp.is_pub,
                        },
                    );
                }
                protos.push((fp.name.clone(), params, ret, fp.span.clone()));
            }
            Item::ExternFn(ef) => {
                let mut params = Vec::new();
                for p in &ef.params {
                    params.push(analyzer.normalize_type(&p.ty, &p.span)?);
                }
                let ret = analyzer.normalize_type(&ef.ret_ty, &ef.span)?;
                let mut norm_ef = ef.clone();
                for (p, nt) in norm_ef.params.iter_mut().zip(params.iter()) {
                    p.ty = nt.clone();
                }
                norm_ef.ret_ty = ret.clone();
                analyzer.fn_sigs.insert(
                    ef.name.clone(),
                    FnSig {
                        params,
                        ret,
                        abi: ef.abi,
                        is_extern: true,
                        is_pub: false,
                    },
                );
                extern_fns.push(norm_ef);
            }
            Item::Fn(f) => {
                let mut params = Vec::new();
                for p in &f.params {
                    params.push(analyzer.normalize_type(&p.ty, &p.span)?);
                }
                let ret = analyzer.normalize_type(&f.ret_ty, &f.span)?;
                analyzer.fn_sigs.insert(
                    f.name.clone(),
                    FnSig {
                        params,
                        ret,
                        abi: f.abi,
                        is_extern: false,
                        is_pub: f.is_pub,
                    },
                );
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    let mut params = Vec::new();
                    for p in &m.params {
                        if p.name == "self" && p.ty == Type::Unknown {
                            params.push(Type::Ptr(Box::new(Type::Struct(imp.target.clone()))));
                        } else {
                            params.push(analyzer.normalize_type(&p.ty, &p.span)?);
                        }
                    }
                    let ret = analyzer.normalize_type(&m.ret_ty, &m.span)?;
                    let full_name = format!("{}::{}", imp.target, m.name);
                    analyzer.fn_sigs.insert(
                        full_name,
                        FnSig {
                            params,
                            ret,
                            abi: m.abi,
                            is_extern: false,
                            is_pub: m.is_pub,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    // Pass 3: check consts
    let mut consts = Vec::new();
    for item in &prog.items {
        if let Item::Const(c) = item {
            let hint = match &c.ty {
                Some(t) => Some(analyzer.normalize_type(t, &c.span)?),
                None => None,
            };
            let tv = analyzer.check_expr(&c.value, hint.as_ref())?;
            let ty = hint.unwrap_or_else(|| tv.ty.clone());
            analyzer.consts_types.insert(c.name.clone(), ty.clone());
            consts.push(CheckedConst {
                name: c.name.clone(),
                ty,
                value: tv,
                span: c.span.clone(),
            });
        }
    }

    // Pass 4: check function & method bodies
    let mut fns = Vec::new();
    let mut defined_names = std::collections::HashSet::new();
    for item in &prog.items {
        match item {
            Item::Fn(f) => {
                defined_names.insert(f.name.clone());
                fns.push(check_fn(&mut analyzer, f, None)?);
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    defined_names.insert(format!("{}::{}", imp.target, m.name));
                    fns.push(check_fn(&mut analyzer, m, Some(&imp.target))?);
                }
            }
            _ => {}
        }
    }
    for ef in &extern_fns {
        defined_names.insert(ef.name.clone());
    }

    // Verify all `.ixh` forward prototypes match a concrete definition with identical signature.
    for (pname, pparams, pret, pspan) in &protos {
        if !defined_names.contains(pname) {
            if !allow_unresolved_protos {
                return Err(analyzer.err(
                    pspan,
                    format!(
                        "function `{pname}` declared in `.ixh` header has no implementation in linked `.ix`/`.ixg` sources"
                    ),
                ));
            }
            continue;
        }
        if let Some(def) = fns.iter().find(|f| f.name == *pname) {
            let def_params: Vec<Type> = def.params.iter().map(|(_, t, _)| t.clone()).collect();
            if def_params != *pparams || def.ret_ty != *pret {
                return Err(analyzer.err(
                    &def.span,
                    format!(
                        "definition of `{pname}` does not match `.ixh` header prototype signature"
                    ),
                ));
            }
        }
    }

    // Closures synthesized during body checking become ordinary top-level
    // functions (with their captures as trailing parameters).
    fns.extend(analyzer.extra_fns.drain(..));
    fn_sigs = analyzer.fn_sigs;
    Ok(CheckedProgram {
        consts,
        structs,
        soas,
        struct_map: analyzer.struct_map,
        soa_map: analyzer.soa_map,
        extern_fns,
        fns,
        fn_sigs,
    })
}

fn check_fn(
    analyzer: &mut Analyzer<'_>,
    f: &FnDecl,
    method_of: Option<&str>,
) -> Result<CheckedFn, CompileError> {
    let full_name = match method_of {
        Some(t) => format!("{t}::{}", f.name),
        None => f.name.clone(),
    };
    let ret_ty = analyzer.normalize_type(&f.ret_ty, &f.span)?;
    analyzer.current_ret = ret_ty.clone();
    analyzer.in_loop = 0;
    analyzer.in_simd_var = None;
    analyzer.scopes.clear();
    analyzer.push_scope();

    let mut params = Vec::new();
    for p in &f.params {
        let pty = if p.name == "self" && p.ty == Type::Unknown {
            if let Some(t) = method_of {
                Type::Ptr(Box::new(Type::Struct(t.to_string())))
            } else {
                return Err(analyzer.err(&p.span, "`self` parameter outside `impl` block"));
            }
        } else {
            analyzer.normalize_type(&p.ty, &p.span)?
        };
        analyzer.define(p.name.clone(), pty.clone(), p.is_mut);
        params.push((p.name.clone(), pty, p.is_mut));
    }

    let mut body = Vec::new();
    for s in &f.body {
        body.push(analyzer.check_stmt(s)?);
    }
    analyzer.pop_scope();

    Ok(CheckedFn {
        name: full_name,
        params,
        ret_ty,
        body,
        abi: f.abi,
        is_pub: f.is_pub,
        is_method_of: method_of.map(|s| s.to_string()),
        span: f.span.clone(),
    })
}


/// Parse the element tag produced by `chan::<tag>` callee names.
pub fn parse_type_tag(tag: &str) -> Option<Type> {
    Some(match tag {
        "i8" => Type::I8,
        "i16" => Type::I16,
        "i32" => Type::I32,
        "i64" => Type::I64,
        "u8" => Type::U8,
        "u16" => Type::U16,
        "u32" => Type::U32,
        "u64" => Type::U64,
        "f32" => Type::F32,
        "f64" => Type::F64,
        "bool" => Type::Bool,
        "str" => Type::Str,
        "f32x4" => Type::F32x4,
        "f32x8" => Type::F32x8,
        _ => return None,
    })
}

fn collect_idents_expr(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Ident(n) => out.push(n.clone()),
        ExprKind::Binary { left, right, .. } => {
            collect_idents_expr(left, out);
            collect_idents_expr(right, out);
        }
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => collect_idents_expr(expr, out),
        ExprKind::Call { callee, args } => {
            out.push(callee.clone());
            for a in args {
                collect_idents_expr(a, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_idents_expr(receiver, out);
            for a in args {
                collect_idents_expr(a, out);
            }
        }
        ExprKind::FieldAccess { object, .. } => collect_idents_expr(object, out),
        ExprKind::Index { object, index } => {
            collect_idents_expr(object, out);
            collect_idents_expr(index, out);
        }
        ExprKind::StructInit { fields, name, .. } => {
            out.push(name.clone());
            for (_, v) in fields {
                collect_idents_expr(v, out);
            }
        }
        ExprKind::SoaNew { count, .. } => collect_idents_expr(count, out),
        ExprKind::ArenaAlloc { count, .. } => collect_idents_expr(count, out),
        ExprKind::ArrayLit(items) => {
            for i in items {
                collect_idents_expr(i, out);
            }
        }
        ExprKind::Lambda { body, .. } => collect_idents_stmts(body, out),
        _ => {}
    }
}

fn collect_idents_stmts(stmts: &[Stmt], out: &mut Vec<String>) {
    for st in stmts {
        match st {
            Stmt::Let { init, .. } => collect_idents_expr(init, out),
            Stmt::ArenaDecl { capacity, .. } => collect_idents_expr(capacity, out),
            Stmt::Assign { target, value, .. } => {
                collect_idents_expr(target, out);
                collect_idents_expr(value, out);
            }
            Stmt::Expr(e) => collect_idents_expr(e, out),
            Stmt::If { cond, then_body, else_body, .. } => {
                collect_idents_expr(cond, out);
                collect_idents_stmts(then_body, out);
                collect_idents_stmts(else_body, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_idents_expr(cond, out);
                collect_idents_stmts(body, out);
            }
            Stmt::ForRange { start, end, body, .. } => {
                collect_idents_expr(start, out);
                collect_idents_expr(end, out);
                collect_idents_stmts(body, out);
            }
            Stmt::SimdEach { body, .. } => collect_idents_stmts(body, out),
            Stmt::Match { expr, arms, .. } => {
                collect_idents_expr(expr, out);
                for a in arms {
                    collect_idents_stmts(&a.body, out);
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    collect_idents_expr(v, out);
                }
            }
            _ => {}
        }
    }
}
