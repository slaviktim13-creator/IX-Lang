use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::ast::{Abi, AssignOp, BinOp, BuildProfile, MatchPattern, UnaryOp};
use crate::ast::Type;
use crate::sema::{CheckedConst, CheckedFn, CheckedProgram, TExpr, TExprKind, TMatchArm, TStmt};

#[derive(Clone, Debug, Default)]
pub struct OptStats {
    pub const_folds: usize,
    pub alg_simpls: usize,
    pub fma_fusions: usize,
    pub dce_stmts: usize,
    pub dce_vars: usize,
    pub simd_kernels: usize,
    pub parallel_kernels: usize,
    pub simd_reductions: usize,
}

#[derive(Clone, Debug)]
pub struct SimdPlan {
    pub eligible: bool,
    pub lanes: usize,
    pub reason: String,
    pub read_fields: Vec<String>,
    pub write_fields: Vec<String>,
    pub reductions: Vec<String>, // outer mut f32 scalars reduced via +=
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct IrProgram {
    pub consts: Vec<CheckedConst>,
    pub structs: Vec<crate::ast::StructDecl>,
    pub soas: Vec<crate::ast::SoaDecl>,
    pub struct_map: HashMap<String, Vec<crate::ast::FieldDecl>>,
    pub soa_map: HashMap<String, Vec<crate::ast::FieldDecl>>,
    pub extern_fns: Vec<crate::ast::ExternFnDecl>,
    pub fns: Vec<IrFn>,
    pub fn_sigs: HashMap<String, crate::sema::FnSig>,
    pub stats: OptStats,
    pub profile: BuildProfile,
    pub uses_ixsh: bool,
    pub embedded_ixsh: Vec<(String, String)>,
    pub ixcfg_schemas: Vec<crate::ixcfg::IxCfgSchema>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct IrFn {
    pub name: String,
    pub params: Vec<(String, Type, bool)>,
    pub ret_ty: Type,
    pub body: Vec<IrStmt>,
    pub abi: Abi,
    pub is_pub: bool,
    pub is_method_of: Option<String>,
    /// Source file this function came from (`.ix` / `<stdlib>/…`); used by the
    /// incremental object cache to map functions to compilation units.
    pub origin: Option<String>,
}

#[derive(Clone, Debug)]
pub enum IrStmt {
    Let {
        name: String,
        is_mut: bool,
        ty: Type,
        init: IrExpr,
    },
    ArenaDecl {
        name: String,
        capacity: IrExpr,
    },
    Assign {
        target: IrExpr,
        op: AssignOp,
        value: IrExpr,
    },
    Expr(IrExpr),
    If {
        cond: IrExpr,
        then_body: Vec<IrStmt>,
        else_body: Vec<IrStmt>,
    },
    While {
        cond: IrExpr,
        body: Vec<IrStmt>,
    },
    ForRange {
        var: String,
        start: IrExpr,
        end: IrExpr,
        body: Vec<IrStmt>,
    },
    SimdEach {
        parallel: bool,
        var: String,
        table: String,
        soa_type: String,
        body: Vec<IrStmt>,
        plan: SimdPlan,
    },
    Match {
        expr: IrExpr,
        arms: Vec<IrMatchArm>,
    },
    Return(Option<IrExpr>),
    Break,
    Continue,
}

#[derive(Clone, Debug)]
pub struct IrMatchArm {
    pub pattern: MatchPattern,
    pub body: Vec<IrStmt>,
}

#[derive(Clone, Debug)]
pub struct IrExpr {
    pub kind: IrExprKind,
    pub ty: Type,
}

#[derive(Clone, Debug)]
pub enum IrExprKind {
    IntLit(i128),
    FloatLit(f64),
    BoolLit(bool),
    StrLit(String),
    Null,
    Ident(String),
    Binary {
        op: BinOp,
        left: Box<IrExpr>,
        right: Box<IrExpr>,
    },
    Fma {
        // a * b + c (neg_ab: -(a*b)+c, neg_c: a*b - c)
        a: Box<IrExpr>,
        b: Box<IrExpr>,
        c: Box<IrExpr>,
        neg_ab: bool,
        neg_c: bool,
    },
    Unary {
        op: UnaryOp,
        expr: Box<IrExpr>,
    },
    Cast {
        expr: Box<IrExpr>,
        ty: Type,
    },
    Call {
        callee: String,
        args: Vec<IrExpr>,
        is_builtin: bool,
    },
    FieldAccess {
        object: Box<IrExpr>,
        field: String,
        is_soa_field: bool,
    },
    Index {
        object: Box<IrExpr>,
        index: Box<IrExpr>,
    },
    StructInit {
        name: String,
        fields: Vec<(String, IrExpr)>,
    },
    SoaNew {
        table: String,
        count: Box<IrExpr>,
    },
    SoaLen {
        table: Box<IrExpr>,
    },
    SoaFree {
        table: Box<IrExpr>,
    },
    ArenaAlloc {
        arena: String,
        ty: Type,
        count: Box<IrExpr>,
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
    ArrayLit(Vec<IrExpr>),
    FnRef(String),
}

#[allow(dead_code)]
pub fn build_and_optimize(prog: &CheckedProgram) -> IrProgram {
    build_and_optimize_with_profile(prog, BuildProfile::default())
}

pub fn build_and_optimize_with_profile(prog: &CheckedProgram, profile: BuildProfile) -> IrProgram {
    let mut stats = OptStats::default();
    let mut const_ints: HashMap<String, i128> = HashMap::new();
    let mut const_floats: HashMap<String, f64> = HashMap::new();
    let mut const_bools: HashMap<String, bool> = HashMap::new();

    for c in &prog.consts {
        let mut e = lower_expr(&c.value);
        e = opt_expr(e, &const_ints, &const_floats, &const_bools, &mut stats);
        match e.kind {
            IrExprKind::IntLit(v) => {
                const_ints.insert(c.name.clone(), v);
            }
            IrExprKind::FloatLit(v) => {
                const_floats.insert(c.name.clone(), v);
            }
            IrExprKind::BoolLit(b) => {
                const_bools.insert(c.name.clone(), b);
            }
            _ => {}
        }
    }

    let mut ir_fns = Vec::with_capacity(prog.fns.len());
    for f in &prog.fns {
        ir_fns.push(lower_and_opt_fn(
            f,
            &prog.soa_map,
            &const_ints,
            &const_floats,
            &const_bools,
            &mut stats,
        ));
    }

    let uses_ixsh = ir_fns.iter().any(|f| f.body.iter().any(stmt_uses_ixsh));
    IrProgram {
        consts: prog.consts.clone(),
        structs: prog.structs.clone(),
        soas: prog.soas.clone(),
        struct_map: prog.struct_map.clone(),
        soa_map: prog.soa_map.clone(),
        extern_fns: prog.extern_fns.clone(),
        fns: ir_fns,
        fn_sigs: prog.fn_sigs.clone(),
        stats,
        profile,
        uses_ixsh,
        embedded_ixsh: Vec::new(),
        ixcfg_schemas: Vec::new(),
    }
}

fn expr_uses_ixsh(e: &IrExpr) -> bool {
    match &e.kind {
        IrExprKind::Call { callee, args, .. } => {
            callee.starts_with("ixsh_") || args.iter().any(expr_uses_ixsh)
        }
        IrExprKind::Binary { left, right, .. } => expr_uses_ixsh(left) || expr_uses_ixsh(right),
        IrExprKind::Fma { a, b, c, .. } => {
            expr_uses_ixsh(a) || expr_uses_ixsh(b) || expr_uses_ixsh(c)
        }
        IrExprKind::Unary { expr, .. }
        | IrExprKind::Cast { expr, .. }
        | IrExprKind::FieldAccess { object: expr, .. }
        | IrExprKind::SoaLen { table: expr }
        | IrExprKind::SoaFree { table: expr } => expr_uses_ixsh(expr),
        IrExprKind::Index { object, index } => expr_uses_ixsh(object) || expr_uses_ixsh(index),
        IrExprKind::StructInit { fields, .. } => fields.iter().any(|(_, v)| expr_uses_ixsh(v)),
        IrExprKind::SoaNew { count, .. } | IrExprKind::ArenaAlloc { count, .. } => {
            expr_uses_ixsh(count)
        }
        _ => false,
    }
}

fn stmt_uses_ixsh(st: &IrStmt) -> bool {
    match st {
        IrStmt::Let { init, .. } => expr_uses_ixsh(init),
        IrStmt::ArenaDecl { capacity, .. } => expr_uses_ixsh(capacity),
        IrStmt::Assign { target, value, .. } => expr_uses_ixsh(target) || expr_uses_ixsh(value),
        IrStmt::Expr(e) => expr_uses_ixsh(e),
        IrStmt::If {
            cond,
            then_body,
            else_body,
        } => {
            expr_uses_ixsh(cond)
                || then_body.iter().any(stmt_uses_ixsh)
                || else_body.iter().any(stmt_uses_ixsh)
        }
        IrStmt::While { cond, body } => expr_uses_ixsh(cond) || body.iter().any(stmt_uses_ixsh),
        IrStmt::ForRange {
            start, end, body, ..
        } => expr_uses_ixsh(start) || expr_uses_ixsh(end) || body.iter().any(stmt_uses_ixsh),
        IrStmt::SimdEach { body, .. } => body.iter().any(stmt_uses_ixsh),
        IrStmt::Match { expr, arms } => {
            expr_uses_ixsh(expr) || arms.iter().any(|a| a.body.iter().any(stmt_uses_ixsh))
        }
        IrStmt::Return(value) => value.as_ref().map(expr_uses_ixsh).unwrap_or(false),
        IrStmt::Break | IrStmt::Continue => false,
    }
}

fn lower_and_opt_fn(
    f: &CheckedFn,
    soa_map: &HashMap<String, Vec<crate::ast::FieldDecl>>,
    ci: &HashMap<String, i128>,
    cf: &HashMap<String, f64>,
    cb: &HashMap<String, bool>,
    stats: &mut OptStats,
) -> IrFn {
    let mut body: Vec<IrStmt> = f.body.iter().map(lower_stmt).collect();
    // Run 2 optimization passes for cascading folds + DCE.
    for _ in 0..2 {
        body = opt_block(body, ci, cf, cb, stats);
        body = eliminate_dead_lets(body, stats);
    }
    // Analyze SIMD vectorization plans on final optimized IR.
    let mut var_types = HashMap::new();
    for (pname, pty, _) in &f.params {
        var_types.insert(pname.clone(), pty.clone());
    }
    analyze_block_simd(&mut body, &mut var_types, soa_map, stats);

    IrFn {
        name: f.name.clone(),
        params: f.params.clone(),
        ret_ty: f.ret_ty.clone(),
        body,
        abi: f.abi,
        is_pub: f.is_pub,
        is_method_of: f.is_method_of.clone(),
        origin: Some(f.span.file.clone()),
    }
}

fn lower_stmt(s: &TStmt) -> IrStmt {
    match s {
        TStmt::Let {
            name,
            is_mut,
            ty,
            init,
            ..
        } => IrStmt::Let {
            name: name.clone(),
            is_mut: *is_mut,
            ty: ty.clone(),
            init: lower_expr(init),
        },
        TStmt::ArenaDecl { name, capacity, .. } => IrStmt::ArenaDecl {
            name: name.clone(),
            capacity: lower_expr(capacity),
        },
        TStmt::Assign {
            target, op, value, ..
        } => IrStmt::Assign {
            target: lower_expr(target),
            op: op.clone(),
            value: lower_expr(value),
        },
        TStmt::Expr(e) => IrStmt::Expr(lower_expr(e)),
        TStmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => IrStmt::If {
            cond: lower_expr(cond),
            then_body: then_body.iter().map(lower_stmt).collect(),
            else_body: else_body.iter().map(lower_stmt).collect(),
        },
        TStmt::While { cond, body, .. } => IrStmt::While {
            cond: lower_expr(cond),
            body: body.iter().map(lower_stmt).collect(),
        },
        TStmt::ForRange {
            var,
            start,
            end,
            body,
            ..
        } => IrStmt::ForRange {
            var: var.clone(),
            start: lower_expr(start),
            end: lower_expr(end),
            body: body.iter().map(lower_stmt).collect(),
        },
        TStmt::SimdEach {
            parallel,
            var,
            table,
            soa_type,
            body,
            ..
        } => IrStmt::SimdEach {
            parallel: *parallel,
            var: var.clone(),
            table: table.clone(),
            soa_type: soa_type.clone(),
            body: body.iter().map(lower_stmt).collect(),
            plan: SimdPlan {
                eligible: false,
                lanes: 1,
                reason: "pending analysis".into(),
                read_fields: Vec::new(),
                write_fields: Vec::new(),
                reductions: Vec::new(),
            },
        },
        TStmt::Match { expr, arms, .. } => IrStmt::Match {
            expr: lower_expr(expr),
            arms: arms
                .iter()
                .map(|a: &TMatchArm| IrMatchArm {
                    pattern: a.pattern.clone(),
                    body: a.body.iter().map(lower_stmt).collect(),
                })
                .collect(),
        },
        TStmt::Return { value, .. } => IrStmt::Return(value.as_ref().map(lower_expr)),
        TStmt::Break(_) => IrStmt::Break,
        TStmt::Continue(_) => IrStmt::Continue,
    }
}

fn lower_expr(e: &TExpr) -> IrExpr {
    let kind = match &e.kind {
        TExprKind::IntLit(v) => IrExprKind::IntLit(*v),
        TExprKind::FloatLit(v) => IrExprKind::FloatLit(*v),
        TExprKind::BoolLit(b) => IrExprKind::BoolLit(*b),
        TExprKind::StrLit(s) => IrExprKind::StrLit(s.clone()),
        TExprKind::Null => IrExprKind::Null,
        TExprKind::Ident(n) => IrExprKind::Ident(n.clone()),
        TExprKind::Binary { op, left, right } => IrExprKind::Binary {
            op: *op,
            left: Box::new(lower_expr(left)),
            right: Box::new(lower_expr(right)),
        },
        TExprKind::Unary { op, expr } => IrExprKind::Unary {
            op: *op,
            expr: Box::new(lower_expr(expr)),
        },
        TExprKind::Cast { expr, ty } => IrExprKind::Cast {
            expr: Box::new(lower_expr(expr)),
            ty: ty.clone(),
        },
        TExprKind::Call {
            callee,
            args,
            is_builtin,
        } => IrExprKind::Call {
            callee: callee.clone(),
            args: args.iter().map(lower_expr).collect(),
            is_builtin: *is_builtin,
        },
        TExprKind::FieldAccess {
            object,
            field,
            is_soa_field,
        } => IrExprKind::FieldAccess {
            object: Box::new(lower_expr(object)),
            field: field.clone(),
            is_soa_field: *is_soa_field,
        },
        TExprKind::Index { object, index } => IrExprKind::Index {
            object: Box::new(lower_expr(object)),
            index: Box::new(lower_expr(index)),
        },
        TExprKind::StructInit { name, fields } => IrExprKind::StructInit {
            name: name.clone(),
            fields: fields.iter().map(|(n, fe)| (n.clone(), lower_expr(fe))).collect(),
        },
        TExprKind::SoaNew { table, count } => IrExprKind::SoaNew {
            table: table.clone(),
            count: Box::new(lower_expr(count)),
        },
        TExprKind::SoaLen { table } => IrExprKind::SoaLen {
            table: Box::new(lower_expr(table)),
        },
        TExprKind::SoaFree { table } => IrExprKind::SoaFree {
            table: Box::new(lower_expr(table)),
        },
        TExprKind::ArenaAlloc { arena, ty, count } => IrExprKind::ArenaAlloc {
            arena: arena.clone(),
            ty: ty.clone(),
            count: Box::new(lower_expr(count)),
        },
        TExprKind::ArenaReset { arena } => IrExprKind::ArenaReset {
            arena: arena.clone(),
        },
        TExprKind::ArenaUsed { arena } => IrExprKind::ArenaUsed {
            arena: arena.clone(),
        },
        TExprKind::ArenaCap { arena } => IrExprKind::ArenaCap {
            arena: arena.clone(),
        },
        TExprKind::ArrayLit(es) => IrExprKind::ArrayLit(es.iter().map(lower_expr).collect()),
        TExprKind::FnRef(n) => IrExprKind::FnRef(n.clone()),
    };
    IrExpr {
        kind,
        ty: e.ty.clone(),
    }
}

fn opt_block(
    stmts: Vec<IrStmt>,
    ci: &HashMap<String, i128>,
    cf: &HashMap<String, f64>,
    cb: &HashMap<String, bool>,
    stats: &mut OptStats,
) -> Vec<IrStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    let mut terminated = false;

    for s in stmts {
        if terminated {
            stats.dce_stmts += 1;
            continue;
        }
        match s {
            IrStmt::Let {
                name,
                is_mut,
                ty,
                init,
            } => {
                let init = opt_expr(init, ci, cf, cb, stats);
                out.push(IrStmt::Let {
                    name,
                    is_mut,
                    ty,
                    init,
                });
            }
            IrStmt::ArenaDecl { name, capacity } => {
                out.push(IrStmt::ArenaDecl {
                    name,
                    capacity: opt_expr(capacity, ci, cf, cb, stats),
                });
            }
            IrStmt::Assign { target, op, value } => {
                let target = opt_expr(target, ci, cf, cb, stats);
                let value = opt_expr(value, ci, cf, cb, stats);
                // Convert `x += a * b` into `x = fma(a, b, x)` inside SIMD/float hot paths later in codegen.
                out.push(IrStmt::Assign { target, op, value });
            }
            IrStmt::Expr(e) => {
                let e = opt_expr(e, ci, cf, cb, stats);
                if has_side_effects(&e) {
                    out.push(IrStmt::Expr(e));
                } else {
                    stats.dce_stmts += 1;
                }
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond = opt_expr(cond, ci, cf, cb, stats);
                match cond.kind {
                    IrExprKind::BoolLit(true) => {
                        stats.dce_stmts += else_body.len() + 1;
                        let tb = opt_block(then_body, ci, cf, cb, stats);
                        out.extend(tb);
                    }
                    IrExprKind::BoolLit(false) => {
                        stats.dce_stmts += then_body.len() + 1;
                        let eb = opt_block(else_body, ci, cf, cb, stats);
                        out.extend(eb);
                    }
                    _ => {
                        let tb = opt_block(then_body, ci, cf, cb, stats);
                        let eb = opt_block(else_body, ci, cf, cb, stats);
                        if tb.is_empty() && eb.is_empty() && !has_side_effects(&cond) {
                            stats.dce_stmts += 1;
                        } else {
                            out.push(IrStmt::If {
                                cond,
                                then_body: tb,
                                else_body: eb,
                            });
                        }
                    }
                }
            }
            IrStmt::While { cond, body } => {
                let cond = opt_expr(cond, ci, cf, cb, stats);
                if matches!(cond.kind, IrExprKind::BoolLit(false)) {
                    stats.dce_stmts += body.len() + 1;
                } else {
                    out.push(IrStmt::While {
                        cond,
                        body: opt_block(body, ci, cf, cb, stats),
                    });
                }
            }
            IrStmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let start = opt_expr(start, ci, cf, cb, stats);
                let end = opt_expr(end, ci, cf, cb, stats);
                if let (IrExprKind::IntLit(a), IrExprKind::IntLit(b)) = (&start.kind, &end.kind) {
                    if a >= b {
                        stats.dce_stmts += body.len() + 1;
                        continue;
                    }
                }
                out.push(IrStmt::ForRange {
                    var,
                    start,
                    end,
                    body: opt_block(body, ci, cf, cb, stats),
                });
            }
            IrStmt::SimdEach {
                parallel,
                var,
                table,
                soa_type,
                body,
                plan,
            } => {
                out.push(IrStmt::SimdEach {
                    parallel,
                    var,
                    table,
                    soa_type,
                    body: opt_block(body, ci, cf, cb, stats),
                    plan,
                });
            }
            IrStmt::Match { expr, arms } => {
                let expr = opt_expr(expr, ci, cf, cb, stats);
                let arms = arms
                    .into_iter()
                    .map(|a| IrMatchArm {
                        pattern: a.pattern,
                        body: opt_block(a.body, ci, cf, cb, stats),
                    })
                    .collect();
                out.push(IrStmt::Match { expr, arms });
            }
            IrStmt::Return(v) => {
                out.push(IrStmt::Return(v.map(|e| opt_expr(e, ci, cf, cb, stats))));
                terminated = true;
            }
            IrStmt::Break => {
                out.push(IrStmt::Break);
                terminated = true;
            }
            IrStmt::Continue => {
                out.push(IrStmt::Continue);
                terminated = true;
            }
        }
    }
    out
}

fn opt_expr(
    e: IrExpr,
    ci: &HashMap<String, i128>,
    cf: &HashMap<String, f64>,
    cb: &HashMap<String, bool>,
    stats: &mut OptStats,
) -> IrExpr {
    let ty = e.ty;
    match e.kind {
        IrExprKind::Ident(ref name) => {
            if let Some(&v) = ci.get(name) {
                if ty.is_int() {
                    stats.const_folds += 1;
                    return IrExpr {
                        kind: IrExprKind::IntLit(v),
                        ty,
                    };
                }
            }
            if let Some(&v) = cf.get(name) {
                if ty.is_float() {
                    stats.const_folds += 1;
                    return IrExpr {
                        kind: IrExprKind::FloatLit(v),
                        ty,
                    };
                }
            }
            if let Some(&b) = cb.get(name) {
                if ty == Type::Bool {
                    stats.const_folds += 1;
                    return IrExpr {
                        kind: IrExprKind::BoolLit(b),
                        ty,
                    };
                }
            }
            IrExpr { kind: e.kind, ty }
        }
        IrExprKind::Unary { op, expr } => {
            let inner = opt_expr(*expr, ci, cf, cb, stats);
            match (op, &inner.kind) {
                (UnaryOp::Neg, IrExprKind::IntLit(v)) => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::IntLit(-v),
                        ty,
                    }
                }
                (UnaryOp::Neg, IrExprKind::FloatLit(v)) => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::FloatLit(-v),
                        ty,
                    }
                }
                (UnaryOp::Not, IrExprKind::BoolLit(b)) => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::BoolLit(!b),
                        ty,
                    }
                }
                (UnaryOp::Neg, IrExprKind::Unary { op: UnaryOp::Neg, expr: inner2 }) => {
                    stats.alg_simpls += 1;
                    (**inner2).clone()
                }
                _ => IrExpr {
                    kind: IrExprKind::Unary {
                        op,
                        expr: Box::new(inner),
                    },
                    ty,
                },
            }
        }
        IrExprKind::Cast { expr, ty: target_ty } => {
            let inner = opt_expr(*expr, ci, cf, cb, stats);
            if inner.ty == target_ty {
                stats.alg_simpls += 1;
                return inner;
            }
            match (&inner.kind, &target_ty) {
                (IrExprKind::IntLit(v), t) if t.is_float() => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::FloatLit(*v as f64),
                        ty: target_ty,
                    }
                }
                (IrExprKind::FloatLit(v), t) if t.is_int() => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::IntLit(*v as i128),
                        ty: target_ty,
                    }
                }
                (IrExprKind::IntLit(v), t) if t.is_int() => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::IntLit(*v),
                        ty: target_ty,
                    }
                }
                (IrExprKind::FloatLit(v), t) if t.is_float() => {
                    stats.const_folds += 1;
                    IrExpr {
                        kind: IrExprKind::FloatLit(*v),
                        ty: target_ty,
                    }
                }
                _ => IrExpr {
                    kind: IrExprKind::Cast {
                        expr: Box::new(inner),
                        ty: target_ty.clone(),
                    },
                    ty: target_ty,
                },
            }
        }
        IrExprKind::Binary { op, left, right } => {
            let l = opt_expr(*left, ci, cf, cb, stats);
            let r = opt_expr(*right, ci, cf, cb, stats);

            // Constant folding (int)
            if let (IrExprKind::IntLit(a), IrExprKind::IntLit(b)) = (&l.kind, &r.kind) {
                let folded = match op {
                    BinOp::Add => Some(IrExprKind::IntLit(a.wrapping_add(*b))),
                    BinOp::Sub => Some(IrExprKind::IntLit(a.wrapping_sub(*b))),
                    BinOp::Mul => Some(IrExprKind::IntLit(a.wrapping_mul(*b))),
                    BinOp::Div if *b != 0 => Some(IrExprKind::IntLit(a / b)),
                    BinOp::Mod if *b != 0 => Some(IrExprKind::IntLit(a % b)),
                    BinOp::BitAnd => Some(IrExprKind::IntLit(a & b)),
                    BinOp::BitOr => Some(IrExprKind::IntLit(a | b)),
                    BinOp::BitXor => Some(IrExprKind::IntLit(a ^ b)),
                    BinOp::Shl => Some(IrExprKind::IntLit(a << (*b & 63))),
                    BinOp::Shr => Some(IrExprKind::IntLit(a >> (*b & 63))),
                    BinOp::Eq => Some(IrExprKind::BoolLit(a == b)),
                    BinOp::Ne => Some(IrExprKind::BoolLit(a != b)),
                    BinOp::Lt => Some(IrExprKind::BoolLit(a < b)),
                    BinOp::Le => Some(IrExprKind::BoolLit(a <= b)),
                    BinOp::Gt => Some(IrExprKind::BoolLit(a > b)),
                    BinOp::Ge => Some(IrExprKind::BoolLit(a >= b)),
                    _ => None,
                };
                if let Some(k) = folded {
                    stats.const_folds += 1;
                    return IrExpr { kind: k, ty };
                }
            }
            // Constant folding (float)
            if let (IrExprKind::FloatLit(a), IrExprKind::FloatLit(b)) = (&l.kind, &r.kind) {
                let folded = match op {
                    BinOp::Add => Some(IrExprKind::FloatLit(a + b)),
                    BinOp::Sub => Some(IrExprKind::FloatLit(a - b)),
                    BinOp::Mul => Some(IrExprKind::FloatLit(a * b)),
                    BinOp::Div if *b != 0.0 => Some(IrExprKind::FloatLit(a / b)),
                    BinOp::Eq => Some(IrExprKind::BoolLit(a == b)),
                    BinOp::Ne => Some(IrExprKind::BoolLit(a != b)),
                    BinOp::Lt => Some(IrExprKind::BoolLit(a < b)),
                    BinOp::Le => Some(IrExprKind::BoolLit(a <= b)),
                    BinOp::Gt => Some(IrExprKind::BoolLit(a > b)),
                    BinOp::Ge => Some(IrExprKind::BoolLit(a >= b)),
                    _ => None,
                };
                if let Some(k) = folded {
                    stats.const_folds += 1;
                    return IrExpr { kind: k, ty };
                }
            }
            // Constant folding (bool)
            if let (IrExprKind::BoolLit(a), IrExprKind::BoolLit(b)) = (&l.kind, &r.kind) {
                let folded = match op {
                    BinOp::And => Some(IrExprKind::BoolLit(*a && *b)),
                    BinOp::Or => Some(IrExprKind::BoolLit(*a || *b)),
                    BinOp::Eq => Some(IrExprKind::BoolLit(a == b)),
                    BinOp::Ne => Some(IrExprKind::BoolLit(a != b)),
                    _ => None,
                };
                if let Some(k) = folded {
                    stats.const_folds += 1;
                    return IrExpr { kind: k, ty };
                }
            }

            // Algebraic simplifications
            match (op, &l.kind, &r.kind) {
                (BinOp::Add, _, IrExprKind::IntLit(0)) | (BinOp::Sub, _, IrExprKind::IntLit(0)) => {
                    stats.alg_simpls += 1;
                    return l;
                }
                (BinOp::Add, IrExprKind::IntLit(0), _) => {
                    stats.alg_simpls += 1;
                    return r;
                }
                (BinOp::Add, _, IrExprKind::FloatLit(v)) | (BinOp::Sub, _, IrExprKind::FloatLit(v))
                    if *v == 0.0 =>
                {
                    stats.alg_simpls += 1;
                    return l;
                }
                (BinOp::Add, IrExprKind::FloatLit(v), _) if *v == 0.0 => {
                    stats.alg_simpls += 1;
                    return r;
                }
                (BinOp::Mul, _, IrExprKind::IntLit(1)) | (BinOp::Div, _, IrExprKind::IntLit(1)) => {
                    stats.alg_simpls += 1;
                    return l;
                }
                (BinOp::Mul, IrExprKind::IntLit(1), _) => {
                    stats.alg_simpls += 1;
                    return r;
                }
                (BinOp::Mul, _, IrExprKind::FloatLit(v)) | (BinOp::Div, _, IrExprKind::FloatLit(v))
                    if *v == 1.0 =>
                {
                    stats.alg_simpls += 1;
                    return l;
                }
                (BinOp::Mul, IrExprKind::FloatLit(v), _) if *v == 1.0 => {
                    stats.alg_simpls += 1;
                    return r;
                }
                (BinOp::Mul, _, IrExprKind::IntLit(0)) | (BinOp::Mul, IrExprKind::IntLit(0), _)
                    if !has_side_effects(&l) && !has_side_effects(&r) =>
                {
                    stats.alg_simpls += 1;
                    return IrExpr {
                        kind: IrExprKind::IntLit(0),
                        ty,
                    };
                }
                (BinOp::Mul, _, IrExprKind::FloatLit(v)) | (BinOp::Mul, IrExprKind::FloatLit(v), _)
                    if *v == 0.0 && !has_side_effects(&l) && !has_side_effects(&r) =>
                {
                    stats.alg_simpls += 1;
                    return IrExpr {
                        kind: IrExprKind::FloatLit(0.0),
                        ty,
                    };
                }
                _ => {}
            }

            // FMA fusion on f32/f64
            if ty.is_float() {
                if op == BinOp::Add {
                    if let IrExprKind::Binary {
                        op: BinOp::Mul,
                        left: a,
                        right: b,
                    } = l.kind
                    {
                        stats.fma_fusions += 1;
                        return IrExpr {
                            kind: IrExprKind::Fma {
                                a,
                                b,
                                c: Box::new(r),
                                neg_ab: false,
                                neg_c: false,
                            },
                            ty,
                        };
                    }
                    if let IrExprKind::Binary {
                        op: BinOp::Mul,
                        left: a,
                        right: b,
                    } = r.kind
                    {
                        stats.fma_fusions += 1;
                        return IrExpr {
                            kind: IrExprKind::Fma {
                                a,
                                b,
                                c: Box::new(l),
                                neg_ab: false,
                                neg_c: false,
                            },
                            ty,
                        };
                    }
                } else if op == BinOp::Sub {
                    if let IrExprKind::Binary {
                        op: BinOp::Mul,
                        left: a,
                        right: b,
                    } = l.kind
                    {
                        stats.fma_fusions += 1;
                        return IrExpr {
                            kind: IrExprKind::Fma {
                                a,
                                b,
                                c: Box::new(r),
                                neg_ab: false,
                                neg_c: true,
                            },
                            ty,
                        };
                    }
                    if let IrExprKind::Binary {
                        op: BinOp::Mul,
                        left: a,
                        right: b,
                    } = r.kind
                    {
                        stats.fma_fusions += 1;
                        return IrExpr {
                            kind: IrExprKind::Fma {
                                a,
                                b,
                                c: Box::new(l),
                                neg_ab: true,
                                neg_c: false,
                            },
                            ty,
                        };
                    }
                }
            }

            IrExpr {
                kind: IrExprKind::Binary {
                    op,
                    left: Box::new(l),
                    right: Box::new(r),
                },
                ty,
            }
        }
        IrExprKind::Fma {
            a,
            b,
            c,
            neg_ab,
            neg_c,
        } => IrExpr {
            kind: IrExprKind::Fma {
                a: Box::new(opt_expr(*a, ci, cf, cb, stats)),
                b: Box::new(opt_expr(*b, ci, cf, cb, stats)),
                c: Box::new(opt_expr(*c, ci, cf, cb, stats)),
                neg_ab,
                neg_c,
            },
            ty,
        },
        IrExprKind::Call {
            callee,
            args,
            is_builtin,
        } => IrExpr {
            kind: IrExprKind::Call {
                callee,
                args: args
                    .into_iter()
                    .map(|a| opt_expr(a, ci, cf, cb, stats))
                    .collect(),
                is_builtin,
            },
            ty,
        },
        IrExprKind::FieldAccess {
            object,
            field,
            is_soa_field,
        } => IrExpr {
            kind: IrExprKind::FieldAccess {
                object: Box::new(opt_expr(*object, ci, cf, cb, stats)),
                field,
                is_soa_field,
            },
            ty,
        },
        IrExprKind::Index { object, index } => IrExpr {
            kind: IrExprKind::Index {
                object: Box::new(opt_expr(*object, ci, cf, cb, stats)),
                index: Box::new(opt_expr(*index, ci, cf, cb, stats)),
            },
            ty,
        },
        IrExprKind::StructInit { name, fields } => IrExpr {
            kind: IrExprKind::StructInit {
                name,
                fields: fields
                    .into_iter()
                    .map(|(n, fe)| (n, opt_expr(fe, ci, cf, cb, stats)))
                    .collect(),
            },
            ty,
        },
        IrExprKind::SoaNew { table, count } => IrExpr {
            kind: IrExprKind::SoaNew {
                table,
                count: Box::new(opt_expr(*count, ci, cf, cb, stats)),
            },
            ty,
        },
        IrExprKind::SoaLen { table } => IrExpr {
            kind: IrExprKind::SoaLen {
                table: Box::new(opt_expr(*table, ci, cf, cb, stats)),
            },
            ty,
        },
        IrExprKind::SoaFree { table } => IrExpr {
            kind: IrExprKind::SoaFree {
                table: Box::new(opt_expr(*table, ci, cf, cb, stats)),
            },
            ty,
        },
        IrExprKind::ArenaAlloc {
            arena,
            ty: ety,
            count,
        } => IrExpr {
            kind: IrExprKind::ArenaAlloc {
                arena,
                ty: ety,
                count: Box::new(opt_expr(*count, ci, cf, cb, stats)),
            },
            ty,
        },
        IrExprKind::ArrayLit(es) => IrExpr {
            kind: IrExprKind::ArrayLit(
                es.into_iter()
                    .map(|x| opt_expr(x, ci, cf, cb, stats))
                    .collect(),
            ),
            ty,
        },
        other => IrExpr { kind: other, ty },
    }
}

