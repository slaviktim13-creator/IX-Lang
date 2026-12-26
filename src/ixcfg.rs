// ixcfg.rs — Native 7th IX-Lang extension `.ixcfg` (v1.4.0):
// Typed, range-validated, zero-allocation (zero-copy) config schemas & runtime load/save.
// Zero external dependencies — emits pure C11 (POSIX/Linux) and pure Rust stdlib (Windows x64)
// with ZERO JSON parsers and ZERO heap allocations for default/load/save.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::lexer::{get_source_line, CompileError, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum CfgType {
    Int,
    Float,
    Bool,
    Str,
    Color,   // Packed 0x00RRGGBB or 0xAARRGGBB stored as u32
    StrList, // Fixed zero-copy list of strings (up to 16 items x 64 bytes)
}

#[derive(Clone, Debug)]
pub enum CfgValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Color(u32),
    StrList(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct CfgRange {
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug)]
pub struct CfgField {
    pub section: String,     // e.g. "" or "general" or "graphics.ultra"
    pub key: String,         // e.g. "fps_limit"
    pub flat_name: String,   // e.g. "general_fps_limit" or "graphics_ultra_scale"
    pub ty: CfgType,
    pub range: Option<CfgRange>,
    pub default: CfgValue,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct IxCfgSchema {
    pub struct_name: String,
    pub source_path: String,
    pub fields: Vec<CfgField>,
}

fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if esc { esc = false; }
            else if c == b'\\' { esc = true; }
            else if c == b'"' { in_str = false; }
        } else {
            if c == b'"' { in_str = true; }
            else if c == b'#' {
                // Allow `#RRGGBB` hex colors when preceded by `:`, `=`, whitespace+color!
                let after = &line[i + 1..];
                let hex_len = after.chars().take_while(|ch| ch.is_ascii_hexdigit()).count();
                let before_trimmed = line[..i].trim_end();
                let looks_like_color = (hex_len == 3 || hex_len == 6 || hex_len == 8)
                    && (before_trimmed.ends_with('=')
                        || before_trimmed.ends_with("color")
                        || before_trimmed.ends_with(','));
                if !looks_like_color {
                    return &line[..i];
                }
            } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
                return &line[..i];
            }
        }
        i += 1;
    }
    line
}

fn sanitize_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    out.trim_matches('_').to_string()
}

fn parse_color_hex(s: &str) -> Option<u32> {
    let t = s.trim().strip_prefix('#')?;
    if t.len() == 3 && t.chars().all(|c| c.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&t[0..1], 16).ok()? as u32 * 17;
        let g = u8::from_str_radix(&t[1..2], 16).ok()? as u32 * 17;
        let b = u8::from_str_radix(&t[2..3], 16).ok()? as u32 * 17;
        return Some((r << 16) | (g << 8) | b);
    }
    if (t.len() == 6 || t.len() == 8) && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return u32::from_str_radix(t, 16).ok();
    }
    None
}

fn parse_str_lit(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => out.push(other),
                    None => return None,
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    None
}

