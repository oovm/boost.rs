//! UCF kernels for every compositor operator.
//!
//! The kernels are plain [`Program`] values so the same program can be emitted
//! to DXBC (production D3D12 path) or to WGSL (Web/WASM), and every operator
//! mirrors the CPU reference operation by operation:
//!
//! - `resample` mirrors `media.raster::Paint::resample_from` (bilinear
//!   `Frame::sample`, 1..3-tap box, truncating byte cast, alpha 255).
//! - `vignette` mirrors `media.post-processing::Vignette::apply`
//!   (`smoothstep(0.25, 0.95, d·√2)` 乘暗, rounding cast, alpha passthrough).
//! - `fill` / `v_gradient` / `radial` mirror the background painters in
//!   `media.raster::Paint` (`Rgba::lerp` with clamped `t` and rounding cast).
//!
//! Sin/cos, zoom clamping, tap counts and step sizes are computed on the CPU
//! and passed in, so the kernel only runs the per-pixel arithmetic in the same
//! order as the reference loops.

use hardware_program::{BinOp, FunctionBuilder, Program, ProgramBuilder, Rounding, ScalarTy, Ty, UnOp, ValueId};

/// Operator selector, matching the shader id used for the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Resample,
    Vignette,
    Fill,
    VGradient,
    Radial,
    CompositeQuad,
}

impl Op {
    /// Every operator, in shader-id order.
    pub(crate) const ALL: [Self; 6] = [Self::Resample, Self::Vignette, Self::Fill, Self::VGradient, Self::Radial, Self::CompositeQuad];

    /// Shader id used by the D3D12 dispatch graph.
    #[cfg(feature = "dx12")]
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Resample => 0,
            Self::Vignette => 1,
            Self::Fill => 2,
            Self::VGradient => 3,
            Self::Radial => 4,
            Self::CompositeQuad => 5,
        }
    }

    #[cfg(feature = "dx12")]
    pub(crate) fn shader(self) -> u64 {
        self.index() as u64
    }

    /// Stable variant name, used by the WGSL bundles and by GPU failure reports.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Resample => "resample",
            Self::Vignette => "vignette",
            Self::Fill => "fill",
            Self::VGradient => "v_gradient",
            Self::Radial => "radial",
            Self::CompositeQuad => "composite_quad",
        }
    }
}

/// Compute workgroup size in invocations (the emitter maps `GlobalId` to
/// `SV_DispatchThreadID.x` in DXBC and to `global_invocation_id.x` in WGSL,
/// one pixel per invocation).
pub(crate) const WORKGROUP: u32 = 64;

/// Resource ids shared by every kernel.
pub(crate) const SRC: u64 = 0;
pub(crate) const STOPS: u64 = 1;
pub(crate) const DST: u64 = 2;
pub(crate) const SCRATCH: u64 = 3;

/// The uniform slots every kernel shares.
const U_WIDTH: u32 = 0;
const U_HEIGHT: u32 = 1;
const U_TILE: u32 = 2;

fn u32_ty() -> Ty {
    Ty::Scalar(ScalarTy::U32)
}