fn has_side_effects(e: &IrExpr) -> bool {
    match &e.kind {
        IrExprKind::Call { callee, args, is_builtin } => {
            let pure_builtin = *is_builtin
                && matches!(
                    callee.as_str(),
                    "sin" | "cos" | "tan" | "sqrt" | "abs" | "floor" | "ceil" | "pow" | "min" | "max" | "clamp"
                );
            if !pure_builtin {
                return true;
            }
            args.iter().any(has_side_effects)
        }
        IrExprKind::SoaNew { .. }
        | IrExprKind::SoaFree { .. }
        | IrExprKind::ArenaAlloc { .. }
        | IrExprKind::ArenaReset { .. } => true,
        IrExprKind::Binary { left, right, .. } => has_side_effects(left) || has_side_effects(right),
        IrExprKind::Fma { a, b, c, .. } => {
            has_side_effects(a) || has_side_effects(b) || has_side_effects(c)
        }
        IrExprKind::Unary { expr, .. } | IrExprKind::Cast { expr, .. } => has_side_effects(expr),
        IrExprKind::FieldAccess { object, .. } => has_side_effects(object),
        IrExprKind::Index { object, index } => has_side_effects(object) || has_side_effects(index),
        IrExprKind::StructInit { fields, .. } => fields.iter().any(|(_, fe)| has_side_effects(fe)),
        IrExprKind::ArrayLit(es) => es.iter().any(has_side_effects),
        _ => false,
    }
}

