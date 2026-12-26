//! IX-Lang v1.4.0 — `std::gpu` native runtime (Direct3D 11).
//!
//! The IX-Lang side (`std/gpu.ix`) declares `extern "C"` Rust the runtime
//! implements; the implementation lives here and is emitted only when the
//! program actually references a `gpu_*` symbol.
//!
//! COM calls go through the exact vtable slots of the Windows SDK headers
//! (verified against `shared/dxgi.h` and `um/d3d11.h`):
//!   IDXGISwapChain : Present=8, GetBuffer=9
//!   ID3D11Device   : CreateBuffer=3, CreateTexture2D=5, CreateShaderResourceView=7,
//!                    CreateRenderTargetView=9, CreateInputLayout=11,
//!                    CreateVertexShader=12, CreatePixelShader=15
//!   ID3D11DeviceContext: VSSetConstantBuffers=7, PSSetShader=9, VSSetShader=11,
//!                    DrawIndexed=12, Draw=13, Map=14, Unmap=15,
//!                    PSSetConstantBuffers=16, IASetInputLayout=17,
//!                    IASetVertexBuffers=18, IASetIndexBuffer=19,
//!                    IASetPrimitiveTopology=24, OMSetRenderTargets=33,
//!                    RSSetViewports=44, ClearRenderTargetView=50, Flush=111

use crate::ir::{IrExprKind, IrFn, IrProgram, IrStmt};

/// True when the program references any `gpu_*` runtime entry point.
pub fn uses_gpu(prog: &IrProgram) -> bool {
    fn expr_has_gpu(e: &crate::ir::IrExpr) -> bool {
        match &e.kind {
            IrExprKind::Call { callee, args, .. } => {
                callee.starts_with("gpu_") || args.iter().any(expr_has_gpu)
            }
            IrExprKind::Binary { left, right, .. } => expr_has_gpu(left) || expr_has_gpu(right),
            IrExprKind::Unary { expr, .. } => expr_has_gpu(expr),
            IrExprKind::Cast { expr, .. } => expr_has_gpu(expr),
            IrExprKind::FieldAccess { object, .. } => expr_has_gpu(object),
            IrExprKind::Index { object, index } => expr_has_gpu(object) || expr_has_gpu(index),
            IrExprKind::StructInit { fields, .. } => fields.iter().any(|(_, v)| expr_has_gpu(v)),
            _ => false,
        }
    }
    fn stmt_has_gpu(s: &IrStmt) -> bool {
        match s {
            IrStmt::Let { init, .. } => expr_has_gpu(init),
            IrStmt::Assign { target, value, .. } => expr_has_gpu(target) || expr_has_gpu(value),
            IrStmt::Expr(e) => expr_has_gpu(e),
            IrStmt::If { cond, then_body, else_body } => {
                expr_has_gpu(cond) || then_body.iter().any(stmt_has_gpu) || else_body.iter().any(stmt_has_gpu)
            }
            IrStmt::While { cond, body } => expr_has_gpu(cond) || body.iter().any(stmt_has_gpu),
            IrStmt::ForRange { start, end, body, .. } => {
                expr_has_gpu(start) || expr_has_gpu(end) || body.iter().any(stmt_has_gpu)
            }
            IrStmt::Return(Some(e)) => expr_has_gpu(e),
            _ => false,
        }
    }
    prog.fns.iter().any(|f: &IrFn| f.body.iter().any(stmt_has_gpu))
}