/// Expression helpers over the UCF program builder.
///
/// Every method performs exactly one builder call; callers sequence operands
/// into locals because the builder takes `&mut self`.
trait Emit {
    fn c_f32(&mut self, value: f32) -> ValueId;
    fn c_u32(&mut self, value: u32) -> ValueId;
    fn uniform_f32(&mut self, slot: u32) -> ValueId;
    fn uniform_u32(&mut self, slot: u32) -> ValueId;
    fn bin(&mut self, op: BinOp, lhs: ValueId, rhs: ValueId) -> ValueId;
    fn un(&mut self, op: UnOp, arg: ValueId, ty: Ty) -> ValueId;
    fn add(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn sub(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn mul(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn div(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn lt(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn eq(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn select(&mut self, cond: ValueId, then_: ValueId, else_: ValueId) -> ValueId;
    fn min_u32(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn max_f32(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn min_f32(&mut self, a: ValueId, b: ValueId) -> ValueId;
    fn to_f32(&mut self, value: ValueId) -> ValueId;
    fn to_u32_trunc(&mut self, value: ValueId) -> ValueId;
    fn to_u32_round(&mut self, value: ValueId) -> ValueId;
    fn channel_u32(&mut self, word: ValueId, index: u32) -> ValueId;
    fn channel_f32(&mut self, word: ValueId, index: u32) -> ValueId;
    fn pack(&mut self, r: ValueId, g: ValueId, b: ValueId, a: ValueId) -> ValueId;
    fn to8_trunc(&mut self, value: ValueId) -> ValueId;
    fn to8_round(&mut self, value: ValueId) -> ValueId;
    fn lerp_word(&mut self, a: ValueId, b: ValueId, t: ValueId) -> ValueId;
}

impl Emit for FunctionBuilder {
    fn c_f32(&mut self, value: f32) -> ValueId {
        self.emit_const_f32(value).expect("open block")
    }
    fn c_u32(&mut self, value: u32) -> ValueId {
        self.emit_const_u32(value).expect("open block")
    }
    fn uniform_f32(&mut self, slot: u32) -> ValueId {
        self.emit_load_uniform(slot, Ty::f32()).expect("open block")
    }
    fn uniform_u32(&mut self, slot: u32) -> ValueId {
        let value = self.uniform_f32(slot);
        self.to_u32_trunc(value)
    }
    fn bin(&mut self, op: BinOp, lhs: ValueId, rhs: ValueId) -> ValueId {
        self.emit_binary(op, lhs, rhs).expect("matching types")
    }
    fn un(&mut self, op: UnOp, arg: ValueId, ty: Ty) -> ValueId {
        self.emit_unary(op, arg, ty).expect("matching types")
    }
    fn add(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Add, a, b)
    }
    fn sub(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Sub, a, b)
    }
    fn mul(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Mul, a, b)
    }
    fn div(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Div, a, b)
    }
    fn lt(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Lt, a, b)
    }
    fn eq(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Eq, a, b)
    }
    fn select(&mut self, cond: ValueId, then_: ValueId, else_: ValueId) -> ValueId {
        self.emit_select(cond, then_, else_).expect("matching types")
    }
    fn min_u32(&mut self, a: ValueId, b: ValueId) -> ValueId {
        let cond = self.lt(a, b);
        self.select(cond, a, b)
    }
    fn max_f32(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Max, a, b)
    }
    fn min_f32(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.bin(BinOp::Min, a, b)
    }
    fn to_f32(&mut self, value: ValueId) -> ValueId {
        self.un(UnOp::U32ToF32, value, Ty::f32())
    }
    fn to_u32_trunc(&mut self, value: ValueId) -> ValueId {
        self.un(UnOp::F32ToU32(Rounding::Trunc), value, u32_ty())
    }
    fn to_u32_round(&mut self, value: ValueId) -> ValueId {
        self.un(UnOp::F32ToU32(Rounding::Round), value, u32_ty())
    }
    fn channel_u32(&mut self, word: ValueId, index: u32) -> ValueId {
        let shifted = if index == 0 {
            word
        }
        else {
            let shift = self.c_u32(index * 8);
            self.bin(BinOp::Shr, word, shift)
        };
        let mask = self.c_u32(0xFF);
        self.bin(BinOp::And, shifted, mask)
    }
    fn channel_f32(&mut self, word: ValueId, index: u32) -> ValueId {
        let value = self.channel_u32(word, index);
        self.to_f32(value)
    }
    fn pack(&mut self, r: ValueId, g: ValueId, b: ValueId, a: ValueId) -> ValueId {
        let shift = self.c_u32(8);
        let g = self.bin(BinOp::Shl, g, shift);
        let shift = self.c_u32(16);
        let b = self.bin(BinOp::Shl, b, shift);
        let shift = self.c_u32(24);
        let a = self.bin(BinOp::Shl, a, shift);
        let rg = self.bin(BinOp::Or, r, g);
        let ba = self.bin(BinOp::Or, b, a);
        self.bin(BinOp::Or, rg, ba)
    }
    fn to8_trunc(&mut self, value: ValueId) -> ValueId {
        let lo = self.c_f32(0.0);
        let hi = self.c_f32(255.0);
        let above = self.max_f32(value, lo);
        let clamped = self.min_f32(above, hi);
        self.to_u32_trunc(clamped)
    }
    fn to8_round(&mut self, value: ValueId) -> ValueId {
        let lo = self.c_f32(0.0);
        let hi = self.c_f32(255.0);
        let above = self.max_f32(value, lo);
        let clamped = self.min_f32(above, hi);
        self.to_u32_round(clamped)
    }
    fn lerp_word(&mut self, a: ValueId, b: ValueId, t: ValueId) -> ValueId {
        let lo = self.c_f32(0.0);
        let hi = self.c_f32(1.0);
        let below = self.max_f32(t, lo);
        let t = self.min_f32(below, hi);
        let mut channels: [ValueId; 4] = [a; 4];
        for (index, channel) in channels.iter_mut().enumerate() {
            let ca = self.channel_f32(a, index as u32);
            let cb = self.channel_f32(b, index as u32);
            let delta = self.sub(cb, ca);
            let offset = self.mul(delta, t);
            let mixed = self.add(ca, offset);
            let byte = self.to8_round(mixed);
            *channel = byte;
        }
        self.pack(channels[0], channels[1], channels[2], channels[3])
    }
}

/// Bilinear sample of the source frame in fractional pixel coordinates,
/// channels as display floats 0..255, same order as `media_image::Frame::sample`.
fn sample(f: &mut FunctionBuilder, sx: ValueId, sy: ValueId, sw: ValueId, sh: ValueId) -> [ValueId; 3] {
    let zero = f.c_f32(0.0);
    let one = f.c_u32(1);
    let wm = f.sub(sw, one);
    let hm = f.sub(sh, one);
    let wm_f = f.to_f32(wm);
    let hm_f = f.to_f32(hm);
    let above = f.max_f32(sx, zero);
    let x = f.min_f32(above, wm_f);
    let above = f.max_f32(sy, zero);
    let y = f.min_f32(above, hm_f);
    let x0 = f.to_u32_trunc(x);
    let y0 = f.to_u32_trunc(y);
    let x0_f = f.to_f32(x0);
    let y0_f = f.to_f32(y0);
    let fx = f.sub(x, x0_f);
    let fy = f.sub(y, y0_f);
    let x0p1 = f.add(x0, one);
    let y0p1 = f.add(y0, one);
    let x1 = f.min_u32(x0p1, wm);
    let y1 = f.min_u32(y0p1, hm);
    let row0 = f.mul(y0, sw);
    let row1 = f.mul(y1, sw);
    let i00 = f.add(row0, x0);
    let i10 = f.add(row0, x1);
    let i01 = f.add(row1, x0);
    let i11 = f.add(row1, x1);
    let c00 = f.emit_load_buffer(SRC as u32, i00, u32_ty()).expect("load");
    let c10 = f.emit_load_buffer(SRC as u32, i10, u32_ty()).expect("load");
    let c01 = f.emit_load_buffer(SRC as u32, i01, u32_ty()).expect("load");
    let c11 = f.emit_load_buffer(SRC as u32, i11, u32_ty()).expect("load");
    let mut out: [ValueId; 3] = [c00; 3];
    for (index, channel) in out.iter_mut().enumerate() {
        let p00 = f.channel_f32(c00, index as u32);
        let p10 = f.channel_f32(c10, index as u32);
        let p01 = f.channel_f32(c01, index as u32);
        let p11 = f.channel_f32(c11, index as u32);
        let d10 = f.sub(p10, p00);
        let w10 = f.mul(d10, fx);
        let top = f.add(p00, w10);
        let d11 = f.sub(p11, p01);
        let w11 = f.mul(d11, fx);
        let bottom = f.add(p01, w11);
        let dv = f.sub(bottom, top);
        let wv = f.mul(dv, fy);
        *channel = f.add(top, wv);
    }
    out
}

/// Bilinear sample of the source texture in fractional pixel coordinates, all
/// four channels as display floats 0..255. Used by the texture-quad composite,
/// which carries the source alpha through the same interpolation.
fn sample4(f: &mut FunctionBuilder, sx: ValueId, sy: ValueId, sw: ValueId, sh: ValueId) -> [ValueId; 4] {
    let zero = f.c_f32(0.0);
    let one = f.c_u32(1);
    let wm = f.sub(sw, one);
    let hm = f.sub(sh, one);
    let wm_f = f.to_f32(wm);
    let hm_f = f.to_f32(hm);
    let above = f.max_f32(sx, zero);
    let x = f.min_f32(above, wm_f);
    let above = f.max_f32(sy, zero);
    let y = f.min_f32(above, hm_f);
    let x0 = f.to_u32_trunc(x);
    let y0 = f.to_u32_trunc(y);
    let x0_f = f.to_f32(x0);
    let y0_f = f.to_f32(y0);
    let fx = f.sub(x, x0_f);
    let fy = f.sub(y, y0_f);
    let x0p1 = f.add(x0, one);
    let y0p1 = f.add(y0, one);
    let x1 = f.min_u32(x0p1, wm);
    let y1 = f.min_u32(y0p1, hm);
    let row0 = f.mul(y0, sw);
    let row1 = f.mul(y1, sw);
    let i00 = f.add(row0, x0);
    let i10 = f.add(row0, x1);
    let i01 = f.add(row1, x0);
    let i11 = f.add(row1, x1);
    let c00 = f.emit_load_buffer(SRC as u32, i00, u32_ty()).expect("load");
    let c10 = f.emit_load_buffer(SRC as u32, i10, u32_ty()).expect("load");
    let c01 = f.emit_load_buffer(SRC as u32, i01, u32_ty()).expect("load");
    let c11 = f.emit_load_buffer(SRC as u32, i11, u32_ty()).expect("load");
    let mut out: [ValueId; 4] = [c00; 4];
    for (index, channel) in out.iter_mut().enumerate() {
        let k = index as u32;
        let p00 = f.channel_f32(c00, k);
        let p10 = f.channel_f32(c10, k);
        let p01 = f.channel_f32(c01, k);
        let p11 = f.channel_f32(c11, k);
        let d10 = f.sub(p10, p00);
        let w10 = f.mul(d10, fx);
        let top = f.add(p00, w10);
        let d11 = f.sub(p11, p01);
        let w11 = f.mul(d11, fx);
        let bottom = f.add(p01, w11);
        let dv = f.sub(bottom, top);
        let wv = f.mul(dv, fy);
        *channel = f.add(top, wv);
    }
    out
}

/// Builds one operator kernel.
pub(crate) fn build_program(op: Op) -> Program {
    let mut f = FunctionBuilder::new("composite");
    let gid = f.emit_global_id().expect("global id");
    let tile = f.uniform_u32(U_TILE);
    let index = f.add(gid, tile);
    let width_u = f.uniform_u32(U_WIDTH);
    let height_u = f.uniform_u32(U_HEIGHT);
    let total = f.mul(width_u, height_u);
    let inside = f.lt(index, total);
    let body = f.create_block();
    let exit = f.create_block();
    f.conditional_branch(inside, body, exit).expect("branch");

    f.switch_to(body).expect("body");
    let x = f.bin(BinOp::Mod, index, width_u);
    let y = f.bin(BinOp::Div, index, width_u);
    let value = emit_operator(&mut f, op, index, x, y, width_u, height_u);
    f.emit_store_buffer(DST as u32, index, value).expect("store");
    // The DXBC emitter only supports scalar `f32` returns; the return lane is
    // the dispatch's scratch UAV and is not read back.
    let zero = f.c_f32(0.0);
    f.return_value(zero).expect("return");

    f.switch_to(exit).expect("exit");
    let zero = f.c_f32(0.0);
    f.return_value(zero).expect("return");

    ProgramBuilder::new().entry(f).expect("entry").finish().expect("valid kernel")
}

fn emit_operator(f: &mut FunctionBuilder, op: Op, index: ValueId, x: ValueId, y: ValueId, width_u: ValueId, height_u: ValueId) -> ValueId {
    match op {
        Op::Fill => {
            let r = f.uniform_u32(3);
            let g = f.uniform_u32(4);
            let b = f.uniform_u32(5);
            let a = f.uniform_u32(6);
            f.pack(r, g, b, a)
        }
        Op::VGradient => {
            let y_f = f.to_f32(y);
            let stops = f.uniform_u32(3);
            let segments = f.uniform_f32(4);
            let step = f.uniform_f32(5);
            let scaled = f.div(y_f, step);
            let t = f.mul(scaled, segments);
            let raw = f.to_u32_trunc(t);
            let two = f.c_u32(2);
            let max_seg = f.sub(stops, two);
            let seg = f.min_u32(raw, max_seg);
            let seg_f = f.to_f32(seg);
            let local = f.sub(t, seg_f);
            let one = f.c_u32(1);
            let next = f.add(seg, one);
            let a = f.emit_load_buffer(STOPS as u32, seg, u32_ty()).expect("stop");
            let b = f.emit_load_buffer(STOPS as u32, next, u32_ty()).expect("stop");
            f.lerp_word(a, b, local)
        }
        Op::Radial => {
            let x_f = f.to_f32(x);
            let y_f = f.to_f32(y);
            let width_f = f.to_f32(width_u);
            let height_f = f.to_f32(height_u);
            let two = f.c_f32(2.0);
            let cx = f.div(width_f, two);
            let cy = f.div(height_f, two);
            let cx2 = f.mul(cx, cx);
            let cy2 = f.mul(cy, cy);
            let sum = f.add(cx2, cy2);
            let max_r = f.un(UnOp::Sqrt, sum, Ty::f32());
            let dx = f.sub(x_f, cx);
            let dy = f.sub(y_f, cy);
            let dx2 = f.mul(dx, dx);
            let dy2 = f.mul(dy, dy);
            let sum = f.add(dx2, dy2);
            let dist = f.un(UnOp::Sqrt, sum, Ty::f32());
            let t = f.div(dist, max_r);
            let mut center: [ValueId; 4] = [width_u; 4];
            let mut edge: [ValueId; 4] = [height_u; 4];
            for (slot, channel) in center.iter_mut().enumerate() {
                let value = f.uniform_u32(3 + slot as u32);
                *channel = value;
            }
            for (slot, channel) in edge.iter_mut().enumerate() {
                let value = f.uniform_u32(7 + slot as u32);
                *channel = value;
            }
            let center = f.pack(center[0], center[1], center[2], center[3]);
            let edge = f.pack(edge[0], edge[1], edge[2], edge[3]);
            f.lerp_word(center, edge, t)
        }
        Op::Vignette => {
            let word = f.emit_load_buffer(SRC as u32, index, u32_ty()).expect("load");
            let x_f = f.to_f32(x);
            let y_f = f.to_f32(y);
            let half = f.c_f32(0.5);
            let width_f = f.to_f32(width_u);
            let height_f = f.to_f32(height_u);
            let shifted = f.add(x_f, half);
            let u = f.div(shifted, width_f);
            let shifted = f.add(y_f, half);
            let v = f.div(shifted, height_f);
            let du = f.sub(u, half);
            let dv = f.sub(v, half);
            let du2 = f.mul(du, du);
            let dv2 = f.mul(dv, dv);
            let sum = f.add(du2, dv2);
            let root = f.un(UnOp::Sqrt, sum, Ty::f32());
            let root2 = f.c_f32(std::f32::consts::SQRT_2);
            let dist = f.mul(root, root2);
            let lo = f.c_f32(0.25);
            let span = f.c_f32(0.7);
            let over = f.sub(dist, lo);
            let raw = f.div(over, span);
            let zero = f.c_f32(0.0);
            let one = f.c_f32(1.0);
            let above = f.max_f32(raw, zero);
            let t = f.min_f32(above, one);
            let three = f.c_f32(3.0);
            let two = f.c_f32(2.0);
            let t2 = f.mul(t, t);
            let tt = f.mul(two, t);
            let inner = f.sub(three, tt);
            let edge = f.mul(t2, inner);
            let strength = f.uniform_f32(3);
            let dark = f.mul(strength, edge);
            let factor = f.sub(one, dark);
            let r0 = f.channel_f32(word, 0);
            let r1 = f.mul(r0, factor);
            let r = f.to8_round(r1);
            let g0 = f.channel_f32(word, 1);
            let g1 = f.mul(g0, factor);
            let g = f.to8_round(g1);
            let b0 = f.channel_f32(word, 2);
            let b1 = f.mul(b0, factor);
            let b = f.to8_round(b1);
            let a = f.channel_u32(word, 3);
            f.pack(r, g, b, a)
        }
        Op::Resample => {
            let src_w = f.uniform_u32(3);
            let src_h = f.uniform_u32(4);
            let zoom = f.uniform_f32(5);
            let focus_x = f.uniform_f32(6);
            let focus_y = f.uniform_f32(7);
            let taps = f.uniform_u32(8);
            let step = f.uniform_f32(9);
            let sin = f.uniform_f32(10);
            let cos = f.uniform_f32(11);
            let x_f = f.to_f32(x);
            let y_f = f.to_f32(y);
            let half = f.c_f32(0.5);
            let width_f = f.to_f32(width_u);
            let height_f = f.to_f32(height_u);
            let shifted = f.add(x_f, half);
            let u0 = f.div(shifted, width_f);
            let u = f.sub(u0, half);
            let shifted = f.add(y_f, half);
            let v0 = f.div(shifted, height_f);
            let v = f.sub(v0, half);
            let zu = f.div(u, zoom);
            let zv = f.div(v, zoom);
            let zu_cos = f.mul(zu, cos);
            let zv_sin = f.mul(zv, sin);
            let ru = f.add(zu_cos, zv_sin);
            let neg_sin = f.un(UnOp::Neg, sin, Ty::f32());
            let zu_neg = f.mul(zu, neg_sin);
            let zv_cos = f.mul(zv, cos);
            let rv = f.add(zu_neg, zv_cos);
            let src_w_f = f.to_f32(src_w);
            let src_h_f = f.to_f32(src_h);
            let fx = f.add(focus_x, ru);
            let fx = f.mul(fx, src_w_f);
            let sx = f.sub(fx, half);
            let fx = f.add(focus_y, rv);
            let fx = f.mul(fx, src_h_f);
            let sy = f.sub(fx, half);

            let single = sample(f, sx, sy, src_w, src_h);
            let zero_acc = f.c_f32(0.0);

            let half_step = f.mul(step, half);
            let neg_half = f.un(UnOp::Neg, half_step, Ty::f32());
            let offsets2 = [
                (neg_half, neg_half),
                (half_step, neg_half),
                (neg_half, half_step),
                (half_step, half_step),
            ];
            let mut acc2: [ValueId; 3] = [zero_acc; 3];
            for (dx, dy) in offsets2 {
                let tx = f.add(sx, dx);
                let ty = f.add(sy, dy);
                let tap = sample(f, tx, ty, src_w, src_h);
                for (channel, value) in acc2.iter_mut().enumerate() {
                    let sum = f.add(*value, tap[channel]);
                    *value = sum;
                }
            }
            let four = f.c_f32(4.0);
            let mut pair: [ValueId; 3] = [zero_acc; 3];
            for (channel, value) in pair.iter_mut().enumerate() {
                let avg = f.div(acc2[channel], four);
                *value = avg;
            }

            let neg_step = f.un(UnOp::Neg, step, Ty::f32());
            let zero = f.c_f32(0.0);
            let offsets3 = [
                (neg_step, neg_step),
                (zero, neg_step),
                (step, neg_step),
                (neg_step, zero),
                (zero, zero),
                (step, zero),
                (neg_step, step),
                (zero, step),
                (step, step),
            ];
            let mut acc3: [ValueId; 3] = [zero_acc; 3];
            for (dx, dy) in offsets3 {
                let tx = f.add(sx, dx);
                let ty = f.add(sy, dy);
                let tap = sample(f, tx, ty, src_w, src_h);
                for (channel, value) in acc3.iter_mut().enumerate() {
                    let sum = f.add(*value, tap[channel]);
                    *value = sum;
                }
            }
            let nine = f.c_f32(9.0);
            let mut triple: [ValueId; 3] = [zero_acc; 3];
            for (channel, value) in triple.iter_mut().enumerate() {
                let avg = f.div(acc3[channel], nine);
                *value = avg;
            }

            let one_u = f.c_u32(1);
            let two_u = f.c_u32(2);
            let is_one = f.eq(taps, one_u);
            let is_two = f.eq(taps, two_u);
            let mut channels: [ValueId; 3] = [zero_acc; 3];
            for (channel, value) in channels.iter_mut().enumerate() {
                let two_or_three = f.select(is_two, pair[channel], triple[channel]);
                let chosen = f.select(is_one, single[channel], two_or_three);
                *value = chosen;
            }
            let r = f.to8_trunc(channels[0]);
            let g = f.to8_trunc(channels[1]);
            let b = f.to8_trunc(channels[2]);
            let a = f.c_u32(255);
            f.pack(r, g, b, a)
        }
        Op::CompositeQuad => {
            // Uniform decomposition mirrors `Paint::draw_bitmap_transformed`:
            // authored box, anchor box, target point, scale/rotate, source crop,
            // fit offset and drawn size. Target pixels are inverse-mapped back to
            // the source texel; the source crop and fit offset are resolved on the
            // CPU, so the kernel only runs the per-pixel mapping.
            let sw = f.uniform_u32(3);
            let sh = f.uniform_u32(4);
            let cx = f.uniform_f32(5);
            let cy = f.uniform_f32(6);
            let cw = f.uniform_f32(7);
            let ch = f.uniform_f32(8);
            let box_x = f.uniform_f32(9);
            let box_y = f.uniform_f32(10);
            let box_w = f.uniform_f32(11);
            let box_h = f.uniform_f32(12);
            let abx = f.uniform_f32(13);
            let aby = f.uniform_f32(14);
            let tgx = f.uniform_f32(15);
            let tgy = f.uniform_f32(16);
            let scale = f.uniform_f32(17);
            let sin = f.uniform_f32(18);
            let cos = f.uniform_f32(19);
            let ox = f.uniform_f32(20);
            let oy = f.uniform_f32(21);
            let dw = f.uniform_f32(22);
            let dh = f.uniform_f32(23);
            let radius = f.uniform_f32(24);
            let alpha = f.uniform_f32(25);

            let half = f.c_f32(0.5);
            let one_f = f.c_f32(1.0);
            let zero_f = f.c_f32(0.0);
            let ff = f.c_f32(255.0);
            let x_f = f.to_f32(x);
            let y_f = f.to_f32(y);
            let pxc = f.add(x_f, half);
            let pyc = f.add(y_f, half);
            let dx = f.sub(pxc, tgx);
            let dy = f.sub(pyc, tgy);
            let neg_sin = f.un(UnOp::Neg, sin, Ty::f32());
            let dx_cos = f.mul(dx, cos);
            let dy_sin = f.mul(dy, sin);
            let ru_num = f.add(dx_cos, dy_sin);
            let ru = f.div(ru_num, scale);
            let ns_dx = f.mul(neg_sin, dx);
            let dy_cos = f.mul(dy, cos);
            let rv_num = f.add(ns_dx, dy_cos);
            let rv = f.div(rv_num, scale);
            let bx = f.add(abx, ru);
            let by = f.add(aby, rv);

            // The IR has no logical Bool And: guards are combined through
            // nested `select`, with a constant-false comparison as the leaf.
            let one_ = f.c_f32(1.0);
            let zero_ = f.c_f32(0.0);
            let false_b = f.bin(BinOp::Lt, one_, zero_);
            let true_b = f.bin(BinOp::Le, zero_, one_);
            let tol = f.c_f32(1.0);
            let bx_lo = f.sub(box_x, tol);
            let bw_tol = f.add(box_w, tol);
            let bx_hi = f.add(box_x, bw_tol);
            let by_lo = f.sub(box_y, tol);
            let bh_tol = f.add(box_h, tol);
            let by_hi = f.add(box_y, bh_tol);
            let gx_lo = f.bin(BinOp::Ge, bx, bx_lo);
            let gx_hi = f.bin(BinOp::Le, bx, bx_hi);
            let in_x = f.select(gx_lo, gx_hi, false_b);
            let gy_lo = f.bin(BinOp::Ge, by, by_lo);
            let gy_hi = f.bin(BinOp::Le, by, by_hi);
            let in_y = f.select(gy_lo, gy_hi, false_b);
            let mut covered = f.select(in_x, in_y, false_b);

            // Rounded-rectangle coverage, same clamped-centre distance test as the CPU.
            let point01 = f.c_f32(0.01);
            let r_gt = f.lt(point01, radius);
            let r2 = f.mul(radius, radius);
            let inner_x0 = f.add(box_x, radius);
            let inner_w = f.sub(box_w, radius);
            let inner_x1 = f.add(box_x, inner_w);
            let inner_y0 = f.add(box_y, radius);
            let inner_h = f.sub(box_h, radius);
            let inner_y1 = f.add(box_y, inner_h);
            let qx_lo = f.max_f32(bx, inner_x0);
            let qx = f.min_f32(qx_lo, inner_x1);
            let qy_lo = f.max_f32(by, inner_y0);
            let qy = f.min_f32(qy_lo, inner_y1);
            let ddx = f.sub(bx, qx);
            let ddy = f.sub(by, qy);
            let ddx2 = f.mul(ddx, ddx);
            let ddy2 = f.mul(ddy, ddy);
            let d2 = f.add(ddx2, ddy2);
            let inside_r = f.bin(BinOp::Le, d2, r2);
            let radius_ok = f.select(r_gt, inside_r, true_b);
            covered = f.select(covered, radius_ok, false_b);

            let bx_ox = f.sub(bx, ox);
            let u = f.div(bx_ox, dw);
            let by_oy = f.sub(by, oy);
            let v = f.div(by_oy, dh);
            let u_lo = f.bin(BinOp::Ge, u, zero_f);
            let u_hi = f.bin(BinOp::Le, u, one_f);
            let u_ok = f.select(u_lo, u_hi, false_b);
            let v_lo = f.bin(BinOp::Ge, v, zero_f);
            let v_hi = f.bin(BinOp::Le, v, one_f);
            let v_ok = f.select(v_lo, v_hi, false_b);
            let uv_ok = f.select(u_ok, v_ok, false_b);
            covered = f.select(covered, uv_ok, false_b);

            // Source crop rectangle, resolved from normalized crop fractions.
            let sw_f = f.to_f32(sw);
            let sh_f = f.to_f32(sh);
            let sx0 = f.mul(cx, sw_f);
            let sw_rect = f.mul(sw_f, cw);
            let sh_rect = f.mul(sh_f, ch);
            let sw_m1 = f.sub(sw_rect, one_f);
            let u_off = f.mul(u, sw_m1);
            let sx = f.add(sx0, u_off);
            let sy0 = f.mul(cy, sh_f);
            let sh_m1 = f.sub(sh_rect, one_f);
            let v_off = f.mul(v, sh_m1);
            let sy = f.add(sy0, v_off);

            let tex = sample4(f, sx, sy, sw, sh);
            let src_a_raw = tex[3];
            let a_norm = f.div(src_a_raw, ff);
            let src_a = f.mul(a_norm, alpha);
            let a = f.mul(src_a, ff);
            let a_ok = f.lt(point01, src_a);
            covered = f.select(covered, a_ok, false_b);

            // Source-over over the existing backdrop carried on the read-only
            // `STOPS` binding (the UCF model keeps a resource read-only or
            // write-only; DST stays the write-only output).
            let dst = f.emit_load_buffer(STOPS as u32, index, u32_ty()).expect("load backdrop");
            let backdrop_a = f.channel_f32(dst, 3);
            let inv = f.sub(ff, a);
            let a255 = f.mul(a, ff);
            let bk_inv = f.mul(backdrop_a, inv);
            let coverage = f.add(a255, bk_inv);
            let mut out_channels: [ValueId; 4] = [dst; 4];
            for k in 0..3 {
                let src_k = tex[k];
                let dst_k = f.channel_f32(dst, k as u32);
                let src_term = f.mul(src_k, a255);
                let dst_term = f.mul(dst_k, bk_inv);
                let num = f.add(src_term, dst_term);
                let mixed = f.div(num, coverage);
                out_channels[k] = f.to8_round(mixed);
            }
            let one27 = f.c_f32(127.0);
            let cov127 = f.add(coverage, one27);
            let out_a = f.div(cov127, ff);
            out_channels[3] = f.to8_round(out_a);
            let blended = f.pack(out_channels[0], out_channels[1], out_channels[2], out_channels[3]);
            f.select(covered, blended, dst)
        }
    }
}