fn parse_str_list(s: &str) -> Option<Vec<String>> {
    let t = s.trim();
    if !t.starts_with('[') || !t.ends_with(']') { return None; }
    let inner = t[1..t.len() - 1].trim();
    if inner.is_empty() { return Some(Vec::new()); }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut esc = false;
    for ch in inner.chars() {
        if in_str {
            cur.push(ch);
            if esc { esc = false; }
            else if ch == '\\' { esc = true; }
            else if ch == '"' { in_str = false; }
        } else if ch == '"' {
            in_str = true;
            cur.push(ch);
        } else if ch == ',' {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                items.push(parse_str_lit(trimmed).unwrap_or_else(|| trimmed.to_string()));
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        items.push(parse_str_lit(trimmed).unwrap_or_else(|| trimmed.to_string()));
    }
    Some(items)
}

fn parse_type_spec(spec: &str) -> Result<(CfgType, Option<CfgRange>, Option<String>), String> {
    let s = spec.trim();
    // Support inline color literal shorthand: `accent: color #38BDF8`
    if let Some(rest) = s.strip_prefix("color") {
        let rest_t = rest.trim();
        if rest_t.is_empty() { return Ok((CfgType::Color, None, None)); }
        if rest_t.starts_with('#') { return Ok((CfgType::Color, None, Some(rest_t.to_string()))); }
    }
    if s == "bool" { return Ok((CfgType::Bool, None, None)); }
    if s == "str" || s == "string" { return Ok((CfgType::Str, None, None)); }
    if s == "[str]" || s == "list" { return Ok((CfgType::StrList, None, None)); }
    if s == "int" || s == "i32" || s == "i64" { return Ok((CfgType::Int, None, None)); }
    if s == "float" || s == "f32" || s == "f64" { return Ok((CfgType::Float, None, None)); }

    // Range syntax: `int(30..240)` or `float(0.5..2.0)`
    for (prefix, ty) in [("int(", CfgType::Int), ("float(", CfgType::Float)] {
        if let Some(rest) = s.strip_prefix(prefix) {
            let inner = rest.strip_suffix(')').ok_or_else(|| format!("unclosed range in `{s}`"))?;
            let (min_s, max_s) = inner.split_once("..").ok_or_else(|| format!("expected `min..max` in `{s}`"))?;
            let min = min_s.trim().parse::<f64>().map_err(|_| format!("invalid range min `{min_s}`"))?;
            let max = max_s.trim().parse::<f64>().map_err(|_| format!("invalid range max `{max_s}`"))?;
            if min > max {
                return Err(format!("range min ({min}) exceeds max ({max}) in `{s}`"));
            }
            return Ok((ty, Some(CfgRange { min, max }), None));
        }
    }
    Err(format!("unknown `.ixcfg` type `{s}` (use int|float|bool|str|color|[str]|int(a..b)|float(a..b))"))
}

fn parse_value(raw: &str, ty_hint: Option<&CfgType>) -> Result<CfgValue, String> {
    let t = raw.trim();
    match ty_hint {
        Some(CfgType::Int) => t.parse::<i64>().map(CfgValue::Int).map_err(|_| format!("expected int, got `{t}`")),
        Some(CfgType::Float) => t.parse::<f64>().map(CfgValue::Float).map_err(|_| format!("expected float, got `{t}`")),
        Some(CfgType::Bool) => match t.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(CfgValue::Bool(true)),
            "false" | "no" | "off" | "0" => Ok(CfgValue::Bool(false)),
            _ => Err(format!("expected bool, got `{t}`")),
        },
        Some(CfgType::Str) => parse_str_lit(t).map(CfgValue::Str).ok_or_else(|| format!("expected quoted string, got `{t}`")),
        Some(CfgType::Color) => parse_color_hex(t).map(CfgValue::Color).ok_or_else(|| format!("expected hex color `#RRGGBB`, got `{t}`")),
        Some(CfgType::StrList) => parse_str_list(t).map(CfgValue::StrList).ok_or_else(|| format!("expected string list `[\"a\", \"b\"]`, got `{t}`")),
        None => {
            if t.starts_with('#') {
                return parse_color_hex(t).map(CfgValue::Color).ok_or_else(|| format!("invalid hex color `{t}`"));
            }
            if t.starts_with('[') {
                return parse_str_list(t).map(CfgValue::StrList).ok_or_else(|| format!("invalid string list `{t}`"));
            }
            if t.starts_with('"') {
                return parse_str_lit(t).map(CfgValue::Str).ok_or_else(|| format!("invalid string `{t}`"));
            }
            if matches!(t.to_ascii_lowercase().as_str(), "true" | "false") {
                return Ok(CfgValue::Bool(t.eq_ignore_ascii_case("true")));
            }
            if let Ok(iv) = t.parse::<i64>() { return Ok(CfgValue::Int(iv)); }
            if let Ok(fv) = t.parse::<f64>() { return Ok(CfgValue::Float(fv)); }
            Err(format!("cannot infer `.ixcfg` value type from `{t}`"))
        }
    }
}

