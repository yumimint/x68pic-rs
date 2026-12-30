//! PICエンコードのテスト。decode とのラウンドトリップを中心に確認する。

use x68pic::{Header, RawPIC, decode, encode, encode_rgb8};

const X68: u8 = 0;
const PC88: u8 = 1;
const FMT: u8 = 2;
const MAC: u8 = 3;
const GP: u8 = 15;

fn pic(mtype: u8, bpp: u16, width: u16, height: u16, pixel: Vec<u32>) -> RawPIC {
    RawPIC {
        header: Header {
            mtype,
            bpp,
            width,
            height,
            sx: -1,
            sy: -1,
            aw: 1,
            ah: 1,
            ..Header::default()
        },
        pixel,
        palette: Vec::new(),
    }
}

/// 決定的な擬似乱数でピクセルを作る
fn noise(n: usize, max: u32, seed: u32) -> Vec<u32> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            (x >> 16) % max
        })
        .collect()
}

fn roundtrip(original: &RawPIC) {
    let bytes = encode(original).unwrap();
    let back = decode(&bytes).unwrap();
    assert_eq!(back.header.mtype, original.header.mtype);
    assert_eq!(back.header.mode, original.header.mode);
    assert_eq!(back.header.bpp, original.header.bpp);
    assert_eq!(back.header.width, original.header.width);
    assert_eq!(back.header.height, original.header.height);
    assert_eq!(back.header.comment, original.header.comment);
    assert_eq!(back.pixel, original.pixel);
    assert_eq!(back.palette, original.palette);
    assert_eq!(back.to_rgb8(), original.to_rgb8());
}

#[test]
fn roundtrip_direct_color_formats() {
    for (mtype, bpp) in [
        (X68, 15),
        (X68, 16),
        (PC88, 8),
        (PC88, 12),
        (PC88, 16),
        (FMT, 15),
        (MAC, 15),
        (GP, 12),
        (GP, 15),
        (GP, 16),
        (GP, 24),
    ] {
        let pixel = noise(64 * 48, 1 << bpp, 42 + bpp as u32);
        roundtrip(&pic(mtype, bpp, 64, 48, pixel));
    }
}

#[test]
fn roundtrip_indexed_formats() {
    for (mtype, bpp, palbits) in [(X68, 4, 0), (X68, 8, 0), (GP, 4, 0), (GP, 4, 5), (GP, 8, 8)] {
        let mut p = pic(mtype, bpp, 32, 24, noise(32 * 24, 1 << bpp, 7));
        p.header.palbits = palbits;
        let pal_bits = if mtype == GP && palbits > 0 {
            palbits as u32 * 3
        } else {
            16
        };
        p.palette = noise(1 << bpp, 1 << pal_bits, 99);
        roundtrip(&p);
    }
}

#[test]
fn roundtrip_gp_header_fields() {
    let mut p = pic(GP, 15, 4, 4, noise(16, 1 << 15, 1));
    p.header.sx = 10;
    p.header.sy = -1;
    p.header.aw = 4;
    p.header.ah = 3;
    let back = decode(&encode(&p).unwrap()).unwrap();
    assert_eq!(back.header.sx, 10);
    assert_eq!(back.header.sy, -1);
    assert_eq!(back.header.aw, 4);
    assert_eq!(back.header.ah, 3);
}

#[test]
fn roundtrip_comment_shift_jis() {
    let mut p = pic(X68, 15, 2, 2, vec![0; 4]);
    p.header.comment = "温玉奉行".to_string();
    roundtrip(&p);
}

#[test]
fn roundtrip_pc88_mode2() {
    // 奇数幅でもバイト列として詰め直せること
    let mut p = pic(PC88, 8, 7, 6, noise(42, 256, 3));
    p.header.mode = 2;
    roundtrip(&p);
}

#[test]
fn pc88_mode2_odd_height_is_error() {
    let mut p = pic(PC88, 8, 4, 3, vec![0; 12]);
    p.header.mode = 2;
    assert!(encode(&p).is_err());
}

#[test]
fn encode_chain_pattern() {
    // 斜め線と縦縞。連鎖が効いて素朴な書き方より小さくなるはず
    let (w, h) = (64usize, 64usize);
    let mut pixel = vec![0u32; w * h];
    for y in 0..h {
        pixel[y * w + y] = 0x7c00; // 斜め
        pixel[y * w + 32] = 0x03e0; // 縦線
    }
    let p = pic(X68, 15, w as u16, h as u16, pixel);
    let bytes = encode(&p).unwrap();
    roundtrip(&p);
    // 変化点ごとに色を書くと 1 点あたり約 3 バイト。連鎖が効けば十分小さい
    assert!(bytes.len() < 600, "encoded {} bytes", bytes.len());
}

#[test]
fn encode_color_cache_reuse() {
    // 少数の色を繰り返す画像。キャッシュ参照で書かれる
    let colors = [0x7c00, 0x03e0, 0x001f, 0x7fff];
    let pixel: Vec<u32> = (0..256).map(|i| colors[i % 4]).collect();
    let p = pic(X68, 15, 16, 16, pixel);
    roundtrip(&p);
}

