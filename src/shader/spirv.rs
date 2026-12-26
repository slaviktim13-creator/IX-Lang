// shader/spirv.rs — `.ixs` → SPIR-V 1.0 binary backend (Vulkan 1.0+ / OpenGL 4.6
// via GL_ARB_gl_spirv / MoltenVK).  Pure Rust, zero external dependencies: the
// module is assembled word-by-word straight into the SPIR-V binary format, with
// a matching disassembler for `--emit spvasm`.
//
// Emitted feature surface:
//   * vertex / fragment / compute stages (one module per stage)
//   * cbuffer  ->  Uniform block (DescriptorSet 0, Binding from register(bN))
//   * texture2d / sampler / rw_texture2d -> UniformConstant image / sampler
//   * shader structs, swizzles, arithmetic, comparisons, if / for / return
//   * GLSL.std.450 extended instructions (sqrt, normalize, clamp, mix, …)
//   * helper functions -> real OpFunction / OpFunctionCall
//   * sample_tex -> OpImageSampleImplicitLod

use std::collections::{HashMap, HashSet};

use super::{
    build_struct_field_map, expr_type, CBuffer, ResourceKind, SExpr, SStmt, ShaderFn, ShaderProgram,
    ShaderStage,
};

// ───────────────────────────── binary helpers ─────────────────────────────

const MAGIC: u32 = 0x0723_0203;
const VERSION_1_0: u32 = 0x0001_0000;
const GENERATOR: u32 = 0x0000_1400; // 0x14 << 16 : "ixc .ixs"

/// Encode one instruction into `sink`.
fn ins(sink: &mut Vec<u32>, op: u32, operands: &[u32]) {
    sink.push(((operands.len() as u32 + 1) << 16) | op);
    sink.extend_from_slice(operands);
}

/// Literal string encoding: little-endian bytes, NUL terminated, padded to words.
fn str_words(s: &str) -> Vec<u32> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 + 2);
    let mut cur: u32 = 0;
    let mut shift = 0;
    for &b in bytes {
        cur |= (b as u32) << shift;
        shift += 8;
        if shift == 32 {
            out.push(cur);
            cur = 0;
            shift = 0;
        }
    }
    // always at least one NUL terminator
    out.push(cur);
    out
}

fn ins_str(sink: &mut Vec<u32>, op: u32, id: u32, s: &str) {
    let sw = str_words(s);
    sink.push((((1 + 1 + sw.len()) as u32) << 16) | op);
    sink.push(id);
    sink.extend_from_slice(&sw);
}

fn ins_str2(sink: &mut Vec<u32>, op: u32, a: u32, b: u32, s: &str) {
    let sw = str_words(s);
    sink.push((((2 + 1 + sw.len()) as u32) << 16) | op);
    sink.push(a);
    sink.push(b);
    sink.extend_from_slice(&sw);
}

// ───────────────────────────── opcodes ─────────────────────────────

mod op {
    pub const NAME: u32 = 5;
    pub const MEMBER_NAME: u32 = 6;
    pub const EXT_INST_IMPORT: u32 = 11;
    pub const EXT_INST: u32 = 12;
    pub const MEMORY_MODEL: u32 = 14;
    pub const ENTRY_POINT: u32 = 15;
    pub const EXECUTION_MODE: u32 = 16;
    pub const CAPABILITY: u32 = 17;
    pub const TYPE_VOID: u32 = 19;
    pub const TYPE_BOOL: u32 = 20;
    pub const TYPE_INT: u32 = 21;
    pub const TYPE_FLOAT: u32 = 22;
    pub const TYPE_VECTOR: u32 = 23;
    pub const TYPE_MATRIX: u32 = 24;
    pub const TYPE_IMAGE: u32 = 25;
    pub const TYPE_SAMPLER: u32 = 26;
    pub const TYPE_SAMPLED_IMAGE: u32 = 27;
    pub const TYPE_STRUCT: u32 = 30;
    pub const TYPE_POINTER: u32 = 32;
    pub const TYPE_FUNCTION: u32 = 33;
    pub const CONSTANT_TRUE: u32 = 41;
    pub const CONSTANT_FALSE: u32 = 42;
    pub const CONSTANT: u32 = 43;
    pub const CONSTANT_COMPOSITE: u32 = 44;
    pub const FUNCTION: u32 = 54;
    pub const FUNCTION_PARAMETER: u32 = 55;
    pub const FUNCTION_END: u32 = 56;
    pub const FUNCTION_CALL: u32 = 57;
    pub const VARIABLE: u32 = 59;
    pub const LOAD: u32 = 61;
    pub const STORE: u32 = 62;
    pub const ACCESS_CHAIN: u32 = 65;
    pub const DECORATE: u32 = 71;
    pub const MEMBER_DECORATE: u32 = 72;
    pub const VECTOR_SHUFFLE: u32 = 79;
    pub const COMPOSITE_CONSTRUCT: u32 = 80;
    pub const COMPOSITE_EXTRACT: u32 = 81;
    pub const SAMPLED_IMAGE: u32 = 86;
    pub const IMAGE_SAMPLE_IMPLICIT: u32 = 87;
    pub const F_NEGATE: u32 = 127;
    pub const I_ADD: u32 = 128;
    pub const F_ADD: u32 = 129;
    pub const I_SUB: u32 = 130;
    pub const F_SUB: u32 = 131;
    pub const I_MUL: u32 = 132;
    pub const F_MUL: u32 = 133;
    pub const I_DIV: u32 = 135;
    pub const F_DIV: u32 = 136;
    pub const VECTOR_TIMES_SCALAR: u32 = 142;
    pub const MATRIX_TIMES_SCALAR: u32 = 143;
    pub const VECTOR_TIMES_MATRIX: u32 = 144;
    pub const MATRIX_TIMES_VECTOR: u32 = 145;
    pub const MATRIX_TIMES_MATRIX: u32 = 146;
    pub const DOT: u32 = 148;
    pub const LOGICAL_OR: u32 = 166;
    pub const LOGICAL_AND: u32 = 167;
    pub const LOGICAL_NOT: u32 = 168;
    pub const LOGICAL_EQUAL: u32 = 164;
    pub const LOGICAL_NOT_EQUAL: u32 = 165;
    pub const I_EQUAL: u32 = 170;
    pub const I_NOT_EQUAL: u32 = 171;
    pub const S_GREATER_THAN: u32 = 173;
    pub const S_GREATER_THAN_EQUAL: u32 = 175;
    pub const S_LESS_THAN: u32 = 177;
    pub const S_LESS_THAN_EQUAL: u32 = 179;
    pub const F_ORD_EQUAL: u32 = 180;
    pub const F_ORD_NOT_EQUAL: u32 = 182;
    pub const F_ORD_LESS_THAN: u32 = 184;
    pub const F_ORD_GREATER_THAN: u32 = 186;
    pub const F_ORD_LESS_THAN_EQUAL: u32 = 188;
    pub const F_ORD_GREATER_THAN_EQUAL: u32 = 190;
    pub const SELECT: u32 = 169;
    pub const LOOP_MERGE: u32 = 246;
    pub const SELECTION_MERGE: u32 = 247;
    pub const LABEL: u32 = 248;
    pub const BRANCH: u32 = 249;
    pub const BRANCH_CONDITIONAL: u32 = 250;
    pub const RETURN: u32 = 253;
    pub const RETURN_VALUE: u32 = 254;
    pub const UNDEF: u32 = 1;

    // GLSL.std.450
    pub const GLSL_FAbs: u32 = 4;
    pub const GLSL_FSign: u32 = 6;
    pub const GLSL_Floor: u32 = 8;
    pub const GLSL_Ceil: u32 = 9;
    pub const GLSL_Fract: u32 = 10;
    pub const GLSL_Radians: u32 = 11;
    pub const GLSL_Degrees: u32 = 12;
    pub const GLSL_Sin: u32 = 13;
    pub const GLSL_Cos: u32 = 14;
    pub const GLSL_Tan: u32 = 15;
    pub const GLSL_Sinh: u32 = 19;
    pub const GLSL_Cosh: u32 = 20;
    pub const GLSL_Tanh: u32 = 21;
    pub const GLSL_Atan2: u32 = 25;
    pub const GLSL_Pow: u32 = 26;
    pub const GLSL_Exp: u32 = 27;
    pub const GLSL_Log: u32 = 28;
    pub const GLSL_Exp2: u32 = 29;
    pub const GLSL_Log2: u32 = 30;
    pub const GLSL_Sqrt: u32 = 31;
    pub const GLSL_InverseSqrt: u32 = 32;
    pub const GLSL_FMin: u32 = 37;
    pub const GLSL_FMax: u32 = 40;
    pub const GLSL_FClamp: u32 = 43;
    pub const GLSL_FMix: u32 = 46;
    pub const GLSL_Step: u32 = 48;
    pub const GLSL_SmoothStep: u32 = 49;
    pub const GLSL_Fma: u32 = 50;
    pub const GLSL_Length: u32 = 66;
    pub const GLSL_Distance: u32 = 67;
    pub const GLSL_Cross: u32 = 68;
    pub const GLSL_Normalize: u32 = 69;
    pub const GLSL_FaceForward: u32 = 70;
    pub const GLSL_Reflect: u32 = 71;
    pub const GLSL_Refract: u32 = 72;
}

mod deco {
    pub const BLOCK: u32 = 2;
    pub const ROW_MAJOR: u32 = 4;
    pub const COL_MAJOR: u32 = 5;
    pub const MATRIX_STRIDE: u32 = 7;
    pub const BUILTIN: u32 = 11;
    pub const FLAT: u32 = 14;
    pub const LOCATION: u32 = 30;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
}

mod storage {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const UNIFORM: u32 = 2;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 3;
    pub const FUNCTION: u32 = 7;
}

mod cap {
    pub const SHADER: u32 = 1;
    pub const MATRIX: u32 = 0;
}

/// `@builtin(position)` means clip position in a vertex stage but the fragment
/// coordinate in a pixel stage (same role as `SV_POSITION` in HLSL).
fn builtin_for_stage(name: &str, stage: ShaderStage) -> Option<u32> {
    if matches!(stage, ShaderStage::Pixel) && (name == "position" || name == "sv_position") {
        return Some(15); // FragCoord
    }
    builtin_value(name)
}

fn builtin_value(name: &str) -> Option<u32> {
    Some(match name {
        "position" | "sv_position" => 0,
        "point_size" => 1,
        "vertex_id" | "vertex_index" | "sv_vertexid" => 42,
        "instance_id" | "instance_index" | "sv_instanceid" => 43,
        "frag_coord" | "sv_position_ps" => 15,
        "front_facing" | "sv_isfrontface" => 17,
        "frag_depth" | "sv_depth" => 22,
        "global_id" | "sv_dispatchthreadid" => 28,
        "local_id" | "sv_groupthreadid" => 27,
        "group_id" | "sv_groupid" => 26,
        "local_index" | "sv_groupindex" => 29,
        "primitive_id" | "sv_primitiveid" => 7,
        _ => return None,
    })
}

