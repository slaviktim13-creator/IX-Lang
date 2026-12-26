// shader.rs — Cross-platform IX-Lang Shader Compiler (`.ixs` -> HLSL SM 5.0/6.0 & GLSL 450).
// Pure Rust, zero external dependencies.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

pub mod spirv;
pub use spirv::{disassemble as spirv_disassemble, emit_spirv};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderTarget {
    Hlsl,
    Glsl,
    /// Raw SPIR-V 1.0 binary (`.spv`).
    Spirv,
    /// Human-readable SPIR-V listing (`.spvasm`).
    SpirvAsm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderStage {
    Vertex,
    Pixel,
    Compute(u32, u32, u32),
}

// ─────────────────────────────── Lexer ───────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum TokKind {
    Ident(String),
    Int(i64),
    Float(String),
    At,
    Colon,
    Semi,
    Comma,
    Dot,
    Arrow,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Eq,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    AndAnd,
    OrOr,
    Bang,
    DotDot,
    Eof,
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    line: usize,
}

fn lex_ixs(src: &str) -> Result<Vec<Tok>, String> {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok {
                kind: TokKind::Ident(src[st..i].to_string()),
                line,
            });
            continue;
        }
        if c.is_ascii_digit() {
            let st = i;
            let mut is_float = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                is_float = true;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                is_float = true;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_end = i;
            if i < bytes.len() && (bytes[i] == b'f' || bytes[i] == b'u') {
                if bytes[i] == b'f' {
                    is_float = true;
                }
                i += 1;
            }
            let raw = &src[st..num_end];
            if is_float {
                out.push(Tok {
                    kind: TokKind::Float(raw.to_string()),
                    line,
                });
            } else {
                let v = raw
                    .parse::<i64>()
                    .map_err(|_| format!("line {line}: invalid integer literal `{raw}`"))?;
                out.push(Tok {
                    kind: TokKind::Int(v),
                    line,
                });
            }
            continue;
        }
        let two = if i + 1 < bytes.len() {
            Some([c, bytes[i + 1]])
        } else {
            None
        };
        let tk = match two {
            Some([b'-', b'>']) => { i += 2; TokKind::Arrow }
            Some([b'=', b'=']) => { i += 2; TokKind::EqEq }
            Some([b'!', b'=']) => { i += 2; TokKind::NotEq }
            Some([b'<', b'=']) => { i += 2; TokKind::LtEq }
            Some([b'>', b'=']) => { i += 2; TokKind::GtEq }
            Some([b'+', b'=']) => { i += 2; TokKind::PlusEq }
            Some([b'-', b'=']) => { i += 2; TokKind::MinusEq }
            Some([b'*', b'=']) => { i += 2; TokKind::StarEq }
            Some([b'/', b'=']) => { i += 2; TokKind::SlashEq }
            Some([b'&', b'&']) => { i += 2; TokKind::AndAnd }
            Some([b'|', b'|']) => { i += 2; TokKind::OrOr }
            Some([b'.', b'.']) => { i += 2; TokKind::DotDot }
            _ => {
                i += 1;
                match c {
                    b'@' => TokKind::At,
                    b':' => TokKind::Colon,
                    b';' => TokKind::Semi,
                    b',' => TokKind::Comma,
                    b'.' => TokKind::Dot,
                    b'(' => TokKind::LParen,
                    b')' => TokKind::RParen,
                    b'{' => TokKind::LBrace,
                    b'}' => TokKind::RBrace,
                    b'[' => TokKind::LBracket,
                    b']' => TokKind::RBracket,
                    b'=' => TokKind::Eq,
                    b'<' => TokKind::Lt,
                    b'>' => TokKind::Gt,
                    b'+' => TokKind::Plus,
                    b'-' => TokKind::Minus,
                    b'*' => TokKind::Star,
                    b'/' => TokKind::Slash,
                    b'%' => TokKind::Percent,
                    b'!' => TokKind::Bang,
                    other => {
                        return Err(format!(
                            "shader line {line}: unexpected character `{}`",
                            other as char
                        ))
                    }
                }
            }
        };
        out.push(Tok { kind: tk, line });
    }
    out.push(Tok {
        kind: TokKind::Eof,
        line,
    });
    Ok(out)
}

// ─────────────────────────────── AST ───────────────────────────────

#[derive(Clone, Debug)]
struct ShaderProgram {
    cbuffers: Vec<CBuffer>,
    resources: Vec<ResourceDecl>,
    consts: Vec<ConstItem>,
    structs: Vec<ShaderStruct>,
    funcs: Vec<ShaderFn>,
}

#[derive(Clone, Debug)]
struct CBuffer {
    name: String,
    binding: u32,
    fields: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
enum ResourceKind {
    Texture2D,
    Sampler,
    RwTexture2D,
}

#[derive(Clone, Debug)]
struct ResourceDecl {
    kind: ResourceKind,
    name: String,
    binding: u32,
}

#[derive(Clone, Debug)]
struct ConstItem {
    ty: String,
    name: String,
    value: SExpr,
}

#[derive(Clone, Debug)]
struct StructField {
    loc: Option<u32>,
    builtin: Option<String>,
    ty: String,
    name: String,
    semantic: Option<String>,
}

#[derive(Clone, Debug)]
struct ShaderStruct {
    name: String,
    fields: Vec<StructField>,
}

#[derive(Clone, Debug)]
struct FnParam {
    name: String,
    ty: String,
    builtin: Option<String>,
}

#[derive(Clone, Debug)]
struct ShaderFn {
    stage: Option<ShaderStage>,
    name: String,
    params: Vec<FnParam>,
    ret_ty: String,
    ret_loc: Option<u32>,
    ret_semantic: Option<String>,
    body: Vec<SStmt>,
}

#[derive(Clone, Debug)]
enum SStmt {
    Let {
        name: String,
        ty: Option<String>,
        init: Option<SExpr>,
    },
    Assign {
        target: SExpr,
        op: String,
        value: SExpr,
    },
    If {
        cond: SExpr,
        then_b: Vec<SStmt>,
        else_b: Vec<SStmt>,
    },
    For {
        var: String,
        start: SExpr,
        end: SExpr,
        body: Vec<SStmt>,
    },
    Return(Option<SExpr>),
    Expr(SExpr),
}

#[derive(Clone, Debug)]
enum SExpr {
    Int(i64),
    Float(String),
    Bool(bool),
    Ident(String),
    Field(Box<SExpr>, String),
    Index(Box<SExpr>, Box<SExpr>),
    Call(String, Vec<SExpr>),
    Unary(String, Box<SExpr>),
    Bin(Box<SExpr>, String, Box<SExpr>),
}

// ─────────────────────────────── Parser ───────────────────────────────

struct SParser {
    toks: Vec<Tok>,
    pos: usize,
    next_b: u32,
    next_t: u32,
    next_s: u32,
    next_u: u32,
}

impl SParser {
    fn cur(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or_else(|| self.toks.last().unwrap())
    }
    fn adv(&mut self) -> Tok {
        let t = self.cur().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        let t = self.adv();
        match t.kind {
            TokKind::Ident(s) => Ok(s),
            other => Err(format!("shader line {}: expected identifier, got `{other:?}`", t.line)),
        }
    }
    fn expect_kind(&mut self, want: &TokKind) -> Result<Tok, String> {
        let t = self.adv();
        if &t.kind == want {
            Ok(t)
        } else {
            Err(format!("shader line {}: expected `{want:?}`, got `{:?}`", t.line, t.kind))
        }
    }
    fn expect_int(&mut self) -> Result<u32, String> {
        let t = self.adv();
        match t.kind {
            TokKind::Int(v) if v >= 0 => Ok(v as u32),
            other => Err(format!("shader line {}: expected non-negative int, got `{other:?}`", t.line)),
        }
    }

