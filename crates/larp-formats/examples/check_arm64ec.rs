//! CrossArch-only differential check. Run beside the opt-in ARM64EC DLL.
//! No game, shader cache or GPU required.
use larp_deflate::Decompressor;
use larp_formats::texture::{Desc, Dimension, Layout, Swizzle};

fn copies(swizzle: Swizzle, element_bytes: u32, width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
    let desc = Desc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth: 2,
        mips: 3,
        element_bytes,
        block: if width == 2048 { 4 } else { 1 },
        samples: 1,
        swizzle,
    };
    let layout = Layout::new(&desc).unwrap();
    let mut tiled = vec![0xa5; layout.size as usize];
    let mut result = Vec::new();
    for mip in 0..desc.mips {
        let pitch = (((width >> mip) / desc.block) * element_bytes) as usize + 17;
        let size = pitch * ((height >> mip) / desc.block) as usize;
        let data: Vec<_> = (0..size)
            .map(|i| (i ^ (i >> 9) ^ (i >> 17)) as u8)
            .collect();
        layout.tile(&mut tiled, mip, 1, &data, pitch, size).unwrap();
        let mut out = vec![0xcd; size];
        layout
            .detile(&tiled, mip, 1, &mut out, pitch, size)
            .unwrap();
        result.extend(out);
    }
    (tiled, result)
}

fn decode(d: &mut Decompressor) {
    let mut stream = [
        0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03, 0x08,
        0xb1, 0, 0,
    ];
    let mut buf = [0; 24];
    assert_eq!(d.zlib(&stream, &mut buf), Ok(23));
    assert_eq!(&buf[..23], b"hello hello hello hello");
    assert_eq!(d.zlib(&stream, &mut buf[..22]), Err(larp_deflate::Error(3)));
    stream[15] ^= 1;
    assert_eq!(d.zlib(&stream, &mut buf), Err(larp_deflate::Error(1)));
}

fn main() {
    let cases = [
        (Swizzle::SW_64KB_S, 4, 512, 256),
        (Swizzle::SW_64KB_D, 8, 512, 256),
        (Swizzle::SW_64KB_D, 16, 256, 256),
        (Swizzle::SW_4KB_S, 4, 1024, 129),
        (Swizzle::SW_64KB_S, 4, 513, 259),
        (Swizzle::SW_64KB_S, 16, 2048, 1024),
    ];
    let expected = cases.map(|(s, b, w, h)| copies(s, b, w, h));
    let mut original = Decompressor::new().unwrap();
    decode(&mut original);
    larp_arm64ec::enable().expect("load ARM64EC DLL");
    let api = larp_arm64ec::kernels().unwrap();
    for ((s, b, w, h), (tiled, linear)) in cases.into_iter().zip(expected) {
        let actual = copies(s, b, w, h);
        assert!(
            actual.0 == tiled && actual.1 == linear,
            "layout {s:?}, {b} bytes"
        );
    }
    // Exercise both allocators after loading to catch teardown mismatches.
    decode(&mut original);
    decode(&mut Decompressor::new().unwrap());
    let mut dst = [0xa5; 32];
    assert!(!api.band(
        true, &[0; 8], &mut dst, 256, 1, 256, 256, 4, 16, &[0; 16], &[0; 256]
    ));
    assert_eq!(dst, [0xa5; 32]);
    for (rows, bytes) in [(4, 16), (2, 16), (2, 32)] {
        let x: Vec<_> = (0..(256 / bytes) as u16).rev().collect();
        let y: Vec<_> = (0..256).map(|i| (i / rows * rows * 256) as u32).collect();
        let data: Vec<_> = (0..65536).map(|i| (i ^ (i >> 8)) as u8).collect();
        let mut buf = vec![0xcd; 273 * 256];
        assert!(api.band(true, &data, &mut buf, 273, 1, 256, 256, rows, bytes, &x, &y));
        for (r, line) in buf.chunks_exact(273).enumerate() {
            for (c, &col) in x.iter().enumerate() {
                let start = y[r] as usize + col as usize * rows * bytes + (r % rows) * bytes;
                assert_eq!(&line[c * bytes..][..bytes], &data[start..][..bytes]);
            }
            assert_eq!(&line[256..], &[0xcd; 17]);
        }
        let mut back = vec![0; 65536];
        assert!(api.band(
            false, &buf, &mut back, 273, 1, 256, 256, rows, bytes, &x, &y
        ));
        assert_eq!(back, data);
    }
    let words: Vec<_> = (0..137u32)
        .map(|i| ((i << 16) | 0xfc0000ab).to_le_bytes())
        .collect();
    let mut out = vec![std::mem::MaybeUninit::uninit(); words.len()];
    assert_eq!(api.decode(&words, [1, 2, 3], &mut out), None);
    assert_eq!(api.decode(&words, [54, 0, 83], &mut out), Some(136));
    for (i, slot) in out.into_iter().enumerate() {
        // SAFETY: the successful decode initialized every entry.
        assert_eq!(
            unsafe { slot.assume_init() },
            i as u32 | if i < 54 { 0 } else { 2 << 16 }
        );
    }
    println!("PASS: texture bands, pitched edges, zlib, descriptor batches");
}