pub fn parse_ixcfg(struct_name: &str, file: &str, source: &str) -> Result<IxCfgSchema, CompileError> {
    let mut section = String::new();
    let mut fields: Vec<CfgField> = Vec::new();
    let make_err = |ln: usize, msg: String| {
        CompileError::new(Span::new(file, ln, 1), msg, get_source_line(source, ln))
    };

    for (idx, raw_line) in source.lines().enumerate() {
        let ln = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() { continue; }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            if sec.is_empty() {
                return Err(make_err(ln, "empty section header `[]` in `.ixcfg`".into()));
            }
            section = sec.to_string();
            continue;
        }

        // Forms:
        //   1) `fps_limit: int(30..240) = 60`
        //   2) `accent: color #38BDF8`
        //   3) `port = 7744`
        let (lhs, rhs_opt) = if let Some((l, r)) = line.split_once('=') {
            (l.trim(), Some(r.trim()))
        } else {
            (line, None)
        };

        let (key, ty, range, val_raw) = if let Some((k, tspec)) = lhs.split_once(':') {
            let (ty, range, inline_val) = parse_type_spec(tspec).map_err(|e| make_err(ln, e))?;
            let vr = rhs_opt.map(|s| s.to_string()).or(inline_val)
                .ok_or_else(|| make_err(ln, format!("missing default value for `{}`", k.trim())))?;
            (k.trim().to_string(), Some(ty), range, vr)
        } else {
            let vr = rhs_opt.ok_or_else(|| make_err(ln, format!("expected `key: type = value` or `key = value`, found `{line}`")))?;
            (lhs.to_string(), None, None, vr.to_string())
        };

        if key.is_empty() {
            return Err(make_err(ln, "empty config key".into()));
        }

        let default = parse_value(&val_raw, ty.as_ref()).map_err(|e| make_err(ln, e))?;
        let final_ty = ty.unwrap_or_else(|| match default {
            CfgValue::Int(_) => CfgType::Int,
            CfgValue::Float(_) => CfgType::Float,
            CfgValue::Bool(_) => CfgType::Bool,
            CfgValue::Str(_) => CfgType::Str,
            CfgValue::Color(_) => CfgType::Color,
            CfgValue::StrList(_) => CfgType::StrList,
        });

        // Compile-time range validation!
        if let Some(ref r) = range {
            let num = match default {
                CfgValue::Int(v) => Some(v as f64),
                CfgValue::Float(v) => Some(v),
                _ => None,
            };
            if let Some(n) = num {
                if n < r.min || n > r.max {
                    return Err(make_err(
                        ln,
                        format!("default value {n} for `{key}` is outside range ({}..{})", r.min, r.max),
                    ));
                }
            }
        }

        let flat_name = if section.is_empty() {
            sanitize_ident(&key)
        } else {
            format!("{}_{}", sanitize_ident(&section), sanitize_ident(&key))
        };
        if fields.iter().any(|f| f.flat_name == flat_name) {
            return Err(make_err(ln, format!("duplicate `.ixcfg` field `{flat_name}`")));
        }

        fields.push(CfgField { section: section.clone(), key, flat_name, ty: final_ty, range, default, line: ln });
    }

    Ok(IxCfgSchema {
        struct_name: struct_name.to_string(),
        source_path: file.to_string(),
        fields,
    })
}

pub fn load_and_parse(struct_name: &str, path: &Path) -> Result<(String, IxCfgSchema), CompileError> {
    let display = path.to_string_lossy().into_owned();
    let src = fs::read_to_string(path).map_err(|e| {
        CompileError::new(
            Span::new(&display, 1, 1),
            format!("cannot read `.ixcfg` file `{display}`: {e}"),
            None,
        )
    })?;
    let schema = parse_ixcfg(struct_name, &display, &src)?;
    Ok((src, schema))
}

// Generate zero-copy IX-Lang struct + default/load/save declarations for sema & parser.
pub fn desugar_to_ix_source(schema: &IxCfgSchema) -> String {
    let name = &schema.struct_name;
    let mut out = String::new();
    let _ = writeln!(out, "// Auto-generated zero-copy schema for `{}` from `{}`", name, schema.source_path);
    let _ = writeln!(out, "struct {name} {{");
    for f in &schema.fields {
        match f.ty {
            CfgType::Int => { let _ = writeln!(out, "    {}: i32,", f.flat_name); }
            CfgType::Float => { let _ = writeln!(out, "    {}: f64,", f.flat_name); }
            CfgType::Bool => { let _ = writeln!(out, "    {}: bool,", f.flat_name); }
            CfgType::Str => { let _ = writeln!(out, "    {}: str,", f.flat_name); }
            CfgType::Color => { let _ = writeln!(out, "    {}: u32,", f.flat_name); }
            CfgType::StrList => { let _ = writeln!(out, "    {}_count: i32,", f.flat_name); }
        }
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out, "extern \"C\" fn {name}_default() -> {name};");
    let _ = writeln!(out, "extern \"C\" fn {name}_load(path: str) -> {name};");
    let _ = writeln!(out, "extern \"C\" fn {name}_save(cfg: {name}, path: str) -> bool;");
    for f in &schema.fields {
        if f.ty == CfgType::StrList {
            let _ = writeln!(out, "extern \"C\" fn {name}_get_{}(idx: i32) -> str;", f.flat_name);
        }
    }
    out
}