/// Windows Rust runtime: real Direct3D 11 device + swap chain + pipeline.
pub fn emit_win_rs() -> String {
    String::from(
        r#"
// ═══════════════════════════════════════════════════════════════════════════
// IX-Lang v1.4.0 — std::gpu (Direct3D 11) native runtime
// ═══════════════════════════════════════════════════════════════════════════
pub mod ix_gpu {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;

    #[repr(C)]
    pub struct IxGpu {
        pub hwnd: Handle,
        pub swap: Handle,
        pub dev: Handle,
        pub ctx: Handle,
        pub rtv: Handle,
        pub vs: Handle,
        pub ps: Handle,
        pub layout: Handle,
        pub cb: Handle,
        pub width: i32,
        pub height: i32,
        pub alive: i32,
        pub rt_format: u32,
        pub sampler: Handle,
        pub srv: Handle,
        pub srv1: Handle,
        pub rast: Handle,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
        fn PeekMessageW(msg: *mut u8, hwnd: Handle, min: u32, max: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const u8) -> i32;
        fn DispatchMessageW(msg: *const u8) -> isize;
        fn ExitProcess(code: u32) -> !;
    }
    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(wc: *const u8) -> u16;
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: Handle,
            menu: Handle,
            inst: Handle,
            param: Handle,
        ) -> Handle;
        fn DefWindowProcW(hwnd: Handle, msg: u32, wp: usize, lp: isize) -> isize;
        fn ShowWindow(hwnd: Handle, cmd: i32) -> i32;
        fn SetWindowTextW(hwnd: Handle, text: *const u16) -> i32;
        fn DestroyWindow(hwnd: Handle) -> i32;
    }
    #[link(name = "d3d11")]
    extern "system" {
        fn D3D11CreateDeviceAndSwapChain(
            adapter: Handle,
            driver_type: u32,
            software: Handle,
            flags: u32,
            feature_levels: *const u32,
            num_levels: u32,
            sdk_version: u32,
            swap_desc: *const u8,
            swap_out: *mut Handle,
            dev_out: *mut Handle,
            level_out: *mut u32,
            ctx_out: *mut Handle,
        ) -> i32;
    }
    #[link(name = "d3dcompiler")]
    extern "system" {
        fn D3DCompile(
            src: *const u8,
            len: usize,
            name: *const u8,
            defines: *const u8,
            include: *const u8,
            entry: *const u8,
            target: *const u8,
            flags1: u32,
            flags2: u32,
            code: *mut Handle,
            errmsg: *mut Handle,
        ) -> i32;
    }

    /// Call COM method `slot` on `this`.
    #[inline]
    unsafe fn vt(this: Handle, slot: usize) -> usize {
        let vtbl = *(this as *const *const usize);
        *vtbl.add(slot)
    }

    #[inline]
    unsafe fn call2(this: Handle, slot: usize, a: usize, b: usize) -> i32 {
        let f: extern "system" fn(Handle, usize, usize) -> i32 = std::mem::transmute(vt(this, slot));
        f(this, a, b)
    }

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    static mut WNDPROC_HWND: Handle = std::ptr::null_mut();

    extern "system" fn ix_wndproc(hwnd: Handle, msg: u32, wp: usize, lp: isize) -> isize {
        match msg {
            0x0010 /* WM_CLOSE */ => {
                unsafe { WNDPROC_HWND = hwnd };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    fn create_window(width: i32, height: i32, title: &str) -> Handle {
        unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let class_name = wide("IxGpuWindow");
            // WNDCLASSW: style, lpfnWndProc, cbClsExtra, cbWndExtra, hInstance,
            //            hIcon, hCursor, hbrBackground, lpszMenuName, lpszClassName
            let mut wc = [0u8; 72];
            let p = wc.as_mut_ptr();
            *(p as *mut u32) = 0x0002 | 0x0001; // CS_HREDRAW | CS_VREDRAW
            *(p.add(8) as *mut usize) = ix_wndproc as usize;
            *(p.add(24) as *mut usize) = inst as usize;
            *(p.add(56) as *mut usize) = class_name.as_ptr() as usize;
            RegisterClassW(p);
            let t = wide(title);
            let style = 0x00CF_0000u32; // WS_OVERLAPPEDWINDOW
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                t.as_ptr(),
                style,
                120,
                80,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                inst,
                std::ptr::null_mut(),
            );
            if !hwnd.is_null() {
                ShowWindow(hwnd, 5);
            }
            hwnd
        }
    }

    /// Open a window + D3D11 device + swap chain.  Returns a handle or null.
    pub fn window_open(width: i32, height: i32, title: *const u8, title_len: i64) -> *mut IxGpu {
        let title = if title.is_null() || title_len <= 0 {
            "IX-Lang 1.4.0".to_string()
        } else {
            let s = unsafe { std::slice::from_raw_parts(title, title_len as usize) };
            String::from_utf8_lossy(s).into_owned()
        };
        let hwnd = create_window(width, height, &title);
        if hwnd.is_null() {
            return std::ptr::null_mut();
        }
        unsafe {
            let mut sd = [0u8; 96];
            let p = sd.as_mut_ptr();
            *(p as *mut u32) = width as u32;
            *(p.add(4) as *mut u32) = height as u32;
            *(p.add(16) as *mut u32) = 28; // DXGI_FORMAT_R8G8B8A8_UNORM
            *(p.add(28) as *mut u32) = 1; // SampleDesc.Count
            *(p.add(40) as *mut u32) = 2; // BufferCount
            *(p.add(48) as *mut usize) = hwnd as usize; // OutputWindow
            *(p.add(56) as *mut u32) = 1; // Windowed
            *(p.add(60) as *mut u32) = 1; // DXGI_SWAP_EFFECT_DISCARD
            let levels = [0xB100u32, 0xB000, 0xA100, 0xA000]; // 11_1, 11_0, 10_1, 10_0
            let mut swap: Handle = std::ptr::null_mut();
            let mut dev: Handle = std::ptr::null_mut();
            let mut ctx: Handle = std::ptr::null_mut();
            let mut lvl: u32 = 0;
            let hr = D3D11CreateDeviceAndSwapChain(
                std::ptr::null_mut(),
                1, // D3D_DRIVER_TYPE_HARDWARE
                std::ptr::null_mut(),
                0,
                levels.as_ptr(),
                levels.len() as u32,
                7, // D3D11_SDK_VERSION
                p,
                &mut swap,
                &mut dev,
                &mut lvl,
                &mut ctx,
            );
            if hr < 0 || swap.is_null() || dev.is_null() {
                return std::ptr::null_mut();
            }
            // swap->GetBuffer(0, IID_ID3D11Texture2D, &backbuffer)
            let mut back: Handle = std::ptr::null_mut();
            let iid_tex: [u32; 4] = [0xdc8e63f3, 0xd12b_4952, 0xb4_7b02, 0xae_450ee7];
            let f: extern "system" fn(Handle, u32, *const u32, *mut Handle) -> i32 =
                std::mem::transmute(vt(swap, 9));
            f(swap, 0, iid_tex.as_ptr(), &mut back);
            let mut rtv: Handle = std::ptr::null_mut();
            if !back.is_null() {
                let f2: extern "system" fn(Handle, Handle, *const u8, *mut Handle) -> i32 =
                    std::mem::transmute(vt(dev, 9));
                f2(dev, back, std::ptr::null(), &mut rtv);
                let rel: extern "system" fn(Handle) -> u32 = std::mem::transmute(vt(back, 2));
                rel(back);
            }
            let g = Box::into_raw(Box::new(IxGpu {
                hwnd,
                swap,
                dev,
                ctx,
                rtv,
                vs: std::ptr::null_mut(),
                ps: std::ptr::null_mut(),
                layout: std::ptr::null_mut(),
                cb: std::ptr::null_mut(),
                width,
                height,
                alive: 1,
                rt_format: 28,
                sampler: std::ptr::null_mut(),
                srv: std::ptr::null_mut(),
                srv1: std::ptr::null_mut(),
                rast: std::ptr::null_mut(),
            }));
            (*g).cb = const_buffer(g, 256);
            // Rasterizer state: solid fill, culling disabled (a demo mesh may be
            // wound either way, and there is no depth buffer in the v1.4.0 core).
            {
                let mut rdesc = [0u8; 24];
                let rp = rdesc.as_mut_ptr();
                *(rp as *mut u32) = 3; // D3D11_FILL_SOLID
                *(rp.add(4) as *mut u32) = 1; // D3D11_CULL_NONE
                *(rp.add(8) as *mut u32) = 0; // FrontCounterClockwise = FALSE
                *(rp.add(12) as *mut i32) = 0; // DepthBias
                *(rp.add(16) as *mut f32) = 0.0; // DepthBiasClamp
                *(rp.add(20) as *mut f32) = 0.0; // SlopeScaledDepthBias
                let mut rast: Handle = std::ptr::null_mut();
                let cr: extern "system" fn(Handle, *const u8, *mut Handle) -> i32 =
                    std::mem::transmute(vt((*g).dev, 22));
                if cr((*g).dev, rdesc.as_ptr(), &mut rast) >= 0 {
                    (*g).rast = rast;
                }
            }
            // Default linear/wrap sampler for `std::gpu` texture binding.
            {
                // D3D11_SAMPLER_DESC (52 bytes)
                let mut sdesc = [0u8; 52];
                let sp = sdesc.as_mut_ptr();
                *(sp as *mut u32) = 0x15; // FILTER_MIN_MAG_MIP_LINEAR
                *(sp.add(4) as *mut u32) = 1; // AddressU = WRAP
                *(sp.add(8) as *mut u32) = 1; // AddressV = WRAP
                *(sp.add(12) as *mut u32) = 1; // AddressW = WRAP
                *(sp.add(16) as *mut f32) = 0.0; // MipLODBias
                *(sp.add(20) as *mut u32) = 1; // MaxAnisotropy
                *(sp.add(24) as *mut u32) = 8; // COMPARISON_NEVER
                *(sp.add(40) as *mut f32) = 0.0; // MinLOD
                *(sp.add(44) as *mut f32) = f32::MAX; // MaxLOD
                let mut sampler: Handle = std::ptr::null_mut();
                let cs: extern "system" fn(Handle, *const u8, *mut Handle) -> i32 =
                    std::mem::transmute(vt((*g).dev, 23));
                if cs((*g).dev, sdesc.as_ptr(), &mut sampler) >= 0 {
                    (*g).sampler = sampler;
                }
            }
            // Viewport covering the whole target.
            let mut vp = [0u8; 24];
            *(vp.as_mut_ptr() as *mut f32) = 0.0;
            *(vp.as_mut_ptr().add(4) as *mut f32) = 0.0;
            *(vp.as_mut_ptr().add(8) as *mut f32) = width as f32;
            *(vp.as_mut_ptr().add(12) as *mut f32) = height as f32;
            *(vp.as_mut_ptr().add(16) as *mut f32) = 0.0;
            *(vp.as_mut_ptr().add(20) as *mut f32) = 1.0;
            let set_vp: extern "system" fn(Handle, u32, *const u8) =
                std::mem::transmute(vt(ctx, 44));
            set_vp(ctx, 1, vp.as_ptr());
            g
        }
    }

    pub fn window_poll(g: *mut IxGpu) -> i32 {
        if g.is_null() {
            return 0;
        }
        unsafe {
            let mut msg = [0u8; 64];
            while PeekMessageW(msg.as_mut_ptr(), std::ptr::null_mut(), 0, 0, 1) != 0 {
                if *(msg.as_ptr().add(8) as *const u32) == 0x0012 {
                    (*g).alive = 0;
                }
                TranslateMessage(msg.as_ptr());
                DispatchMessageW(msg.as_ptr());
            }
            (*g).alive
        }
    }

    pub fn window_close(g: *mut IxGpu) -> i32 {
        if g.is_null() {
            return -1;
        }
        unsafe {
            let rel = |p: Handle| {
                if !p.is_null() {
                    let f: extern "system" fn(Handle) -> u32 = std::mem::transmute(vt(p, 2));
                    f(p);
                }
            };
            rel((*g).vs);
            rel((*g).ps);
            rel((*g).layout);
            rel((*g).cb);
            rel((*g).rtv);
            rel((*g).swap);
            rel((*g).ctx);
            rel((*g).dev);
            DestroyWindow((*g).hwnd);
            drop(Box::from_raw(g));
            0
        }
    }

    pub fn set_title(g: *mut IxGpu, text: *const u8, len: i64) {
        if g.is_null() || text.is_null() || len <= 0 {
            return;
        }
        unsafe {
            let s = std::slice::from_raw_parts(text, len as usize);
            let t = wide(&String::from_utf8_lossy(s));
            SetWindowTextW((*g).hwnd, t.as_ptr());
        }
    }

    pub fn begin_frame(g: *mut IxGpu, r: f32, gg: f32, b: f32, a: f32) -> i32 {
        if g.is_null() || unsafe { (*g).rtv.is_null() } {
            return -1;
        }
        unsafe {
            let col = [r, gg, b, a];
            let f: extern "system" fn(Handle, Handle, *const f32) =
                std::mem::transmute(vt((*g).ctx, 50));
            f((*g).ctx, (*g).rtv, col.as_ptr());
            let om: extern "system" fn(Handle, u32, *const Handle, Handle) =
                std::mem::transmute(vt((*g).ctx, 33));
            om((*g).ctx, 1, &(*g).rtv, std::ptr::null_mut());
            0
        }
    }

    pub fn end_frame(g: *mut IxGpu) -> i32 {
        if g.is_null() {
            return -1;
        }
        unsafe {
            let f: extern "system" fn(Handle, u32, u32) -> i32 = std::mem::transmute(vt((*g).swap, 8));
            f((*g).swap, 1, 0)
        }
    }

    /// Compile HLSL to GPU byte code through `D3DCompile`.
    pub fn shader(
        g: *mut IxGpu,
        src: *const u8,
        src_len: i64,
        entry: *const u8,
        entry_len: i64,
        target: *const u8,
        target_len: i64,
    ) -> Handle {
        if g.is_null() || src.is_null() || src_len <= 0 {
            return std::ptr::null_mut();
        }
        unsafe {
            let mut code: Handle = std::ptr::null_mut();
            let mut err: Handle = std::ptr::null_mut();
            let e = if entry.is_null() || entry_len <= 0 {
                b"main\0".to_vec()
            } else {
                let s = std::slice::from_raw_parts(entry, entry_len as usize);
                let mut v = s.to_vec();
                v.push(0);
                v
            };
            let t = if target.is_null() || target_len <= 0 {
                b"vs_5_0\0".to_vec()
            } else {
                let s = std::slice::from_raw_parts(target, target_len as usize);
                let mut v = s.to_vec();
                v.push(0);
                v
            };
            let hr = D3DCompile(
                src,
                src_len as usize,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                e.as_ptr(),
                t.as_ptr(),
                0x0800 | 0x0003,
                0,
                &mut code,
                &mut err,
            );
            if hr < 0 {
                return std::ptr::null_mut();
            }
            code
        }
    }

    pub fn vertex_shader(g: *mut IxGpu, code: Handle) -> Handle {
        if g.is_null() || code.is_null() {
            return std::ptr::null_mut();
        }
        unsafe {
            // ID3DBlob: 0 QueryInterface, 1 AddRef, 2 Release,
            //            3 GetBufferPointer, 4 GetBufferSize
            let blobbuf: extern "system" fn(Handle, *mut *const u8, *mut usize) -> u32 =
                std::mem::transmute(vt(code, 3));
            let mut ptr: *const u8 = std::ptr::null();
            let mut size: usize = 0;
            blobbuf(code, &mut ptr, &mut size);
            let mut out: Handle = std::ptr::null_mut();
            let f: extern "system" fn(Handle, *const u8, usize, Handle, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 12));
            f((*g).dev, ptr, size, std::ptr::null_mut(), &mut out);
            (*g).vs = out;
            // Position + Normal + UV input layout (matches the demo HLSL).
            let mut elems = [0u8; 32 * 3];
            let sem = [b"POSITION\0".as_ptr(), b"NORMAL\0".as_ptr(), b"TEXCOORD\0".as_ptr()];
            let fmts = [6u32, 6, 2]; // R32G32B32_FLOAT, R32G32B32_FLOAT, R32G32_FLOAT
            for i in 0..3 {
                let ep = elems.as_mut_ptr().add(i * 32);
                *(ep as *mut usize) = sem[i] as usize;
                *(ep.add(8) as *mut u32) = 0;
                *(ep.add(12) as *mut u32) = fmts[i];
                *(ep.add(16) as *mut u32) = 0;
                *(ep.add(20) as *mut u32) = if i == 0 { 0 } else if i == 1 { 12 } else { 24 };
                *(ep.add(24) as *mut u32) = 0;
                *(ep.add(28) as *mut u32) = 0;
            }
            let mut layout: Handle = std::ptr::null_mut();
            let fl: extern "system" fn(Handle, *const u8, u32, *const u8, usize, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 11));
            fl((*g).dev, elems.as_ptr(), 3, ptr, size, &mut layout);
            (*g).layout = layout;
            out
        }
    }

    pub fn pixel_shader(g: *mut IxGpu, code: Handle) -> Handle {
        if g.is_null() || code.is_null() {
            return std::ptr::null_mut();
        }
        unsafe {
            let gp: extern "system" fn(Handle, *mut *const u8, *mut usize) -> u32 =
                std::mem::transmute(vt(code, 3));
            let mut ptr: *const u8 = std::ptr::null();
            let mut size: usize = 0;
            gp(code, &mut ptr, &mut size);
            let mut out: Handle = std::ptr::null_mut();
            let f: extern "system" fn(Handle, *const u8, usize, Handle, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 15));
            f((*g).dev, ptr, size, std::ptr::null_mut(), &mut out);
            (*g).ps = out;
            out
        }
    }

    fn make_buffer(g: *mut IxGpu, byte_width: u32, bind: u32, usage: u32, cpu: u32, data: *const u8) -> Handle {
        unsafe {
            let mut d = [0u8; 24];
            let p = d.as_mut_ptr();
            *(p as *mut u32) = byte_width;
            *(p.add(4) as *mut u32) = usage;
            *(p.add(8) as *mut u32) = bind;
            *(p.add(12) as *mut u32) = cpu;
            *(p.add(16) as *mut u32) = 0;
            *(p.add(20) as *mut u32) = 0;
            let mut sd = [0u8; 16];
            let sp = sd.as_mut_ptr();
            *(sp as *mut usize) = data as usize;
            *(sp.add(8) as *mut u32) = 0;
            *(sp.add(12) as *mut u32) = 0;
            let mut out: Handle = std::ptr::null_mut();
            let f: extern "system" fn(Handle, *const u8, *const u8, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 3));
            let sdp = if data.is_null() { std::ptr::null() } else { sp as *const u8 };
            f((*g).dev, p, sdp, &mut out);
            out
        }
    }

    pub fn vertex_buffer(g: *mut IxGpu, data: *const u8, bytes: i64, stride: i64) -> Handle {
        if g.is_null() || data.is_null() || bytes <= 0 {
            return std::ptr::null_mut();
        }
        let _ = stride;
        make_buffer(g, bytes as u32, 8 /* D3D11_BIND_VERTEX_BUFFER */, 0, 0, data)
    }

    pub fn index_buffer(g: *mut IxGpu, data: *const u8, bytes: i64) -> Handle {
        if g.is_null() || data.is_null() || bytes <= 0 {
            return std::ptr::null_mut();
        }
        make_buffer(g, bytes as u32, 2 /* INDEX_BUFFER */, 0, 0, data)
    }

    pub fn const_buffer(g: *mut IxGpu, bytes: i64) -> Handle {
        if g.is_null() || bytes <= 0 {
            return std::ptr::null_mut();
        }
        let sz = ((bytes as u32) + 15) & !15;
        make_buffer(g, sz, 4 /* CONSTANT_BUFFER */, 2 /* DYNAMIC */, 0x10000 /* CPU_WRITE */, std::ptr::null())
    }

    pub fn update_const_buffer(g: *mut IxGpu, cb: Handle, data: *const u8, bytes: i64) -> i32 {
        if g.is_null() || cb.is_null() || data.is_null() || bytes <= 0 {
            return -1;
        }
        unsafe {
            let mut mapped: *mut c_void = std::ptr::null_mut();
            // Map(ctx, resource, subresource=0, D3D11_MAP_WRITE_DISCARD=4, flags=0, &mapped)
            let f: extern "system" fn(Handle, Handle, u32, u32, u32, *mut *mut c_void) -> i32 =
                std::mem::transmute(vt((*g).ctx, 14));
            let hr = f((*g).ctx, cb, 0, 4, 0, &mut mapped);
            if hr < 0 || mapped.is_null() {
                return -1;
            }
            std::ptr::copy_nonoverlapping(data, mapped as *mut u8, bytes as usize);
            let un: extern "system" fn(Handle, Handle, u32) = std::mem::transmute(vt((*g).ctx, 15));
            un((*g).ctx, cb, 0);
            0
        }
    }

    /// Create a BC5/BC7/linear 2D texture (hardware block compression).
    pub fn texture_bc(g: *mut IxGpu, width: i32, height: i32, format: u32, data: *const u8, bytes: i64) -> Handle {
        if g.is_null() || data.is_null() || bytes <= 0 || width <= 0 || height <= 0 {
            return std::ptr::null_mut();
        }
        unsafe {
            let mut d = [0u8; 44];
            let p = d.as_mut_ptr();
            *(p as *mut u32) = width as u32;
            *(p.add(4) as *mut u32) = height as u32;
            *(p.add(8) as *mut u32) = 1; // MipLevels
            *(p.add(12) as *mut u32) = 1; // ArraySize
            *(p.add(16) as *mut u32) = format;
            *(p.add(20) as *mut u32) = 1; // SampleDesc.Count
            *(p.add(28) as *mut u32) = 0; // Usage DEFAULT
            *(p.add(32) as *mut u32) = 8; // BIND_SHADER_RESOURCE
            let mut sd = [0u8; 16];
            let sp = sd.as_mut_ptr();
            *(sp as *mut usize) = data as usize;
            *(sp.add(8) as *mut u32) = bytes as u32;
            *(sp.add(12) as *mut u32) = bytes as u32;
            let mut tex: Handle = std::ptr::null_mut();
            let f: extern "system" fn(Handle, *const u8, *const u8, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 5));
            if f((*g).dev, p, sp as *const u8, &mut tex) < 0 {
                return std::ptr::null_mut();
            }
            let mut srv: Handle = std::ptr::null_mut();
            let fs: extern "system" fn(Handle, Handle, *const u8, *mut Handle) -> i32 =
                std::mem::transmute(vt((*g).dev, 7));
            fs((*g).dev, tex, std::ptr::null(), &mut srv);
            srv
        }
    }

    /// Bind a shader-resource view (texture) as `t0`/`s0` for subsequent draws.
    pub fn bind_texture(g: *mut IxGpu, srv: Handle) -> i32 {
        if g.is_null() || srv.is_null() {
            return -1;
        }
        unsafe {
            (*g).srv = srv;
            0
        }
    }

    /// Bind a texture to PS slot `slot` (0 = albedo, 1 = normal map, …).
    pub fn bind_texture_slot(g: *mut IxGpu, srv: Handle, slot: i32) -> i32 {
        if g.is_null() || srv.is_null() || slot < 0 || slot > 7 {
            return -1;
        }
        unsafe {
            match slot {
                0 => (*g).srv = srv,
                1 => (*g).srv1 = srv,
                _ => {}
            }
            if !(*g).sampler.is_null() {
                let cs: extern "system" fn(Handle, u32, u32, *const Handle) =
                    std::mem::transmute(vt((*g).ctx, 8));
                cs((*g).ctx, slot as u32, 1, &srv);
                let ss: extern "system" fn(Handle, u32, u32, *const Handle) =
                    std::mem::transmute(vt((*g).ctx, 10));
                ss((*g).ctx, slot as u32, 1, &(*g).sampler);
            }
            0
        }
    }

    /// Bind pipeline state and draw `index_count` indices.
    pub fn draw(
        g: *mut IxGpu,
        vb: Handle,
        ib: Handle,
        cb: Handle,
        stride: i64,
        index_count: i64,
        topo: i64,
    ) -> i32 {
        if g.is_null() || vb.is_null() || ib.is_null() {
            return -1;
        }
        unsafe {
            let ctx = (*g).ctx;
            let set_layout: extern "system" fn(Handle, Handle) =
                std::mem::transmute(vt(ctx, 17));
            set_layout(ctx, (*g).layout);
            let set_vs: extern "system" fn(Handle, Handle, u32) =
                std::mem::transmute(vt(ctx, 11));
            set_vs(ctx, (*g).vs, 0);
            let set_ps: extern "system" fn(Handle, Handle, u32) =
                std::mem::transmute(vt(ctx, 9));
            set_ps(ctx, (*g).ps, 0);
            let set_vb: extern "system" fn(Handle, u32, u32, *const Handle, *const u32, *const u32) =
                std::mem::transmute(vt(ctx, 18));
            let strides = [stride.max(1) as u32];
            let offsets = [0u32];
            set_vb(ctx, 0, 1, &vb, strides.as_ptr(), offsets.as_ptr());
            let set_ib: extern "system" fn(Handle, Handle, u32, u32) =
                std::mem::transmute(vt(ctx, 19));
            set_ib(ctx, ib, 42 /* DXGI_FORMAT_R32_UINT */, 0);
            let set_topo: extern "system" fn(Handle, u32) = std::mem::transmute(vt(ctx, 24));
            set_topo(ctx, if topo > 0 { topo as u32 } else { 4 });
            if !(*g).rast.is_null() {
                let set_rs: extern "system" fn(Handle, Handle) =
                    std::mem::transmute(vt(ctx, 43)); // RSSetState
                set_rs(ctx, (*g).rast);
            }
            if !(*g).srv.is_null() {
                // PSSetShaderResources(0, 1, &srv) + PSSetSamplers(0, 1, &sampler)
                let set_srv: extern "system" fn(Handle, u32, u32, *const Handle) =
                    std::mem::transmute(vt(ctx, 8));
                set_srv(ctx, 0, 1, &(*g).srv);
                if !(*g).srv1.is_null() {
                    set_srv(ctx, 1, 1, &(*g).srv1);
                }
                if !(*g).sampler.is_null() {
                    let set_smp: extern "system" fn(Handle, u32, u32, *const Handle) =
                        std::mem::transmute(vt(ctx, 10));
                    set_smp(ctx, 0, 1, &(*g).sampler);
                }
            }
            if !cb.is_null() {
                let set_cb: extern "system" fn(Handle, u32, u32, *const Handle) =
                    std::mem::transmute(vt(ctx, 7));
                set_cb(ctx, 0, 1, &cb);
                let set_pcb: extern "system" fn(Handle, u32, u32, *const Handle) =
                    std::mem::transmute(vt(ctx, 16));
                set_pcb(ctx, 0, 1, &cb);
            }
            let di: extern "system" fn(Handle, u32, u32, i32) = std::mem::transmute(vt(ctx, 12));
            di(ctx, index_count.max(0) as u32, 0, 0);
            0
        }
    }
}