    fn parse_register(&mut self, expected_pfx: char, fallback: u32) -> Result<u32, String> {
        if self.cur().kind == TokKind::Colon {
            self.adv();
            let kw = self.expect_ident()?;
            if kw != "register" {
                return Err(format!("shader line {}: expected `register(...)`", self.cur().line));
            }
            self.expect_kind(&TokKind::LParen)?;
            let reg = self.expect_ident()?;
            self.expect_kind(&TokKind::RParen)?;
            if !reg.starts_with(expected_pfx) {
                return Err(format!(
                    "shader line {}: expected register `{expected_pfx}N`, got `{reg}`",
                    self.cur().line
                ));
            }
            let num = reg[1..]
                .parse::<u32>()
                .map_err(|_| format!("invalid register slot `{reg}`"))?;
            Ok(num)
        } else {
            Ok(fallback)
        }
    }

    fn parse_program(&mut self) -> Result<ShaderProgram, String> {
        let mut prog = ShaderProgram {
            cbuffers: Vec::new(),
            resources: Vec::new(),
            consts: Vec::new(),
            structs: Vec::new(),
            funcs: Vec::new(),
        };
        while self.cur().kind != TokKind::Eof {
            let mut stage: Option<ShaderStage> = None;
            if self.cur().kind == TokKind::At {
                self.adv();
                let attr = self.expect_ident()?;
                stage = match attr.as_str() {
                    "vertex" => Some(ShaderStage::Vertex),
                    "pixel" | "fragment" => Some(ShaderStage::Pixel),
                    "compute" => {
                        let (mut x, mut y, mut z) = (8u32, 8u32, 1u32);
                        if self.cur().kind == TokKind::LParen {
                            self.adv();
                            x = self.expect_int()?;
                            if self.cur().kind == TokKind::Comma {
                                self.adv();
                                y = self.expect_int()?;
                            }
                            if self.cur().kind == TokKind::Comma {
                                self.adv();
                                z = self.expect_int()?;
                            }
                            self.expect_kind(&TokKind::RParen)?;
                        }
                        Some(ShaderStage::Compute(x, y, z))
                    }
                    other => {
                        return Err(format!(
                            "shader line {}: unknown stage attribute `@{other}`",
                            self.cur().line
                        ))
                    }
                };
            }
            let kw = match self.cur().kind.clone() {
                TokKind::Ident(s) => s,
                other => {
                    return Err(format!(
                        "shader line {}: unexpected top-level token `{other:?}`",
                        self.cur().line
                    ))
                }
            };
            match kw.as_str() {
                "cbuffer" => {
                    self.adv();
                    let name = self.expect_ident()?;
                    let slot = self.parse_register('b', self.next_b)?;
                    self.next_b = slot + 1;
                    self.expect_kind(&TokKind::LBrace)?;
                    let mut fields = Vec::new();
                    while self.cur().kind != TokKind::RBrace {
                        let ty = self.expect_ident()?;
                        let fname = self.expect_ident()?;
                        self.expect_kind(&TokKind::Semi)?;
                        fields.push((ty, fname));
                    }
                    self.expect_kind(&TokKind::RBrace)?;
                    if self.cur().kind == TokKind::Semi {
                        self.adv();
                    }
                    prog.cbuffers.push(CBuffer {
                        name,
                        binding: slot,
                        fields,
                    });
                }
                "texture2d" | "sampler" | "rw_texture2d" => {
                    self.adv();
                    let name = self.expect_ident()?;
                    let (kind, pfx, fb) = match kw.as_str() {
                        "texture2d" => (ResourceKind::Texture2D, 't', self.next_t),
                        "sampler" => (ResourceKind::Sampler, 's', self.next_s),
                        _ => (ResourceKind::RwTexture2D, 'u', self.next_u),
                    };
                    let slot = self.parse_register(pfx, fb)?;
                    match kind {
                        ResourceKind::Texture2D => self.next_t = slot + 1,
                        ResourceKind::Sampler => self.next_s = slot + 1,
                        ResourceKind::RwTexture2D => self.next_u = slot + 1,
                    }
                    self.expect_kind(&TokKind::Semi)?;
                    prog.resources.push(ResourceDecl {
                        kind,
                        name,
                        binding: slot,
                    });
                }
                "const" => {
                    self.adv();
                    let ty = self.expect_ident()?;
                    let name = self.expect_ident()?;
                    self.expect_kind(&TokKind::Eq)?;
                    let value = self.parse_expr()?;
                    self.expect_kind(&TokKind::Semi)?;
                    prog.consts.push(ConstItem { ty, name, value });
                }
                "struct" => {
                    self.adv();
                    let name = self.expect_ident()?;
                    self.expect_kind(&TokKind::LBrace)?;
                    let mut fields = Vec::new();
                    while self.cur().kind != TokKind::RBrace {
                        let (mut loc, mut builtin) = (None, None);
                        while self.cur().kind == TokKind::At {
                            self.adv();
                            let ak = self.expect_ident()?;
                            self.expect_kind(&TokKind::LParen)?;
                            match ak.as_str() {
                                "loc" => loc = Some(self.expect_int()?),
                                "builtin" => builtin = Some(self.expect_ident()?),
                                other => {
                                    return Err(format!("unknown field attribute `@{other}`"))
                                }
                            }
                            self.expect_kind(&TokKind::RParen)?;
                        }
                        let ty = self.expect_ident()?;
                        let fname = self.expect_ident()?;
                        let semantic = if self.cur().kind == TokKind::Colon {
                            self.adv();
                            Some(self.expect_ident()?)
                        } else {
                            None
                        };
                        if self.cur().kind == TokKind::Semi || self.cur().kind == TokKind::Comma {
                            self.adv();
                        }
                        fields.push(StructField {
                            loc,
                            builtin,
                            ty,
                            name: fname,
                            semantic,
                        });
                    }
                    self.expect_kind(&TokKind::RBrace)?;
                    if self.cur().kind == TokKind::Semi {
                        self.adv();
                    }
                    prog.structs.push(ShaderStruct { name, fields });
                }
                "fn" => {
                    self.adv();
                    let name = self.expect_ident()?;
                    self.expect_kind(&TokKind::LParen)?;
                    let mut params = Vec::new();
                    while self.cur().kind != TokKind::RParen {
                        let pname = self.expect_ident()?;
                        self.expect_kind(&TokKind::Colon)?;
                        let mut builtin = None;
                        if self.cur().kind == TokKind::At {
                            self.adv();
                            let ak = self.expect_ident()?;
                            self.expect_kind(&TokKind::LParen)?;
                            if ak == "builtin" {
                                builtin = Some(self.expect_ident()?);
                            } else {
                                let _ = self.expect_ident()?;
                            }
                            self.expect_kind(&TokKind::RParen)?;
                        }
                        let pty = self.expect_ident()?;
                        params.push(FnParam {
                            name: pname,
                            ty: pty,
                            builtin,
                        });
                        if self.cur().kind == TokKind::Comma {
                            self.adv();
                        }
                    }
                    self.expect_kind(&TokKind::RParen)?;
                    let mut ret_ty = "void".to_string();
                    let mut ret_loc = None;
                    let mut ret_semantic = None;
                    if self.cur().kind == TokKind::Arrow {
                        self.adv();
                        if self.cur().kind == TokKind::At {
                            self.adv();
                            let ak = self.expect_ident()?;
                            self.expect_kind(&TokKind::LParen)?;
                            if ak == "loc" {
                                ret_loc = Some(self.expect_int()?);
                            }
                            self.expect_kind(&TokKind::RParen)?;
                        }
                        ret_ty = self.expect_ident()?;
                        if self.cur().kind == TokKind::Colon {
                            self.adv();
                            ret_semantic = Some(self.expect_ident()?);
                        }
                    }
                    let body = self.parse_block()?;
                    prog.funcs.push(ShaderFn {
                        stage,
                        name,
                        params,
                        ret_ty,
                        ret_loc,
                        ret_semantic,
                        body,
                    });
                }
                other => {
                    return Err(format!(
                        "shader line {}: unexpected declaration `{other}`",
                        self.cur().line
                    ))
                }
            }
        }
        if !prog.funcs.iter().any(|f| f.stage.is_some()) {
            return Err("shader `.ixs` must declare at least one @vertex, @pixel, or @compute entry point".into());
        }
        Ok(prog)
    }