/// Canonical IX shader type name.
fn canon(ty: &str) -> String {
    let t = ty.trim();
    match t {
        "float" | "f32" | "float1" | "half" => "f32".into(),
        "int" | "i32" => "i32".into(),
        "uint" | "u32" => "u32".into(),
        "bool" => "bool".into(),
        "void" => "void".into(),
        "float2" | "vec2" | "f32x2" => "vec2".into(),
        "float3" | "vec3" | "f32x3" => "vec3".into(),
        "float4" | "vec4" | "f32x4" => "vec4".into(),
        "int2" | "ivec2" => "ivec2".into(),
        "int3" | "ivec3" => "ivec3".into(),
        "int4" | "ivec4" => "ivec4".into(),
        "uint2" | "uvec2" => "uvec2".into(),
        "uint3" | "uvec3" => "uvec3".into(),
        "uint4" | "uvec4" => "uvec4".into(),
        "float3x3" | "mat3" => "mat3".into(),
        "float4x4" | "mat4" => "mat4".into(),
        "float2x2" | "mat2" => "mat2".into(),
        "texture2d" | "texture2D" => "texture2d".into(),
        "sampler" => "sampler".into(),
        "rw_texture2d" | "rwtexture2d" => "rw_texture2d".into(),
        other => other.to_string(),
    }
}

fn vec_len(ty: &str) -> Option<u32> {
    Some(match ty {
        "vec2" | "ivec2" | "uvec2" => 2,
        "vec3" | "ivec3" | "uvec3" => 3,
        "vec4" | "ivec4" | "uvec4" => 4,
        _ => return None,
    })
}

fn is_float_ty(ty: &str) -> bool {
    ty == "f32" || ty.starts_with("vec") || ty.starts_with("mat")
}

fn is_int_ty(ty: &str) -> bool {
    ty == "i32" || ty == "u32" || ty.starts_with("ivec") || ty.starts_with("uvec")
}

fn mat_cols(ty: &str) -> Option<(&'static str, u32)> {
    Some(match ty {
        "mat2" => ("vec2", 2),
        "mat3" => ("vec3", 3),
        "mat4" => ("vec4", 4),
        _ => return None,
    })
}

/// std140 / HLSL-compatible cbuffer member layout.
fn align_of(ty: &str) -> u32 {
    match ty {
        "f32" | "i32" | "u32" | "bool" => 4,
        "vec2" | "ivec2" | "uvec2" => 8,
        "vec3" | "ivec3" | "uvec3" | "vec4" | "ivec4" | "uvec4" => 16,
        "mat2" => 16,
        "mat3" => 16,
        "mat4" => 16,
        _ => 16,
    }
}

fn size_of_std140(ty: &str) -> u32 {
    match ty {
        "f32" | "i32" | "u32" | "bool" => 4,
        "vec2" | "ivec2" | "uvec2" => 8,
        "vec3" | "ivec3" | "uvec3" => 12,
        "vec4" | "ivec4" | "uvec4" => 16,
        "mat2" => 32,
        "mat3" => 48,
        "mat4" => 64,
        _ => 16,
    }
}

// ───────────────────────────── builder ─────────────────────────────

#[derive(Clone)]
struct GlobalField {
    var: u32,
    ty: String,
    var_ty: u32,
    index: u32,
}

#[derive(Clone)]
struct ResInfo {
    var: u32,
    kind: String, // texture2d | sampler | rw_texture2d
}

#[derive(Clone)]
struct ConstVal {
    ty: String,
    id: u32,
}

#[derive(Default)]
struct Module {
    caps: Vec<u32>,
    imports: Vec<u32>,
    memory: Vec<u32>,
    entries: Vec<u32>,
    exec: Vec<u32>,
    names: Vec<u32>,
    decor: Vec<u32>,
    globals: Vec<u32>,
    funcs: Vec<u32>,
    iface: Vec<u32>,
    next_id: u32,
}

impl Module {
    fn fresh(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }
    fn name(&mut self, id: u32, s: &str) {
        ins_str(&mut self.names, op::NAME, id, s);
    }
    fn decorate(&mut self, id: u32, d: u32, args: &[u32]) {
        let mut ops = vec![id, d];
        ops.extend_from_slice(args);
        ins(&mut self.decor, op::DECORATE, &ops);
    }
    fn member_decorate(&mut self, ty: u32, member: u32, d: u32, args: &[u32]) {
        let mut ops = vec![ty, member, d];
        ops.extend_from_slice(args);
        ins(&mut self.decor, op::MEMBER_DECORATE, &ops);
    }
}

/// Builds the type / constant / global sections of one module.
struct Ctx {
    prog: ShaderProgram,
    sf: HashMap<(String, String), String>,
    struct_fields: HashMap<String, Vec<(String, String)>>,
    m: Module,
    tmap: HashMap<String, u32>,
    ptr_map: HashMap<(u32, u32), u32>,
    f32_map: HashMap<u32, u32>,
    i32_map: HashMap<i32, u32>,
    glsl_ext: u32,
    glsl_void: u32,
    cb_fields: HashMap<String, GlobalField>,
    resources: HashMap<String, ResInfo>,
    consts: HashMap<String, ConstVal>,
    fn_types: HashMap<String, (u32, u32)>, // name -> (fn id, fn type id)
    struct_ty: HashMap<String, u32>,
}

impl Ctx {
    fn new(prog: ShaderProgram) -> Result<Ctx, String> {
        let sf = build_struct_field_map(&prog);
        let mut struct_fields = HashMap::new();
        for st in &prog.structs {
            struct_fields.insert(
                st.name.clone(),
                st.fields
                    .iter()
                    .map(|f| (f.name.clone(), canon(&f.ty)))
                    .collect::<Vec<_>>(),
            );
        }
        let mut ctx = Ctx {
            prog,
            sf,
            struct_fields,
            m: Module::default(),
            tmap: HashMap::new(),
            ptr_map: HashMap::new(),
            f32_map: HashMap::new(),
            i32_map: HashMap::new(),
            glsl_ext: 0,
            glsl_void: 0,
            cb_fields: HashMap::new(),
            resources: HashMap::new(),
            consts: HashMap::new(),
            fn_types: HashMap::new(),
            struct_ty: HashMap::new(),
        };
        ctx.build_globals()?;
        Ok(ctx)
    }

    // ── type constructors ────────────────────────────────────────────

    fn ty_void(&mut self) -> u32 {
        if self.glsl_void == 0 {
            let id = self.m.fresh();
            ins(&mut self.m.globals, op::TYPE_VOID, &[id]);
            self.m.name(id, "void");
            self.glsl_void = id;
        }
        self.glsl_void
    }

    fn ty_scalar(&mut self, name: &str) -> Result<u32, String> {
        if let Some(&id) = self.tmap.get(name) {
            return Ok(id);
        }
        let id = self.m.fresh();
        match name {
            "f32" => ins(&mut self.m.globals, op::TYPE_FLOAT, &[id, 32]),
            "i32" => ins(&mut self.m.globals, op::TYPE_INT, &[id, 32, 1]),
            "u32" => ins(&mut self.m.globals, op::TYPE_INT, &[id, 32, 0]),
            "bool" => ins(&mut self.m.globals, op::TYPE_BOOL, &[id]),
            _ => return Err(format!("spirv: unknown scalar type `{name}`")),
        }
        self.m.name(id, name);
        self.tmap.insert(name.to_string(), id);
        Ok(id)
    }

    /// Resolve a canonical type name into a SPIR-V type id.
    fn ty(&mut self, name: &str) -> Result<u32, String> {
        let name = canon(name);
        if name == "void" {
            return Ok(self.ty_void());
        }
        if let Some(&id) = self.tmap.get(&name) {
            return Ok(id);
        }
        if let Some(n) = vec_len(&name) {
            let comp = if name.starts_with('i') {
                "i32"
            } else if name.starts_with('u') {
                "u32"
            } else {
                "f32"
            };
            let c = self.ty_scalar(comp)?;
            let id = self.m.fresh();
            ins(&mut self.m.globals, op::TYPE_VECTOR, &[id, c, n]);
            self.m.name(id, &name);
            self.tmap.insert(name, id);
            return Ok(id);
        }
        if let Some((col, cnt)) = mat_cols(&name) {
            let c = self.ty(col)?;
            let id = self.m.fresh();
            ins(&mut self.m.globals, op::TYPE_MATRIX, &[id, c, cnt]);
            self.m.name(id, &name);
            self.tmap.insert(name, id);
            return Ok(id);
        }
        if name == "texture2d" || name == "rw_texture2d" {
            let f = self.ty_scalar("f32")?;
            let img = self.m.fresh();
            // sampled: 1 = sampled texture, 2 = storage image
            let sampled = if name == "rw_texture2d" { 2 } else { 1 };
            ins(
                &mut self.m.globals,
                op::TYPE_IMAGE,
                &[img, f, 1 /*2D*/, 0, 0, 0, sampled, 0],
            );
            self.m.name(img, &name);
            self.tmap.insert(name.clone(), img);
            return Ok(img);
        }
        if name == "sampler" {
            let id = self.m.fresh();
            ins(&mut self.m.globals, op::TYPE_SAMPLER, &[id]);
            self.m.name(id, "sampler");
            self.tmap.insert(name, id);
            return Ok(id);
        }
        // shader struct
        if let Some(fields) = self.struct_fields.get(&name).cloned() {
            let mut ops = vec![0u32];
            let id = self.m.fresh();
            let _ = id;
            let mut member_ids = Vec::new();
            for (_, ft) in &fields {
                member_ids.push(self.ty(ft)?);
            }
            ops[0] = id;
            ops.extend_from_slice(&member_ids);
            ins(&mut self.m.globals, op::TYPE_STRUCT, &ops);
            self.m.name(id, &name);
            self.tmap.insert(name.clone(), id);
            self.struct_ty.insert(name, id);
            return Ok(id);
        }
        Err(format!("spirv: unknown type `{name}`"))
    }

    fn ptr(&mut self, storage_class: u32, ty: u32) -> Result<u32, String> {
        if let Some(&id) = self.ptr_map.get(&(storage_class, ty)) {
            return Ok(id);
        }
        let id = self.m.fresh();
        ins(
            &mut self.m.globals,
            op::TYPE_POINTER,
            &[id, storage_class, ty],
        );
        self.ptr_map.insert((storage_class, ty), id);
        Ok(id)
    }

    fn fn_type(&mut self, ret: u32, params: &[u32]) -> u32 {
        let id = self.m.fresh();
        let mut ops = vec![id, ret];
        ops.extend_from_slice(params);
        ins(&mut self.m.globals, op::TYPE_FUNCTION, &ops);
        id
    }

    // ── constants ────────────────────────────────────────────────────

    fn const_f32(&mut self, v: f32) -> Result<u32, String> {
        let bits = v.to_bits();
        if let Some(&id) = self.f32_map.get(&bits) {
            return Ok(id);
        }
        let t = self.ty_scalar("f32")?;
        let id = self.m.fresh();
        ins(&mut self.m.globals, op::CONSTANT, &[t, id, bits]);
        self.f32_map.insert(bits, id);
        Ok(id)
    }

    fn const_i32(&mut self, v: i32) -> Result<u32, String> {
        if let Some(&id) = self.i32_map.get(&v) {
            return Ok(id);
        }
        let t = self.ty_scalar("i32")?;
        let id = self.m.fresh();
        ins(&mut self.m.globals, op::CONSTANT, &[t, id, v as u32]);
        self.i32_map.insert(v, id);
        Ok(id)
    }

    fn const_bool(&mut self, v: bool) -> Result<u32, String> {
        let t = self.ty_scalar("bool")?;
        let key = if v { "bool#true" } else { "bool#false" };
        if let Some(id) = self.tmap.get(key) {
            return Ok(*id);
        }
        let id = self.m.fresh();
        let opc = if v {
            op::CONSTANT_TRUE
        } else {
            op::CONSTANT_FALSE
        };
        ins(&mut self.m.globals, opc, &[t, id]);
        self.tmap.insert(key.to_string(), id);
        Ok(id)
    }