#[inline]
pub fn gpu_window_open(width: i32, height: i32, title: *const u8, len: i64) -> i64 {
    ix_gpu::window_open(width, height, title, len) as i64
}
#[inline]
pub fn gpu_window_poll(h: i64) -> i32 { ix_gpu::window_poll(h as *mut ix_gpu::IxGpu) }
#[inline]
pub fn gpu_window_close(h: i64) -> i32 { ix_gpu::window_close(h as *mut ix_gpu::IxGpu) }
#[inline]
pub fn gpu_set_title(h: i64, text: *const u8, len: i64) { ix_gpu::set_title(h as *mut ix_gpu::IxGpu, text, len) }
#[inline]
pub fn gpu_begin_frame(h: i64, r: f32, g: f32, b: f32, a: f32) -> i32 {
    ix_gpu::begin_frame(h as *mut ix_gpu::IxGpu, r, g, b, a)
}
#[inline]
pub fn gpu_end_frame(h: i64) -> i32 { ix_gpu::end_frame(h as *mut ix_gpu::IxGpu) }
#[inline]
pub fn gpu_shader(h: i64, src: *const u8, sl: i64, entry: *const u8, el: i64, target: *const u8, tl: i64) -> i64 {
    ix_gpu::shader(h as *mut ix_gpu::IxGpu, src, sl, entry, el, target, tl) as i64
}
#[inline]
pub fn gpu_vertex_shader(h: i64, code: i64) -> i64 {
    ix_gpu::vertex_shader(h as *mut ix_gpu::IxGpu, code as ix_gpu::Handle) as i64
}
#[inline]
pub fn gpu_pixel_shader(h: i64, code: i64) -> i64 {
    ix_gpu::pixel_shader(h as *mut ix_gpu::IxGpu, code as ix_gpu::Handle) as i64
}
#[inline]
pub fn gpu_vertex_buffer(h: i64, data: *const u8, bytes: i64, stride: i64) -> i64 {
    ix_gpu::vertex_buffer(h as *mut ix_gpu::IxGpu, data, bytes, stride) as i64
}
#[inline]
pub fn gpu_index_buffer(h: i64, data: *const u8, bytes: i64) -> i64 {
    ix_gpu::index_buffer(h as *mut ix_gpu::IxGpu, data, bytes) as i64
}
#[inline]
pub fn gpu_const_buffer(h: i64, bytes: i64) -> i64 {
    ix_gpu::const_buffer(h as *mut ix_gpu::IxGpu, bytes) as i64
}
#[inline]
pub fn gpu_update_const_buffer(h: i64, cb: i64, data: *const u8, bytes: i64) -> i32 {
    ix_gpu::update_const_buffer(h as *mut ix_gpu::IxGpu, cb as ix_gpu::Handle, data, bytes)
}
#[inline]
pub fn gpu_texture_bc(h: i64, w: i32, hgt: i32, fmt: u32, data: *const u8, bytes: i64) -> i64 {
    ix_gpu::texture_bc(h as *mut ix_gpu::IxGpu, w, hgt, fmt, data, bytes) as i64
}
#[inline]
pub fn gpu_texture_bind(h: i64, srv: i64) -> i32 {
    ix_gpu::bind_texture(h as *mut ix_gpu::IxGpu, srv as ix_gpu::Handle)
}
#[inline]
pub fn gpu_texture_bind_slot(h: i64, srv: i64, slot: i32) -> i32 {
    ix_gpu::bind_texture_slot(h as *mut ix_gpu::IxGpu, srv as ix_gpu::Handle, slot)
}
#[inline]
pub fn gpu_draw(h: i64, vb: i64, ib: i64, cb: i64, stride: i64, index_count: i64, topo: i64) -> i32 {
    ix_gpu::draw(
        h as *mut ix_gpu::IxGpu,
        vb as ix_gpu::Handle,
        ib as ix_gpu::Handle,
        cb as ix_gpu::Handle,
        stride,
        index_count,
        topo,
    )
}
"#,
    )
}