fn collect_used_vars_block(stmts: &[IrStmt], used: &mut HashSet<String>) {
    for s in stmts {
        match s {
            IrStmt::Let { init, .. } => collect_used_vars_expr(init, used),
            IrStmt::ArenaDecl { capacity, .. } => collect_used_vars_expr(capacity, used),
            IrStmt::Assign { target, value, .. } => {
                // If assigning to `x` directly, keep `x` used only if compound op or not dead.
                if let IrExprKind::Ident(n) = &target.kind {
                    used.insert(n.clone());
                } else {
                    collect_used_vars_expr(target, used);
                }
                collect_used_vars_expr(value, used);
            }
            IrStmt::Expr(e) => collect_used_vars_expr(e, used),
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_used_vars_expr(cond, used);
                collect_used_vars_block(then_body, used);
                collect_used_vars_block(else_body, used);
            }
            IrStmt::While { cond, body } => {
                collect_used_vars_expr(cond, used);
                collect_used_vars_block(body, used);
            }
            IrStmt::ForRange {
                start, end, body, ..
            } => {
                collect_used_vars_expr(start, used);
                collect_used_vars_expr(end, used);
                collect_used_vars_block(body, used);
            }
            IrStmt::SimdEach { table, body, .. } => {
                used.insert(table.clone());
                collect_used_vars_block(body, used);
            }
            IrStmt::Match { expr, arms } => {
                collect_used_vars_expr(expr, used);
                for a in arms {
                    collect_used_vars_block(&a.body, used);
                }
            }
            IrStmt::Return(Some(e)) => collect_used_vars_expr(e, used),
            _ => {}
        }
    }
}