    /// Constant composite builder (used for literal vector/matrix constants).
    fn const_composite(&mut self, ty_name: &str, parts: &[u32]) -> Result<u32, String> {
        let t = self.ty(ty_name)?;
        let id = self.m.fresh();
        let mut ops = vec![t, id];
        ops.extend_from_slice(parts);
        ins(&mut self.m.globals, op::CONSTANT_COMPOSITE, &ops);
        Ok(id)
    }

    // ── globals: cbuffers, resources, consts ─────────────────────────

    fn build_globals(&mut self) -> Result<(), String> {
        // capabilities / memory model / ext imports
        ins(&mut self.m.caps, op::CAPABILITY, &[cap::SHADER]);
        let gid = self.m.fresh();
        ins_str(&mut self.m.imports, op::EXT_INST_IMPORT, gid, "GLSL.std.450");
        self.glsl_ext = gid;
        ins(
            &mut self.m.memory,
            op::MEMORY_MODEL,
            &[0 /*Logical*/, 1 /*GLSL450*/],
        );

        // ── cbuffers ──
        let needs_matrix = {
            let mut n = false;
            for c in &self.prog.cbuffers {
                for (ty, _) in &c.fields {
                    if mat_cols(&canon(ty)).is_some() {
                        n = true;
                    }
                }
            }
            n
        };
        if needs_matrix {
            ins(&mut self.m.caps, op::CAPABILITY, &[cap::MATRIX]);
        }

        let cbuffers: Vec<CBuffer> = self.prog.cbuffers.clone();
        let mut next_binding: u32 = 0;
        for c in &cbuffers {
            let b = next_binding.max(c.binding);
            next_binding = b + 1;
            let mut offset: u32 = 0;
            let mut member_tys = Vec::new();
            let mut layout = Vec::new();
            for (ty, _name) in &c.fields {
                let ct = canon(ty);
                let al = align_of(&ct);
                offset = (offset + al - 1) / al * al;
                layout.push((ct.clone(), offset));
                offset += size_of_std140(&ct);
                member_tys.push(self.ty(&ct)?);
            }
            let sid = self.m.fresh();
            let mut ops = vec![sid];
            ops.extend_from_slice(&member_tys);
            ins(&mut self.m.globals, op::TYPE_STRUCT, &ops);
            self.m.name(sid, &format!("{}_t", c.name));
            self.m.decorate(sid, deco::BLOCK, &[]);
            for (idx, (ct, off)) in layout.iter().enumerate() {
                self.m.member_decorate(sid, idx as u32, deco::OFFSET, &[*off]);
                if mat_cols(ct).is_some() {
                    self.m.member_decorate(
                        sid,
                        idx as u32,
                        deco::COL_MAJOR,
                        &[],
                    );
                    self.m.member_decorate(sid, idx as u32, deco::MATRIX_STRIDE, &[16]);
                }
            }
            let pty = self.ptr(storage::UNIFORM, sid)?;
            let var = self.m.fresh();
            ins(&mut self.m.globals, op::VARIABLE, &[pty, var, storage::UNIFORM]);
            self.m.name(var, &c.name);
            self.m.decorate(var, deco::DESCRIPTOR_SET, &[0]);
            self.m.decorate(var, deco::BINDING, &[b]);
            for (idx, (_, name)) in c.fields.iter().enumerate() {
                self.cb_fields.insert(
                    name.clone(),
                    GlobalField {
                        var,
                        ty: canon(&c.fields[idx].0),
                        var_ty: sid,
                        index: idx as u32,
                    },
                );
            }
        }

        // storage images are declared without a format, which needs explicit caps
        let has_storage_image = self
            .prog
            .resources
            .iter()
            .any(|r| matches!(r.kind, ResourceKind::RwTexture2D));
        if has_storage_image {
            ins(&mut self.m.caps, op::CAPABILITY, &[55]); // StorageImageReadWithoutFormat
            ins(&mut self.m.caps, op::CAPABILITY, &[56]); // StorageImageWriteWithoutFormat
        }

        // ── resources ──
        let resources: Vec<(String, u32, String)> = self
            .prog
            .resources
            .iter()
            .map(|r| {
                let kind = match r.kind {
                    ResourceKind::Texture2D => "texture2d",
                    ResourceKind::Sampler => "sampler",
                    ResourceKind::RwTexture2D => "rw_texture2d",
                };
                (r.name.clone(), r.binding, kind.to_string())
            })
            .collect();
        for (name, binding, kind) in resources {
            let b = next_binding.max(binding);
            next_binding = b + 1;
            let t = self.ty(&kind)?;
            let pty = self.ptr(storage::UNIFORM_CONSTANT, t)?;
            let var = self.m.fresh();
            ins(
                &mut self.m.globals,
                op::VARIABLE,
                &[pty, var, storage::UNIFORM_CONSTANT],
            );
            self.m.name(var, &name);
            self.m.decorate(var, deco::DESCRIPTOR_SET, &[0]);
            self.m.decorate(var, deco::BINDING, &[b]);
            self.resources.insert(name.clone(), ResInfo { var, kind });
        }

        // ── module constants ──
        let consts = self.prog.consts.clone();
        for ct in &consts {
            if let Some((ty, id)) = self.eval_const(&ct.value, &canon(&ct.ty))? {
                self.consts.insert(ct.name.clone(), ConstVal { ty, id });
            }
        }
        Ok(())
    }

