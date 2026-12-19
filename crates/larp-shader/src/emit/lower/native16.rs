//! Native binary16 arithmetic, adapted from sahib453/WinMac's native16
//! lowering (33cc2ca). Only arithmetic on existing halves changes. Keep
//! conversions, modifiers on the result and non-nearest rounding on the
//! existing path. This is distinct from LARP_F16_NATIVE's shorter f32
//! narrowing sequence. Native FMad and NaN handling can differ from that
//! sequence, so only request this on Metal when explicitly opted in.

use super::{Attr, Bin, Cast, Fields, Inst, Lower, Operand, Reg, V, Why, flags};

#[cfg(test)]
thread_local! {
    static TEST_MODE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn requested(metal: bool, value: Option<&str>) -> bool {
    metal && value == Some("1")
}

pub(super) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_MODE.get() {
        return on;
    }
    static REQUESTED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    // Host selection can change before translation starts. Cache only
    // the process switch, not the initially unselected adapter.
    let value = REQUESTED.get_or_init(|| std::env::var("LARP_MACOS_NATIVE_F16").ok());
    requested(super::super::host_metal(), value.as_deref())
}

#[derive(Clone, Copy)]
pub(super) enum Alu {
    Add,
    Sub,
    ReverseSub,
    Mul,
    Fma,
    Fmac,
}

impl Alu {
    pub(super) fn scalar(name: &str) -> Option<Self> {
        Some(match name {
            "v_add_f16" => Self::Add,
            "v_sub_f16" => Self::Sub,
            "v_subrev_f16" => Self::ReverseSub,
            "v_mul_f16" => Self::Mul,
            "v_fma_f16" => Self::Fma,
            "v_fmac_f16" => Self::Fmac,
            _ => return None,
        })
    }

    pub(super) fn packed(op: &str) -> Option<Self> {
        Some(match op {
            "add_f16" => Self::Add,
            "mul_f16" => Self::Mul,
            "fma_f16" => Self::Fma,
            _ => return None,
        })
    }
}

impl Lower<'_> {
    /// Modify the sign bit directly, including on negative zero and NaNs.
    pub(super) fn native_half(&mut self, mut bits: V, abs: bool, neg: bool) -> V {
        self.s.flags |= flags::NATIVE16;
        let m = &mut self.s.m;
        if abs {
            let magnitude = m.i32(0x7fff);
            bits = m.bin(self.cur, Bin::And, bits, magnitude);
        }
        if neg {
            let sign = m.i32(0x8000);
            bits = m.bin(self.cur, Bin::Xor, bits, sign);
        }
        let word = m.int(16);
        let half = m.half();
        let low = m.cast(self.cur, Cast::Trunc, bits, word);
        m.cast(self.cur, Cast::Bitcast, low, half)
    }

    /// A native result as a zero-extended 16-bit register word.
    pub(super) fn native_result(&mut self, op: Alu, xs: &[V]) -> V {
        let c = self.cur;
        let (a, b) = (xs[0], xs[1]);
        let value = match op {
            Alu::Add => self.s.m.bin(c, Bin::Add, a, b),
            Alu::Sub => self.s.m.bin(c, Bin::Sub, a, b),
            Alu::ReverseSub => self.s.m.bin(c, Bin::Sub, b, a),
            Alu::Mul => self.s.m.bin(c, Bin::Mul, a, b),
            Alu::Fma | Alu::Fmac => {
                let half = self.s.m.half();
                self.s.op(c, "tertiary.f16", Attr::ReadNone, half, 46, &[a, b, xs[2]])
            }
        };
        let word = self.s.m.int(16);
        let bits = self.s.m.cast(c, Cast::Bitcast, value, word);
        self.s.m.cast(c, Cast::ZExt, bits, self.s.t.i32)
    }

    pub(super) fn native_scalar(&mut self, inst: &Inst, op: Alu, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else { unreachable!() };
        let source = |l: &mut Self, k: usize| -> Result<V, Why> {
            let bits = l.half_src(inst, k)?;
            Ok(l.native_half(bits, v.abs >> k & 1 != 0, v.neg >> k & 1 != 0))
        };
        let a = source(self, 0)?;
        let b = source(self, 1)?;
        let result = match op {
            Alu::Fma => {
                let addend = source(self, 2)?;
                self.native_result(op, &[a, b, addend])
            }
            Alu::Fmac => {
                // FMAC reads the same half of the destination it overwrites.
                let Some(Operand::Vector { reg, .. }) = v.dst else { return Err("an accumulator") };
                let mut bits = self.i32_of(inst.read(Reg::V(reg)).ok_or("an accumulator")?)?;
                if v.opsel & 8 != 0 {
                    let shift = self.s.m.i32(16);
                    bits = self.s.m.bin(self.cur, Bin::LShr, bits, shift);
                }
                let acc = self.native_half(bits, false, false);
                self.native_result(op, &[a, b, acc])
            }
            _ => self.native_result(op, &[a, b]),
        };
        self.write_half(inst, result, guard)
    }
}