fn collect_used_vars_expr(e: &IrExpr, used: &mut HashSet<String>) {
    match &e.kind {
        IrExprKind::Ident(n) => {
            used.insert(n.clone());
        }
        IrExprKind::Binary { left, right, .. } => {
            collect_used_vars_expr(left, used);
            collect_used_vars_expr(right, used);
        }
        IrExprKind::Fma { a, b, c, .. } => {
            collect_used_vars_expr(a, used);
            collect_used_vars_expr(b, used);
            collect_used_vars_expr(c, used);
        }
        IrExprKind::Unary { expr, .. } | IrExprKind::Cast { expr, .. } => {
            collect_used_vars_expr(expr, used);
        }
        IrExprKind::Call { args, .. } => {
            for a in args {
                collect_used_vars_expr(a, used);
            }
        }
        IrExprKind::FieldAccess { object, .. } => collect_used_vars_expr(object, used),
        IrExprKind::Index { object, index } => {
            collect_used_vars_expr(object, used);
            collect_used_vars_expr(index, used);
        }
        IrExprKind::StructInit { fields, .. } => {
            for (_, fe) in fields {
                collect_used_vars_expr(fe, used);
            }
        }
        IrExprKind::SoaNew { count, .. } => collect_used_vars_expr(count, used),
        IrExprKind::SoaLen { table } | IrExprKind::SoaFree { table } => {
            collect_used_vars_expr(table, used);
        }
        IrExprKind::ArenaAlloc { arena, count, .. } => {
            used.insert(arena.clone());
            collect_used_vars_expr(count, used);
        }
        IrExprKind::ArenaReset { arena }
        | IrExprKind::ArenaUsed { arena }
        | IrExprKind::ArenaCap { arena } => {
            used.insert(arena.clone());
        }
        IrExprKind::ArrayLit(es) => {
            for x in es {
                collect_used_vars_expr(x, used);
            }
        }
        _ => {}
    }
}