    fn parse_block(&mut self) -> Result<Vec<SStmt>, String> {
        self.expect_kind(&TokKind::LBrace)?;
        let mut stmts = Vec::new();
        while self.cur().kind != TokKind::RBrace && self.cur().kind != TokKind::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.expect_kind(&TokKind::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<SStmt, String> {
        if let TokKind::Ident(kw) = self.cur().kind.clone() {
            match kw.as_str() {
                "let" => {
                    self.adv();
                    if let TokKind::Ident(m) = &self.cur().kind {
                        if m == "mut" {
                            self.adv();
                        }
                    }
                    let name = self.expect_ident()?;
                    let ty = if self.cur().kind == TokKind::Colon {
                        self.adv();
                        Some(self.expect_ident()?)
                    } else {
                        None
                    };
                    let init = if self.cur().kind == TokKind::Eq {
                        self.adv();
                        Some(self.parse_expr()?)
                    } else {
                        None
                    };
                    self.expect_kind(&TokKind::Semi)?;
                    return Ok(SStmt::Let { name, ty, init });
                }
                "if" => {
                    self.adv();
                    let cond = self.parse_expr()?;
                    let then_b = self.parse_block()?;
                    let else_b = if matches!(&self.cur().kind, TokKind::Ident(e) if e == "else") {
                        self.adv();
                        if matches!(&self.cur().kind, TokKind::Ident(i) if i == "if") {
                            vec![self.parse_stmt()?]
                        } else {
                            self.parse_block()?
                        }
                    } else {
                        Vec::new()
                    };
                    return Ok(SStmt::If {
                        cond,
                        then_b,
                        else_b,
                    });
                }
                "for" => {
                    self.adv();
                    let var = self.expect_ident()?;
                    let in_kw = self.expect_ident()?;
                    if in_kw != "in" {
                        return Err("shader `for` loop expects `in`".into());
                    }
                    let start = self.parse_expr()?;
                    self.expect_kind(&TokKind::DotDot)?;
                    let end = self.parse_expr()?;
                    let body = self.parse_block()?;
                    return Ok(SStmt::For {
                        var,
                        start,
                        end,
                        body,
                    });
                }
                "return" => {
                    self.adv();
                    if self.cur().kind == TokKind::Semi {
                        self.adv();
                        return Ok(SStmt::Return(None));
                    }
                    let val = self.parse_expr()?;
                    self.expect_kind(&TokKind::Semi)?;
                    return Ok(SStmt::Return(Some(val)));
                }
                _ => {}
            }
        }
        let lhs = self.parse_expr()?;
        let assign_op = match self.cur().kind {
            TokKind::Eq => Some("="),
            TokKind::PlusEq => Some("+="),
            TokKind::MinusEq => Some("-="),
            TokKind::StarEq => Some("*="),
            TokKind::SlashEq => Some("/="),
            _ => None,
        };
        if let Some(op) = assign_op {
            self.adv();
            let val = self.parse_expr()?;
            self.expect_kind(&TokKind::Semi)?;
            Ok(SStmt::Assign {
                target: lhs,
                op: op.to_string(),
                value: val,
            })
        } else {
            self.expect_kind(&TokKind::Semi)?;
            Ok(SStmt::Expr(lhs))
        }
    }

    fn parse_expr(&mut self) -> Result<SExpr, String> {
        self.parse_or()
    }
    fn parse_or(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_and()?;
        while self.cur().kind == TokKind::OrOr {
            self.adv();
            l = SExpr::Bin(Box::new(l), "||".into(), Box::new(self.parse_and()?));
        }
        Ok(l)
    }
    fn parse_and(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_eq()?;
        while self.cur().kind == TokKind::AndAnd {
            self.adv();
            l = SExpr::Bin(Box::new(l), "&&".into(), Box::new(self.parse_eq()?));
        }
        Ok(l)
    }
    fn parse_eq(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_cmp()?;
        loop {
            let op = match self.cur().kind {
                TokKind::EqEq => "==",
                TokKind::NotEq => "!=",
                _ => break,
            };
            self.adv();
            l = SExpr::Bin(Box::new(l), op.into(), Box::new(self.parse_cmp()?));
        }
        Ok(l)
    }
    fn parse_cmp(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_add()?;
        loop {
            let op = match self.cur().kind {
                TokKind::Lt => "<",
                TokKind::LtEq => "<=",
                TokKind::Gt => ">",
                TokKind::GtEq => ">=",
                _ => break,
            };
            self.adv();
            l = SExpr::Bin(Box::new(l), op.into(), Box::new(self.parse_add()?));
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.cur().kind {
                TokKind::Plus => "+",
                TokKind::Minus => "-",
                _ => break,
            };
            self.adv();
            l = SExpr::Bin(Box::new(l), op.into(), Box::new(self.parse_mul()?));
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<SExpr, String> {
        let mut l = self.parse_unary()?;
        loop {
            let op = match self.cur().kind {
                TokKind::Star => "*",
                TokKind::Slash => "/",
                TokKind::Percent => "%",
                _ => break,
            };
            self.adv();
            l = SExpr::Bin(Box::new(l), op.into(), Box::new(self.parse_unary()?));
        }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<SExpr, String> {
        match self.cur().kind {
            TokKind::Minus => {
                self.adv();
                Ok(SExpr::Unary("-".into(), Box::new(self.parse_unary()?)))
            }
            TokKind::Bang => {
                self.adv();
                Ok(SExpr::Unary("!".into(), Box::new(self.parse_unary()?)))
            }
            _ => self.parse_postfix(),
        }
    }
    fn parse_postfix(&mut self) -> Result<SExpr, String> {
        let mut e = self.parse_primary()?;
        loop {
            match self.cur().kind {
                TokKind::Dot => {
                    self.adv();
                    let field = self.expect_ident()?;
                    e = SExpr::Field(Box::new(e), field);
                }
                TokKind::LBracket => {
                    self.adv();
                    let idx = self.parse_expr()?;
                    self.expect_kind(&TokKind::RBracket)?;
                    e = SExpr::Index(Box::new(e), Box::new(idx));
                }
                _ => break,
            }
        }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<SExpr, String> {
        let t = self.adv();
        match t.kind {
            TokKind::Int(v) => Ok(SExpr::Int(v)),
            TokKind::Float(s) => Ok(SExpr::Float(s)),
            TokKind::LParen => {
                let e = self.parse_expr()?;
                self.expect_kind(&TokKind::RParen)?;
                Ok(e)
            }
            TokKind::Ident(s) => {
                if s == "true" {
                    return Ok(SExpr::Bool(true));
                }
                if s == "false" {
                    return Ok(SExpr::Bool(false));
                }
                if self.cur().kind == TokKind::LParen {
                    self.adv();
                    let mut args = Vec::new();
                    while self.cur().kind != TokKind::RParen {
                        args.push(self.parse_expr()?);
                        if self.cur().kind == TokKind::Comma {
                            self.adv();
                        }
                    }
                    self.expect_kind(&TokKind::RParen)?;
                    Ok(SExpr::Call(s, args))
                } else {
                    Ok(SExpr::Ident(s))
                }
            }
            other => Err(format!(
                "shader line {}: unexpected expression token `{other:?}`",
                t.line
            )),
        }
    }
}

// ─────────────────────────────── Codegen Helpers ───────────────────────────────

fn map_type(ty: &str, tgt: ShaderTarget) -> String {
    match tgt {
        ShaderTarget::Hlsl => match ty {
            "vec2" | "float2" => "float2",
            "vec3" | "float3" => "float3",
            "vec4" | "float4" => "float4",
            "ivec2" | "int2" => "int2",
            "ivec3" | "int3" => "int3",
            "ivec4" | "int4" => "int4",
            "uvec2" | "uint2" => "uint2",
            "uvec3" | "uint3" => "uint3",
            "uvec4" | "uint4" => "uint4",
            "mat3" | "float3x3" => "float3x3",
            "mat4" | "float4x4" => "float4x4",
            "f32" => "float",
            "i32" => "int",
            "u32" => "uint",
            other => other,
        }
        .to_string(),
        ShaderTarget::Glsl => match ty {
            "float2" | "vec2" => "vec2",
            "float3" | "vec3" => "vec3",
            "float4" | "vec4" => "vec4",
            "int2" | "ivec2" => "ivec2",
            "int3" | "ivec3" => "ivec3",
            "int4" | "ivec4" => "ivec4",
            "uint2" | "uvec2" => "uvec2",
            "uint3" | "uvec3" => "uvec3",
            "uint4" | "uvec4" => "uvec4",
            "float3x3" | "mat3" => "mat3",
            "float4x4" | "mat4" => "mat4",
            "f32" => "float",
            "i32" => "int",
            "u32" => "uint",
            other => other,
        }
        .to_string(),
        ShaderTarget::Spirv | ShaderTarget::SpirvAsm => canon_hint(ty).to_string(),
    }
}

/// Reserved-type spelling used by the SPIR-V backend (GLSL 450 names).
fn canon_hint(ty: &str) -> &str {
    match ty {
        "f32" => "float",
        "float2" | "vec2" => "vec2",
        "float3" | "vec3" => "vec3",
        "float4" | "vec4" => "vec4",
        "float4x4" | "mat4" => "mat4",
        "float3x3" | "mat3" => "mat3",
        other => other,
    }
}

fn is_matrix_type(ty: &str) -> bool {
    matches!(ty, "mat3" | "mat4" | "float3x3" | "float4x4")
}

fn expr_type(
    e: &SExpr,
    env: &HashMap<String, String>,
    struct_fields: &HashMap<(String, String), String>,
) -> String {
    match e {
        SExpr::Int(_) => "int".into(),
        SExpr::Float(_) => "float".into(),
        SExpr::Bool(_) => "bool".into(),
        SExpr::Ident(n) => env.get(n).cloned().unwrap_or_else(|| "float".into()),
        SExpr::Field(obj, f) => {
            let ot = expr_type(obj, env, struct_fields);
            if let Some(ft) = struct_fields.get(&(ot.clone(), f.clone())) {
                return ft.clone();
            }
            // Vector swizzling: only if all chars are in xyzw/rgba/stpq
            let is_swizzle = !f.is_empty()
                && f.len() <= 4
                && f.chars().all(|c| "xyzwrgbastpq".contains(c));
            if is_swizzle {
                match f.len() {
                    1 => "float".into(),
                    2 => "vec2".into(),
                    3 => "vec3".into(),
                    4 => "vec4".into(),
                    _ => ot,
                }
            } else {
                ot
            }
        }
        SExpr::Call(name, args) => match name.as_str() {
            "vec2" | "float2" | "vec3" | "float3" | "vec4" | "float4" | "ivec2" | "ivec3"
            | "ivec4" | "uvec2" | "uvec3" | "uvec4" | "mat3" | "mat4" => name.clone(),
            "float" => "float".into(),
            "int" => "int".into(),
            "uint" => "uint".into(),
            "dot" | "length" => "float".into(),
            "sin" | "cos" | "abs" | "sqrt" | "pow" | "floor" | "fract" | "frac" | "saturate"
            | "exp" | "tanh" => args
                .first()
                .map(|a| expr_type(a, env, struct_fields))
                .unwrap_or_else(|| "float".into()),
            "normalize" | "reflect" | "cross" | "mix" | "lerp" | "clamp" | "smoothstep" => args
                .first()
                .map(|a| expr_type(a, env, struct_fields))
                .unwrap_or_else(|| "vec3".into()),
            "mul" => "vec4".into(),
            "sample_tex" => "vec4".into(),
            _ => "float".into(),
        },
        SExpr::Bin(l, op, r) => {
            let lt = expr_type(l, env, struct_fields);
            let rt = expr_type(r, env, struct_fields);
            if op == "*" && is_matrix_type(&lt) {
                return rt;
            }
            if lt.starts_with("vec") || (lt.starts_with("float") && lt.len() > 5) {
                lt
            } else {
                rt
            }
        }
        SExpr::Unary(_, x) => expr_type(x, env, struct_fields),
        SExpr::Index(_, _) => "float".into(),
    }
}

fn build_struct_field_map(prog: &ShaderProgram) -> HashMap<(String, String), String> {
    let mut m = HashMap::new();
    for st in &prog.structs {
        for f in &st.fields {
            m.insert((st.name.clone(), f.name.clone()), f.ty.clone());
        }
    }
    m
}

fn emit_expr(
    e: &SExpr,
    tgt: ShaderTarget,
    env: &HashMap<String, String>,
    sf: &HashMap<(String, String), String>,
    struct_renames: &HashMap<String, String>,
) -> String {
    match e {
        SExpr::Int(v) => v.to_string(),
        SExpr::Float(s) => s.clone(),
        SExpr::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        SExpr::Ident(s) => struct_renames.get(s).cloned().unwrap_or_else(|| s.clone()),
        SExpr::Field(obj, f) => format!("{}.{f}", emit_expr(obj, tgt, env, sf, struct_renames)),
        SExpr::Index(obj, i) => format!("{}[{}]", emit_expr(obj, tgt, env, sf, struct_renames), emit_expr(i, tgt, env, sf, struct_renames)),
        SExpr::Unary(op, x) => format!("({op}{})", emit_expr(x, tgt, env, sf, struct_renames)),
        SExpr::Bin(l, op, r) => {
            let lt = expr_type(l, env, sf);
            let ls = emit_expr(l, tgt, env, sf, struct_renames);
            let rs = emit_expr(r, tgt, env, sf, struct_renames);
            if op == "*" && tgt == ShaderTarget::Hlsl && is_matrix_type(&lt) {
                return format!("mul({ls}, {rs})");
            }
            format!("({ls} {op} {rs})")
        }
        SExpr::Call(name, args) => {
            let ea: Vec<String> = args
                .iter()
                .map(|a| emit_expr(a, tgt, env, sf, struct_renames))
                .collect();
            match tgt {
                ShaderTarget::Hlsl => match name.as_str() {
                    "vec2" | "vec3" | "vec4" | "ivec2" | "ivec3" | "ivec4" | "uvec2"
                    | "uvec3" | "uvec4" | "mat3" | "mat4" => {
                        format!("{}({})", map_type(name, tgt), ea.join(", "))
                    }
                    "mix" => format!("lerp({})", ea.join(", ")),
                    "fract" => format!("frac({})", ea.join(", ")),
                    "inversesqrt" => format!("rsqrt({})", ea.join(", ")),
                    "dFdx" => format!("ddx({})", ea.join(", ")),
                    "dFdy" => format!("ddy({})", ea.join(", ")),
                    "mod" => format!("fmod({})", ea.join(", ")),
                    "sample_tex" if ea.len() == 3 => format!("{}.Sample({}, {})", ea[0], ea[1], ea[2]),
                    "store_tex" if ea.len() == 3 => format!("{}[{}] = {}", ea[0], ea[1], ea[2]),
                    _ => format!("{name}({})", ea.join(", ")),
                },
                ShaderTarget::Glsl => match name.as_str() {
                    "float2" | "float3" | "float4" | "int2" | "int3" | "int4" | "uint2"
                    | "uint3" | "uint4" | "float3x3" | "float4x4" => {
                        format!("{}({})", map_type(name, tgt), ea.join(", "))
                    }
                    "lerp" => format!("mix({})", ea.join(", ")),
                    "frac" => format!("fract({})", ea.join(", ")),
                    "saturate" if ea.len() == 1 => format!("clamp({}, 0.0, 1.0)", ea[0]),
                    "rsqrt" => format!("inversesqrt({})", ea.join(", ")),
                    "ddx" => format!("dFdx({})", ea.join(", ")),
                    "ddy" => format!("dFdy({})", ea.join(", ")),
                    "fmod" => format!("mod({})", ea.join(", ")),
                    "mul" if ea.len() == 2 => format!("({} * {})", ea[0], ea[1]),
                    "sample_tex" if ea.len() == 3 => format!("texture(sampler2D({}, {}), {})", ea[0], ea[1], ea[2]),
                    "store_tex" if ea.len() == 3 => format!("imageStore({}, ivec2({}), {})", ea[0], ea[1], ea[2]),
                    _ => format!("{name}({})", ea.join(", ")),
                },
                // The SPIR-V backend builds expressions from the SExpr tree
                // directly (typed ids), so this textual path is unused; keep a
                // readable fallback for diagnostics.
                ShaderTarget::Spirv | ShaderTarget::SpirvAsm => {
                    format!("{name}({})", ea.join(", "))
                }
            }
        }
    }
}

fn emit_stmt_list(
    out: &mut String,
    stmts: &[SStmt],
    indent: usize,
    tgt: ShaderTarget,
    env: &mut HashMap<String, String>,
    sf: &HashMap<(String, String), String>,
    renames: &HashMap<String, String>,
    ret_hook: Option<&str>,
) {
    let p = "    ".repeat(indent);
    for st in stmts {
        match st {
            SStmt::Let { name, ty, init } => {
                let inf = ty
                    .clone()
                    .or_else(|| init.as_ref().map(|e| expr_type(e, env, sf)))
                    .unwrap_or_else(|| "float".into());
                env.insert(name.clone(), inf.clone());
                let is_struct = !matches!(
                    inf.as_str(),
                    "float" | "int" | "uint" | "bool" | "vec2" | "vec3" | "vec4" | "ivec2"
                    | "ivec3" | "ivec4" | "uvec2" | "uvec3" | "uvec4" | "mat3" | "mat4"
                    | "float2" | "float3" | "float4" | "float3x3" | "float4x4" | "void"
                );
                if tgt == ShaderTarget::Glsl && is_struct && renames.contains_key(&format!("__is_out_{name}")) {
                    continue;
                }
                if let Some(ref ie) = init {
                    let es = emit_expr(ie, tgt, env, sf, renames);
                    let _ = writeln!(out, "{p}{} {name} = {es};", map_type(&inf, tgt));
                } else {
                    let _ = writeln!(out, "{p}{} {name};", map_type(&inf, tgt));
                }
            }
            SStmt::Assign { target, op, value } => {
                let ts = emit_expr(target, tgt, env, sf, renames);
                let vs = emit_expr(value, tgt, env, sf, renames);
                let _ = writeln!(out, "{p}{ts} {op} {vs};");
            }
            SStmt::If { cond, then_b, else_b } => {
                let cs = emit_expr(cond, tgt, env, sf, renames);
                let _ = writeln!(out, "{p}if ({cs}) {{");
                emit_stmt_list(out, then_b, indent + 1, tgt, env, sf, renames, ret_hook);
                if else_b.is_empty() {
                    let _ = writeln!(out, "{p}}}");
                } else {
                    let _ = writeln!(out, "{p}}} else {{");
                    emit_stmt_list(out, else_b, indent + 1, tgt, env, sf, renames, ret_hook);
                    let _ = writeln!(out, "{p}}}");
                }
            }
            SStmt::For { var, start, end, body } => {
                let ss = emit_expr(start, tgt, env, sf, renames);
                let es = emit_expr(end, tgt, env, sf, renames);
                env.insert(var.clone(), "int".into());
                let _ = writeln!(out, "{p}for (int {var} = {ss}; {var} < {es}; {var}++) {{");
                emit_stmt_list(out, body, indent + 1, tgt, env, sf, renames, ret_hook);
                let _ = writeln!(out, "{p}}}");
            }
            SStmt::Return(val) => match (ret_hook, val) {
                (Some(lhs), Some(v)) => {
                    let vs = emit_expr(v, tgt, env, sf, renames);
                    let _ = writeln!(out, "{p}{lhs} = {vs};");
                    let _ = writeln!(out, "{p}return;");
                }
                (_, Some(v)) => {
                    let vs = emit_expr(v, tgt, env, sf, renames);
                    let _ = writeln!(out, "{p}return {vs};");
                }
                (_, None) => {
                    let _ = writeln!(out, "{p}return;");
                }
            },
            SStmt::Expr(e) => {
                let _ = writeln!(out, "{p}{};", emit_expr(e, tgt, env, sf, renames));
            }
        }
    }
}

// ─────────────────────────────── HLSL Emitter ───────────────────────────────

fn emit_hlsl(prog: &ShaderProgram, sm: &str) -> String {
    let mut out = String::with_capacity(4096);
    let mut base_env = HashMap::new();
    let sf = build_struct_field_map(prog);
    let _ = writeln!(out, "// Generated by ixc 1.4.0 (.ixs -> HLSL Shader Model {sm})");
    let _ = writeln!(out, "// Target: DirectX 11 / DirectX 12\n");

    for c in &prog.cbuffers {
        let _ = writeln!(out, "cbuffer {} : register(b{}) {{", c.name, c.binding);
        for (ty, name) in &c.fields {
            base_env.insert(name.clone(), ty.clone());
            let _ = writeln!(out, "    {} {name};", map_type(ty, ShaderTarget::Hlsl));
        }
        let _ = writeln!(out, "}};\n");
    }
    for r in &prog.resources {
        match r.kind {
            ResourceKind::Texture2D => {
                let _ = writeln!(out, "Texture2D<float4> {} : register(t{});", r.name, r.binding);
            }
            ResourceKind::Sampler => {
                let _ = writeln!(out, "SamplerState {} : register(s{});", r.name, r.binding);
            }
            ResourceKind::RwTexture2D => {
                let _ = writeln!(out, "RWTexture2D<float4> {} : register(u{});", r.name, r.binding);
            }
        }
    }
    if !prog.resources.is_empty() {
        out.push('\n');
    }
    let no_ren = HashMap::new();
    for ct in &prog.consts {
        base_env.insert(ct.name.clone(), ct.ty.clone());
        let vs = emit_expr(&ct.value, ShaderTarget::Hlsl, &base_env, &sf, &no_ren);
        let _ = writeln!(
            out,
            "static const {} {} = {vs};",
            map_type(&ct.ty, ShaderTarget::Hlsl),
            ct.name
        );
    }
    if !prog.consts.is_empty() {
        out.push('\n');
    }
    for st in &prog.structs {
        let _ = writeln!(out, "struct {} {{", st.name);
        for f in &st.fields {
            let sem = f.semantic.clone().unwrap_or_else(|| {
                if let Some(ref b) = f.builtin {
                    match b.as_str() {
                        "position" => "SV_POSITION".into(),
                        "global_id" => "SV_DispatchThreadID".into(),
                        "local_id" => "SV_GroupThreadID".into(),
                        "vertex_id" => "SV_VertexID".into(),
                        "instance_id" => "SV_InstanceID".into(),
                        _ => "TEXCOORD0".into(),
                    }
                } else {
                    format!("TEXCOORD{}", f.loc.unwrap_or(0))
                }
            });
            let _ = writeln!(
                out,
                "    {} {} : {sem};",
                map_type(&f.ty, ShaderTarget::Hlsl),
                f.name
            );
        }
        let _ = writeln!(out, "}};\n");
    }

    for f in &prog.funcs {
        if let Some(ShaderStage::Compute(x, y, z)) = f.stage {
            let _ = writeln!(out, "[numthreads({x}, {y}, {z})]");
        }
        let mut params = Vec::new();
        let mut env = base_env.clone();
        for p in &f.params {
            env.insert(p.name.clone(), p.ty.clone());
            let sem = if let Some(ref b) = p.builtin {
                match b.as_str() {
                    "global_id" => " : SV_DispatchThreadID",
                    "local_id" => " : SV_GroupThreadID",
                    "vertex_id" => " : SV_VertexID",
                    "instance_id" => " : SV_InstanceID",
                    _ => "",
                }
            } else {
                ""
            };
            params.push(format!(
                "{} {}{sem}",
                map_type(&p.ty, ShaderTarget::Hlsl),
                p.name
            ));
        }
        let ret_sem = if matches!(f.stage, Some(ShaderStage::Pixel)) {
            let s = f.ret_semantic.clone().unwrap_or_else(|| {
                format!("SV_TARGET{}", f.ret_loc.unwrap_or(0))
            });
            format!(" : {s}")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "{} {}({}){ret_sem} {{",
            map_type(&f.ret_ty, ShaderTarget::Hlsl),
            f.name,
            params.join(", ")
        );
        emit_stmt_list(&mut out, &f.body, 1, ShaderTarget::Hlsl, &mut env, &sf, &no_ren, None);
        let _ = writeln!(out, "}}\n");
    }
    out
}

// ─────────────────────────────── GLSL 450 Emitter ───────────────────────────────

fn emit_glsl_stage_wrapper(
    prog: &ShaderProgram,
    stage: Option<ShaderStage>,
    struct_map: &HashMap<String, &ShaderStruct>,
    base_env: &HashMap<String, String>,
    common_helpers: &str,
    include_version_header: bool,
) -> String {
    let mut out = String::with_capacity(2048);
    if include_version_header {
        let _ = writeln!(out, "#version 450 core");
        let _ = writeln!(out, "// Generated by ixc 1.4.0 (.ixs -> GLSL 450 for Vulkan / OpenGL)\n");
        out.push_str(common_helpers);
    }
    let Some(f) = prog.funcs.iter().find(|x| x.stage == stage) else {
        return out;
    };
    let no_ren = HashMap::new();
    let sf = build_struct_field_map(prog);
    match stage {
        Some(ShaderStage::Vertex) => {
            if let Some(in_p) = f.params.first() {
                if let Some(st) = struct_map.get(&in_p.ty) {
                    for fld in &st.fields {
                        if let Some(loc) = fld.loc {
                            let _ = writeln!(
                                out,
                                "layout(location = {loc}) in {} in_{};",
                                map_type(&fld.ty, ShaderTarget::Glsl),
                                fld.name
                            );
                        }
                    }
                }
            }
            let mut clip_fld = None;
            if let Some(st) = struct_map.get(&f.ret_ty) {
                for fld in &st.fields {
                    if fld.builtin.as_deref() == Some("position") {
                        clip_fld = Some(fld.name.clone());
                    } else if let Some(loc) = fld.loc {
                        let _ = writeln!(
                            out,
                            "layout(location = {loc}) out {} v_out_{};",
                            map_type(&fld.ty, ShaderTarget::Glsl),
                            fld.name
                        );
                    }
                }
            }
            let _ = writeln!(out, "\nvoid main() {{");
            let mut env = base_env.clone();
            if let Some(in_p) = f.params.first() {
                if let Some(st) = struct_map.get(&in_p.ty) {
                    let _ = writeln!(out, "    {} {};", in_p.ty, in_p.name);
                    for fld in &st.fields {
                        if fld.loc.is_some() {
                            let _ = writeln!(out, "    {}.{} = in_{};", in_p.name, fld.name, fld.name);
                        }
                    }
                    env.insert(in_p.name.clone(), in_p.ty.clone());
                }
            }
            let mut body_out = String::new();
            emit_stmt_list(
                &mut body_out,
                &f.body,
                1,
                ShaderTarget::Glsl,
                &mut env,
                &sf,
                &no_ren,
                Some("__ix_vs_ret"),
            );
            if let Some(st) = struct_map.get(&f.ret_ty) {
                let _ = writeln!(out, "    {} __ix_vs_ret;", f.ret_ty);
                let replaced = body_out.replace("    return;\n", "");
                out.push_str(&replaced);
                if let Some(ref cf) = clip_fld {
                    let _ = writeln!(out, "    gl_Position = __ix_vs_ret.{cf};");
                }
                for fld in &st.fields {
                    if fld.builtin.as_deref() != Some("position") && fld.loc.is_some() {
                        let _ = writeln!(out, "    v_out_{} = __ix_vs_ret.{};", fld.name, fld.name);
                    }
                }
            } else {
                out.push_str(&body_out);
            }
            let _ = writeln!(out, "}}\n");
        }
        Some(ShaderStage::Pixel) => {
            if let Some(in_p) = f.params.first() {
                if let Some(st) = struct_map.get(&in_p.ty) {
                    for fld in &st.fields {
                        if fld.builtin.as_deref() != Some("position") {
                            if let Some(loc) = fld.loc {
                                let _ = writeln!(
                                    out,
                                    "layout(location = {loc}) in {} v_in_{};",
                                    map_type(&fld.ty, ShaderTarget::Glsl),
                                    fld.name
                                );
                            }
                        }
                    }
                }
            }
            let out_loc = f.ret_loc.unwrap_or(0);
            let _ = writeln!(
                out,
                "layout(location = {out_loc}) out {} ix_frag_out;\n",
                map_type(&f.ret_ty, ShaderTarget::Glsl)
            );
            let _ = writeln!(out, "void main() {{");
            let mut env = base_env.clone();
            if let Some(in_p) = f.params.first() {
                if let Some(st) = struct_map.get(&in_p.ty) {
                    let _ = writeln!(out, "    {} {};", in_p.ty, in_p.name);
                    for fld in &st.fields {
                        if fld.builtin.as_deref() == Some("position") {
                            let _ = writeln!(out, "    {}.{} = gl_FragCoord;", in_p.name, fld.name);
                        } else if fld.loc.is_some() {
                            let _ = writeln!(out, "    {}.{} = v_in_{};", in_p.name, fld.name, fld.name);
                        }
                    }
                    env.insert(in_p.name.clone(), in_p.ty.clone());
                }
            }
            emit_stmt_list(
                &mut out,
                &f.body,
                1,
                ShaderTarget::Glsl,
                &mut env,
                &sf,
                &no_ren,
                Some("ix_frag_out"),
            );
            let _ = writeln!(out, "}}\n");
        }
        Some(ShaderStage::Compute(x, y, z)) => {
            let _ = writeln!(
                out,
                "layout(local_size_x = {x}, local_size_y = {y}, local_size_z = {z}) in;\n"
            );
            let _ = writeln!(out, "void main() {{");
            let mut env = base_env.clone();
            for p in &f.params {
                if p.builtin.as_deref() == Some("global_id") {
                    let _ = writeln!(out, "    uvec3 {} = gl_GlobalInvocationID;", p.name);
                    env.insert(p.name.clone(), "uvec3".into());
                } else if p.builtin.as_deref() == Some("local_id") {
                    let _ = writeln!(out, "    uvec3 {} = gl_LocalInvocationID;", p.name);
                    env.insert(p.name.clone(), "uvec3".into());
                }
            }
            emit_stmt_list(&mut out, &f.body, 1, ShaderTarget::Glsl, &mut env, &sf, &no_ren, None);
            let _ = writeln!(out, "}}\n");
        }
        None => {}
    }
    out
}

fn emit_glsl_common(prog: &ShaderProgram) -> (String, HashMap<String, String>) {
    let mut common = String::with_capacity(2048);
    let mut base_env = HashMap::new();
    let sf = build_struct_field_map(prog);
    let no_ren = HashMap::new();
    let mut next_binding: u32 = 0;

    for c in &prog.cbuffers {
        let b = next_binding.max(c.binding);
        next_binding = b + 1;
        let _ = writeln!(common, "layout(std140, binding = {b}) uniform {} {{", c.name);
        for (ty, name) in &c.fields {
            base_env.insert(name.clone(), ty.clone());
            let _ = writeln!(common, "    {} {name};", map_type(ty, ShaderTarget::Glsl));
        }
        let _ = writeln!(common, "}};\n");
    }
    for r in &prog.resources {
        let b = next_binding;
        next_binding += 1;
        match r.kind {
            ResourceKind::Texture2D => {
                let _ = writeln!(common, "layout(binding = {b}) uniform texture2D {};", r.name);
            }
            ResourceKind::Sampler => {
                let _ = writeln!(common, "layout(binding = {b}) uniform sampler {};", r.name);
            }
            ResourceKind::RwTexture2D => {
                let _ = writeln!(
                    common,
                    "layout(binding = {b}, rgba16f) uniform image2D {};",
                    r.name
                );
            }
        }
    }
    if !prog.resources.is_empty() {
        common.push('\n');
    }
    for ct in &prog.consts {
        base_env.insert(ct.name.clone(), ct.ty.clone());
        let vs = emit_expr(&ct.value, ShaderTarget::Glsl, &base_env, &sf, &no_ren);
        let _ = writeln!(
            common,
            "const {} {} = {vs};",
            map_type(&ct.ty, ShaderTarget::Glsl),
            ct.name
        );
    }
    if !prog.consts.is_empty() {
        common.push('\n');
    }
    for st in &prog.structs {
        let _ = writeln!(common, "struct {} {{", st.name);
        for f in &st.fields {
            let _ = writeln!(common, "    {} {};", map_type(&f.ty, ShaderTarget::Glsl), f.name);
        }
        let _ = writeln!(common, "}};\n");
    }
    for f in &prog.funcs {
        if f.stage.is_some() {
            continue;
        }
        let mut env = base_env.clone();
        let params: Vec<String> = f
            .params
            .iter()
            .map(|p| {
                env.insert(p.name.clone(), p.ty.clone());
                format!("{} {}", map_type(&p.ty, ShaderTarget::Glsl), p.name)
            })
            .collect();
        let _ = writeln!(
            common,
            "{} {}({}) {{",
            map_type(&f.ret_ty, ShaderTarget::Glsl),
            f.name,
            params.join(", ")
        );
        emit_stmt_list(&mut common, &f.body, 1, ShaderTarget::Glsl, &mut env, &sf, &no_ren, None);
        let _ = writeln!(common, "}}\n");
    }
    (common, base_env)
}

fn emit_glsl_combined(prog: &ShaderProgram) -> String {
    let mut struct_map = HashMap::new();
    for s in &prog.structs {
        struct_map.insert(s.name.clone(), s);
    }
    let (common, base_env) = emit_glsl_common(prog);
    let mut out = String::with_capacity(4096);
    let _ = writeln!(out, "#version 450 core");
    let _ = writeln!(out, "// Generated by ixc 1.4.0 (.ixs -> GLSL 450 for Vulkan / OpenGL)");
    let _ = writeln!(out, "// Compile per stage with -DVERTEX_SHADER | -DFRAGMENT_SHADER | -DCOMPUTE_SHADER\n");
    out.push_str(&common);

    for f in &prog.funcs {
        if let Some(st) = f.stage {
            let guard = match st {
                ShaderStage::Vertex => "VERTEX_SHADER",
                ShaderStage::Pixel => "FRAGMENT_SHADER",
                ShaderStage::Compute(_, _, _) => "COMPUTE_SHADER",
            };
            let _ = writeln!(out, "#if defined({guard})");
            out.push_str(&emit_glsl_stage_wrapper(
                prog,
                Some(st),
                &struct_map,
                &base_env,
                &common,
                false,
            ));
            let _ = writeln!(out, "#endif\n");
        }
    }
    out
}

pub fn compile_shader_file(
    input: &Path,
    target: ShaderTarget,
    sm: &str,
    output: Option<&Path>,
    split_stages: bool,
) -> Result<Vec<PathBuf>, String> {
    let src = fs::read_to_string(input)
        .map_err(|e| format!("cannot read shader `{}`: {e}", input.display()))?;
    let toks = lex_ixs(&src)?;
    let mut p = SParser {
        toks,
        pos: 0,
        next_b: 0,
        next_t: 0,
        next_s: 0,
        next_u: 0,
    };
    let prog = p.parse_program()?;

    let mut written = Vec::new();
    match target {
        ShaderTarget::Spirv | ShaderTarget::SpirvAsm => {
            let modules = emit_spirv(&prog)?;
            let asm = matches!(target, ShaderTarget::SpirvAsm);
            let ext = if asm { "spvasm" } else { "spv" };
            let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("shader");
            // A SPIR-V module carries exactly one stage, so every stage gets
            // its own file.  `-o` is honoured when there is a single stage.
            let single = modules.len() == 1 && !split_stages;
            for (stage_name, words) in &modules {
                let out_p = match (single, output) {
                    (true, Some(op)) => op.to_path_buf(),
                    _ => {
                        let dir = output
                            .and_then(|o| o.parent())
                            .filter(|d| !d.as_os_str().is_empty())
                            .map(|d| d.to_path_buf())
                            .unwrap_or_else(|| {
                                input
                                    .parent()
                                    .map(|d| d.to_path_buf())
                                    .unwrap_or_else(|| PathBuf::from("."))
                            });
                        dir.join(format!("{stem}.{stage_name}.{ext}"))
                    }
                };
                if let Some(parent) = out_p.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                }
                if asm {
                    fs::write(&out_p, spirv::disassemble(words))
                        .map_err(|e| format!("failed to write `{}`: {e}", out_p.display()))?;
                } else {
                    let mut bytes = Vec::with_capacity(words.len() * 4);
                    for w in words {
                        bytes.extend_from_slice(&w.to_le_bytes());
                    }
                    fs::write(&out_p, bytes)
                        .map_err(|e| format!("failed to write `{}`: {e}", out_p.display()))?;
                }
                written.push(out_p);
            }
        }
        ShaderTarget::Hlsl => {
            let code = emit_hlsl(&prog, sm);
            let out_p = match output {
                Some(op) => op.to_path_buf(),
                None => input.with_extension("hlsl"),
            };
            if let Some(parent) = out_p.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
            }
            fs::write(&out_p, code).map_err(|e| format!("failed to write `{}`: {e}", out_p.display()))?;
            written.push(out_p);
        }
        ShaderTarget::Glsl => {
            if split_stages {
                let mut struct_map = HashMap::new();
                for s in &prog.structs {
                    struct_map.insert(s.name.clone(), s);
                }
                let (common, base_env) = emit_glsl_common(&prog);
                let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("shader");
                let dir = output
                    .and_then(|o| o.parent())
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| input.parent().unwrap_or_else(|| Path::new(".")));
                fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                for f in &prog.funcs {
                    if let Some(st) = f.stage {
                        let sfx = match st {
                            ShaderStage::Vertex => "vert",
                            ShaderStage::Pixel => "frag",
                            ShaderStage::Compute(_, _, _) => "comp",
                        };
                        let code = emit_glsl_stage_wrapper(
                            &prog,
                            Some(st),
                            &struct_map,
                            &base_env,
                            &common,
                            true,
                        );
                        let out_p = dir.join(format!("{stem}.{sfx}.glsl"));
                        fs::write(&out_p, code)
                            .map_err(|e| format!("failed to write `{}`: {e}", out_p.display()))?;
                        written.push(out_p);
                    }
                }
            } else {
                let code = emit_glsl_combined(&prog);
                let out_p = match output {
                    Some(op) => op.to_path_buf(),
                    None => input.with_extension("glsl"),
                };
                if let Some(parent) = out_p.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                }
                fs::write(&out_p, code)
                    .map_err(|e| format!("failed to write `{}`: {e}", out_p.display()))?;
                written.push(out_p);
            }
        }
    }
    Ok(written)
}