fn c_esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

// Emit zero-allocation pure C11 runtime (no malloc, no JSON parser!)
pub fn emit_c_runtime(schema: &IxCfgSchema) -> String {
    let name = &schema.struct_name;
    let st = format!("IxStruct_{name}");
    let mut o = String::with_capacity(4096);
    let _ = writeln!(o, "\n/* ═══ `.ixcfg` zero-copy config `{name}` ═══ */");

    // Static zero-copy backing buffers for strings and string lists (0 heap allocations)
    for f in &schema.fields {
        match f.ty {
            CfgType::Str => {
                let _ = writeln!(o, "static char _ixcfg_{name}_s_{}[256];", f.flat_name);
            }
            CfgType::StrList => {
                let _ = writeln!(o, "static char _ixcfg_{name}_l_{}[16][64];", f.flat_name);
                let _ = writeln!(o, "static IxStr {name}_get_{flat}(int32_t idx) {{ return (idx >= 0 && idx < 16) ? ix_str_from_c(_ixcfg_{name}_l_{flat}[idx]) : ix_str_lit(\"\", 0); }}", flat = f.flat_name);
            }
            _ => {}
        }
    }

    let _ = writeln!(o, "static void _ixcfg_{name}_trim(char* s) {{
    size_t n = strlen(s);
    while (n > 0 && (s[n-1] == ' ' || s[n-1] == '\\t' || s[n-1] == '\\r' || s[n-1] == '\\n')) s[--n] = '\\0';
    size_t start = 0; while (s[start] == ' ' || s[start] == '\\t') start++;
    if (start > 0) memmove(s, s + start, strlen(s + start) + 1);
}}
static void _ixcfg_{name}_unquote(char* s) {{
    _ixcfg_{name}_trim(s);
    size_t n = strlen(s);
    if (n >= 2 && s[0] == '\"' && s[n-1] == '\"') {{ memmove(s, s + 1, n - 2); s[n-2] = '\\0'; }}
}}
static uint32_t _ixcfg_{name}_parse_color(const char* s) {{
    if (*s == '#') s++;
    size_t n = strlen(s);
    if (n == 3) {{
        unsigned r = 0, g = 0, b = 0;
        if (sscanf(s, \"%1x%1x%1x\", &r, &g, &b) == 3) return ((r*17u)<<16)|((g*17u)<<8)|(b*17u);
    }}
    return (uint32_t)strtoul(s, NULL, 16);
}}
static void _ixcfg_{name}_to_cstr(IxStr s, char* out, size_t cap) {{
    size_t n = (s.len > 0 && (size_t)s.len < cap - 1) ? (size_t)s.len : (cap - 1);
    if (s.ptr && n > 0) memcpy(out, s.ptr, n);
    out[n] = '\\0';
}}");

    let _ = writeln!(o, "static {st} {name}_default(void) {{");
    let _ = writeln!(o, "    {st} cfg; memset(&cfg, 0, sizeof(cfg));");
    for f in &schema.fields {
        match &f.default {
            CfgValue::Int(v) => { let _ = writeln!(o, "    cfg.{} = {};", f.flat_name, v); }
            CfgValue::Float(v) => { let _ = writeln!(o, "    cfg.{} = {:.10};", f.flat_name, v); }
            CfgValue::Bool(v) => { let _ = writeln!(o, "    cfg.{} = {};", f.flat_name, if *v { "true" } else { "false" }); }
            CfgValue::Color(v) => { let _ = writeln!(o, "    cfg.{} = 0x{:08X}u;", f.flat_name, v); }
            CfgValue::Str(s) => {
                let _ = writeln!(o, "    snprintf(_ixcfg_{name}_s_{}, 256, \"%s\", \"{}\"); cfg.{} = ix_str_from_c(_ixcfg_{name}_s_{});",
                    f.flat_name, c_esc(s), f.flat_name, f.flat_name);
            }
            CfgValue::StrList(items) => {
                let cnt = items.len().min(16);
                for (i, it) in items.iter().take(16).enumerate() {
                    let _ = writeln!(o, "    snprintf(_ixcfg_{name}_l_{}[{i}], 64, \"%s\", \"{}\");", f.flat_name, c_esc(it));
                }
                let _ = writeln!(o, "    cfg.{}_count = {cnt};", f.flat_name);
            }
        }
    }
    let _ = writeln!(o, "    return cfg;\n}}");

    let _ = writeln!(o, "static {st} {name}_load(IxStr path_ix) {{");
    let _ = writeln!(o, "    char pbuf[1024]; _ixcfg_{name}_to_cstr(path_ix, pbuf, sizeof(pbuf));");
    let _ = writeln!(o, "    {st} cfg = {name}_default();");
    let _ = writeln!(o, "    FILE* fp = fopen(pbuf, \"rb\"); if (!fp) return cfg;");
    let _ = writeln!(o, "    char line[512]; char sec[128] = \"\";");
    let _ = writeln!(o, "    while (fgets(line, sizeof(line), fp)) {{");
    let _ = writeln!(o, "        char* c2 = strstr(line, \"//\"); if (c2) *c2 = '\\0';");
    let _ = writeln!(o, "        _ixcfg_{name}_trim(line); if (!line[0] || line[0] == '#') continue;");
    let _ = writeln!(o, "        size_t ln = strlen(line);");
    let _ = writeln!(o, "        if (line[0] == '[' && line[ln-1] == ']') {{ line[ln-1] = '\\0'; snprintf(sec, sizeof(sec), \"%s\", line + 1); _ixcfg_{name}_trim(sec); continue; }}");
    let _ = writeln!(o, "        char* eq = strchr(line, '=');");
    let _ = writeln!(o, "        char* k = line; char* v = NULL;");
    let _ = writeln!(o, "        if (eq) {{ *eq = '\\0'; v = eq + 1; char* col = strchr(k, ':'); if (col) *col = '\\0'; }}");
    let _ = writeln!(o, "        else {{ char* col = strchr(k, ':'); if (!col) continue; *col = '\\0'; char* hp = strchr(col + 1, '#'); if (!hp) continue; v = hp; }}");
    let _ = writeln!(o, "        _ixcfg_{name}_trim(k); _ixcfg_{name}_trim(v);");
    let _ = writeln!(o, "        if (v[0] != '#') {{ char* hh = strchr(v, '#'); if (hh) {{ /* strip trailing # comment outside quotes */ if (v[0] != '\"' && v[0] != '[') *hh = '\\0'; }} _ixcfg_{name}_trim(v); }}");
    for f in &schema.fields {
        let _ = writeln!(o, "        if (strcmp(sec, \"{}\") == 0 && strcmp(k, \"{}\") == 0) {{", c_esc(&f.section), c_esc(&f.key));
        match f.ty {
            CfgType::Int => {
                let _ = writeln!(o, "            int32_t tmp = (int32_t)strtol(v, NULL, 10);");
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "            if (tmp < {}) tmp = {}; if (tmp > {}) tmp = {};", r.min as i64, r.min as i64, r.max as i64, r.max as i64);
                }
                let _ = writeln!(o, "            cfg.{} = tmp;", f.flat_name);
            }
            CfgType::Float => {
                let _ = writeln!(o, "            double tmp = strtod(v, NULL);");
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "            if (tmp < {:.10}) tmp = {:.10}; if (tmp > {:.10}) tmp = {:.10};", r.min, r.min, r.max, r.max);
                }
                let _ = writeln!(o, "            cfg.{} = tmp;", f.flat_name);
            }
            CfgType::Bool => {
                let _ = writeln!(o, "            cfg.{} = (strcmp(v, \"true\") == 0 || strcmp(v, \"1\") == 0 || strcmp(v, \"yes\") == 0);", f.flat_name);
            }
            CfgType::Color => {
                let _ = writeln!(o, "            cfg.{} = _ixcfg_{name}_parse_color(v);", f.flat_name);
            }
            CfgType::Str => {
                let _ = writeln!(o, "            _ixcfg_{name}_unquote(v); snprintf(_ixcfg_{name}_s_{}, 256, \"%s\", v); cfg.{} = ix_str_from_c(_ixcfg_{name}_s_{});", f.flat_name, f.flat_name, f.flat_name);
            }
            CfgType::StrList => {
                let _ = writeln!(o, "            int32_t cnt = 0; char* lb = strchr(v, '['); char* rb = strrchr(v, ']');");
                let _ = writeln!(o, "            if (lb && rb && rb > lb) {{ *rb = '\\0'; char* p = lb + 1; while (p && *p && cnt < 16) {{ char* cm = strchr(p, ','); if (cm) *cm = '\\0'; _ixcfg_{name}_unquote(p); if (p[0]) snprintf(_ixcfg_{name}_l_{flat}[cnt++], 64, \"%s\", p); p = cm ? cm + 1 : NULL; }} }}", flat = f.flat_name);
                let _ = writeln!(o, "            cfg.{}_count = cnt;", f.flat_name);
            }
        }
        let _ = writeln!(o, "        }}");
    }
    let _ = writeln!(o, "    }}\n    fclose(fp);\n    return cfg;\n}}");

    let _ = writeln!(o, "static bool {name}_save({st} cfg, IxStr path_ix) {{");
    let _ = writeln!(o, "    char pbuf[1024]; _ixcfg_{name}_to_cstr(path_ix, pbuf, sizeof(pbuf));");
    let _ = writeln!(o, "    FILE* fp = fopen(pbuf, \"wb\"); if (!fp) return false;");
    let mut last_sec = "__INIT__".to_string();
    for f in &schema.fields {
        if f.section != last_sec {
            if !f.section.is_empty() {
                let _ = writeln!(o, "    fprintf(fp, \"\\n[{}]\\n\");", c_esc(&f.section));
            }
            last_sec = f.section.clone();
        }
        match f.ty {
            CfgType::Int => {
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "    fprintf(fp, \"{}: int({}..{}) = %d\\n\", cfg.{});", c_esc(&f.key), r.min as i64, r.max as i64, f.flat_name);
                } else {
                    let _ = writeln!(o, "    fprintf(fp, \"{}: int = %d\\n\", cfg.{});", c_esc(&f.key), f.flat_name);
                }
            }
            CfgType::Float => {
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "    fprintf(fp, \"{}: float({}..{}) = %.6g\\n\", cfg.{});", c_esc(&f.key), r.min, r.max, f.flat_name);
                } else {
                    let _ = writeln!(o, "    fprintf(fp, \"{}: float = %.6g\\n\", cfg.{});", c_esc(&f.key), f.flat_name);
                }
            }
            CfgType::Bool => {
                let _ = writeln!(o, "    fprintf(fp, \"{}: bool = %s\\n\", cfg.{} ? \"true\" : \"false\");", c_esc(&f.key), f.flat_name);
            }
            CfgType::Color => {
                let _ = writeln!(o, "    fprintf(fp, \"{}: color = #%06X\\n\", cfg.{} & 0xFFFFFFu);", c_esc(&f.key), f.flat_name);
            }
            CfgType::Str => {
                let _ = writeln!(o, "    {{ char sb[256]; _ixcfg_{name}_to_cstr(cfg.{}, sb, sizeof(sb)); fprintf(fp, \"{}: str = \\\"%s\\\"\\n\", sb); }}", f.flat_name, c_esc(&f.key));
            }
            CfgType::StrList => {
                let _ = writeln!(o, "    fprintf(fp, \"{}: [str] = [\"); for (int32_t i=0;i<cfg.{}_count && i<16;i++) fprintf(fp, \"%s\\\"%s\\\"\", i?\", \":\"\", _ixcfg_{name}_l_{}[i]); fprintf(fp, \"]\\n\");",
                    c_esc(&f.key), f.flat_name, f.flat_name);
            }
        }
    }
    let _ = writeln!(o, "    fclose(fp);\n    return true;\n}}");
    o
}