fn eliminate_dead_lets(stmts: Vec<IrStmt>, stats: &mut OptStats) -> Vec<IrStmt> {
    let mut used = HashSet::new();
    collect_used_vars_block(&stmts, &mut used);
    // Keep any variable whose name appears in an `Assign` only if it's NOT just a pure dead `let`.
    let mut out = Vec::with_capacity(stmts.len());
    for s in stmts {
        match s {
            IrStmt::Let {
                name,
                is_mut,
                ty,
                init,
            } => {
                // Keep arenas, SoA tables, and side-effectful initializers unconditionally.
                let must_keep = matches!(ty, Type::Arena | Type::Soa(_))
                    || has_side_effects(&init)
                    || used.contains(&name);
                if !must_keep {
                    stats.dce_vars += 1;
                    continue;
                }
                out.push(IrStmt::Let {
                    name,
                    is_mut,
                    ty,
                    init,
                });
            }
            other => out.push(other),
        }
    }
    out
}

fn analyze_block_simd(
    stmts: &mut [IrStmt],
    var_types: &mut HashMap<String, Type>,
    soa_map: &HashMap<String, Vec<crate::ast::FieldDecl>>,
    stats: &mut OptStats,
) {
    for s in stmts.iter_mut() {
        match s {
            IrStmt::Let { name, ty, .. } => {
                var_types.insert(name.clone(), ty.clone());
            }
            IrStmt::ArenaDecl { name, .. } => {
                var_types.insert(name.clone(), Type::Arena);
            }
            IrStmt::If {
                then_body,
                else_body,
                ..
            } => {
                let mut vt1 = var_types.clone();
                let mut vt2 = var_types.clone();
                analyze_block_simd(then_body, &mut vt1, soa_map, stats);
                analyze_block_simd(else_body, &mut vt2, soa_map, stats);
            }
            IrStmt::While { body, .. } | IrStmt::ForRange { body, .. } => {
                let mut vt = var_types.clone();
                analyze_block_simd(body, &mut vt, soa_map, stats);
            }
            IrStmt::Match { arms, .. } => {
                for a in arms {
                    let mut vt = var_types.clone();
                    analyze_block_simd(&mut a.body, &mut vt, soa_map, stats);
                }
            }
            IrStmt::SimdEach {
                parallel,
                var,
                soa_type,
                body,
                plan,
                ..
            } => {
                let fields = soa_map.get(soa_type);
                let mut reads = Vec::new();
                let mut writes = Vec::new();
                let mut reductions = Vec::new();
                let mut locals = HashSet::new();
                let mut ok = true;
                let mut reason = String::from("AVX2/FMA 8x f32 vectorized");

                if let Some(flds) = fields {
                    for f in flds {
                        if f.ty != Type::F32 {
                            // Still allow if field is not touched; checked below.
                        }
                    }
                    check_simd_block(
                        body,
                        var,
                        flds,
                        var_types,
                        &mut locals,
                        &mut reads,
                        &mut writes,
                        &mut reductions,
                        &mut ok,
                        &mut reason,
                    );
                } else {
                    ok = false;
                    reason = "unknown SoA schema".into();
                }

                if ok {
                    stats.simd_kernels += 1;
                    if *parallel {
                        stats.parallel_kernels += 1;
                    }
                    stats.simd_reductions += reductions.len();
                    *plan = SimdPlan {
                        eligible: true,
                        lanes: 8,
                        reason,
                        read_fields: reads,
                        write_fields: writes,
                        reductions,
                    };
                } else {
                    if *parallel {
                        stats.parallel_kernels += 1;
                    }
                    *plan = SimdPlan {
                        eligible: false,
                        lanes: 1,
                        reason,
                        read_fields: reads,
                        write_fields: writes,
                        reductions: Vec::new(),
                    };
                }
            }
            _ => {}
        }
    }
}