/// POSIX C runtime: no D3D11 on Linux, every entry point reports failure so a
/// cross-platform program can branch on `gpu_window_open() == 0`.
pub fn emit_c() -> String {
    String::from(
        r#"
/* ═══ IX-Lang v1.4.0 std::gpu — POSIX build (no Direct3D) ═══ */
static inline int64_t gpu_window_open(int32_t w, int32_t h, const uint8_t* title, int64_t len) {
  (void)w; (void)h; (void)title; (void)len;
  fprintf(stderr, "[std::gpu] Direct3D 11 is Windows-only; build with --target windows-x64\n");
  return 0;
}
static inline int32_t gpu_window_poll(int64_t g) { (void)g; return 0; }
static inline int32_t gpu_window_close(int64_t g) { (void)g; return 0; }
static inline void gpu_set_title(int64_t g, const uint8_t* t, int64_t l) { (void)g; (void)t; (void)l; }
static inline int32_t gpu_begin_frame(int64_t g, float r, float gg, float b, float a) { (void)g; (void)r; (void)gg; (void)b; (void)a; return -1; }
static inline int32_t gpu_end_frame(int64_t g) { (void)g; return -1; }
static inline int64_t gpu_shader(int64_t g, const uint8_t* s, int64_t sl, const uint8_t* e, int64_t el, const uint8_t* t, int64_t tl) { (void)g; (void)s; (void)sl; (void)e; (void)el; (void)t; (void)tl; return 0; }
static inline int64_t gpu_vertex_shader(int64_t g, int64_t c) { (void)g; (void)c; return 0; }
static inline int64_t gpu_pixel_shader(int64_t g, int64_t c) { (void)g; (void)c; return 0; }
static inline int64_t gpu_vertex_buffer(int64_t g, const uint8_t* d, int64_t b, int64_t s) { (void)g; (void)d; (void)b; (void)s; return 0; }
static inline int64_t gpu_index_buffer(int64_t g, const uint8_t* d, int64_t b) { (void)g; (void)d; (void)b; return 0; }
static inline int64_t gpu_const_buffer(int64_t g, int64_t b) { (void)g; (void)b; return 0; }
static inline int32_t gpu_update_const_buffer(int64_t g, int64_t cb, const uint8_t* d, int64_t b) { (void)g; (void)cb; (void)d; (void)b; return -1; }
static inline int64_t gpu_texture_bc(int64_t g, int32_t w, int32_t h, uint32_t f, const uint8_t* d, int64_t b) { (void)g; (void)w; (void)h; (void)f; (void)d; (void)b; return 0; }
static inline int32_t gpu_draw(int64_t g, int64_t vb, int64_t ib, int64_t cb, int64_t st, int64_t ic, int64_t tp) { (void)g; (void)vb; (void)ib; (void)cb; (void)st; (void)ic; (void)tp; return -1; }
static inline int32_t gpu_texture_bind(int64_t g, int64_t srv) { (void)g; (void)srv; return -1; }
static inline int32_t gpu_texture_bind_slot(int64_t g, int64_t srv, int32_t slot) { (void)g; (void)srv; (void)slot; return -1; }
"#,
    )
}