    fn eval_const(&mut self, e: &SExpr, want: &str) -> Result<Option<(String, u32)>, String> {
        match e {
            SExpr::Int(v) => {
                let id = self.const_i32(*v as i32)?;
                Ok(Some(("i32".into(), id)))
            }
            SExpr::Float(s) => {
                let v: f32 = s.parse().map_err(|_| format!("spirv: bad float `{s}`"))?;
                let id = self.const_f32(v)?;
                Ok(Some(("f32".into(), id)))
            }
            SExpr::Bool(b) => {
                let id = self.const_bool(*b)?;
                Ok(Some(("bool".into(), id)))
            }
            SExpr::Unary(o, x) if o == "-" => {
                if let Some((_, id)) = self.eval_const(x, want)? {
                    // negate via a 0 - x composite is not needed for constants:
                    // recompute from the literal when possible.
                    if let SExpr::Float(s) = &**x {
                        let v: f32 = s.parse().unwrap_or(0.0);
                        let nid = self.const_f32(-v)?;
                        return Ok(Some(("f32".into(), nid)));
                    }
                    if let SExpr::Int(v) = &**x {
                        let nid = self.const_i32(-(*v as i32))?;
                        return Ok(Some(("i32".into(), nid)));
                    }
                    return Ok(Some(("f32".into(), id)));
                }
                Ok(None)
            }
            SExpr::Call(name, args) => {
                let ct = canon(name);
                if vec_len(&ct).is_some() || mat_cols(&ct).is_some() {
                    let mut parts = Vec::new();
                    for a in args {
                        match self.eval_const(a, want)? {
                            Some((_, id)) => parts.push(id),
                            None => return Ok(None),
                        }
                    }
                    if parts.len() == 1 {
                        // splat
                        let n = vec_len(&ct).unwrap_or(4);
                        let p = parts[0];
                        parts = vec![p; n as usize];
                    }
                    let id = self.const_composite(&ct, &parts)?;
                    return Ok(Some((ct, id)));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn env_names(&self) -> HashMap<String, String> {
        let mut env = HashMap::new();
        for (k, v) in &self.cb_fields {
            env.insert(k.clone(), v.ty.clone());
        }
        for (k, v) in &self.consts {
            env.insert(k.clone(), v.ty.clone());
        }
        for (k, v) in &self.resources {
            env.insert(k.clone(), v.kind.clone());
        }
        env
    }
}

// ───────────────────────── function body emission ─────────────────────────

#[derive(Clone)]
struct Local {
    ty: String,
    ty_id: u32,
    ptr_id: u32,
    var: u32,
}

#[derive(Clone)]
struct Val {
    id: u32,
    ty: String,
}

struct FnEmit<'a> {
    c: &'a mut Ctx,
    env: HashMap<String, Local>,
    params: Vec<u32>,
    entry_label: Vec<u32>,
    fn_vars: Vec<u32>,
    body: Vec<u32>,
    terminated: bool,
    is_entry: bool,
    /// struct return bookkeeping for entry points: struct ty name
    out_struct: Option<String>,
    out_vars: HashMap<String, u32>,
    out_loc_var: Option<u32>,
}

impl<'a> FnEmit<'a> {
    fn emit(&mut self, sink: &mut Vec<u32>, opcode: u32, ops: &[u32]) {
        ins(sink, opcode, ops);
    }

    fn block_label(&mut self) -> u32 {
        let id = self.c.m.fresh();
        id
    }

    fn start_block(&mut self, id: u32) {
        ins(&mut self.body, op::LABEL, &[id]);
        self.terminated = false;
    }

    fn new_local(
        &mut self,
        name: &str,
        ty: &str,
        init: Option<Val>,
    ) -> Result<Val, String> {
        let ct = canon(ty);
        let ty_id = self.c.ty(&ct)?;
        let ptr_id = self.c.ptr(storage::FUNCTION, ty_id)?;
        let var = self.c.m.fresh();
        ins(&mut self.fn_vars, op::VARIABLE, &[ptr_id, var, storage::FUNCTION]);
        self.c.m.name(var, name);
        self.env.insert(
            name.to_string(),
            Local {
                ty: ct.clone(),
                ty_id,
                ptr_id,
                var,
            },
        );
        if let Some(v) = init {
            let v = self.coerce(v, &ct)?;
            ins(&mut self.body, op::STORE, &[var, v.id]);
        }
        Ok(Val { id: var, ty: ct })
    }

    /// Broadcast a scalar to a vector, or retype where compatible.
    fn coerce(&mut self, v: Val, want: &str) -> Result<Val, String> {
        let want = canon(want);
        if v.ty == want {
            return Ok(v);
        }
        if let Some(n) = vec_len(&want) {
            if vec_len(&v.ty).is_none() && is_float_ty(&v.ty) {
                let t = self.c.ty(&want)?;
                let id = self.c.m.fresh();
                let mut ops = vec![t, id];
                for _ in 0..n {
                    ops.push(v.id);
                }
                ins(&mut self.body, op::COMPOSITE_CONSTRUCT, &ops);
                return Ok(Val { id, ty: want });
            }
        }
        Ok(Val {
            id: v.id,
            ty: v.ty,
        })
    }

    fn load(&mut self, ptr: u32, ty: &str) -> Result<Val, String> {
        let t = self.c.ty(ty)?;
        let id = self.c.m.fresh();
        ins(&mut self.body, op::LOAD, &[t, id, ptr]);
        Ok(Val {
            id,
            ty: ty.to_string(),
        })
    }

    fn access_chain_st(
        &mut self,
        storage_class: u32,
        base: u32,
        base_ty_name: &str,
        indices: &[u32],
        result_ty_name: &str,
    ) -> Result<u32, String> {
        let rt = self.c.ty(result_ty_name)?;
        let pt = self.c.ptr(storage_class, rt)?;
        let id = self.c.m.fresh();
        let mut ops = vec![pt, id, base];
        ops.extend_from_slice(indices);
        ins(&mut self.body, op::ACCESS_CHAIN, &ops);
        let _ = base_ty_name;
        Ok(id)
    }

    fn access_chain(
        &mut self,
        base: u32,
        base_ty_name: &str,
        indices: &[u32],
        result_ty_name: &str,
    ) -> Result<u32, String> {
        self.access_chain_st(
            storage::FUNCTION,
            base,
            base_ty_name,
            indices,
            result_ty_name,
        )
    }

    fn struct_field_index(&self, struct_ty: &str, field: &str) -> Option<u32> {
        self.c
            .struct_fields
            .get(struct_ty)
            .and_then(|fs| fs.iter().position(|(n, _)| n == field).map(|i| i as u32))
    }

    fn struct_field_ty(&self, struct_ty: &str, field: &str) -> Option<String> {
        self.c
            .struct_fields
            .get(struct_ty)
            .and_then(|fs| fs.iter().find(|(n, _)| n == field).map(|(_, t)| t.clone()))
    }

    // ── expressions ─────────────────────────────────────────────────

    fn type_of(&self, e: &SExpr) -> String {
        let mut env = self.c.env_names();
        for (k, v) in &self.env {
            env.insert(k.clone(), v.ty.clone());
        }
        canon(&expr_type(e, &env, &self.c.sf))
    }

    fn emit_expr(&mut self, e: &SExpr) -> Result<Val, String> {
        match e {
            SExpr::Int(v) => {
                let id = self.c.const_i32(*v as i32)?;
                Ok(Val {
                    id,
                    ty: "i32".into(),
                })
            }
            SExpr::Float(s) => {
                let v: f32 = s.parse().map_err(|_| format!("spirv: bad float `{s}`"))?;
                let id = self.c.const_f32(v)?;
                Ok(Val {
                    id,
                    ty: "f32".into(),
                })
            }
            SExpr::Bool(b) => {
                let id = self.c.const_bool(*b)?;
                Ok(Val {
                    id,
                    ty: "bool".into(),
                })
            }
            SExpr::Ident(n) => self.emit_ident(n),
            SExpr::Field(obj, f) => self.emit_field(obj, f),
            SExpr::Index(obj, idx) => {
                let base = self.emit_expr(obj)?;
                let i = self.emit_expr(idx)?;
                if let Some(n) = vec_len(&base.ty) {
                    let _ = n;
                    if base.ty.starts_with('m') {
                        // matrix column
                        let comp = "vec4";
                        let id = self.c.m.fresh();
                        let t = self.c.ty(comp)?;
                        ins(
                            &mut self.body,
                            op::COMPOSITE_EXTRACT,
                            &[t, id, base.id, i.id],
                        );
                        return Ok(Val {
                            id,
                            ty: comp.into(),
                        });
                    }
                    let id = self.c.m.fresh();
                    let t = self.c.ty("f32")?;
                    ins(
                        &mut self.body,
                        op::COMPOSITE_EXTRACT,
                        &[t, id, base.id, i.id],
                    );
                    return Ok(Val {
                        id,
                        ty: "f32".into(),
                    });
                }
                Ok(base)
            }
            SExpr::Unary(o, x) => {
                let v = self.emit_expr(x)?;
                match o.as_str() {
                    "-" => {
                        let t = self.c.ty(&v.ty)?;
                        let id = self.c.m.fresh();
                        let opc = if is_int_ty(&v.ty) {
                            op::I_SUB
                        } else {
                            op::F_NEGATE
                        };
                        if opc == op::I_SUB {
                            let zero = self.c.const_i32(0)?;
                            ins(&mut self.body, op::I_SUB, &[t, id, zero, v.id]);
                        } else {
                            ins(&mut self.body, op::F_NEGATE, &[t, id, v.id]);
                        }
                        Ok(Val {
                            id,
                            ty: v.ty,
                        })
                    }
                    "!" => {
                        let t = self.c.ty("bool")?;
                        let id = self.c.m.fresh();
                        ins(&mut self.body, op::LOGICAL_NOT, &[t, id, v.id]);
                        Ok(Val {
                            id,
                            ty: "bool".into(),
                        })
                    }
                    "+" => Ok(v),
                    _ => Err(format!("spirv: unsupported unary `{o}`")),
                }
            }
            SExpr::Bin(l, o, r) => self.emit_bin(l, o, r),
            SExpr::Call(name, args) => self.emit_call(name, args),
        }
    }

    fn emit_ident(&mut self, n: &str) -> Result<Val, String> {
        if let Some(l) = self.env.get(n).cloned() {
            return self.load(l.var, &l.ty);
        }
        if let Some(g) = self.c.cb_fields.get(n).cloned() {
            let idx = self.c.const_i32(g.index as i32)?;
            let ptr = self.access_chain_st(storage::UNIFORM, g.var, "", &[idx], &g.ty)?;
            return self.load(ptr, &g.ty);
        }
        if let Some(cv) = self.c.consts.get(n).cloned() {
            return Ok(Val {
                id: cv.id,
                ty: cv.ty,
            });
        }
        if let Some(r) = self.c.resources.get(n).cloned() {
            let l = self.load(r.var, &r.kind)?;
            return Ok(l);
        }
        Err(format!("spirv: unknown identifier `{n}`"))
    }

    fn emit_field(&mut self, obj: &SExpr, f: &str) -> Result<Val, String> {
        // struct member?
        let ot = self.type_of(obj);
        if self.struct_field_index(&ot, f).is_some() {
            let base_ptr = self.place(obj)?;
            let idx = self.struct_field_index(&ot, f).unwrap();
            let ft = self.struct_field_ty(&ot, f).unwrap();
            let ci = self.c.const_i32(idx as i32)?;
            let ptr = self.access_chain(base_ptr, &ot, &[ci], &ft)?;
            return self.load(ptr, &ft);
        }
        // swizzle
        let base = self.emit_expr(obj)?;
        if let Some(n) = vec_len(&base.ty) {
            let comps: Vec<u32> = f
                .chars()
                .filter_map(|ch| match ch {
                    'x' | 'r' | 's' => Some(0u32),
                    'y' | 'g' | 't' => Some(1),
                    'z' | 'b' | 'p' => Some(2),
                    'w' | 'a' | 'q' => Some(3),
                    _ => None,
                })
                .collect();
            if comps.is_empty() || comps.len() > 4 {
                return Err(format!("spirv: bad swizzle `.{f}`"));
            }
            // keep the component kind (float / int / uint) of the source
            let (scal, pfx) = if base.ty.starts_with("ivec") {
                ("i32", "ivec")
            } else if base.ty.starts_with("uvec") {
                ("u32", "uvec")
            } else {
                ("f32", "vec")
            };
            let out_ty = match comps.len() {
                1 => scal.to_string(),
                2 => format!("{pfx}2"),
                3 => format!("{pfx}3"),
                _ => format!("{pfx}4"),
            };
            let t = self.c.ty(&out_ty)?;
            let id = self.c.m.fresh();
            if comps.len() == 1 {
                let mut ops = vec![t, id, base.id];
                ops.extend_from_slice(&comps);
                ins(&mut self.body, op::COMPOSITE_EXTRACT, &ops);
            } else {
                // multi-component swizzle: OpVectorShuffle over the source twice
                let mut ops = vec![t, id, base.id, base.id];
                ops.extend_from_slice(&comps);
                ins(&mut self.body, op::VECTOR_SHUFFLE, &ops);
            }
            let _ = n;
            return Ok(Val { id, ty: out_ty });
        }
        Err(format!("spirv: cannot take field `{f}` of `{ot}`"))
    }

    /// Resolve an lvalue expression to a pointer id.
    fn place(&mut self, e: &SExpr) -> Result<u32, String> {
        match e {
            SExpr::Ident(n) => {
                if let Some(l) = self.env.get(n).cloned() {
                    return Ok(l.var);
                }
                Err(format!("spirv: cannot assign to `{n}`"))
            }
            SExpr::Field(obj, f) => {
                let ot = self.type_of(obj);
                if self.struct_field_index(&ot, f).is_some() {
                    let base = self.place(obj)?;
                    let idx = self.struct_field_index(&ot, f).unwrap();
                    let ft = self.struct_field_ty(&ot, f).unwrap();
                    let ci = self.c.const_i32(idx as i32)?;
                    return self.access_chain(base, &ot, &[ci], &ft);
                }
                Err(format!("spirv: cannot assign to swizzle `.{}`", f))
            }
            _ => Err("spirv: unsupported assignment target".into()),
        }
    }

    fn emit_bin(&mut self, l: &SExpr, o: &str, r: &SExpr) -> Result<Val, String> {
        let lv = self.emit_expr(l)?;
        let rv = self.emit_expr(r)?;
        self.bin_op(lv, o, rv)
    }

    fn bin_op(&mut self, lv: Val, o: &str, rv: Val) -> Result<Val, String> {
        let lt = lv.ty.clone();
        let rt = rv.ty.clone();
        // matrix products
        if mat_cols(&lt).is_some() || mat_cols(&rt).is_some() {
            let (mcol, mn) = mat_cols(&lt)
                .or_else(|| mat_cols(&rt))
                .ok_or("spirv: mat?" )?;
            match o {
                "*" if mat_cols(&lt).is_some() && mat_cols(&rt).is_some() => {
                    let t = self.c.ty(&lt)?;
                    let id = self.c.m.fresh();
                    ins(&mut self.body, op::MATRIX_TIMES_MATRIX, &[t, id, lv.id, rv.id]);
                    return Ok(Val { id, ty: lt });
                }
                "*" if mat_cols(&lt).is_some() && vec_len(&rt).is_some() => {
                    let t = self.c.ty(&rt)?;
                    let id = self.c.m.fresh();
                    ins(&mut self.body, op::MATRIX_TIMES_VECTOR, &[t, id, lv.id, rv.id]);
                    return Ok(Val { id, ty: rt });
                }
                "*" if vec_len(&lt).is_some() && mat_cols(&rt).is_some() => {
                    let t = self.c.ty(&lt)?;
                    let id = self.c.m.fresh();
                    ins(&mut self.body, op::VECTOR_TIMES_MATRIX, &[t, id, lv.id, rv.id]);
                    return Ok(Val { id, ty: lt });
                }
                "*" if mat_cols(&lt).is_some() => {
                    let t = self.c.ty(&lt)?;
                    let id = self.c.m.fresh();
                    ins(&mut self.body, op::MATRIX_TIMES_SCALAR, &[t, id, lv.id, rv.id]);
                    return Ok(Val { id, ty: lt });
                }
                _ => {
                    let _ = (mcol, mn);
                    return Err(format!("spirv: unsupported matrix operator `{o}`"));
                }
            }
        }

        // scalar / vector arithmetic
        let target = if vec_len(&lt).is_some() {
            lt.clone()
        } else if vec_len(&rt).is_some() {
            rt.clone()
        } else if is_int_ty(&lt) || is_int_ty(&rt) {
            "i32".to_string()
        } else {
            "f32".to_string()
        };

        // comparisons / logic first (bool results)
        let cmp = match o {
            "<" => Some((op::F_ORD_LESS_THAN, op::S_LESS_THAN)),
            ">" => Some((op::F_ORD_GREATER_THAN, op::S_GREATER_THAN)),
            "<=" => Some((op::F_ORD_LESS_THAN_EQUAL, op::S_LESS_THAN_EQUAL)),
            ">=" => Some((op::F_ORD_GREATER_THAN_EQUAL, op::S_GREATER_THAN_EQUAL)),
            "==" => Some((op::F_ORD_EQUAL, op::I_EQUAL)),
            "!=" => Some((op::F_ORD_NOT_EQUAL, op::I_NOT_EQUAL)),
            _ => None,
        };
        if let Some((fopc, iopc)) = cmp {
            let a = self.coerce(lv, &target)?;
            let b = self.coerce(rv, &target)?;
            let t = self.c.ty("bool")?;
            let id = self.c.m.fresh();
            let opc = if is_int_ty(&target) { iopc } else { fopc };
            ins(&mut self.body, opc, &[t, id, a.id, b.id]);
            return Ok(Val {
                id,
                ty: "bool".into(),
            });
        }
        match o {
            "&&" | "||" => {
                let t = self.c.ty("bool")?;
                let id = self.c.m.fresh();
                let opc = if o == "&&" {
                    op::LOGICAL_AND
                } else {
                    op::LOGICAL_OR
                };
                ins(&mut self.body, opc, &[t, id, lv.id, rv.id]);
                return Ok(Val {
                    id,
                    ty: "bool".into(),
                });
            }
            _ => {}
        }

        let a = self.coerce(lv, &target)?;
        let b = self.coerce(rv, &target)?;
        let int = is_int_ty(&target);
        // vector * scalar / scalar * vector
        if o == "*" && vec_len(&target).is_some() {
            let ls = vec_len(&a.ty).is_none();
            let rs = vec_len(&b.ty).is_none();
            if ls != rs {
                let t = self.c.ty(&target)?;
                let id = self.c.m.fresh();
                if ls {
                    ins(
                        &mut self.body,
                        op::VECTOR_TIMES_SCALAR,
                        &[t, id, b.id, a.id],
                    );
                } else {
                    ins(
                        &mut self.body,
                        op::VECTOR_TIMES_SCALAR,
                        &[t, id, a.id, b.id],
                    );
                }
                return Ok(Val { id, ty: target });
            }
        }
        let opc = match (o, int) {
            ("+", true) => op::I_ADD,
            ("+", false) => op::F_ADD,
            ("-", true) => op::I_SUB,
            ("-", false) => op::F_SUB,
            ("*", true) => op::I_MUL,
            ("*", false) => op::F_MUL,
            ("/", true) => op::I_DIV,
            ("/", false) => op::F_DIV,
            _ => return Err(format!("spirv: unsupported operator `{o}`")),
        };
        let t = self.c.ty(&target)?;
        let id = self.c.m.fresh();
        ins(&mut self.body, opc, &[t, id, a.id, b.id]);
        Ok(Val { id, ty: target })
    }

    fn glsl(&mut self, ext: u32, args: &[Val]) -> Result<Val, String> {
        let ty = args
            .first()
            .map(|a| a.ty.clone())
            .unwrap_or_else(|| "f32".into());
        let t = self.c.ty(&ty)?;
        let gid = self.c.glsl_ext;
        // the GLSL.std.450 instruction index is a *literal*, not an id
        let id = self.c.m.fresh();
        let mut ops = vec![t, id, gid, ext];
        for a in args {
            ops.push(a.id);
        }
        ins(&mut self.body, op::EXT_INST, &ops);
        Ok(Val { id, ty })
    }

    fn emit_call(&mut self, name: &str, args: &[SExpr]) -> Result<Val, String> {
        let ct = canon(name);
        // constructor: vec3 / vec4 / mat4 ...
        if vec_len(&ct).is_some() || mat_cols(&ct).is_some() {
            let mut parts = Vec::new();
            for a in args {
                let v = self.emit_expr(a)?;
                parts.push(v);
            }
            let t = self.c.ty(&ct)?;
            let id = self.c.m.fresh();
            let mut ops = vec![t, id];
            if parts.len() == 1 {
                let n = vec_len(&ct).unwrap_or(4);
                for _ in 0..n {
                    ops.push(parts[0].id);
                }
            } else {
                for p in &parts {
                    ops.push(p.id);
                }
            }
            ins(&mut self.body, op::COMPOSITE_CONSTRUCT, &ops);
            return Ok(Val { id, ty: ct });
        }
        // scalar constructors / conversions: float(x), int(x), uint(x)
        if ct == "f32" || ct == "i32" || ct == "u32" {
            let v = self.emit_expr(args.first().ok_or("spirv: conversion needs 1 arg")?)?;
            if v.ty == ct {
                return Ok(Val { id: v.id, ty: ct });
            }
            let opc = match (v.ty.as_str(), ct.as_str()) {
                ("i32", "f32") => 111u32, // OpConvertSToF
                ("u32", "f32") => 112,    // OpConvertUToF
                ("f32", "i32") => 110,    // OpConvertFToS
                ("f32", "u32") => 109,    // OpConvertFToU
                _ if is_int_ty(&v.ty) && is_int_ty(&ct) => 114, // OpSConvert
                _ => 115,                 // OpFConvert
            };
            let t = self.c.ty(&ct)?;
            let id = self.c.m.fresh();
            ins(&mut self.body, opc, &[t, id, v.id]);
            return Ok(Val { id, ty: ct });
        }
        match name {
            "sample_tex" | "sample" | "tex2d" => {
                if args.len() < 3 {
                    return Err("spirv: sample_tex needs (texture, sampler, uv)".into());
                }
                let tex = self.emit_ident(match &args[0] {
                    SExpr::Ident(n) => n,
                    _ => return Err("spirv: sample_tex texture must be a name".into()),
                })?;
                let smp = self.emit_ident(match &args[1] {
                    SExpr::Ident(n) => n,
                    _ => return Err("spirv: sample_tex sampler must be a name".into()),
                })?;
                let mut uv = self.emit_expr(&args[2])?;
                if uv.ty != "vec2" {
                    let comps: Vec<u32> = vec![0, 1];
                    let t = self.c.ty("vec2")?;
                    let id = self.c.m.fresh();
                    let mut ops = vec![t, id, uv.id];
                    ops.extend_from_slice(&comps);
                    ins(&mut self.body, op::VECTOR_SHUFFLE, &ops);
                    uv = Val {
                        id,
                        ty: "vec2".into(),
                    };
                }
                let si_ty = {
                    let t = self.c.ty("texture2d")?;
                    let key = format!("sampledimage#{t}");
                    match self.c.tmap.get(&key) {
                        Some(&id) => id,
                        None => {
                            let sid = self.c.m.fresh();
                            ins(&mut self.c.m.globals, op::TYPE_SAMPLED_IMAGE, &[sid, t]);
                            self.c.tmap.insert(key, sid);
                            sid
                        }
                    }
                };
                let si = self.c.m.fresh();
                ins(
                    &mut self.body,
                    op::SAMPLED_IMAGE,
                    &[si_ty, si, tex.id, smp.id],
                );
                let vt = self.c.ty("vec4")?;
                let id = self.c.m.fresh();
                ins(
                    &mut self.body,
                    op::IMAGE_SAMPLE_IMPLICIT,
                    &[vt, id, si, uv.id],
                );
                return Ok(Val {
                    id,
                    ty: "vec4".into(),
                });
            }
            "store_tex" | "store_texture" => {
                if args.len() < 3 {
                    return Err("spirv: store_tex needs (image, coord, value)".into());
                }
                let img = self.emit_ident(match &args[0] {
                    SExpr::Ident(n) => n,
                    _ => return Err("spirv: store_tex image must be a name".into()),
                })?;
                let coord = self.emit_expr(&args[1])?;
                let val = self.emit_expr(&args[2])?;
                ins(&mut self.body, 99 /*OpImageWrite*/, &[img.id, coord.id, val.id]);
                return Ok(val);
            }
            "dot" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                let t = self.c.ty("f32")?;
                let id = self.c.m.fresh();
                ins(&mut self.body, op::DOT, &[t, id, a.id, b.id]);
                return Ok(Val {
                    id,
                    ty: "f32".into(),
                });
            }
            "mul" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                return self.bin_op(a, "*", b);
            }
            "saturate" => {
                let v = self.emit_expr(&args[0])?;
                let target = v.ty.clone();
                let z0 = self.c.const_f32(0.0)?;
                let o0 = self.c.const_f32(1.0)?;
                let zero = self.coerce(
                    Val {
                        id: z0,
                        ty: "f32".into(),
                    },
                    &target,
                )?;
                let one = self.coerce(
                    Val {
                        id: o0,
                        ty: "f32".into(),
                    },
                    &target,
                )?;
                return self.glsl(op::GLSL_FClamp, &[v, zero, one]);
            }
            "frac" | "fract" => {
                let v = self.emit_expr(&args[0])?;
                return self.glsl(op::GLSL_Fract, &[v]);
            }
            "lerp" | "mix" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                let t = self.emit_expr(&args[2])?;
                let target = a.ty.clone();
                let b2 = self.coerce(b, &target)?;
                let t2 = self.coerce(t, &target)?;
                return self.glsl(op::GLSL_FMix, &[a, b2, t2]);
            }
            "min" | "max" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                let target = a.ty.clone();
                let b2 = self.coerce(b, &target)?;
                let opc = if name == "min" {
                    op::GLSL_FMin
                } else {
                    op::GLSL_FMax
                };
                return self.glsl(opc, &[a, b2]);
            }
            "clamp" => {
                let a = self.emit_expr(&args[0])?;
                let lo = self.emit_expr(&args[1])?;
                let hi = self.emit_expr(&args[2])?;
                let target = a.ty.clone();
                let lo2 = self.coerce(lo, &target)?;
                let hi2 = self.coerce(hi, &target)?;
                return self.glsl(op::GLSL_FClamp, &[a, lo2, hi2]);
            }
            "pow" | "atan2" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                let opc = if name == "pow" {
                    op::GLSL_Pow
                } else {
                    op::GLSL_Atan2
                };
                return self.glsl(opc, &[a, b]);
            }
            "smoothstep" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                let c = self.emit_expr(&args[2])?;
                let target = c.ty.clone();
                let a2 = self.coerce(a, &target)?;
                let b2 = self.coerce(b, &target)?;
                return self.glsl(op::GLSL_SmoothStep, &[a2, b2, c]);
            }
            "normalize" | "length" | "abs" | "sqrt" | "sin" | "cos" | "tan" | "floor"
            | "ceil" | "exp" | "log" | "exp2" | "log2" | "tanh" | "rsqrt" | "sign"
            | "step" | "reflect" => {
                let v = self.emit_expr(&args[0])?;
                let opc = match name {
                    "normalize" => op::GLSL_Normalize,
                    "length" => op::GLSL_Length,
                    "abs" => op::GLSL_FAbs,
                    "sqrt" => op::GLSL_Sqrt,
                    "sin" => op::GLSL_Sin,
                    "cos" => op::GLSL_Cos,
                    "tan" => op::GLSL_Tan,
                    "floor" => op::GLSL_Floor,
                    "ceil" => op::GLSL_Ceil,
                    "exp" => op::GLSL_Exp,
                    "log" => op::GLSL_Log,
                    "exp2" => op::GLSL_Exp2,
                    "log2" => op::GLSL_Log2,
                    "tanh" => op::GLSL_Tanh,
                    "rsqrt" => op::GLSL_InverseSqrt,
                    "sign" => op::GLSL_FSign,
                    _ => op::GLSL_Step,
                };
                if name == "length" {
                    let t = self.c.ty("f32")?;
                    let gid = self.c.glsl_ext;
                    let id = self.c.m.fresh();
                    ins(&mut self.body, op::EXT_INST, &[t, id, gid, opc, v.id]);
                    return Ok(Val {
                        id,
                        ty: "f32".into(),
                    });
                }
                return self.glsl(opc, &[v]);
            }
            "cross" => {
                let a = self.emit_expr(&args[0])?;
                let b = self.emit_expr(&args[1])?;
                return self.glsl(op::GLSL_Cross, &[a, b]);
            }
            _ => {}
        }
        // user function call
        if let Some((fid, _fty)) = self.c.fn_types.get(name).cloned() {
            let mut vals = Vec::new();
            for a in args {
                vals.push(self.emit_expr(a)?);
            }
            let ret_ty = self
                .c
                .prog
                .funcs
                .iter()
                .find(|f| f.name == name)
                .map(|f| canon(&f.ret_ty))
                .unwrap_or_else(|| "f32".into());
            let t = self.c.ty(&ret_ty)?;
            let id = self.c.m.fresh();
            let mut ops = vec![t, id, fid];
            for v in vals {
                ops.push(v.id);
            }
            ins(&mut self.body, op::FUNCTION_CALL, &ops);
            return Ok(Val { id, ty: ret_ty });
        }
        Err(format!("spirv: unknown function `{name}`"))
    }

    // ── statements ───────────────────────────────────────────────────

    fn emit_stmts(&mut self, body: &[SStmt]) -> Result<(), String> {
        for s in body {
            if self.terminated {
                break;
            }
            self.emit_stmt(s)?;
        }
        Ok(())
    }

    fn emit_stmt(&mut self, s: &SStmt) -> Result<(), String> {
        match s {
            SStmt::Let { name, ty, init } => {
                let tyname = match (ty, init) {
                    (Some(t), _) => canon(t),
                    (None, Some(e)) => self.type_of(e),
                    (None, None) => "f32".into(),
                };
                let initv = match init {
                    Some(e) => Some(self.emit_expr(e)?),
                    None => None,
                };
                let initv = match initv {
                    Some(v) => Some(v),
                    None => {
                        // materialise an undef of the right type
                        let t = self.c.ty(&tyname)?;
                        let id = self.c.m.fresh();
                        ins(&mut self.body, op::UNDEF, &[t, id]);
                        Some(Val {
                            id,
                            ty: tyname.clone(),
                        })
                    }
                };
                self.new_local(name, &tyname, initv)?;
            }
            SStmt::Assign { target, op, value } => {
                let val = self.emit_expr(value)?;
                let ptr = self.place(target)?;
                let tty = match target {
                    SExpr::Ident(n) => self.env.get(n).map(|l| l.ty.clone()),
                    SExpr::Field(obj, f) => {
                        let ot = self.type_of(obj);
                        self.struct_field_ty(&ot, f)
                    }
                    _ => None,
                }
                .unwrap_or_else(|| val.ty.clone());
                let final_val = if op == "=" {
                    self.coerce(val, &tty)?
                } else {
                    let cur = self.load(ptr, &tty)?;
                    let bop = match op.as_str() {
                        "+=" => "+",
                        "-=" => "-",
                        "*=" => "*",
                        "/=" => "/",
                        other => return Err(format!("spirv: unsupported assign op `{other}`")),
                    };
                    self.bin_op(cur, bop, val)?
                };
                ins(&mut self.body, op::STORE, &[ptr, final_val.id]);
            }
            SStmt::If {
                cond,
                then_b,
                else_b,
            } => {
                let c = self.emit_expr(cond)?;
                let then_l = self.block_label();
                let else_l = self.block_label();
                let merge_l = self.block_label();
                ins(&mut self.body, op::SELECTION_MERGE, &[merge_l, 0]);
                ins(
                    &mut self.body,
                    op::BRANCH_CONDITIONAL,
                    &[c.id, then_l, else_l],
                );
                self.start_block(then_l);
                self.emit_stmts(then_b)?;
                if !self.terminated {
                    ins(&mut self.body, op::BRANCH, &[merge_l]);
                }
                self.start_block(else_l);
                self.emit_stmts(else_b)?;
                if !self.terminated {
                    ins(&mut self.body, op::BRANCH, &[merge_l]);
                }
                self.start_block(merge_l);
            }
            SStmt::For {
                var,
                start,
                end,
                body,
            } => {
                let s0 = self.emit_expr(start)?;
                if !self.env.contains_key(var) {
                    self.new_local(var, "i32", None)?;
                }
                let lp = self.env.get(var).cloned().unwrap();
                let s0 = self.coerce(s0, "i32")?;
                ins(&mut self.body, op::STORE, &[lp.var, s0.id]);
                let head = self.block_label();
                let body_l = self.block_label();
                let cont = self.block_label();
                let merge = self.block_label();
                ins(&mut self.body, op::BRANCH, &[head]);
                self.start_block(head);
                ins(&mut self.body, op::LOOP_MERGE, &[merge, cont, 0]);
                let cur = self.load(lp.var, "i32")?;
                let endv = self.emit_expr(end)?;
                let bt = self.c.ty("bool")?;
                let cond = self.c.m.fresh();
                ins(&mut self.body, op::S_LESS_THAN, &[bt, cond, cur.id, endv.id]);
                ins(
                    &mut self.body,
                    op::BRANCH_CONDITIONAL,
                    &[cond, body_l, merge],
                );
                self.start_block(body_l);
                self.emit_stmts(body)?;
                if !self.terminated {
                    ins(&mut self.body, op::BRANCH, &[cont]);
                }
                self.start_block(cont);
                let cur2 = self.load(lp.var, "i32")?;
                let one = self.c.const_i32(1)?;
                let it = self.c.ty("i32")?;
                let nxt = self.c.m.fresh();
                ins(&mut self.body, op::I_ADD, &[it, nxt, cur2.id, one]);
                ins(&mut self.body, op::STORE, &[lp.var, nxt]);
                ins(&mut self.body, op::BRANCH, &[head]);
                self.start_block(merge);
            }
            SStmt::Return(v) => {
                match v {
                    Some(e) => {
                        let val = self.emit_expr(e)?;
                        if self.is_entry {
                            if let Some(st) = self.out_struct.clone() {
                                // write every struct field into its output variable
                                let fields = self
                                    .c
                                    .struct_fields
                                    .get(&st)
                                    .cloned()
                                    .unwrap_or_default();
                                for (idx, (fname, fty)) in fields.iter().enumerate() {
                                    if let Some(&outv) = self.out_vars.get(fname) {
                                        let t = self.c.ty(fty)?;
                                        let ex = self.c.m.fresh();
                                        ins(
                                            &mut self.body,
                                            op::COMPOSITE_EXTRACT,
                                            &[t, ex, val.id, idx as u32],
                                        );
                                        ins(&mut self.body, op::STORE, &[outv, ex]);
                                    }
                                }
                            } else if let Some(outv) = self.out_loc_var {
                                ins(&mut self.body, op::STORE, &[outv, val.id]);
                            }
                            ins(&mut self.body, op::RETURN, &[]);
                        } else {
                            ins(&mut self.body, op::RETURN_VALUE, &[val.id]);
                        }
                    }
                    None => {
                        if self.is_entry {
                            ins(&mut self.body, op::RETURN, &[]);
                        } else {
                            ins(&mut self.body, op::RETURN, &[]);
                        }
                    }
                }
                self.terminated = true;
            }
            SStmt::Expr(e) => {
                let _ = self.emit_expr(e)?;
            }
        }
        Ok(())
    }
}