fn push_unique(v: &mut Vec<String>, item: String) {
    if !v.contains(&item) {
        v.push(item);
    }
}

#[allow(clippy::too_many_arguments)]
fn check_simd_block(
    stmts: &[IrStmt],
    row_var: &str,
    fields: &[crate::ast::FieldDecl],
    outer_vars: &HashMap<String, Type>,
    locals: &mut HashSet<String>,
    reads: &mut Vec<String>,
    writes: &mut Vec<String>,
    reductions: &mut Vec<String>,
    ok: &mut bool,
    reason: &mut String,
) {
    for s in stmts {
        if !*ok {
            return;
        }
        match s {
            IrStmt::Let { name, ty, init, .. } => {
                if *ty != Type::F32 && *ty != Type::Bool {
                    *ok = false;
                    *reason = format!("local `{name}` has non-AVX2-f32 type `{}`", ty.display_name());
                    return;
                }
                check_simd_expr(init, row_var, fields, outer_vars, locals, reads, ok, reason);
                locals.insert(name.clone());
            }
            IrStmt::Assign { target, op, value } => {
                check_simd_expr(value, row_var, fields, outer_vars, locals, reads, ok, reason);
                match &target.kind {
                    IrExprKind::FieldAccess {
                        object,
                        field,
                        is_soa_field: true,
                    } if matches!(&object.kind, IrExprKind::Ident(n) if n == row_var) => {
                        let fty = fields.iter().find(|f| f.name == *field).map(|f| &f.ty);
                        if fty != Some(&Type::F32) {
                            *ok = false;
                            *reason = format!("field `{field}` is not f32");
                            return;
                        }
                        if !matches!(op, AssignOp::Eq) {
                            push_unique(reads, field.clone());
                        }
                        push_unique(writes, field.clone());
                    }
                    IrExprKind::Ident(vname) => {
                        if locals.contains(vname) {
                            // Local SIMD register update.
                        } else if matches!(outer_vars.get(vname), Some(Type::F32))
                            && matches!(op, AssignOp::PlusEq | AssignOp::MinusEq)
                        {
                            push_unique(reductions, vname.clone());
                        } else {
                            *ok = false;
                            *reason = format!("unsupported write to outer variable `{vname}`");
                            return;
                        }
                    }
                    _ => {
                        *ok = false;
                        *reason = "unsupported assignment target inside `simd each`".into();
                        return;
                    }
                }
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                check_simd_expr(cond, row_var, fields, outer_vars, locals, reads, ok, reason);
                check_simd_block(
                    then_body, row_var, fields, outer_vars, locals, reads, writes, reductions, ok, reason,
                );
                check_simd_block(
                    else_body, row_var, fields, outer_vars, locals, reads, writes, reductions, ok, reason,
                );
            }
            _ => {
                *ok = false;
                *reason = "control flow/call not vectorizable via 256-bit mask".into();
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_simd_expr(
    e: &IrExpr,
    row_var: &str,
    fields: &[crate::ast::FieldDecl],
    outer_vars: &HashMap<String, Type>,
    locals: &HashSet<String>,
    reads: &mut Vec<String>,
    ok: &mut bool,
    reason: &mut String,
) {
    if !*ok {
        return;
    }
    match &e.kind {
        IrExprKind::FloatLit(_) | IrExprKind::BoolLit(_) => {}
        IrExprKind::Ident(n) => {
            if locals.contains(n) {
                return;
            }
            if matches!(outer_vars.get(n), Some(Type::F32) | Some(Type::Bool)) {
                return;
            }
            *ok = false;
            *reason = format!("outer variable `{n}` is not f32/bool");
        }
        IrExprKind::FieldAccess {
            object,
            field,
            is_soa_field: true,
        } if matches!(&object.kind, IrExprKind::Ident(n) if n == row_var) => {
            let fty = fields.iter().find(|f| f.name == *field).map(|f| &f.ty);
            if fty != Some(&Type::F32) {
                *ok = false;
                *reason = format!("SoA field `{field}` is not f32");
                return;
            }
            push_unique(reads, field.clone());
        }
        IrExprKind::Binary { op, left, right } => {
            if matches!(op, BinOp::Mod | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr) {
                *ok = false;
                *reason = format!("operator `{op:?}` not supported in AVX2 float kernel");
                return;
            }
            check_simd_expr(left, row_var, fields, outer_vars, locals, reads, ok, reason);
            check_simd_expr(right, row_var, fields, outer_vars, locals, reads, ok, reason);
        }
        IrExprKind::Fma { a, b, c, .. } => {
            check_simd_expr(a, row_var, fields, outer_vars, locals, reads, ok, reason);
            check_simd_expr(b, row_var, fields, outer_vars, locals, reads, ok, reason);
            check_simd_expr(c, row_var, fields, outer_vars, locals, reads, ok, reason);
        }
        IrExprKind::Unary { op: UnaryOp::Neg | UnaryOp::Not, expr } => {
            check_simd_expr(expr, row_var, fields, outer_vars, locals, reads, ok, reason);
        }
        IrExprKind::Call { callee, args, is_builtin: true }
            if matches!(callee.as_str(), "sqrt" | "abs" | "min" | "max" | "clamp" | "floor" | "ceil") =>
        {
            for a in args {
                check_simd_expr(a, row_var, fields, outer_vars, locals, reads, ok, reason);
            }
        }
        _ => {
            *ok = false;
            *reason = "expression contains non-vectorizable operation".into();
        }
    }
}

pub fn format_ir(prog: &IrProgram) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "; === IX-Lang Optimized IR ===");
    let _ = writeln!(
        s,
        "; OptStats: const_folds={}, alg_simpls={}, fma_fusions={}, dce_stmts={}, dce_vars={}, simd_kernels={}, parallel_kernels={}, simd_reductions={}",
        prog.stats.const_folds,
        prog.stats.alg_simpls,
        prog.stats.fma_fusions,
        prog.stats.dce_stmts,
        prog.stats.dce_vars,
        prog.stats.simd_kernels,
        prog.stats.parallel_kernels,
        prog.stats.simd_reductions,
    );
    let _ = writeln!(s);

    for soa in &prog.soas {
        let _ = write!(s, "soa align(64) {} {{ ", soa.name);
        for (i, f) in soa.fields.iter().enumerate() {
            if i > 0 {
                let _ = write!(s, ", ");
            }
            let _ = write!(s, "{}: {}", f.name, f.ty.display_name());
        }
        let _ = writeln!(s, " }}");
    }
    for st in &prog.structs {
        let _ = write!(s, "struct {} {{ ", st.name);
        for (i, f) in st.fields.iter().enumerate() {
            if i > 0 {
                let _ = write!(s, ", ");
            }
            let _ = write!(s, "{}: {}", f.name, f.ty.display_name());
        }
        let _ = writeln!(s, " }}");
    }
    let _ = writeln!(s);

    for f in &prog.fns {
        let _ = write!(s, "fn {}(", f.name);
        for (i, (pn, pt, _)) in f.params.iter().enumerate() {
            if i > 0 {
                let _ = write!(s, ", ");
            }
            let _ = write!(s, "{pn}: {}", pt.display_name());
        }
        let _ = writeln!(s, ") -> {} {{", f.ret_ty.display_name());
        fmt_block(&mut s, &f.body, 2);
        let _ = writeln!(s, "}}\n");
    }
    s
}

fn fmt_block(out: &mut String, stmts: &[IrStmt], indent: usize) {
    let pad = " ".repeat(indent);
    for st in stmts {
        match st {
            IrStmt::Let { name, ty, init, .. } => {
                let _ = writeln!(out, "{pad}let {name}: {} = {};", ty.display_name(), fmt_expr(init));
            }
            IrStmt::ArenaDecl { name, capacity } => {
                let _ = writeln!(out, "{pad}arena {name} = {};", fmt_expr(capacity));
            }
            IrStmt::Assign { target, op, value } => {
                let ops = match op {
                    AssignOp::Eq => "=",
                    AssignOp::PlusEq => "+=",
                    AssignOp::MinusEq => "-=",
                    AssignOp::StarEq => "*=",
                    AssignOp::SlashEq => "/=",
                };
                let _ = writeln!(out, "{pad}{} {ops} {};", fmt_expr(target), fmt_expr(value));
            }
            IrStmt::Expr(e) => {
                let _ = writeln!(out, "{pad}{};", fmt_expr(e));
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let _ = writeln!(out, "{pad}if {} {{", fmt_expr(cond));
                fmt_block(out, then_body, indent + 2);
                if !else_body.is_empty() {
                    let _ = writeln!(out, "{pad}}} else {{");
                    fmt_block(out, else_body, indent + 2);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            IrStmt::While { cond, body } => {
                let _ = writeln!(out, "{pad}while {} {{", fmt_expr(cond));
                fmt_block(out, body, indent + 2);
                let _ = writeln!(out, "{pad}}}");
            }
            IrStmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let _ = writeln!(out, "{pad}for {var} in {}..{} {{", fmt_expr(start), fmt_expr(end));
                fmt_block(out, body, indent + 2);
                let _ = writeln!(out, "{pad}}}");
            }
            IrStmt::SimdEach {
                parallel,
                var,
                table,
                body,
                plan,
                ..
            } => {
                let kw = if *parallel { "parallel each" } else { "simd each" };
                let _ = writeln!(
                    out,
                    "{pad}; [SIMD plan: eligible={}, lanes={}, reads={:?}, writes={:?}, reductions={:?}, {}]",
                    plan.eligible, plan.lanes, plan.read_fields, plan.write_fields, plan.reductions, plan.reason
                );
                let _ = writeln!(out, "{pad}{kw} {var} in {table} {{");
                fmt_block(out, body, indent + 2);
                let _ = writeln!(out, "{pad}}}");
            }
            IrStmt::Match { expr, arms } => {
                let _ = writeln!(out, "{pad}match {} {{", fmt_expr(expr));
                for a in arms {
                    let _ = writeln!(out, "{pad}  {:?} => {{", a.pattern);
                    fmt_block(out, &a.body, indent + 4);
                    let _ = writeln!(out, "{pad}  }}");
                }
                let _ = writeln!(out, "{pad}}}");
            }
            IrStmt::Return(Some(e)) => {
                let _ = writeln!(out, "{pad}return {};", fmt_expr(e));
            }
            IrStmt::Return(None) => {
                let _ = writeln!(out, "{pad}return;");
            }
            IrStmt::Break => {
                let _ = writeln!(out, "{pad}break;");
            }
            IrStmt::Continue => {
                let _ = writeln!(out, "{pad}continue;");
            }
        }
    }
}

fn fmt_expr(e: &IrExpr) -> String {
    match &e.kind {
        IrExprKind::IntLit(v) => v.to_string(),
        IrExprKind::FloatLit(v) => format!("{v}"),
        IrExprKind::BoolLit(b) => b.to_string(),
        IrExprKind::StrLit(s) => format!("{s:?}"),
        IrExprKind::Null => "null".into(),
        IrExprKind::Ident(n) => n.clone(),
        IrExprKind::Binary { op, left, right } => {
            format!("({} {:?} {})", fmt_expr(left), op, fmt_expr(right))
        }
        IrExprKind::Fma {
            a,
            b,
            c,
            neg_ab,
            neg_c,
        } => {
            let tag = match (neg_ab, neg_c) {
                (false, false) => "fma",
                (false, true) => "fmsub",
                (true, false) => "fnmadd",
                (true, true) => "fnmsub",
            };
            format!("{tag}({}, {}, {})", fmt_expr(a), fmt_expr(b), fmt_expr(c))
        }
        IrExprKind::Unary { op, expr } => format!("({op:?} {})", fmt_expr(expr)),
        IrExprKind::Cast { expr, ty } => format!("({} as {})", fmt_expr(expr), ty.display_name()),
        IrExprKind::Call { callee, args, .. } => {
            let a: Vec<String> = args.iter().map(fmt_expr).collect();
            format!("{callee}({})", a.join(", "))
        }
        IrExprKind::FieldAccess { object, field, .. } => format!("{}.{field}", fmt_expr(object)),
        IrExprKind::Index { object, index } => format!("{}[{}]", fmt_expr(object), fmt_expr(index)),
        IrExprKind::StructInit { name, fields } => {
            let f: Vec<String> = fields.iter().map(|(n, fe)| format!("{n}: {}", fmt_expr(fe))).collect();
            format!("{name} {{ {} }}", f.join(", "))
        }
        IrExprKind::SoaNew { table, count } => format!("{table}::new({})", fmt_expr(count)),
        IrExprKind::SoaLen { table } => format!("{}.len()", fmt_expr(table)),
        IrExprKind::SoaFree { table } => format!("{}.free()", fmt_expr(table)),
        IrExprKind::ArenaAlloc { arena, ty, count } => {
            format!("{arena}.alloc<{}>({})", ty.display_name(), fmt_expr(count))
        }
        IrExprKind::ArenaReset { arena } => format!("{arena}.reset()"),
        IrExprKind::ArenaUsed { arena } => format!("{arena}.used()"),
        IrExprKind::ArenaCap { arena } => format!("{arena}.cap()"),
        IrExprKind::ArrayLit(es) => {
            let parts: Vec<String> = es.iter().map(fmt_expr).collect();
            format!("[{}]", parts.join(", "))
        }
        IrExprKind::FnRef(n) => format!("&{n}"),
    }
}