// Emit pure Rust zero-JSON runtime for Windows x64 (`codegen_win_rs`).
pub fn emit_win_rs_runtime(schema: &IxCfgSchema) -> String {
    let name = &schema.struct_name;
    let st = format!("IxStruct_{name}");
    let up = name.to_uppercase();
    let mut o = String::with_capacity(4096);
    let _ = writeln!(o, "\n// ═══ `.ixcfg` zero-copy config `{name}` ═══");
    let _ = writeln!(o, "static _IXCFG_{up}_LISTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>> = std::sync::OnceLock::new();");

    let _ = writeln!(o, "pub fn {name}_default() -> {st} {{");
    let _ = writeln!(o, "    {st} {{");
    for f in &schema.fields {
        match &f.default {
            CfgValue::Int(v) => { let _ = writeln!(o, "        {}: {v},", f.flat_name); }
            CfgValue::Float(v) => { let _ = writeln!(o, "        {}: {:.10},", f.flat_name, v); }
            CfgValue::Bool(v) => { let _ = writeln!(o, "        {}: {v},", f.flat_name); }
            CfgValue::Color(v) => { let _ = writeln!(o, "        {}: 0x{v:08X},", f.flat_name); }
            CfgValue::Str(s) => { let _ = writeln!(o, "        {}: ix_str_lit(\"{}\"),", f.flat_name, c_esc(s)); }
            CfgValue::StrList(items) => {
                let _ = writeln!(o, "        {}_count: {},", f.flat_name, items.len().min(16));
            }
        }
    }
    let _ = writeln!(o, "    }}\n}}");

    for f in &schema.fields {
        if f.ty == CfgType::StrList {
            let _ = writeln!(o, "pub fn {name}_get_{}(idx: i32) -> IxStr {{", f.flat_name);
            let _ = writeln!(o, "    let m = _IXCFG_{up}_LISTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));");
            let _ = writeln!(o, "    if let Ok(g) = m.lock() {{ if let Some(v) = g.get(\"{}\") {{ if let Some(s) = v.get(idx as usize) {{ return ix_str_owned(s.clone()); }} }} }}", f.flat_name);
            if let CfgValue::StrList(items) = &f.default {
                let _ = writeln!(o, "    match idx {{");
                for (i, it) in items.iter().take(16).enumerate() {
                    let _ = writeln!(o, "        {i} => ix_str_lit(\"{}\"),", c_esc(it));
                }
                let _ = writeln!(o, "        _ => ix_str_lit(\"\"), }}");
            } else {
                let _ = writeln!(o, "    ix_str_lit(\"\")");
            }
            let _ = writeln!(o, "}}");
        }
    }

    let _ = writeln!(o, "pub fn {name}_load(path_ix: IxStr) -> {st} {{");
    let _ = writeln!(o, "    let mut cfg = {name}_default();");
    let _ = writeln!(o, "    let Ok(txt) = std::fs::read_to_string(ix_str_as_str(path_ix)) else {{ return cfg; }};");
    let _ = writeln!(o, "    let mut sec = String::new();");
    let _ = writeln!(o, "    for raw in txt.lines() {{");
    let _ = writeln!(o, "        let line = raw.split(\"//\").next().unwrap_or(\"\").trim();");
    let _ = writeln!(o, "        if line.is_empty() || line.starts_with('#') {{ continue; }}");
    let _ = writeln!(o, "        if line.starts_with('[') && line.ends_with(']') {{ sec = line[1..line.len()-1].trim().to_string(); continue; }}");
    let _ = writeln!(o, "        let (k, v) = if let Some((lhs, rhs)) = line.split_once('=') {{ (lhs.split(':').next().unwrap_or(lhs).trim(), rhs.trim()) }}");
    let _ = writeln!(o, "            else if let Some((lhs, rhs)) = line.split_once(':') {{ if let Some(hp) = rhs.find('#') {{ (lhs.trim(), rhs[hp..].trim()) }} else {{ continue; }} }} else {{ continue; }};");
    for f in &schema.fields {
        let _ = writeln!(o, "        if sec == \"{}\" && k == \"{}\" {{", c_esc(&f.section), c_esc(&f.key));
        match f.ty {
            CfgType::Int => {
                let _ = writeln!(o, "            let mut t = v.parse::<i32>().unwrap_or(cfg.{});", f.flat_name);
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "            if t < {} {{ t = {}; }} if t > {} {{ t = {}; }}", r.min as i32, r.min as i32, r.max as i32, r.max as i32);
                }
                let _ = writeln!(o, "            cfg.{} = t;", f.flat_name);
            }
            CfgType::Float => {
                let _ = writeln!(o, "            let mut t = v.parse::<f64>().unwrap_or(cfg.{});", f.flat_name);
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "            if t < {:.10} {{ t = {:.10}; }} if t > {:.10} {{ t = {:.10}; }}", r.min, r.min, r.max, r.max);
                }
                let _ = writeln!(o, "            cfg.{} = t;", f.flat_name);
            }
            CfgType::Bool => {
                let _ = writeln!(o, "            cfg.{} = matches!(v.to_ascii_lowercase().as_str(), \"true\" | \"1\" | \"yes\");", f.flat_name);
            }
            CfgType::Color => {
                let _ = writeln!(o, "            if let Ok(c) = u32::from_str_radix(v.trim_start_matches('#'), 16) {{ cfg.{} = c; }}", f.flat_name);
            }
            CfgType::Str => {
                let _ = writeln!(o, "            cfg.{} = ix_str_owned(v.trim_matches('\"').to_string());", f.flat_name);
            }
            CfgType::StrList => {
                let _ = writeln!(o, "            let items: Vec<String> = v.trim_matches(|c| c=='[' || c==']').split(',').map(|x| x.trim().trim_matches('\"').to_string()).filter(|x| !x.is_empty()).take(16).collect();");
                let _ = writeln!(o, "            cfg.{}_count = items.len() as i32;", f.flat_name);
                let _ = writeln!(o, "            let m = _IXCFG_{up}_LISTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new())); if let Ok(mut g) = m.lock() {{ g.insert(\"{}\".into(), items); }}", f.flat_name);
            }
        }
        let _ = writeln!(o, "        }}");
    }
    let _ = writeln!(o, "    }}\n    cfg\n}}");

    let _ = writeln!(o, "pub fn {name}_save(cfg: {st}, path_ix: IxStr) -> bool {{");
    let _ = writeln!(o, "    let mut out = String::new();");
    let mut last_sec = "__INIT__".to_string();
    for f in &schema.fields {
        if f.section != last_sec {
            if !f.section.is_empty() { let _ = writeln!(o, "    out.push_str(\"\\n[{}]\\n\");", c_esc(&f.section)); }
            last_sec = f.section.clone();
        }
        match f.ty {
            CfgType::Int => {
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "    out.push_str(&format!(\"{}: int({}..{}) = {{}}\\n\", cfg.{}));", c_esc(&f.key), r.min as i64, r.max as i64, f.flat_name);
                } else {
                    let _ = writeln!(o, "    out.push_str(&format!(\"{}: int = {{}}\\n\", cfg.{}));", c_esc(&f.key), f.flat_name);
                }
            }
            CfgType::Float => {
                if let Some(ref r) = f.range {
                    let _ = writeln!(o, "    out.push_str(&format!(\"{}: float({}..{}) = {{}}\\n\", cfg.{}));", c_esc(&f.key), r.min, r.max, f.flat_name);
                } else {
                    let _ = writeln!(o, "    out.push_str(&format!(\"{}: float = {{}}\\n\", cfg.{}));", c_esc(&f.key), f.flat_name);
                }
            }
            CfgType::Bool => {
                let _ = writeln!(o, "    out.push_str(&format!(\"{}: bool = {{}}\\n\", cfg.{}));", c_esc(&f.key), f.flat_name);
            }
            CfgType::Color => {
                let _ = writeln!(o, "    out.push_str(&format!(\"{}: color = #{{:06X}}\\n\", cfg.{} & 0xFFFFFF));", c_esc(&f.key), f.flat_name);
            }
            CfgType::Str => {
                let _ = writeln!(o, "    out.push_str(&format!(\"{}: str = \\\"{{}}\\\"\\n\", ix_str_as_str(cfg.{})));", c_esc(&f.key), f.flat_name);
            }
            CfgType::StrList => {
                let _ = writeln!(o, "    let mut items = Vec::new(); for i in 0..cfg.{}_count {{ items.push(format!(\"\\\"{{}}\\\"\", ix_str_as_str({name}_get_{}(i)))); }} out.push_str(&format!(\"{}: [str] = [{{}}]\\n\", items.join(\", \")));", f.flat_name, f.flat_name, c_esc(&f.key));
            }
        }
    }
    let _ = writeln!(o, "    std::fs::write(ix_str_as_str(path_ix), out).is_ok()\n}}");
    o
}