// ───────────────────────── module assembly ─────────────────────────

fn stage_kind(st: ShaderStage) -> (u32, String) {
    match st {
        ShaderStage::Vertex => (0, "Vertex".into()),
        ShaderStage::Pixel => (4, "Fragment".into()),
        ShaderStage::Compute(_, _, _) => (5, "GLCompute".into()),
    }
}

/// Collect all functions used by `f` (transitively) in dependency order.
fn call_order(prog: &ShaderProgram, first: &str) -> Vec<String> {
    fn walk(prog: &ShaderProgram, name: &str, seen: &mut HashSet<String>, order: &mut Vec<String>) {
        if !seen.insert(name.to_string()) {
            return;
        }
        if let Some(f) = prog.funcs.iter().find(|f| f.name == name) {
            let mut callees = Vec::new();
            collect_calls(&f.body, &mut callees);
            for c in callees {
                if prog.funcs.iter().any(|g| g.name == c) {
                    walk(prog, &c, seen, order);
                }
            }
        }
        order.push(name.to_string());
    }
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    walk(prog, first, &mut seen, &mut order);
    order
}

fn collect_calls(body: &[SStmt], out: &mut Vec<String>) {
    for s in body {
        match s {
            SStmt::Let { init, .. } => {
                if let Some(e) = init {
                    collect_calls_expr(e, out);
                }
            }
            SStmt::Assign { target, value, .. } => {
                collect_calls_expr(target, out);
                collect_calls_expr(value, out);
            }
            SStmt::If {
                cond,
                then_b,
                else_b,
            } => {
                collect_calls_expr(cond, out);
                collect_calls(&then_b, out);
                collect_calls(&else_b, out);
            }
            SStmt::For {
                start, end, body, ..
            } => {
                collect_calls_expr(start, out);
                collect_calls_expr(end, out);
                collect_calls(&body, out);
            }
            SStmt::Return(Some(e)) => collect_calls_expr(e, out),
            SStmt::Return(None) => {}
            SStmt::Expr(e) => collect_calls_expr(e, out),
        }
    }
}

