use crate::lexer::Span;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    /// SSE 4-lane float vector (`__m128` / `__m128`).
    F32x4,
    /// AVX2 8-lane float vector (`__m256` / `__m256`).
    F32x8,
    /// Typed multi-producer/single-consumer channel (`chan<T>`).
    Chan(Box<Type>),
    /// Join handle returned by `spawn` (`JoinHandle<T>`).
    Handle(Box<Type>),
    Bool,
    Str,
    Void,
    Ptr(Box<Type>),
    Array(Box<Type>),
    Struct(String),
    Soa(String),
    Arena,
    Unknown,
}

impl Type {
    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Self::I8
                | Self::I16
                | Self::I32
                | Self::I64
                | Self::U8
                | Self::U16
                | Self::U32
                | Self::U64
        )
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    /// Hardware SIMD vector (4 or 8 f32 lanes).
    pub fn is_vector(&self) -> bool {
        matches!(self, Self::F32x4 | Self::F32x8)
    }

    pub fn lanes(&self) -> usize {
        match self {
            Self::F32x4 => 4,
            Self::F32x8 => 8,
            _ => 1,
        }
    }

    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::I8 => "i8".into(),
            Self::I16 => "i16".into(),
            Self::I32 => "i32".into(),
            Self::I64 => "i64".into(),
            Self::U8 => "u8".into(),
            Self::U16 => "u16".into(),
            Self::U32 => "u32".into(),
            Self::U64 => "u64".into(),
            Self::F32 => "f32".into(),
            Self::F64 => "f64".into(),
            Self::F32x4 => "f32x4".into(),
            Self::F32x8 => "f32x8".into(),
            Self::Chan(t) => format!("chan<{}>", t.display_name()),
            Self::Handle(t) => format!("JoinHandle<{}>", t.display_name()),
            Self::Bool => "bool".into(),
            Self::Str => "str".into(),
            Self::Void => "void".into(),
            Self::Ptr(t) => format!("*{}", t.display_name()),
            Self::Array(t) => format!("[{}]", t.display_name()),
            Self::Struct(n) | Self::Soa(n) => n.clone(),
            Self::Arena => "arena".into(),
            Self::Unknown => "<unknown>".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimdMode {
    Avx2,
    Native,
}

#[derive(Clone, Copy, Debug)]
pub struct BuildProfile {
    pub game_mode: bool,
    pub fast_math: bool,
    pub no_bounds_checks: bool,
    pub align64: bool,
    pub simd_mode: SimdMode,
}

impl Default for BuildProfile {
    fn default() -> Self {
        Self {
            game_mode: false,
            fast_math: false,
            no_bounds_checks: false,
            align64: false,
            simd_mode: SimdMode::Avx2,
        }
    }
}

impl BuildProfile {
    pub fn game() -> Self {
        Self {
            game_mode: true,
            fast_math: true,
            no_bounds_checks: true,
            align64: true,
            simd_mode: SimdMode::Avx2,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Import(String, Span),
    Config { name: String, path: String, span: Span },
    Const(ConstDecl),
    Struct(StructDecl),
    Impl(ImplBlock),
    Soa(SoaDecl),
    Fn(FnDecl),
    FnProto(FnProtoDecl),
    ExternFn(ExternFnDecl),
}

#[derive(Clone, Debug)]
pub struct FnProtoDecl {
    pub name: String,
    pub params: Vec<Param>,
    pub ret_ty: Type,
    pub abi: Abi,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: String,
    pub ty: Option<Type>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ImplBlock {
    pub target: String,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SoaDecl {
    pub name: String,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub is_mut: bool,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    Ix,
    C,
    System,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub name: String,
    pub params: Vec<Param>,
    pub ret_ty: Type,
    pub body: Vec<Stmt>,
    pub abi: Abi,
    pub is_pub: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ExternFnDecl {
    pub abi: Abi,
    pub name: String,
    pub params: Vec<Param>,
    pub ret_ty: Type,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum AssignOp {
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Let {
        name: String,
        is_mut: bool,
        ty: Option<Type>,
        init: Expr,
        span: Span,
    },
    ArenaDecl {
        name: String,
        capacity: Expr,
        span: Span,
    },
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
        span: Span,
    },
    Expr(Expr),
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
        span: Span,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    ForRange {
        var: String,
        start: Expr,
        end: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    SimdEach {
        parallel: bool,
        var: String,
        table: String,
        body: Vec<Stmt>,
        span: Span,
    },
    Match {
        expr: Expr,
        arms: Vec<MatchArm>,
        span: Span,
    },
    Return {
        value: Option<Expr>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
}

#[derive(Clone, Debug)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum MatchPattern {
    Int(i128),
    Bool(bool),
    Str(String),
    Wildcard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    Deref,
    AddrOf,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum ExprKind {
    IntLit(i128, Type),
    FloatLit(f64, Type),
    BoolLit(bool),
    StrLit(String),
    Null,
    Ident(String),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        ty: Type,
    },
    Call {
        callee: String,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
    },
    FieldAccess {
        object: Box<Expr>,
        field: String,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    StructInit {
        name: String,
        fields: Vec<(String, Expr)>,
    },
    SoaNew {
        table: String,
        count: Box<Expr>,
    },
    ArenaAlloc {
        arena: String,
        ty: Type,
        count: Box<Expr>,
    },
    ArrayLit(Vec<Expr>),
    /// Non-capturing closure `|i| { ... }`.  Lowered to a synthesized top-level
    /// function by sema, so it can be handed to `parallel_for` / `spawn`.
    Lambda {
        params: Vec<Param>,
        body: Vec<Stmt>,
        ret_ty: Option<Type>,
    },
}