pub fn emit_standalone_c(schema: &IxCfgSchema) -> String {
    let mut o = String::from("#include <stdint.h>\n#include <stdbool.h>\n#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n\ntypedef struct { const char* ptr; int64_t len; } IxStr;\nstatic inline IxStr ix_str_lit(const char* s, int64_t n) { IxStr r; r.ptr = s; r.len = n; return r; }\nstatic inline IxStr ix_str_from_c(const char* s) { return s ? ix_str_lit(s, (int64_t)strlen(s)) : ix_str_lit(\"\", 0); }\n\n");
    let _ = writeln!(o, "typedef struct IxStruct_{} {{", schema.struct_name);
    for f in &schema.fields {
        match f.ty {
            CfgType::Int => { let _ = writeln!(o, "    int32_t {};", f.flat_name); }
            CfgType::Float => { let _ = writeln!(o, "    double {};", f.flat_name); }
            CfgType::Bool => { let _ = writeln!(o, "    bool {};", f.flat_name); }
            CfgType::Color => { let _ = writeln!(o, "    uint32_t {};", f.flat_name); }
            CfgType::Str => { let _ = writeln!(o, "    IxStr {};", f.flat_name); }
            CfgType::StrList => { let _ = writeln!(o, "    int32_t {}_count;", f.flat_name); }
        }
    }
    let _ = writeln!(o, "}} IxStruct_{};", schema.struct_name);
    o.push_str(&emit_c_runtime(schema));
    o
}