fn collect_calls_expr(e: &SExpr, out: &mut Vec<String>) {
    match e {
        SExpr::Call(n, args) => {
            out.push(n.clone());
            for a in args {
                collect_calls_expr(a, out);
            }
        }
        SExpr::Field(o, _) => collect_calls_expr(o, out),
        SExpr::Index(a, b) => {
            collect_calls_expr(a, out);
            collect_calls_expr(b, out);
        }
        SExpr::Unary(_, x) => collect_calls_expr(x, out),
        SExpr::Bin(a, _, b) => {
            collect_calls_expr(a, out);
            collect_calls_expr(b, out);
        }
        _ => {}
    }
}

/// Emit one stage function (`f`) into a complete SPIR-V module.
fn build_stage_module(prog: &ShaderProgram, f: &ShaderFn) -> Result<Vec<u32>, String> {
    let stage = f.stage.ok_or("spirv: not a stage function")?;
    let mut ctx = Ctx::new(prog.clone())?;
    let (exec_model, stage_name) = stage_kind(stage);

    // ── helper functions used by this stage ──
    let order = call_order(prog, &f.name);
    for name in &order {
        let g = match prog.funcs.iter().find(|x| x.name == *name) {
            Some(g) => g,
            None => continue,
        };
        if g.stage.is_some() {
            continue;
        }
        // declare
        let ret_t = ctx.ty(&canon(&g.ret_ty))?;
        let mut ptys = Vec::new();
        for p in &g.params {
            ptys.push(ctx.ty(&canon(&p.ty))?);
        }
        let fty = ctx.fn_type(ret_t, &ptys);
        let fid = ctx.m.fresh();
        ctx.fn_types.insert(g.name.clone(), (fid, fty));
    }

    // ── entry interface ──
    let mut interface: Vec<u32> = Vec::new();
    let mut input_vars: Vec<(String, u32, String)> = Vec::new(); // field -> var, ty
    let mut out_vars: HashMap<String, u32> = HashMap::new();
    let mut out_loc: Option<u32> = None;
    let mut out_struct: Option<String> = None;
    let mut param_layout: Vec<(String, String)> = Vec::new(); // (param name, ty)

    for p in &f.params {
        let pty = canon(&p.ty);
        param_layout.push((p.name.clone(), pty.clone()));
        if ctx.struct_fields.contains_key(&pty) {
            let fields = ctx.struct_fields.get(&pty).cloned().unwrap();
            let stdef = prog.structs.iter().find(|s| s.name == pty).cloned();
            for (fname, fty) in &fields {
                let mut loc = None;
                let mut bi = None;
                if let Some(sd) = &stdef {
                    if let Some(fd) = sd.fields.iter().find(|x| &x.name == fname) {
                        loc = fd.loc;
                        bi = fd.builtin.clone();
                    }
                }
                let t = ctx.ty(fty)?;
                let pty_p = ctx.ptr(storage::INPUT, t)?;
                let var = ctx.m.fresh();
                ins(&mut ctx.m.globals, op::VARIABLE, &[pty_p, var, storage::INPUT]);
                ctx.m.name(var, &format!("in_{fname}"));
                if let Some(b) = bi.as_deref().and_then(|x| builtin_for_stage(x, stage)) {
                    ctx.m.decorate(var, deco::BUILTIN, &[b]);
                } else {
                    ctx.m.decorate(var, deco::LOCATION, &[loc.unwrap_or(0)]);
                }
                interface.push(var);
                input_vars.push((fname.clone(), var, fty.clone()));
            }
        } else {
            let t = ctx.ty(&pty)?;
            let pp = ctx.ptr(storage::INPUT, t)?;
            let var = ctx.m.fresh();
            ins(&mut ctx.m.globals, op::VARIABLE, &[pp, var, storage::INPUT]);
            ctx.m.name(var, &format!("in_{}", p.name));
            match p.builtin.as_deref().and_then(|x| builtin_for_stage(x, stage)) {
                Some(b) => ctx.m.decorate(var, deco::BUILTIN, &[b]),
                None => ctx.m.decorate(var, deco::LOCATION, &[0]),
            }
            interface.push(var);
            input_vars.push((p.name.clone(), var, pty.clone()));
        }
    }

    // outputs
    let ret_ty = canon(&f.ret_ty);
    if ret_ty != "void" {
        if ctx.struct_fields.contains_key(&ret_ty) {
            out_struct = Some(ret_ty.clone());
            let fields = ctx.struct_fields.get(&ret_ty).cloned().unwrap();
            let stdef = prog.structs.iter().find(|s| s.name == ret_ty).cloned();
            for (fname, fty) in &fields {
                let mut loc = None;
                let mut bi = None;
                if let Some(sd) = &stdef {
                    if let Some(fd) = sd.fields.iter().find(|x| &x.name == fname) {
                        loc = fd.loc;
                        bi = fd.builtin.clone();
                    }
                }
                let t = ctx.ty(fty)?;
                let pp = ctx.ptr(storage::OUTPUT, t)?;
                let var = ctx.m.fresh();
                ins(&mut ctx.m.globals, op::VARIABLE, &[pp, var, storage::OUTPUT]);
                ctx.m.name(var, &format!("out_{fname}"));
                if let Some(b) = bi.as_deref().and_then(|x| builtin_for_stage(x, stage)) {
                    ctx.m.decorate(var, deco::BUILTIN, &[b]);
                } else {
                    ctx.m.decorate(var, deco::LOCATION, &[loc.unwrap_or(0)]);
                }
                interface.push(var);
                out_vars.insert(fname.clone(), var);
            }
        } else {
            let t = ctx.ty(&ret_ty)?;
            let pp = ctx.ptr(storage::OUTPUT, t)?;
            let var = ctx.m.fresh();
            ins(&mut ctx.m.globals, op::VARIABLE, &[pp, var, storage::OUTPUT]);
            ctx.m.name(var, "out_color");
            let bi = f.ret_semantic.as_deref().and_then(|x| builtin_for_stage(x, stage));
            if let Some(b) = bi {
                ctx.m.decorate(var, deco::BUILTIN, &[b]);
            } else {
                ctx.m.decorate(var, deco::LOCATION, &[f.ret_loc.unwrap_or(0)]);
            }
            interface.push(var);
            out_loc = Some(var);
        }
    }

    // ── entry point declaration ──
    let main_id = ctx.m.fresh();
    let entry_op = {
        let mut ops = vec![exec_model, main_id];
        let sw = str_words("main");
        ops.extend_from_slice(&sw);
        ops.extend_from_slice(&interface);
        let mut w = Vec::new();
        ins(&mut w, op::ENTRY_POINT, &ops);
        w
    };
    ctx.m.entries.extend_from_slice(&entry_op);
    ctx.m.name(main_id, "main");
    match stage {
        ShaderStage::Pixel => ins(&mut ctx.m.exec, op::EXECUTION_MODE, &[main_id, 7 /*OriginUpperLeft*/]),
        ShaderStage::Compute(x, y, z) => ins(
            &mut ctx.m.exec,
            op::EXECUTION_MODE,
            &[main_id, 17 /*LocalSize*/, x, y, z],
        ),
        _ => {}
    }
    let _ = stage_name;

    // ── helper function bodies ──
    for name in order.iter().rev() {
        let g = match prog.funcs.iter().find(|x| x.name == *name) {
            Some(g) => g,
            None => continue,
        };
        if g.stage.is_some() {
            continue;
        }
        let (fid, fty) = *ctx.fn_types.get(name).unwrap();
        let ret_ty = canon(&g.ret_ty);
        let mut fe = FnEmit {
            c: &mut ctx,
            env: HashMap::new(),
            params: Vec::new(),
            entry_label: Vec::new(),
            fn_vars: Vec::new(),
            body: Vec::new(),
            terminated: false,
            is_entry: false,
            out_struct: None,
            out_vars: HashMap::new(),
            out_loc_var: None,
        };
        let entry = fe.c.m.fresh();
        fe.c.m.name(fid, &g.name);
        let mut head = Vec::new();
        let rt = fe.c.ty(&ret_ty)?;
        ins(&mut head, op::FUNCTION, &[rt, fid, 0, fty]);
        // params
        for p in &g.params {
            let pt = canon(&p.ty);
            let tid = fe.c.ty(&pt)?;
            let pid = fe.c.m.fresh();
            fe.c.m.name(pid, &p.name);
            ins(&mut fe.params, op::FUNCTION_PARAMETER, &[tid, pid]);
            if fe.c.struct_fields.contains_key(&pt) {
                // copy struct param into a local so member access works
                let lp = fe.c.ptr(storage::FUNCTION, tid)?;
                let lv = fe.c.m.fresh();
                ins(&mut fe.fn_vars, op::VARIABLE, &[lp, lv, storage::FUNCTION]);
                fe.c.m.name(lv, &format!("{}_v", p.name));
                ins(&mut fe.body, op::STORE, &[lv, pid]);
                fe.env.insert(
                    p.name.clone(),
                    Local {
                        ty: pt,
                        ty_id: tid,
                        ptr_id: lp,
                        var: lv,
                    },
                );
            } else {
                let lp = fe.c.ptr(storage::FUNCTION, tid)?;
                let lv = fe.c.m.fresh();
                ins(&mut fe.fn_vars, op::VARIABLE, &[lp, lv, storage::FUNCTION]);
                fe.c.m.name(lv, &p.name);
                ins(&mut fe.body, op::STORE, &[lv, pid]);
                fe.env.insert(
                    p.name.clone(),
                    Local {
                        ty: pt,
                        ty_id: tid,
                        ptr_id: lp,
                        var: lv,
                    },
                );
            }
        }
        fe.entry_label = {
            let mut w = Vec::new();
            ins(&mut w, op::LABEL, &[entry]);
            w
        };
        fe.emit_stmts(&g.body)?;
        if !fe.terminated {
            ins(&mut fe.body, op::RETURN, &[]);
        }
        let mut fw = head;
        fw.extend_from_slice(&fe.params);
        fw.extend_from_slice(&fe.entry_label);
        fw.extend_from_slice(&fe.fn_vars);
        fw.extend_from_slice(&fe.body);
        ins(&mut fw, op::FUNCTION_END, &[]);
        fe.c.m.funcs.extend_from_slice(&fw);
    }

    // ── stage / entry function body ──
    {
        // fn type: () -> void  (interface comes from variables)
        let vt = ctx.ty_void();
        let fty = ctx.fn_type(vt, &[]);
        let mut fe = FnEmit {
            c: &mut ctx,
            env: HashMap::new(),
            params: Vec::new(),
            entry_label: Vec::new(),
            fn_vars: Vec::new(),
            body: Vec::new(),
            terminated: false,
            is_entry: true,
            out_struct: out_struct.clone(),
            out_vars,
            out_loc_var: out_loc,
        };
        let mut head = Vec::new();
        ins(&mut head, op::FUNCTION, &[vt, main_id, 0, fty]);

        let entry = fe.c.m.fresh();
        fe.entry_label = {
            let mut w = Vec::new();
            ins(&mut w, op::LABEL, &[entry]);
            w
        };

        // bind parameters
        for (pname, pty) in &param_layout {
            if fe.c.struct_fields.contains_key(pty) {
                let fields = fe.c.struct_fields.get(pty).cloned().unwrap();
                let st_t = fe.c.ty(pty)?;
                // load all inputs in field order and build the struct value
                let mut elems = Vec::new();
                for (fname, fty) in &fields {
                    let iv = input_vars.iter().find(|(n, _, _)| n == fname).cloned();
                    match iv {
                        Some((_, var, _)) => {
                            let v = fe.load(var, fty)?;
                            elems.push(v.id);
                        }
                        None => {
                            let t = fe.c.ty(fty)?;
                            let id = fe.c.m.fresh();
                            ins(&mut fe.body, op::UNDEF, &[t, id]);
                            elems.push(id);
                        }
                    }
                }
                let sid = fe.c.m.fresh();
                let mut ops = vec![st_t, sid];
                ops.extend_from_slice(&elems);
                ins(&mut fe.body, op::COMPOSITE_CONSTRUCT, &ops);
                let lp = fe.c.ptr(storage::FUNCTION, st_t)?;
                let lv = fe.c.m.fresh();
                ins(&mut fe.fn_vars, op::VARIABLE, &[lp, lv, storage::FUNCTION]);
                fe.c.m.name(lv, pname);
                ins(&mut fe.body, op::STORE, &[lv, sid]);
                fe.env.insert(
                    pname.clone(),
                    Local {
                        ty: pty.clone(),
                        ty_id: st_t,
                        ptr_id: lp,
                        var: lv,
                    },
                );
            } else {
                let iv = input_vars.iter().find(|(n, _, _)| n == pname).cloned();
                if let Some((_, var, fty)) = iv {
                    let v = fe.load(var, &fty)?;
                    let t = fe.c.ty(pty)?;
                    let lp = fe.c.ptr(storage::FUNCTION, t)?;
                    let lv = fe.c.m.fresh();
                    ins(&mut fe.fn_vars, op::VARIABLE, &[lp, lv, storage::FUNCTION]);
                    fe.c.m.name(lv, pname);
                    ins(&mut fe.body, op::STORE, &[lv, v.id]);
                    fe.env.insert(
                        pname.clone(),
                        Local {
                            ty: pty.clone(),
                            ty_id: t,
                            ptr_id: lp,
                            var: lv,
                        },
                    );
                }
            }
        }

        fe.emit_stmts(&f.body)?;
        if !fe.terminated {
            ins(&mut fe.body, op::RETURN, &[]);
            fe.terminated = true;
        }
        let mut fw = head;
        fw.extend_from_slice(&fe.params);
        fw.extend_from_slice(&fe.entry_label);
        fw.extend_from_slice(&fe.fn_vars);
        fw.extend_from_slice(&fe.body);
        ins(&mut fw, op::FUNCTION_END, &[]);
        fe.c.m.funcs.extend_from_slice(&fw);
    }

    // ── assemble module ──
    let m = &ctx.m;
    let mut out: Vec<u32> = Vec::new();
    out.push(MAGIC);
    out.push(VERSION_1_0);
    out.push(GENERATOR);
    out.push(m.next_id + 1); // bound
    out.push(0); // schema
    out.extend_from_slice(&m.caps);
    out.extend_from_slice(&m.imports);
    out.extend_from_slice(&m.memory);
    out.extend_from_slice(&m.entries);
    out.extend_from_slice(&m.exec);
    out.extend_from_slice(&m.names);
    out.extend_from_slice(&m.decor);
    out.extend_from_slice(&m.globals);
    out.extend_from_slice(&m.funcs);
    Ok(out)
}

