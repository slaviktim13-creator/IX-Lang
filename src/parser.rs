use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::*;
use crate::lexer::{
    get_source_line, tokenize, CompileError, FloatSuffix, IntSuffix, Span, Token, TokenKind,
};

/// Extra import search roots (dependency packages of an `.ixproj` build).
static SEARCH_ROOTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Register additional directories scanned for `import a::b;`.
pub fn set_search_roots(roots: Vec<PathBuf>) {
    if let Ok(mut g) = SEARCH_ROOTS.lock() {
        *g = roots;
    }
}

fn extra_search_roots() -> Vec<PathBuf> {
    SEARCH_ROOTS.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Persistent AST cache + include-guard state across `.ix` / `.ixh` / `.ixg` / `.ixsh` imports.
#[derive(Default)]
pub struct AstCache {
    modules: HashMap<PathBuf, (String, Program)>,
    pub hits: usize,
    pub misses: usize,
}

#[derive(Debug)]
pub struct LoadedProgram {
    pub program: Program,
    pub sources: HashMap<String, String>,
    pub has_game_modules: bool,
    pub header_files: Vec<PathBuf>,
    pub game_files: Vec<PathBuf>,
    pub source_files: Vec<PathBuf>,
    pub ixsh_files: Vec<PathBuf>,
    pub ixsh_sources: Vec<(String, String)>,
    pub ixcfg_files: Vec<PathBuf>,
    pub ixcfg_schemas: Vec<crate::ixcfg::IxCfgSchema>,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

#[allow(dead_code)]
pub fn load_program_with_imports(entry_path: &Path) -> Result<(Program, HashMap<String, String>), CompileError> {
    let mut cache = AstCache::default();
    let loaded = load_program_bundle(entry_path, &[], &mut cache)?;
    Ok((loaded.program, loaded.sources))
}

pub fn load_program_bundle(
    entry_path: &Path,
    extra_files: &[PathBuf],
    cache: &mut AstCache,
) -> Result<LoadedProgram, CompileError> {
    let mut visited = HashSet::new();
    let mut sources = HashMap::new();
    let mut items = Vec::new();
    let mut meta = LoadedProgram {
        program: Program { items: Vec::new() },
        sources: HashMap::new(),
        has_game_modules: false,
        header_files: Vec::new(),
        game_files: Vec::new(),
        source_files: Vec::new(),
        ixsh_files: Vec::new(),
        ixsh_sources: Vec::new(),
        ixcfg_files: Vec::new(),
        ixcfg_schemas: Vec::new(),
        cache_hits: 0,
        cache_misses: 0,
    };
    load_file_recursive(entry_path, &mut visited, cache, &mut sources, &mut items, &mut meta)?;
    for ef in extra_files {
        load_file_recursive(ef, &mut visited, cache, &mut sources, &mut items, &mut meta)?;
    }
    meta.program = Program { items };
    meta.sources = sources;
    meta.cache_hits = cache.hits;
    meta.cache_misses = cache.misses;
    Ok(meta)
}

fn load_file_recursive(
    path: &Path,
    visited: &mut HashSet<PathBuf>,
    cache: &mut AstCache,
    sources: &mut HashMap<String, String>,
    out_items: &mut Vec<Item>,
    meta: &mut LoadedProgram,
) -> Result<(), CompileError> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // Include guard: prevent circular or duplicate inclusion of `.ixh` / `.ix` / `.ixg` / `.ixsh`.
    if !visited.insert(canon.clone()) {
        cache.hits += 1;
        return Ok(());
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "ixsh" {
        let display = path.to_string_lossy().into_owned();
        let src = fs::read_to_string(path).map_err(|e| {
            CompileError::new(
                Span::new(&display, 1, 1),
                format!("cannot read `.ixsh` script `{display}`: {e}"),
                None,
            )
        })?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("script")
            .to_string();
        sources.insert(display, src.clone());
        meta.ixsh_files.push(path.to_path_buf());
        meta.ixsh_sources.push((stem, src));
        return Ok(());
    }
    match ext.as_str() {
        "ixh" => meta.header_files.push(path.to_path_buf()),
        "ixg" => {
            meta.has_game_modules = true;
            meta.game_files.push(path.to_path_buf());
        }
        _ => meta.source_files.push(path.to_path_buf()),
    }

    let display = path.to_string_lossy().into_owned();
    let (source, prog) = if let Some((cached_src, cached_ast)) = cache.modules.get(&canon) {
        cache.hits += 1;
        (cached_src.clone(), cached_ast.clone())
    } else {
        cache.misses += 1;
        let src = fs::read_to_string(path).map_err(|e| {
            CompileError::new(
                Span::new(&display, 1, 1),
                format!("cannot read source file `{display}`: {e}"),
                None,
            )
        })?;
        let tokens = tokenize(&display, &src)?;
        let mut parser = Parser::new(&display, &src, tokens);
        let ast = parser.parse_program()?;
        cache.modules.insert(canon.clone(), (src.clone(), ast.clone()));
        (src, ast)
    };
    sources.insert(display.clone(), source.clone());

    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    for item in prog.items {
        if let Item::Config { name, path: cfg_rel, span } = item {
            let cfg_path = base_dir.join(&cfg_rel);
            if !cfg_path.exists() {
                return Err(CompileError::new(
                    span,
                    format!("config file `{cfg_rel}` not found at `{}`", cfg_path.display()),
                    get_source_line(&source, 1),
                ));
            }
            let (cfg_src, schema) = crate::ixcfg::load_and_parse(&name, &cfg_path)?;
            let cfg_disp = cfg_path.to_string_lossy().into_owned();
            sources.insert(cfg_disp.clone(), cfg_src);
            let gen_ix = crate::ixcfg::desugar_to_ix_source(&schema);
            let gen_toks = tokenize(&cfg_disp, &gen_ix)?;
            let mut gen_parser = Parser::new(&cfg_disp, &gen_ix, gen_toks);
            let gen_prog = gen_parser.parse_program()?;
            out_items.extend(gen_prog.items);
            meta.ixcfg_files.push(cfg_path);
            meta.ixcfg_schemas.push(schema);
        } else if let Item::Import(target, span) = item {
            // 1) Bundled standard library: `import std::math3d;`
            if let Some(m) = crate::stdlib::get(&target) {
                load_virtual(
                    m.name, m.source, visited, cache, sources, out_items, meta,
                )?;
                continue;
            }
            // 2) Hierarchical module path: `import my_lib::net;` -> my_lib/net.ix
            let resolved_target: String = if target.contains("::") && !target.contains('.') {
                target.replace("::", "/")
            } else {
                target.clone()
            };
            let mut imp_path = base_dir.join(&resolved_target);
            if imp_path.extension().is_none() {
                for try_ext in ["ix", "ixh", "ixg", "ixsh"] {
                    let cand = imp_path.with_extension(try_ext);
                    if cand.exists() {
                        imp_path = cand;
                        break;
                    }
                }
                if imp_path.extension().is_none() {
                    imp_path.set_extension("ix");
                }
            }
            if !imp_path.exists() {
                // v1.4.0: fall back to the registered dependency search roots
                for root in extra_search_roots() {
                    let cand = root.join(&resolved_target);
                    let mut cand = cand.clone();
                    if cand.extension().is_none() {
                        for try_ext in ["ix", "ixh", "ixg", "ixsh"] {
                            let c = cand.with_extension(try_ext);
                            if c.exists() {
                                cand = c;
                                break;
                            }
                        }
                    }
                    if cand.exists() {
                        imp_path = cand;
                        break;
                    }
                }
            }
            if imp_path.exists() {
                load_file_recursive(&imp_path, visited, cache, sources, out_items, meta)?;
            } else {
                // Allow `import std;` as built-in standard library module.
                if target == "std" || target == "std.ix" {
                    continue;
                }
                return Err(CompileError::new(
                    span,
                    format!("imported module `{target}` not found at `{}`", imp_path.display()),
                    get_source_line(&source, 1),
                ));
            }
        } else {
            out_items.push(item);
        }
    }
    Ok(())
}

/// Load a bundled standard-library module from memory (no filesystem access).
fn load_virtual(
    display: &'static str,
    source: &'static str,
    visited: &mut HashSet<PathBuf>,
    cache: &mut AstCache,
    sources: &mut HashMap<String, String>,
    out_items: &mut Vec<Item>,
    meta: &mut LoadedProgram,
) -> Result<(), CompileError> {
    let key = PathBuf::from(format!("<stdlib>/{display}"));
    if !visited.insert(key.clone()) {
        cache.hits += 1;
        return Ok(());
    }
    let (src, prog) = if let Some((cached_src, cached_ast)) = cache.modules.get(&key) {
        cache.hits += 1;
        (cached_src.clone(), cached_ast.clone())
    } else {
        cache.misses += 1;
        let tokens = tokenize(display, source)?;
        let mut parser = Parser::new(display, source, tokens);
        let ast = parser.parse_program()?;
        cache.modules.insert(key.clone(), (source.to_string(), ast.clone()));
        (source.to_string(), ast)
    };
    sources.insert(display.to_string(), src);
    meta.source_files.push(PathBuf::from(format!("<stdlib>/{display}")));
    for item in prog.items {
        match item {
            Item::Import(target, span) => {
                if let Some(m) = crate::stdlib::get(&target) {
                    load_virtual(m.name, m.source, visited, cache, sources, out_items, meta)?;
                } else {
                    return Err(CompileError::new(
                        span,
                        format!("standard-library module `{display}` cannot import `{target}`"),
                        get_source_line(source, 1),
                    ));
                }
            }
            other => out_items.push(other),
        }
    }
    Ok(())
}

pub struct Parser<'a> {
    file: &'a str,
    source: &'a str,
    tokens: Vec<Token>,
    pos: usize,
}

/// Stable, path-safe tag used inside synthesized callee names such as
/// `chan::i32` / `chan::f32x8`.
pub fn type_tag(t: &Type) -> String {
    t.display_name()
}

impl<'a> Parser<'a> {
    pub fn new(file: &'a str, source: &'a str, tokens: Vec<Token>) -> Self {
        Self {
            file,
            source,
            tokens,
            pos: 0,
        }
    }

    fn cur(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn advance(&mut self) -> Token {
        let tok = self.cur().clone();
        if self.pos < self.tokens.len().saturating_sub(1) {
            self.pos += 1;
        }
        tok
    }

    fn err(&self, span: &Span, msg: impl Into<String>) -> CompileError {
        CompileError::new(span.clone(), msg, get_source_line(self.source, span.line))
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<Token, CompileError> {
        if &self.cur().kind == kind {
            Ok(self.advance())
        } else {
            Err(self.err(
                &self.cur().span,
                format!("expected `{kind:?}`, found `{:?}`", self.cur().kind),
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), CompileError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Ident(name) => Ok((name, tok.span)),
            other => Err(self.err(&tok.span, format!("expected identifier, found `{other:?}`"))),
        }
    }

    fn parse_program(&mut self) -> Result<Program, CompileError> {
        let mut items = Vec::new();
        while self.cur().kind != TokenKind::Eof {
            items.push(self.parse_item()?);
        }
        let _ = self.file;
        Ok(Program { items })
    }

    fn parse_item(&mut self) -> Result<Item, CompileError> {
        let is_pub = if self.cur().kind == TokenKind::Pub {
            self.advance();
            true
        } else {
            false
        };

        match self.cur().kind.clone() {
            TokenKind::Import => {
                let sp = self.advance().span;
                let mut path = match self.advance().kind {
                    TokenKind::StrLit(s) => s,
                    TokenKind::Ident(s) => s,
                    other => {
                        return Err(self.err(
                            &sp,
                            format!("expected module path after `import`, found `{other:?}`"),
                        ))
                    }
                };
                // Hierarchical module paths: `import std::math3d;`
                while self.cur().kind == TokenKind::ColonColon {
                    self.advance();
                    path.push_str("::");
                    match self.advance().kind {
                        TokenKind::Ident(seg) => path.push_str(&seg),
                        // Keyword-named modules: `std::simd`, `std::match`, ...
                        TokenKind::Simd => path.push_str("simd"),
                        TokenKind::Parallel => path.push_str("parallel"),
                        TokenKind::Each => path.push_str("each"),
                        TokenKind::In => path.push_str("in"),
                        TokenKind::Match => path.push_str("match"),
                        TokenKind::Mut => path.push_str("mut"),
                        TokenKind::Const => path.push_str("const"),
                        TokenKind::Struct => path.push_str("struct"),
                        TokenKind::Impl => path.push_str("impl"),
                        TokenKind::Soa => path.push_str("soa"),
                        TokenKind::Arena => path.push_str("arena"),
                        TokenKind::Extern => path.push_str("extern"),
                        TokenKind::As => path.push_str("as"),
                        TokenKind::Pub => path.push_str("pub"),
                        TokenKind::SelfKw => path.push_str("self"),
                        other => {
                            return Err(self.err(
                                &sp,
                                format!("expected module segment after `::`, found `{other:?}`"),
                            ))
                        }
                    }
                }
                self.expect(&TokenKind::Semicolon)?;
                Ok(Item::Import(path, sp))
            }
            TokenKind::Ident(ref kw) if kw == "config" => {
                let sp = self.advance().span;
                let (name, _) = self.expect_ident()?;
                let (from_kw, fsp) = self.expect_ident()?;
                if from_kw != "from" {
                    return Err(self.err(&fsp, format!("expected `from` after `config {name}`, found `{from_kw}`")));
                }
                let path = match self.advance().kind {
                    TokenKind::StrLit(s) => s,
                    other => return Err(self.err(&sp, format!("expected `.ixcfg` path string after `from`, found `{other:?}`"))),
                };
                if self.cur().kind == TokenKind::Semicolon {
                    self.advance();
                }
                Ok(Item::Config { name, path, span: sp })
            }
            TokenKind::Const => Ok(Item::Const(self.parse_const()?)),
            TokenKind::Struct => Ok(Item::Struct(self.parse_struct()?)),
            TokenKind::Impl => Ok(Item::Impl(self.parse_impl()?)),
            TokenKind::Soa => Ok(Item::Soa(self.parse_soa()?)),
            TokenKind::Extern => {
                let sp = self.advance().span;
                let abi_str = match self.advance().kind {
                    TokenKind::StrLit(s) => s,
                    other => {
                        return Err(self.err(
                            &sp,
                            format!("expected ABI string (\"C\" or \"system\"), found `{other:?}`"),
                        ))
                    }
                };
                let abi = match abi_str.as_str() {
                    "C" => Abi::C,
                    "system" => Abi::System,
                    other => {
                        return Err(self.err(&sp, format!("unsupported ABI `\"{other}\"` (use \"C\" or \"system\")")))
                    }
                };
                self.expect(&TokenKind::Fn)?;
                let (name, fn_span) = self.expect_ident()?;
                let params = self.parse_params()?;
                let ret_ty = if self.cur().kind == TokenKind::Arrow {
                    self.advance();
                    self.parse_type()?
                } else {
                    Type::Void
                };
                if self.cur().kind == TokenKind::Semicolon {
                    self.advance();
                    Ok(Item::ExternFn(ExternFnDecl {
                        abi,
                        name,
                        params,
                        ret_ty,
                        span: fn_span,
                    }))
                } else {
                    let body = self.parse_block()?;
                    Ok(Item::Fn(FnDecl {
                        name,
                        params,
                        ret_ty,
                        body,
                        abi,
                        is_pub,
                        span: fn_span,
                    }))
                }
            }
            TokenKind::Fn => {
                let sp = self.advance().span;
                let (name, _) = self.expect_ident()?;
                let params = self.parse_params()?;
                let ret_ty = if self.cur().kind == TokenKind::Arrow {
                    self.advance();
                    self.parse_type()?
                } else {
                    Type::Void
                };
                if self.cur().kind == TokenKind::Semicolon {
                    // Forward prototype declaration (commonly used inside `.ixh` headers).
                    self.advance();
                    Ok(Item::FnProto(FnProtoDecl {
                        name,
                        params,
                        ret_ty,
                        abi: Abi::Ix,
                        is_pub,
                        span: sp,
                    }))
                } else {
                    let body = self.parse_block()?;
                    Ok(Item::Fn(FnDecl {
                        name,
                        params,
                        ret_ty,
                        body,
                        abi: Abi::Ix,
                        is_pub,
                        span: sp,
                    }))
                }
            }
            other => Err(self.err(
                &self.cur().span,
                format!("unexpected top-level token `{other:?}`"),
            )),
        }
    }

    fn parse_const(&mut self) -> Result<ConstDecl, CompileError> {
        let sp = self.expect(&TokenKind::Const)?.span;
        let (name, _) = self.expect_ident()?;
        let ty = if self.cur().kind == TokenKind::Colon {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq)?;
        let value = self.parse_expr(true)?;
        self.expect(&TokenKind::Semicolon)?;
        Ok(ConstDecl {
            name,
            ty,
            value,
            span: sp,
        })
    }

    fn parse_struct(&mut self) -> Result<StructDecl, CompileError> {
        let sp = self.expect(&TokenKind::Struct)?.span;
        let (name, _) = self.expect_ident()?;
        let fields = self.parse_field_list()?;
        Ok(StructDecl {
            name,
            fields,
            span: sp,
        })
    }

    fn parse_soa(&mut self) -> Result<SoaDecl, CompileError> {
        let sp = self.expect(&TokenKind::Soa)?.span;
        let (name, _) = self.expect_ident()?;
        let fields = self.parse_field_list()?;
        Ok(SoaDecl {
            name,
            fields,
            span: sp,
        })
    }

    fn parse_field_list(&mut self) -> Result<Vec<FieldDecl>, CompileError> {
        self.expect(&TokenKind::LBrace)?;
        let mut fields = Vec::new();
        while self.cur().kind != TokenKind::RBrace && self.cur().kind != TokenKind::Eof {
            let (name, span) = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            fields.push(FieldDecl { name, ty, span });
            if self.cur().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(fields)
    }

    fn parse_impl(&mut self) -> Result<ImplBlock, CompileError> {
        let sp = self.expect(&TokenKind::Impl)?.span;
        let (target, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        while self.cur().kind != TokenKind::RBrace && self.cur().kind != TokenKind::Eof {
            let is_pub = if self.cur().kind == TokenKind::Pub {
                self.advance();
                true
            } else {
                false
            };
            methods.push(self.parse_fn(Abi::Ix, is_pub)?);
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(ImplBlock {
            target,
            methods,
            span: sp,
        })
    }

    fn parse_fn(&mut self, abi: Abi, is_pub: bool) -> Result<FnDecl, CompileError> {
        self.expect(&TokenKind::Fn)?;
        let (name, span) = self.expect_ident()?;
        let params = self.parse_params()?;
        let ret_ty = if self.cur().kind == TokenKind::Arrow {
            self.advance();
            self.parse_type()?
        } else {
            Type::Void
        };
        let body = self.parse_block()?;
        Ok(FnDecl {
            name,
            params,
            ret_ty,
            body,
            abi,
            is_pub,
            span,
        })
    }

    fn parse_params(&mut self) -> Result<Vec<Param>, CompileError> {
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        while self.cur().kind != TokenKind::RParen && self.cur().kind != TokenKind::Eof {
            // Support `&self`, `&mut self`, `self` in impl methods.
            if self.cur().kind == TokenKind::Amp {
                let sp = self.advance().span;
                let is_mut = if self.cur().kind == TokenKind::Mut {
                    self.advance();
                    true
                } else {
                    false
                };
                if self.cur().kind == TokenKind::SelfKw {
                    self.advance();
                    params.push(Param {
                        name: "self".into(),
                        ty: Type::Unknown, // resolved by sema from impl target
                        is_mut,
                        span: sp,
                    });
                    if self.cur().kind == TokenKind::Comma {
                        self.advance();
                    }
                    continue;
                }
                return Err(self.err(&sp, "expected `self` after `&` in parameter list"));
            }
            if self.cur().kind == TokenKind::SelfKw {
                let sp = self.advance().span;
                params.push(Param {
                    name: "self".into(),
                    ty: Type::Unknown,
                    is_mut: false,
                    span: sp,
                });
                if self.cur().kind == TokenKind::Comma {
                    self.advance();
                }
                continue;
            }

            let is_mut = if self.cur().kind == TokenKind::Mut {
                self.advance();
                true
            } else {
                false
            };
            let (name, span) = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            params.push(Param {
                name,
                ty,
                is_mut,
                span,
            });
            if self.cur().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(params)
    }

    fn parse_type(&mut self) -> Result<Type, CompileError> {
        match self.cur().kind.clone() {
            TokenKind::Star => {
                self.advance();
                Ok(Type::Ptr(Box::new(self.parse_type()?)))
            }
            TokenKind::LBracket => {
                self.advance();
                let inner = self.parse_type()?;
                self.expect(&TokenKind::RBracket)?;
                Ok(Type::Array(Box::new(inner)))
            }
            TokenKind::Arena => {
                self.advance();
                Ok(Type::Arena)
            }
            TokenKind::Ident(name) => {
                self.advance();
                // Generic containers: `chan<i32>`, `JoinHandle<f32>`
                if (name == "chan" || name == "JoinHandle" || name == "Join")
                    && self.cur().kind == TokenKind::Lt
                {
                    self.advance();
                    let inner = self.parse_type()?;
                    if self.cur().kind == TokenKind::Gt {
                        self.advance();
                    } else if self.cur().kind == TokenKind::Shr {
                        // `chan<chan<T>>` tokenizes as `>>`; treat as two closers.
                        return Err(self.err(
                            &self.cur().span,
                            "nested generic types must be spaced: `chan<chan<T> >`".to_string(),
                        ));
                    } else {
                        return Err(self.err(&self.cur().span, "expected `>` closing a generic type".to_string()));
                    }
                    return Ok(if name == "chan" {
                        Type::Chan(Box::new(inner))
                    } else {
                        Type::Handle(Box::new(inner))
                    });
                }
                Ok(match name.as_str() {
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
                    "f32x4" => Type::F32x4,
                    "f32x8" => Type::F32x8,
                    "bool" => Type::Bool,
                    "str" => Type::Str,
                    "void" => Type::Void,
                    "arena" => Type::Arena,
                    other => Type::Struct(other.to_string()),
                })
            }
            other => Err(self.err(&self.cur().span, format!("expected type, found `{other:?}`"))),
        }
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, CompileError> {
        self.expect(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while self.cur().kind != TokenKind::RBrace && self.cur().kind != TokenKind::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, CompileError> {
        match self.cur().kind.clone() {
            TokenKind::Let => {
                let sp = self.advance().span;
                let is_mut = if self.cur().kind == TokenKind::Mut {
                    self.advance();
                    true
                } else {
                    false
                };
                let (name, _) = if self.cur().kind == TokenKind::Underscore {
                    let dsp = self.advance().span;
                    (format!("_ix_discard_{}_{}", dsp.line, dsp.col), dsp)
                } else {
                    self.expect_ident()?
                };
                let ty = if self.cur().kind == TokenKind::Colon {
                    self.advance();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq)?;
                let init = self.parse_expr(true)?;
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::Let {
                    name,
                    is_mut,
                    ty,
                    init,
                    span: sp,
                })
            }
            TokenKind::Arena => {
                let sp = self.advance().span;
                let (name, _) = self.expect_ident()?;
                self.expect(&TokenKind::Eq)?;
                let capacity = self.parse_expr(true)?;
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::ArenaDecl {
                    name,
                    capacity,
                    span: sp,
                })
            }
            TokenKind::If => self.parse_if(),
            TokenKind::While => {
                let sp = self.advance().span;
                let cond = self.parse_expr(false)?;
                let body = self.parse_block()?;
                Ok(Stmt::While {
                    cond,
                    body,
                    span: sp,
                })
            }
            TokenKind::For => {
                let sp = self.advance().span;
                let (var, _) = self.expect_ident()?;
                self.expect(&TokenKind::In)?;
                let start = self.parse_expr(false)?;
                self.expect(&TokenKind::DotDot)?;
                let end = self.parse_expr(false)?;
                let body = self.parse_block()?;
                Ok(Stmt::ForRange {
                    var,
                    start,
                    end,
                    body,
                    span: sp,
                })
            }
            TokenKind::Simd | TokenKind::Parallel => {
                let parallel = self.cur().kind == TokenKind::Parallel;
                let sp = self.advance().span;
                self.expect(&TokenKind::Each)?;
                let (var, _) = self.expect_ident()?;
                self.expect(&TokenKind::In)?;
                let (table, _) = self.expect_ident()?;
                let body = self.parse_block()?;
                Ok(Stmt::SimdEach {
                    parallel,
                    var,
                    table,
                    body,
                    span: sp,
                })
            }
            TokenKind::Match => self.parse_match(),
            TokenKind::Return => {
                let sp = self.advance().span;
                let value = if self.cur().kind == TokenKind::Semicolon {
                    None
                } else {
                    Some(self.parse_expr(true)?)
                };
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::Return { value, span: sp })
            }
            TokenKind::Break => {
                let sp = self.advance().span;
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::Break(sp))
            }
            TokenKind::Continue => {
                let sp = self.advance().span;
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::Continue(sp))
            }
            _ => {
                let expr = self.parse_expr(true)?;
                let op = match self.cur().kind {
                    TokenKind::Eq => Some(AssignOp::Eq),
                    TokenKind::PlusEq => Some(AssignOp::PlusEq),
                    TokenKind::MinusEq => Some(AssignOp::MinusEq),
                    TokenKind::StarEq => Some(AssignOp::StarEq),
                    TokenKind::SlashEq => Some(AssignOp::SlashEq),
                    _ => None,
                };
                if let Some(op) = op {
                    let sp = self.advance().span;
                    let value = self.parse_expr(true)?;
                    self.expect(&TokenKind::Semicolon)?;
                    Ok(Stmt::Assign {
                        target: expr,
                        op,
                        value,
                        span: sp,
                    })
                } else {
                    self.expect(&TokenKind::Semicolon)?;
                    Ok(Stmt::Expr(expr))
                }
            }
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, CompileError> {
        let sp = self.expect(&TokenKind::If)?.span;
        let cond = self.parse_expr(false)?;
        let then_body = self.parse_block()?;
        let else_body = if self.cur().kind == TokenKind::Else {
            self.advance();
            if self.cur().kind == TokenKind::If {
                vec![self.parse_if()?]
            } else {
                self.parse_block()?
            }
        } else {
            Vec::new()
        };
        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
            span: sp,
        })
    }

    fn parse_match(&mut self) -> Result<Stmt, CompileError> {
        let sp = self.expect(&TokenKind::Match)?.span;
        let expr = self.parse_expr(false)?;
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        while self.cur().kind != TokenKind::RBrace && self.cur().kind != TokenKind::Eof {
            let asp = self.cur().span.clone();
            let pattern = match self.advance().kind {
                TokenKind::IntLit(v, _) => MatchPattern::Int(v),
                TokenKind::Minus => match self.advance().kind {
                    TokenKind::IntLit(v, _) => MatchPattern::Int(-v),
                    other => {
                        return Err(self.err(&asp, format!("expected integer after `-` in match arm, found `{other:?}`")))
                    }
                },
                TokenKind::BoolLit(b) => MatchPattern::Bool(b),
                TokenKind::StrLit(s) => MatchPattern::Str(s),
                TokenKind::Underscore => MatchPattern::Wildcard,
                other => {
                    return Err(self.err(&asp, format!("invalid match pattern `{other:?}`")))
                }
            };
            self.expect(&TokenKind::FatArrow)?;
            let body = if self.cur().kind == TokenKind::LBrace {
                self.parse_block()?
            } else if self.cur().kind == TokenKind::Return {
                let rsp = self.advance().span;
                let value = if self.cur().kind == TokenKind::Comma
                    || self.cur().kind == TokenKind::RBrace
                {
                    None
                } else {
                    Some(self.parse_expr(true)?)
                };
                vec![Stmt::Return { value, span: rsp }]
            } else if self.cur().kind == TokenKind::Break {
                vec![Stmt::Break(self.advance().span)]
            } else if self.cur().kind == TokenKind::Continue {
                vec![Stmt::Continue(self.advance().span)]
            } else {
                let e = self.parse_expr(true)?;
                vec![Stmt::Expr(e)]
            };
            if self.cur().kind == TokenKind::Comma {
                self.advance();
            }
            arms.push(MatchArm {
                pattern,
                body,
                span: asp,
            });
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(Stmt::Match {
            expr,
            arms,
            span: sp,
        })
    }

    fn parse_expr(&mut self, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        self.parse_bin(0, allow_struct_lit)
    }

    fn bin_prec(kind: &TokenKind) -> Option<(u8, BinOp)> {
        Some(match kind {
            TokenKind::OrOr => (1, BinOp::Or),
            TokenKind::AndAnd => (2, BinOp::And),
            TokenKind::Pipe => (3, BinOp::BitOr),
            TokenKind::Caret => (4, BinOp::BitXor),
            TokenKind::Amp => (5, BinOp::BitAnd),
            TokenKind::EqEq => (6, BinOp::Eq),
            TokenKind::BangEq => (6, BinOp::Ne),
            TokenKind::Lt => (7, BinOp::Lt),
            TokenKind::LtEq => (7, BinOp::Le),
            TokenKind::Gt => (7, BinOp::Gt),
            TokenKind::GtEq => (7, BinOp::Ge),
            TokenKind::Shl => (8, BinOp::Shl),
            TokenKind::Shr => (8, BinOp::Shr),
            TokenKind::Plus => (9, BinOp::Add),
            TokenKind::Minus => (9, BinOp::Sub),
            TokenKind::Star => (10, BinOp::Mul),
            TokenKind::Slash => (10, BinOp::Div),
            TokenKind::Percent => (10, BinOp::Mod),
            _ => return None,
        })
    }

    fn parse_bin(&mut self, min_prec: u8, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        let mut left = self.parse_cast(allow_struct_lit)?;
        while let Some((prec, op)) = Self::bin_prec(&self.cur().kind) {
            if prec < min_prec {
                break;
            }
            let sp = self.advance().span;
            let right = self.parse_bin(prec + 1, allow_struct_lit)?;
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span: sp,
            };
        }
        Ok(left)
    }

    fn parse_cast(&mut self, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        let mut expr = self.parse_unary(allow_struct_lit)?;
        while self.cur().kind == TokenKind::As {
            let sp = self.advance().span;
            let ty = self.parse_type()?;
            expr = Expr {
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    ty,
                },
                span: sp,
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        let sp = self.cur().span.clone();
        match self.cur().kind {
            TokenKind::Minus => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(self.parse_unary(allow_struct_lit)?),
                    },
                    span: sp,
                })
            }
            TokenKind::Bang => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(self.parse_unary(allow_struct_lit)?),
                    },
                    span: sp,
                })
            }
            TokenKind::Star => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Deref,
                        expr: Box::new(self.parse_unary(allow_struct_lit)?),
                    },
                    span: sp,
                })
            }
            TokenKind::Amp => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::AddrOf,
                        expr: Box::new(self.parse_unary(allow_struct_lit)?),
                    },
                    span: sp,
                })
            }
            TokenKind::Ident(ref kw) if kw == "spawn" => {
                // `spawn work(a, b)` -> Call { callee: "spawn::work" }
                let is_spawn = matches!(self.peek(1).kind, TokenKind::Ident(_))
                    && matches!(self.peek(2).kind, TokenKind::LParen);
                if is_spawn {
                    self.advance(); // spawn
                    let (name, nsp) = self.expect_ident()?;
                    if self.cur().kind != TokenKind::LParen {
                        return Err(self.err(&nsp, "expected `(` after `spawn <fn>`".to_string()));
                    }
                    let args = self.parse_args()?;
                    return Ok(Expr {
                        kind: ExprKind::Call {
                            callee: format!("spawn::{name}"),
                            args,
                        },
                        span: sp,
                    });
                }
                self.parse_postfix(allow_struct_lit)
            }
            _ => self.parse_postfix(allow_struct_lit),
        }
    }

    fn parse_postfix(&mut self, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        let mut expr = self.parse_primary(allow_struct_lit)?;
        loop {
            match self.cur().kind.clone() {
                TokenKind::Dot => {
                    let sp = self.advance().span;
                    let (field, _) = self.expect_ident()?;
                    // Special syntax: `arena.alloc<T>(count)`
                    if field == "alloc" && self.cur().kind == TokenKind::Lt {
                        self.advance();
                        let ty = self.parse_type()?;
                        self.expect(&TokenKind::Gt)?;
                        self.expect(&TokenKind::LParen)?;
                        let count = self.parse_expr(true)?;
                        self.expect(&TokenKind::RParen)?;
                        if let ExprKind::Ident(arena_name) = expr.kind {
                            expr = Expr {
                                kind: ExprKind::ArenaAlloc {
                                    arena: arena_name,
                                    ty,
                                    count: Box::new(count),
                                },
                                span: sp,
                            };
                            continue;
                        }
                        return Err(self.err(&sp, "`alloc<T>` must be called on an arena variable"));
                    }
                    if self.cur().kind == TokenKind::LParen {
                        let args = self.parse_args()?;
                        // Support `AppCfg.load("x.ixcfg")`, `AppCfg.save(cfg, "x.ixcfg")`, `AppCfg.default()`
                        if let ExprKind::Ident(ref rname) = expr.kind {
                            if rname.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false)
                                && matches!(field.as_str(), "load" | "save" | "default")
                            {
                                expr = Expr {
                                    kind: ExprKind::Call {
                                        callee: format!("{rname}_{field}"),
                                        args,
                                    },
                                    span: sp,
                                };
                                continue;
                            }
                            // Support `AppCfg.get_<list>(idx)`
                            if rname.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false)
                                && field.starts_with("get_")
                            {
                                expr = Expr {
                                    kind: ExprKind::Call {
                                        callee: format!("{rname}_{field}"),
                                        args,
                                    },
                                    span: sp,
                                };
                                continue;
                            }
                        }
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: field,
                                args,
                            },
                            span: sp,
                        };
                    } else {
                        expr = Expr {
                            kind: ExprKind::FieldAccess {
                                object: Box::new(expr),
                                field,
                            },
                            span: sp,
                        };
                    }
                }
                TokenKind::LBracket => {
                    let sp = self.advance().span;
                    let index = self.parse_expr(true)?;
                    self.expect(&TokenKind::RBracket)?;
                    expr = Expr {
                        kind: ExprKind::Index {
                            object: Box::new(expr),
                            index: Box::new(index),
                        },
                        span: sp,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, CompileError> {
        self.expect(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while self.cur().kind != TokenKind::RParen && self.cur().kind != TokenKind::Eof {
            args.push(self.parse_expr(true)?);
            if self.cur().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(args)
    }

    fn parse_primary(&mut self, allow_struct_lit: bool) -> Result<Expr, CompileError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::IntLit(v, suf) => {
                let ty = match suf {
                    IntSuffix::I8 => Type::I8,
                    IntSuffix::I16 => Type::I16,
                    IntSuffix::I32 => Type::I32,
                    IntSuffix::I64 => Type::I64,
                    IntSuffix::U8 => Type::U8,
                    IntSuffix::U16 => Type::U16,
                    IntSuffix::U32 => Type::U32,
                    IntSuffix::U64 => Type::U64,
                    IntSuffix::None => Type::Unknown,
                };
                Ok(Expr {
                    kind: ExprKind::IntLit(v, ty),
                    span: tok.span,
                })
            }
            TokenKind::FloatLit(v, suf) => {
                let ty = match suf {
                    FloatSuffix::F32 => Type::F32,
                    FloatSuffix::F64 => Type::F64,
                    FloatSuffix::None => Type::Unknown,
                };
                Ok(Expr {
                    kind: ExprKind::FloatLit(v, ty),
                    span: tok.span,
                })
            }
            TokenKind::BoolLit(b) => Ok(Expr {
                kind: ExprKind::BoolLit(b),
                span: tok.span,
            }),
            TokenKind::StrLit(s) => Ok(Expr {
                kind: ExprKind::StrLit(s),
                span: tok.span,
            }),
            TokenKind::Null => Ok(Expr {
                kind: ExprKind::Null,
                span: tok.span,
            }),
            TokenKind::SelfKw => Ok(Expr {
                kind: ExprKind::Ident("self".into()),
                span: tok.span,
            }),
            TokenKind::Pipe => {
                // Non-capturing closure: `|i| { ... }`, `|i: i64| expr`
                let mut params: Vec<Param> = Vec::new();
                while self.cur().kind != TokenKind::Pipe && self.cur().kind != TokenKind::Eof {
                    let is_mut = if self.cur().kind == TokenKind::Mut {
                        self.advance();
                        true
                    } else {
                        false
                    };
                    let (pname, psp) = self.expect_ident()?;
                    let pty = if self.cur().kind == TokenKind::Colon {
                        self.advance();
                        self.parse_type()?
                    } else {
                        Type::I64
                    };
                    params.push(Param {
                        name: pname,
                        ty: pty,
                        is_mut,
                        span: psp,
                    });
                    if self.cur().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(&TokenKind::Pipe)?;
                let ret_ty = if self.cur().kind == TokenKind::Arrow {
                    self.advance();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                let body = if self.cur().kind == TokenKind::LBrace {
                    self.parse_block()?
                } else {
                    vec![Stmt::Return {
                        value: Some(self.parse_expr(true)?),
                        span: tok.span.clone(),
                    }]
                };
                Ok(Expr {
                    kind: ExprKind::Lambda { params, body, ret_ty },
                    span: tok.span,
                })
            }
            TokenKind::LParen => {
                let inner = self.parse_expr(true)?;
                self.expect(&TokenKind::RParen)?;
                Ok(inner)
            }
            TokenKind::LBracket => {
                let mut elems = Vec::new();
                while self.cur().kind != TokenKind::RBracket && self.cur().kind != TokenKind::Eof {
                    elems.push(self.parse_expr(true)?);
                    if self.cur().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(&TokenKind::RBracket)?;
                Ok(Expr {
                    kind: ExprKind::ArrayLit(elems),
                    span: tok.span,
                })
            }
            TokenKind::Ident(name) => {
                // Static path call: `Type::method(...)` (e.g. `Agents::new(20000)` or `Vec2::new(x, y)` or `std::sin(x)`)
                if self.cur().kind == TokenKind::ColonColon {
                    self.advance();
                    let (member, _) = self.expect_ident()?;
                    let args = self.parse_args()?;
                    if member == "new" && args.len() == 1 && self.peek(0).kind != TokenKind::Dot {
                        // Sema distinguishes Struct::new vs Soa::new(count).
                    }
                    let callee = if name == "std" {
                        member
                    } else {
                        format!("{name}::{member}")
                    };
                    return Ok(Expr {
                        kind: ExprKind::Call { callee, args },
                        span: tok.span,
                    });
                }
                // Generic call: `chan<i32>()`
                if (name == "chan" || name == "JoinHandle") && self.cur().kind == TokenKind::Lt {
                    self.advance();
                    let inner = self.parse_type()?;
                    if self.cur().kind != TokenKind::Gt {
                        return Err(self.err(&self.cur().span, "expected `>` after the type parameter".to_string()));
                    }
                    self.advance();
                    let args = self.parse_args()?;
                    return Ok(Expr {
                        kind: ExprKind::Call {
                            callee: format!("chan::{}", type_tag(&inner)),
                            args,
                        },
                        span: tok.span,
                    });
                }
                // Regular call
                if self.cur().kind == TokenKind::LParen {
                    let args = self.parse_args()?;
                    return Ok(Expr {
                        kind: ExprKind::Call { callee: name, args },
                        span: tok.span,
                    });
                }
                // Struct literal `Name { field: expr, ... }`
                if allow_struct_lit
                    && self.cur().kind == TokenKind::LBrace
                    && (matches!(self.peek(1).kind, TokenKind::RBrace)
                        || (matches!(self.peek(1).kind, TokenKind::Ident(_))
                            && self.peek(2).kind == TokenKind::Colon))
                {
                    self.advance();
                    let mut fields = Vec::new();
                    while self.cur().kind != TokenKind::RBrace && self.cur().kind != TokenKind::Eof {
                        let (fname, _) = self.expect_ident()?;
                        self.expect(&TokenKind::Colon)?;
                        let fval = self.parse_expr(true)?;
                        fields.push((fname, fval));
                        if self.cur().kind == TokenKind::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBrace)?;
                    return Ok(Expr {
                        kind: ExprKind::StructInit { name, fields },
                        span: tok.span,
                    });
                }
                Ok(Expr {
                    kind: ExprKind::Ident(name),
                    span: tok.span,
                })
            }
            other => Err(self.err(
                &tok.span,
                format!("unexpected expression token `{other:?}`"),
            )),
        }
    }
}