#[cfg(test)]
mod tests {
    use super::{TEST_MODE, requested};
    use super::super::int_image_load_tests::{dxil_names, dxil_records, emit_program, image_program, vop3};
    use crate::dxbc::{Container, FourCC};
    use crate::ir;

    fn emit(on: bool, body: &[u32]) -> Vec<u8> {
        emit_wave(on, body, false)
    }

    fn emit_wave(on: bool, body: &[u32], wave64: bool) -> Vec<u8> {
        let mut native = image_program(body);
        native.wave64 = wave64;
        let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let previous = TEST_MODE.replace(Some(on));
        let dxil = emit_program(&native, &p);
        TEST_MODE.set(previous);
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            crate::emit::validator::Validator::load(Some(&path)).unwrap().validate(&mut dxil.clone()).unwrap();
        }
        dxil
    }

    fn check_abi(dxil: &[u8], enabled: bool) {
        let container = Container::parse(dxil).unwrap();
        let features = container.part(FourCC::SFI0).unwrap().data;
        assert_eq!(u64::from_le_bytes(features.try_into().unwrap()) & 0x4_0000 != 0, enabled);
        let mut layout = None;
        let mut half = false;
        dxil_records(dxil, |block, code, values| match (block, code) {
            (8, 3) => layout = Some(values.iter().map(|&v| v as u8 as char).collect::<String>()),
            (17, 10) => half = true,
            _ => {}
        });
        assert_eq!(half, enabled);
        let layout = layout.unwrap();
        assert_eq!(layout.contains("i8:8-i16:16"), enabled);
        assert_eq!(layout.contains("f16:16"), enabled);
    }

    #[test]
    fn metal_native_f16_separates_translation_settings() {
        use crate::emit::key::{LATER_SWITCHES, effective_settings, signature_of};

        let name = "LARP_MACOS_NATIVE_F16";
        assert!(LATER_SWITCHES.contains(&name));
        let mut settings = effective_settings();
        settings.later.retain(|&(key, _)| key != name);
        let before = signature_of(&settings);
        settings.later.push((name, "1".into()));
        assert_ne!(before, signature_of(&settings));
    }

    #[test]
    fn metal_native_f16_is_opt_in_and_preserves_rounding_fallbacks() {
        assert!(!requested(true, None));
        assert!(!requested(true, Some("0")));
        assert!(!requested(false, Some("1")));
        assert!(requested(true, Some("1")));
        let add = vop3(0x132, 0, 257, 258, 0);
        check_abi(&emit(false, &add), false);
        check_abi(&emit(true, &add), true);
        check_abi(&emit_wave(true, &add, true), true);
        let clamp = [add[0] | 1 << 15, add[1]];
        let toward_zero = [0xBF80_0000 | 0x24 << 16 | 3 << 2, add[0], add[1]];
        for body in [&clamp[..], &toward_zero[..]] {
            let fallback = emit(true, body);
            check_abi(&fallback, false);
            assert_eq!(fallback, emit(false, body));
        }
    }

    #[test]
    fn metal_native_f16_scalar_and_packed_fma_use_half_overload() {
        let scalar = vop3(0x34b, 0, 257, 258, 259);
        // v_pk_fma_f16 v0, v1, v2, v3 with the upper lanes selected.
        let packed = [0xcc0e_4000, 3 << 27 | 259 << 18 | 258 << 9 | 257];
        for body in [scalar, packed] {
            let dxil = emit(true, &body);
            check_abi(&dxil, true);
            let names = dxil_names(&dxil);
            assert!(names.iter().any(|s| s == "dx.op.tertiary.f16"), "{names:?}");
            assert!(!names.iter().any(|s| s == "dx.op.legacyF16ToF32"));
        }
    }
}