#[test]
fn encode_matches_python_fixture() {
    // Python版 x68pic でエンコードした 4x3 のバイト列と完全一致すること
    let pixel = vec![
        992, 31744, 31, 32767, //
        0, 992, 31744, 31, //
        32767, 0, 992, 31744,
    ];
    let mut p = pic(X68, 15, 4, 3, pixel);
    p.header.comment = "test".to_string();
    let expected: Vec<u8> = vec![
        80, 73, 67, 116, 101, 115, 116, 26, 0, 0, 0, 0, 15, 0, 4, 0, 3, 0, 248, 62, 7, 192, 15,
        128, 0, 127, 129, 255, 252, 64, 113, 48, 137,
    ];
    assert_eq!(encode(&p).unwrap(), expected);
}

#[test]
fn encode_validation_errors() {
    // ピクセル数が合わない
    assert!(encode(&pic(X68, 15, 4, 4, vec![0; 15])).is_err());
    // ピクセル値が bpp を超える
    assert!(encode(&pic(X68, 15, 1, 1, vec![1 << 15])).is_err());
    // 対応外の機種×bpp
    assert!(encode(&pic(X68, 12, 1, 1, vec![0])).is_err());
    // 0 寸法
    assert!(encode(&pic(X68, 15, 0, 1, vec![])).is_err());
    // mode が 4bit に収まらない
    let mut p = pic(X68, 15, 1, 1, vec![0]);
    p.header.mode = 16;
    assert!(encode(&p).is_err());
    // インデックスカラーでパレットが足りない
    assert!(encode(&pic(X68, 4, 1, 1, vec![0])).is_err());
    // ダイレクトカラーにパレットがある
    let mut p = pic(X68, 15, 1, 1, vec![0]);
    p.palette = vec![0; 16];
    assert!(encode(&p).is_err());
    // Shift_JIS にできないコメント
    let mut p = pic(X68, 15, 1, 1, vec![0]);
    p.header.comment = "🍳".to_string();
    assert!(encode(&p).is_err());
    // 終端バイトを含むコメント
    let mut p = pic(X68, 15, 1, 1, vec![0]);
    p.header.comment = "a\u{1a}b".to_string();
    assert!(encode(&p).is_err());
}

#[test]
fn encode_rgb8_direct_color() {
    // 白・黒・赤・緑・青は正確に戻る
    let rgb = vec![
        255, 255, 255, //
        0, 0, 0, //
        255, 0, 0, //
        0, 255, 0, //
        0, 0, 255,
    ];
    for (mtype, bpp) in [(X68, 15), (PC88, 16), (GP, 24), (MAC, 15)] {
        let bytes = encode_rgb8(5, 1, &rgb, mtype, bpp, "").unwrap();
        let back = decode(&bytes).unwrap();
        assert_eq!(back.to_rgb8(), rgb, "mtype={mtype} bpp={bpp}");
    }
    // 16bit は輝度ビットが全チャネル共通なので、純色は最大で 4 ずれる
    let bytes = encode_rgb8(5, 1, &rgb, X68, 16, "").unwrap();
    let back = decode(&bytes).unwrap().to_rgb8();
    for (a, b) in back.iter().zip(&rgb) {
        assert!(a.abs_diff(*b) <= 4);
    }
}

#[test]
fn encode_rgb8_intensity_bit_gray() {
    // 16bit では i=1 で 4 刻みのグレーも表せる
    let rgb = vec![4, 4, 4];
    let bytes = encode_rgb8(1, 1, &rgb, X68, 16, "").unwrap();
    let back = decode(&bytes).unwrap();
    assert_eq!(back.to_rgb8(), rgb);
}

#[test]
fn encode_rgb8_errors() {
    // インデックスカラーは未対応
    assert!(encode_rgb8(1, 1, &[0, 0, 0], X68, 8, "").is_err());
    // 長さが合わない
    assert!(encode_rgb8(2, 2, &[0, 0, 0], X68, 15, "").is_err());
    // 対応外の組み合わせ
    assert!(encode_rgb8(1, 1, &[0, 0, 0], X68, 12, "").is_err());
}

#[test]
fn roundtrip_comment_with_invalid_shift_jis_bytes() {
    // 拡張ヘッダの作者名に 0xff 等のゴミが入っている実在パターン。
    // comment は lossy になるが、comment_raw 経由でそのまま書き戻せる。
    let raw = b"/MM/AUNV\xff/XY00000000/:".to_vec();
    let mut p = pic(X68, 15, 2, 2, vec![0; 4]);
    p.header.comment = "/MM/AUNV\u{fffd}/XY00000000/:".to_string();
    p.header.comment_raw = raw.clone();
    let bytes = encode(&p).unwrap();
    assert!(bytes.windows(raw.len()).any(|w| w == raw.as_slice()));
    let back = decode(&bytes).unwrap();
    assert_eq!(back.header.comment_raw, raw);
    assert_eq!(back.header.comment, p.header.comment);
}