/// Compile every stage function of `prog` into its own SPIR-V module.
pub fn emit_spirv(prog: &ShaderProgram) -> Result<Vec<(String, Vec<u32>)>, String> {
    let mut out = Vec::new();
    for f in &prog.funcs {
        if f.stage.is_none() {
            continue;
        }
        let stage_sfx = match f.stage.unwrap() {
            ShaderStage::Vertex => "vert",
            ShaderStage::Pixel => "frag",
            ShaderStage::Compute(_, _, _) => "comp",
        };
        let words = build_stage_module(prog, f)?;
        out.push((format!("{}.{}", f.name, stage_sfx), words));
    }
    if out.is_empty() {
        return Err("spirv: shader has no @vertex / @pixel / @compute entry point".into());
    }
    Ok(out)
}

// ───────────────────────────── disassembler ─────────────────────────────

fn opcode_name(op: u32) -> &'static str {
    match op {
        0 => "OpNop",
        1 => "OpUndef",
        5 => "OpName",
        6 => "OpMemberName",
        10 => "OpExtension",
        11 => "OpExtInstImport",
        12 => "OpExtInst",
        14 => "OpMemoryModel",
        15 => "OpEntryPoint",
        16 => "OpExecutionMode",
        17 => "OpCapability",
        19 => "OpTypeVoid",
        20 => "OpTypeBool",
        21 => "OpTypeInt",
        22 => "OpTypeFloat",
        23 => "OpTypeVector",
        24 => "OpTypeMatrix",
        25 => "OpTypeImage",
        26 => "OpTypeSampler",
        27 => "OpTypeSampledImage",
        28 => "OpTypeArray",
        30 => "OpTypeStruct",
        32 => "OpTypePointer",
        33 => "OpTypeFunction",
        41 => "OpConstantTrue",
        42 => "OpConstantFalse",
        43 => "OpConstant",
        44 => "OpConstantComposite",
        46 => "OpConstantNull",
        54 => "OpFunction",
        55 => "OpFunctionParameter",
        56 => "OpFunctionEnd",
        57 => "OpFunctionCall",
        59 => "OpVariable",
        61 => "OpLoad",
        62 => "OpStore",
        65 => "OpAccessChain",
        71 => "OpDecorate",
        72 => "OpMemberDecorate",
        79 => "OpVectorShuffle",
        80 => "OpCompositeConstruct",
        81 => "OpCompositeExtract",
        82 => "OpCompositeInsert",
        86 => "OpSampledImage",
        87 => "OpImageSampleImplicitLod",
        88 => "OpImageSampleExplicitLod",
        124 => "OpBitcast",
        126 => "OpSNegate",
        127 => "OpFNegate",
        128 => "OpIAdd",
        129 => "OpFAdd",
        130 => "OpISub",
        131 => "OpFSub",
        132 => "OpIMul",
        133 => "OpFMul",
        134 => "OpUDiv",
        135 => "OpSDiv",
        136 => "OpFDiv",
        142 => "OpVectorTimesScalar",
        143 => "OpMatrixTimesScalar",
        144 => "OpVectorTimesMatrix",
        145 => "OpMatrixTimesVector",
        146 => "OpMatrixTimesMatrix",
        148 => "OpDot",
        164 => "OpLogicalEqual",
        165 => "OpLogicalNotEqual",
        166 => "OpLogicalOr",
        167 => "OpLogicalAnd",
        168 => "OpLogicalNot",
        169 => "OpSelect",
        170 => "OpIEqual",
        171 => "OpINotEqual",
        173 => "OpSGreaterThan",
        175 => "OpSGreaterThanEqual",
        177 => "OpSLessThan",
        179 => "OpSLessThanEqual",
        180 => "OpFOrdEqual",
        182 => "OpFOrdNotEqual",
        184 => "OpFOrdLessThan",
        186 => "OpFOrdGreaterThan",
        188 => "OpFOrdLessThanEqual",
        190 => "OpFOrdGreaterThanEqual",
        246 => "OpLoopMerge",
        247 => "OpSelectionMerge",
        248 => "OpLabel",
        249 => "OpBranch",
        250 => "OpBranchConditional",
        251 => "OpSwitch",
        252 => "OpKill",
        253 => "OpReturn",
        254 => "OpReturnValue",
        255 => "OpUnreachable",
        _ => "OpUnknown",
    }
}

fn storage_name(s: u32) -> &'static str {
    match s {
        0 => "UniformConstant",
        1 => "Input",
        2 => "Uniform",
        3 => "Output",
        4 => "Workgroup",
        5 => "CrossWorkgroup",
        6 => "Private",
        7 => "Function",
        8 => "Generic",
        9 => "PushConstant",
        10 => "AtomicCounter",
        11 => "Image",
        _ => "Storage?",
    }
}

fn decoration_name(d: u32) -> &'static str {
    match d {
        0 => "RelaxedPrecision",
        2 => "Block",
        4 => "RowMajor",
        5 => "ColMajor",
        7 => "MatrixStride",
        11 => "BuiltIn",
        14 => "Flat",
        30 => "Location",
        33 => "Binding",
        34 => "DescriptorSet",
        35 => "Offset",
        _ => "Decoration",
    }
}

/// Human-readable listing of a SPIR-V module (`--emit spvasm`).
pub fn disassemble(words: &[u32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if words.len() < 5 {
        return ";; truncated SPIR-V module\n".into();
    }
    let _ = writeln!(
        out,
        ";; SPIR-V {} magic=0x{:08x} generator=0x{:04x} bound={} schema={}",
        format!(
            "{}.{}",
            (words[1] >> 16) & 0xff,
            (words[1] >> 8) & 0xff
        ),
        words[0],
        words[2] >> 16,
        words[3],
        words[4]
    );
    let mut i = 5usize;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let opc = w & 0xffff;
        if wc == 0 || i + wc > words.len() {
            let _ = writeln!(out, ";; malformed instruction at word {i}");
            break;
        }
        let ops = &words[i + 1..i + wc];
        let name = opcode_name(opc);
        let human: Vec<String> = match name {
            "OpEntryPoint" => {
                let mut s = vec![
                    format!("%{}", ops[0]),
                    format!("%{}", ops[1]),
                ];
                // decode string
                let mut idx = 2;
                let mut bytes = Vec::new();
                'outer: while idx < ops.len() {
                    for k in 0..4 {
                        let b = ((ops[idx] >> (k * 8)) & 0xff) as u8;
                        if b == 0 {
                            idx += 1;
                            break 'outer;
                        }
                        bytes.push(b);
                    }
                    idx += 1;
                }
                s.push(format!("\"{}\"", String::from_utf8_lossy(&bytes)));
                for x in &ops[idx..] {
                    s.push(format!("%{x}"));
                }
                s
            }
            "OpEntryPoint." => vec![],
            "OpName" => {
                let mut idx = 1;
                let mut bytes = Vec::new();
                'o2: while idx < ops.len() {
                    for k in 0..4 {
                        let b = ((ops[idx] >> (k * 8)) & 0xff) as u8;
                        if b == 0 {
                            break 'o2;
                        }
                        bytes.push(b);
                    }
                    idx += 1;
                }
                vec![
                    format!("%{}", ops[0]),
                    format!("\"{}\"", String::from_utf8_lossy(&bytes)),
                ]
            }
            "OpExtInstImport" => {
                let mut bytes = Vec::new();
                'o3: for &wd in &ops[1..] {
                    for k in 0..4 {
                        let b = ((wd >> (k * 8)) & 0xff) as u8;
                        if b == 0 {
                            break 'o3;
                        }
                        bytes.push(b);
                    }
                }
                vec![
                    format!("%{}", ops[0]),
                    format!("\"{}\"", String::from_utf8_lossy(&bytes)),
                ]
            }
            "OpCapability" | "OpExecutionMode" | "OpTypeInt" | "OpTypeFloat" | "OpTypeVector"
            | "OpTypeMatrix" | "OpConstant" | "OpTypeFunction" | "OpFunction"
            | "OpFunctionParameter" | "OpTypeSampledImage" => {
                ops.iter().map(|x| x.to_string()).collect()
            }
            "OpTypeVoid" | "OpTypeBool" | "OpTypeSampler" | "OpLabel" | "OpReturn"
            | "OpFunctionEnd" => ops.iter().map(|x| format!("%{x}")).collect(),
            "OpVariable" => vec![
                format!("%{}", ops[1]),
                storage_name(ops[2]).to_string(),
                format!(": %{}", ops[0]),
            ],
            "OpTypePointer" => vec![
                format!("%{}", ops[0]),
                storage_name(ops[1]).to_string(),
                format!("%{}", ops[2]),
            ],
            "OpTypeStruct" => {
                let mut s = vec![format!("%{}", ops[0])];
                for x in &ops[1..] {
                    s.push(format!("%{x}"));
                }
                s
            }
            "OpTypeImage" => vec![
                format!("%{}", ops[0]),
                format!("%{}", ops[1]),
                format!("Dim={}", ops[2]),
                format!("Sampled={}", ops[6]),
            ],
            "OpDecorate" => {
                let mut s = vec![
                    format!("%{}", ops[0]),
                    decoration_name(ops[1]).to_string(),
                ];
                for x in &ops[2..] {
                    s.push(x.to_string());
                }
                s
            }
            "OpMemberDecorate" => {
                let mut s = vec![
                    format!("%{}", ops[0]),
                    format!("member {}", ops[1]),
                    decoration_name(ops[2]).to_string(),
                ];
                for x in &ops[3..] {
                    s.push(x.to_string());
                }
                s
            }
            "OpConstantTrue" | "OpConstantFalse" => {
                vec![format!("%{}", ops[1])]
            }
            "OpStore" => vec![format!("%{}", ops[0]), format!("%{}", ops[1])],
            "OpBranch" => vec![format!("%{}", ops[0])],
            "OpBranchConditional" => vec![
                format!("%{}", ops[0]),
                format!("%{}", ops[1]),
                format!("%{}", ops[2]),
            ],
            "OpSelectionMerge" => vec![format!("%{}", ops[0]), "None".into()],
            "OpLoopMerge" => vec![
                format!("%{}", ops[0]),
                format!("%{}", ops[1]),
                "None".into(),
            ],
            _ => ops.iter().map(|x| format!("%{x}")).collect(),
        };
        let _ = writeln!(out, "{name} {}", human.join(" "));
        i += wc;
    }
    out
}
