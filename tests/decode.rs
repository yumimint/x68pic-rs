//! PICデコードのテスト。
//!
//! フィクスチャは手書きのビット列で組み立てる（エンコーダがまだ無いため）。
//! Python版 x68pic で確認済みの挙動を正とする。
//! wyle 符号はフィクスチャ側でも直接書いている
//! （write_wyle のラウンドトリップは lib.rs の単体テスト側）。

use bitstream_io::{BigEndian, BitReader, BitWrite, BitWriter};
use x68pic::{BitReadExt, decode};

/////////////////////////////////////////////////////////////////////////////
// フィクスチャ組み立て用ヘルパ

fn write_wyle<W: BitWrite>(w: &mut W, n: u32) {
    // _encode_length 相当。n は「次の変化点までの距離」
    let bits = if n == 0 {
        0
    } else {
        32 - (n + 1).leading_zeros() - 1
    };
    let lead = (1u32 << bits) - 1;
    w.write_var::<u32>(bits, lead ^ 1).unwrap();
    w.write_var::<u32>(bits, n - lead).unwrap();
}

fn write_color<W: BitWrite>(w: &mut W, bpp: u16, c: u32) {
    if bpp > 8 {
        // カラーキャッシュ未使用（新規色）
        w.write_bit(false).unwrap();
    }
    w.write_var::<u32>(bpp as u32, c).unwrap();
}

struct PicSpec {
    mtype: u8,
    mode: u8,
    bpp: u16,
    width: u16,
    height: u16,
    comment: &'static [u8],
    /// GP用 (sx, sy, aw, ah, palbits)。palbits は bpp<=8 のときだけ書かれる
    gp: Option<(i16, i16, u8, u8, Option<u8>)>,
    /// (パレットエントリ, 1エントリのビット数)
    palette: Option<(Vec<u32>, u32)>,
}

impl PicSpec {
    fn new(mtype: u8, bpp: u16, width: u16, height: u16) -> Self {
        Self {
            mtype,
            mode: 0,
            bpp,
            width,
            height,
            comment: b"",
            gp: None,
            palette: None,
        }
    }

    /// 変化点だけを書く素朴なエンコード（連鎖なし）で PIC を組み立てる
    fn build(&self, pixels: &[u32]) -> Vec<u8> {
        assert_eq!(pixels.len(), self.width as usize * self.height as usize);
        let mut out = Vec::new();
        {
            let mut w = BitWriter::endian(&mut out, BigEndian);
            w.write_bytes(b"PIC").unwrap();
            w.write_bytes(self.comment).unwrap();
            w.write_bytes(&[0x1a, 0x00, 0x00]).unwrap(); // 終端, dummy, 予約
            w.write_var::<u8>(4, self.mode).unwrap();
            w.write_var::<u8>(4, self.mtype).unwrap();
            w.write_var::<u16>(16, self.bpp).unwrap();
            w.write_var::<u16>(16, self.width).unwrap();
            w.write_var::<u16>(16, self.height).unwrap();
            if let Some((sx, sy, aw, ah, palbits)) = self.gp {
                w.write_var::<i16>(16, sx).unwrap();
                w.write_var::<i16>(16, sy).unwrap();
                w.write_var::<u8>(8, aw).unwrap();
                w.write_var::<u8>(8, ah).unwrap();
                if let Some(palbits) = palbits {
                    w.write_var::<u8>(8, palbits).unwrap();
                }
            }
            if let Some((pal, bits)) = &self.palette {
                for entry in pal {
                    w.write_var::<u32>(*bits, *entry).unwrap();
                }
            }
            // 変化点の列として書く。色の初期値は 0
            let mut last: i32 = -1;
            let mut c = 0u32;
            for (i, &pc) in pixels.iter().enumerate() {
                if pc != c {
                    write_wyle(&mut w, (i as i32 - last) as u32);
                    write_color(&mut w, self.bpp, pc);
                    w.write_bit(false).unwrap(); // 連鎖なし
                    last = i as i32;
                    c = pc;
                }
            }
            write_wyle(&mut w, (pixels.len() as i32 - last) as u32);
            w.byte_align().unwrap();
        }
        out
    }
}

const X68: u8 = 0;
const PC88: u8 = 1;
const FMT: u8 = 2;
const MAC: u8 = 3;
const GP: u8 = 15;

// g5r5b5 の色コード
const G5_BLACK: u32 = 0;
const G5_WHITE: u32 = 0b11111_11111_11111;
const G5_RED: u32 = 0b00000_11111_00000;
const G5_GREEN: u32 = 0b11111_00000_00000;
const G5_BLUE: u32 = 0b00000_00000_11111;

/////////////////////////////////////////////////////////////////////////////
// ヘッダ

#[test]
fn header_x68_fields_and_comment() {
    let mut spec = PicSpec::new(X68, 15, 2, 2);
    spec.comment = b"hello";
    let buf = spec.build(&[0, 0, 0, 0]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.header.mtype, X68);
    assert_eq!(pic.header.mode, 0);
    assert_eq!(pic.header.bpp, 15);
    assert_eq!(pic.header.width, 2);
    assert_eq!(pic.header.height, 2);
    assert_eq!(pic.header.comment, "hello");
}

#[test]
fn header_gp_fields() {
    let mut spec = PicSpec::new(GP, 15, 2, 1);
    spec.gp = Some((-1, 20, 4, 3, None));
    let buf = spec.build(&[0, 0]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.header.sx, -1);
    assert_eq!(pic.header.sy, 20);
    assert_eq!(pic.header.aw, 4);
    assert_eq!(pic.header.ah, 3);
}

#[test]
fn header_bad_magic_is_error() {
    let buf = PicSpec::new(X68, 15, 1, 1).build(&[0]);
    let mut bad = buf.clone();
    bad[0] = b'X';
    assert!(decode(&bad).is_err());
}

#[test]
fn empty_and_truncated_input_is_error() {
    assert!(decode(&Vec::new()).is_err());
    let buf = PicSpec::new(X68, 15, 4, 4).build(&[G5_RED; 16]);
    // ヘッダの途中で切れている
    assert!(decode(&buf[..5].to_vec()).is_err());
    // ピクセルデータの途中で切れている
    assert!(decode(&buf[..buf.len() - 1].to_vec()).is_err());
}

#[test]
fn header_comment_shift_jis() {
    let mut spec = PicSpec::new(X68, 15, 1, 1);
    // 「温玉奉行」の Shift_JIS
    spec.comment = b"\x89\xb7\x8b\xca\x95\xf2\x8d\x73";
    let buf = spec.build(&[0]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.header.comment, "温玉奉行");
}

#[test]
fn header_e5_prefix_rescue() {
    let buf = PicSpec::new(X68, 15, 1, 1).build(&[G5_RED]);
    let mut prefixed = vec![0xe5];
    prefixed.extend_from_slice(&buf);
    let pic = decode(&prefixed).unwrap();
    assert_eq!(pic.pixel, vec![G5_RED]);
}

/////////////////////////////////////////////////////////////////////////////
// ピクセルデコード

#[test]
fn decode_x68_15bit_pixels_and_rgb() {
    let pixels = vec![G5_BLACK, G5_WHITE, G5_RED, G5_GREEN, G5_BLUE, G5_WHITE];
    let buf = PicSpec::new(X68, 15, 3, 2).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, pixels);
    assert_eq!(
        pic.to_rgb8(),
        vec![
            0, 0, 0, // black
            255, 255, 255, // white
            255, 0, 0, // red
            0, 255, 0, // green
            0, 0, 255, // blue
            255, 255, 255,
        ]
    );
}

#[test]
fn decode_run_length_fill() {
    // 先頭の 0 の区画と、同色の長い区画
    let mut pixels = vec![0u32; 10];
    pixels.extend([G5_RED; 20]);
    pixels.extend([0u32; 2]);
    let buf = PicSpec::new(X68, 15, 32, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, pixels);
}

#[test]
fn decode_color_cache_hit() {
    // A B A の 3 色目をカラーキャッシュ参照で書く。
    // put は head の prev に入るので、A は index 1、B は index 2 に入る。
    let (a, b) = (G5_RED, G5_BLUE);
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, 3).unwrap();
        w.write_var::<u16>(16, 1).unwrap();
        for c in [a, b] {
            write_wyle(&mut w, 1);
            write_color(&mut w, 15, c);
            w.write_bit(false).unwrap();
        }
        write_wyle(&mut w, 1);
        w.write_bit(true).unwrap(); // キャッシュ参照
        w.write_var::<u8>(7, 1).unwrap(); // A の index
        w.write_bit(false).unwrap();
        write_wyle(&mut w, 1);
        w.byte_align().unwrap();
    }
    let pic = decode(&out).unwrap();
    assert_eq!(pic.pixel, vec![a, b, a]);
}

#[test]
fn decode_chain_diagonal() {
    // 4x3、A が右下へ連鎖する
    //   A B B B
    //   B A B B
    //   B B A B
    let (a, b) = (G5_RED, G5_BLUE);
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, 4).unwrap();
        w.write_var::<u16>(16, 3).unwrap();
        // i=0: A、連鎖 dx=+1, +1
        write_wyle(&mut w, 1);
        write_color(&mut w, 15, a);
        w.write_bit(true).unwrap();
        w.write_var::<u8>(2, 0b11).unwrap(); // dx=+1
        w.write_var::<u8>(2, 0b11).unwrap(); // dx=+1
        w.write_var::<u8>(3, 0).unwrap(); // 連鎖終わり
        // i=1: B
        write_wyle(&mut w, 1);
        write_color(&mut w, 15, b);
        w.write_bit(false).unwrap();
        // i=6: B（連鎖点 i=5 で色が切り替わる）
        write_wyle(&mut w, 5);
        write_color(&mut w, 15, b);
        w.write_bit(false).unwrap();
        // i=11: B
        write_wyle(&mut w, 5);
        write_color(&mut w, 15, b);
        w.write_bit(false).unwrap();
        write_wyle(&mut w, 1);
        w.byte_align().unwrap();
    }
    let pic = decode(&out).unwrap();
    assert_eq!(pic.pixel, vec![a, b, b, b, b, a, b, b, b, b, a, b]);
}

#[test]
fn decode_chain_out_of_bounds_is_skipped() {
    // 2x3、左端から dx=-1 で範囲外へ出て、dx=+1 で戻る連鎖。
    // 範囲外の点は書かれず、反対側に回り込んでもいけない。
    //   A B
    //   B B
    //   A B
    let (a, b) = (G5_RED, G5_BLUE);
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, 2).unwrap();
        w.write_var::<u16>(16, 3).unwrap();
        write_wyle(&mut w, 1);
        write_color(&mut w, 15, a);
        w.write_bit(true).unwrap();
        w.write_var::<u8>(2, 0b01).unwrap(); // dx=-1（範囲外）
        w.write_var::<u8>(2, 0b11).unwrap(); // dx=+1（x=0, y=2）
        w.write_var::<u8>(3, 0).unwrap();
        // i=1: B
        write_wyle(&mut w, 1);
        write_color(&mut w, 15, b);
        w.write_bit(false).unwrap();
        // i=5: B
        write_wyle(&mut w, 4);
        write_color(&mut w, 15, b);
        w.write_bit(false).unwrap();
        write_wyle(&mut w, 1);
        w.byte_align().unwrap();
    }
    let pic = decode(&out).unwrap();
    assert_eq!(pic.pixel, vec![a, b, b, b, a, b]);
}

#[test]
fn decode_length_overshoot_does_not_panic() {
    // 2x1 で最終区画が 1 ピクセル分長い（壊れたデータ）
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, 2).unwrap();
        w.write_var::<u16>(16, 1).unwrap();
        write_wyle(&mut w, 1);
        write_color(&mut w, 15, G5_RED);
        w.write_bit(false).unwrap();
        write_wyle(&mut w, 3); // 本来は 2
        w.byte_align().unwrap();
    }
    let pic = decode(&out).unwrap();
    assert_eq!(pic.pixel, vec![G5_RED, G5_RED]);
}

/////////////////////////////////////////////////////////////////////////////
// 機種・色形式

#[test]
fn decode_x68_4bit_palette() {
    let mut pal = vec![0u32; 16];
    pal[1] = (G5_WHITE << 1) | 1; // パレットは g5r5b5i1 の 16bit
    pal[2] = (G5_RED << 1) | 1;
    let mut spec = PicSpec::new(X68, 4, 3, 1);
    spec.palette = Some((pal, 16));
    let buf = spec.build(&[0, 1, 2]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, vec![0, 1, 2]);
    assert_eq!(pic.palette.len(), 16);
    // 輝度ビット i=1 は全チャネルに効くので、赤でも G/B が 4 になる
    assert_eq!(pic.to_rgb8(), vec![0, 0, 0, 255, 255, 255, 255, 4, 4]);
}

#[test]
fn decode_x68_8bit_palette() {
    let mut pal = vec![0u32; 256];
    pal[255] = (G5_BLUE << 1) | 1;
    let mut spec = PicSpec::new(X68, 8, 2, 1);
    spec.palette = Some((pal, 16));
    let buf = spec.build(&[255, 0]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.palette.len(), 256);
    assert_eq!(pic.to_rgb8(), vec![4, 4, 255, 0, 0, 0]);
}

#[test]
fn decode_x68_16bit_pixels() {
    // 輝度ビット込みの生の色コードがそのまま返ること
    let pixels = vec![0x0000, 0xffff, 0x07c1, 0x8001];
    let buf = PicSpec::new(X68, 16, 4, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, pixels);
}

#[test]
fn rgb_x68_16bit_intensity_bit() {
    // r=0,i=1 / r=31,i=0 / r=31,i=1
    let pixels = vec![
        0b00000_00000_00000_1,
        0b00000_11111_00000_0,
        0b00000_11111_00000_1,
    ];
    let buf = PicSpec::new(X68, 16, 3, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![4, 4, 4, 251, 0, 0, 255, 4, 4]);
}

#[test]
fn rgb_expansion_matches_python_rounding() {
    // g5 の r=3 は round(3/31*255)=25（ビット複製では 24）
    let buf = PicSpec::new(X68, 15, 1, 1).build(&[0b00000_00011_00000]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![25, 0, 0]);
}

#[test]
fn decode_pc88_12bit_rgb() {
    // g4r4b4
    let pixels = vec![0x000, 0xfff, 0x0f0, 0xf00, 0x00f];
    let buf = PicSpec::new(PC88, 12, 5, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(
        pic.to_rgb8(),
        vec![
            0, 0, 0, //
            255, 255, 255, //
            255, 0, 0, //
            0, 255, 0, //
            0, 0, 255,
        ]
    );
}

#[test]
fn decode_pc88_16bit_rgb() {
    // g6r5b5
    let pixels = vec![
        0b111111_00000_00000,
        0b000000_11111_00000,
        0b000000_00000_11111,
    ];
    let buf = PicSpec::new(PC88, 16, 3, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![0, 255, 0, 255, 0, 0, 0, 0, 255]);
}

#[test]
fn decode_pc88_8bit_pixels() {
    let pixels = vec![0, 0b111_000_00, 0b000_111_00, 0b000_000_11, 255];
    let buf = PicSpec::new(PC88, 8, 5, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, pixels);
}

#[test]
fn rgb_pc88_8bit() {
    let pixels = vec![0b000_001_00, 0b001_000_00, 0b000_000_01, 0xff];
    let buf = PicSpec::new(PC88, 8, 4, 1).build(&pixels);
    let pic = decode(&buf).unwrap();
    assert_eq!(
        pic.to_rgb8(),
        vec![36, 0, 0, 0, 36, 0, 0, 0, 85, 255, 255, 255]
    );
}

#[test]
fn decode_pc88_mode2() {
    // 8x4 のヘッダで、中身は 8x8 の 256色画像を 16bit 列に詰めたもの
    let mut spec = PicSpec::new(PC88, 16, 8, 4);
    spec.mode = 2;
    // 下位バイトが上の行、上位バイトが次の行（リトルエンディアン詰め）
    let packed: Vec<u32> = (0..32).map(|i| (2 * i) | ((2 * i + 1) << 8)).collect();
    let buf = spec.build(&packed);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.header.height, 8);
    assert_eq!(pic.pixel.len(), 64);
    // バイト列をそのまま 8 幅で読み直すので 0..64 が並ぶ
    assert_eq!(pic.pixel, (0..64).collect::<Vec<u32>>());
}

#[test]
fn decode_fmt_15bit_rgb() {
    let buf = PicSpec::new(FMT, 15, 1, 1).build(&[G5_RED]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![255, 0, 0]);
}

#[test]
fn decode_mac_15bit_rgb() {
    // r5g5b5（X68 と R/G の位置が逆）
    let buf = PicSpec::new(MAC, 15, 2, 1).build(&[0b11111_00000_00000, 0b00000_11111_00000]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![255, 0, 0, 0, 255, 0]);
}

#[test]
fn decode_gp_24bit_rgb() {
    // g8r8b8
    let mut spec = PicSpec::new(GP, 24, 2, 1);
    spec.gp = Some((-1, -1, 1, 1, None));
    let buf = spec.build(&[0x00_ff_00, 0xff_00_80]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![255, 0, 0, 0, 255, 128]);
}

#[test]
fn decode_gp_indexed_palbits8() {
    let mut pal = vec![0u32; 16];
    pal[1] = 0xff_00_00; // g8r8b8 で緑
    pal[2] = 0x00_ff_00; // 赤
    let mut spec = PicSpec::new(GP, 4, 3, 1);
    spec.gp = Some((-1, -1, 1, 1, Some(8)));
    spec.palette = Some((pal, 24));
    let buf = spec.build(&[0, 1, 2]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.header.palbits, 8);
    assert_eq!(pic.to_rgb8(), vec![0, 0, 0, 0, 255, 0, 255, 0, 0]);
}

#[test]
fn decode_gp_indexed_palbits0() {
    let mut pal = vec![0u32; 16];
    pal[1] = (G5_WHITE << 1) | 1;
    let mut spec = PicSpec::new(GP, 4, 2, 1);
    spec.gp = Some((-1, -1, 1, 1, Some(0)));
    spec.palette = Some((pal, 16));
    let buf = spec.build(&[1, 0]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.pixel, vec![1, 0]);
    assert_eq!(pic.to_rgb8(), vec![255, 255, 255, 0, 0, 0]);
}

#[test]
fn rgb_gp_palette_rounding() {
    let mut pal = vec![0u32; 16];
    pal[1] = 0b111_111_111; // palbits=3 の白
    let mut spec = PicSpec::new(GP, 4, 1, 1);
    spec.gp = Some((-1, -1, 1, 1, Some(3)));
    spec.palette = Some((pal, 9));
    let buf = spec.build(&[1]);
    let pic = decode(&buf).unwrap();
    assert_eq!(pic.to_rgb8(), vec![255, 255, 255]);
}

/////////////////////////////////////////////////////////////////////////////
// 壊れたヘッダ

#[test]
fn unsupported_machine_bpp_is_error() {
    let buf = PicSpec::new(X68, 12, 1, 1).build(&[0]);
    assert!(decode(&buf).is_err());
    let buf = PicSpec::new(MAC, 8, 1, 1).build(&[0]);
    assert!(decode(&buf).is_err());
}

#[test]
fn huge_dimensions_is_error() {
    let mut spec = PicSpec::new(X68, 15, 65535, 65535);
    spec.width = 65535;
    // build はピクセル数が合わないので、ヘッダだけ手で作る
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, spec.width).unwrap();
        w.write_var::<u16>(16, spec.height).unwrap();
        w.byte_align().unwrap();
    }
    out.extend([0u8; 64]);
    assert!(decode(&out).is_err());
}

#[test]
fn zero_dimensions_is_error() {
    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC\x1a\x00\x00").unwrap();
        w.write_var::<u8>(4, 0).unwrap();
        w.write_var::<u8>(4, X68).unwrap();
        w.write_var::<u16>(16, 15).unwrap();
        w.write_var::<u16>(16, 0).unwrap();
        w.write_var::<u16>(16, 0).unwrap();
        write_wyle(&mut w, 1);
        w.byte_align().unwrap();
    }
    assert!(decode(&out).is_err());
}

#[test]
fn gp_palbits_over_8_is_error() {
    let mut spec = PicSpec::new(GP, 4, 1, 1);
    spec.gp = Some((-1, -1, 1, 1, Some(9)));
    spec.palette = Some((vec![0; 16], 27));
    let buf = spec.build(&[0]);
    assert!(decode(&buf).is_err());
}

/////////////////////////////////////////////////////////////////////////////
// wyle 符号

#[test]
fn wyle_read_values() {
    // 手書きエンコードした値を読み戻す
    for n in [1u32, 2, 3, 4, 7, 8, 15, 16, 30, 31, 32, 100, 1000, 65535] {
        let mut out = Vec::new();
        {
            let mut w = BitWriter::endian(&mut out, BigEndian);
            write_wyle(&mut w, n);
            w.byte_align().unwrap();
        }
        let mut r = BitReader::endian(&out[..], BigEndian);
        assert_eq!(r.read_wyle().unwrap(), n, "n={n}");
    }
}

/////////////////////////////////////////////////////////////////////////////
// header() と progress 付きデコード

#[test]
fn header_only_read() {
    let mut spec = PicSpec::new(X68, 15, 4, 3);
    spec.comment = b"hello";
    let buf = spec.build(&[0; 12]);
    let hd = x68pic::header(&buf).unwrap();
    assert_eq!(hd.width, 4);
    assert_eq!(hd.height, 3);
    assert_eq!(hd.bpp, 15);
    assert_eq!(hd.comment, "hello");
    // ピクセルデータが無くてもヘッダは読める
    // ヘッダは PIC + comment + 終端3 + mode/type1 + bpp/width/height 各2 = 18 バイト
    let hd = x68pic::header(&buf[..18]).unwrap();
    assert_eq!(hd.width, 4);
}

#[test]
fn decode_with_progress_calls() {
    use std::ops::ControlFlow;
    let pixels: Vec<u32> = (0..64).map(|i| (i * 499) % 32768).collect();
    let buf = PicSpec::new(X68, 15, 8, 8).build(&pixels);

    let mut calls: Vec<usize> = Vec::new();
    let pic = x68pic::decode_with_progress(&buf, 0, false, |hd, palette, pix, done| {
        assert_eq!(hd.width, 8);
        assert!(palette.is_empty());
        assert_eq!(pix.len(), 64);
        // done まで確定している
        assert_eq!(&pix[..done], &pixels[..done]);
        calls.push(done);
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(pic.pixel, pixels);
    assert_eq!(calls.first(), Some(&0));
    assert_eq!(calls.last(), Some(&64));
    // 単調増加
    assert!(calls.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn decode_with_progress_step() {
    use std::ops::ControlFlow;
    let pixels = vec![G5_RED; 64];
    let buf = PicSpec::new(X68, 15, 8, 8).build(&pixels);
    let mut calls = Vec::new();
    x68pic::decode_with_progress(&buf, 16, false, |_, _, _, done| {
        calls.push(done);
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(calls.first(), Some(&0));
    assert_eq!(calls.last(), Some(&64));
    assert!(calls.len() <= 6, "calls={calls:?}");
}

#[test]
fn decode_with_progress_cancel() {
    use std::ops::ControlFlow;
    let pixels: Vec<u32> = (0..256).map(|i| (i * 499) % 32768).collect();
    let buf = PicSpec::new(X68, 15, 16, 16).build(&pixels);
    let result = x68pic::decode_with_progress(&buf, 0, false, |_, _, _, done| {
        if done >= 32 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert!(matches!(result, Err(x68pic::PICError::Cancelled)));
}

#[test]
fn decode_with_progress_palette_and_rgb() {
    use std::ops::ControlFlow;
    let mut pal = vec![0u32; 16];
    pal[1] = (G5_WHITE << 1) | 1;
    let mut spec = PicSpec::new(X68, 4, 4, 4);
    spec.palette = Some((pal, 16));
    let buf = spec.build(&[1; 16]);
    let mut seen_palette = false;
    let pic = x68pic::decode_with_progress(&buf, 0, false, |hd, palette, pix, done| {
        if done == 16 {
            seen_palette = palette.len() == 16;
            let rgb = x68pic::pixels_to_rgb8(hd, palette, pix);
            assert_eq!(&rgb[..3], &[255, 255, 255]);
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(seen_palette);
    assert_eq!(pic.to_rgb8()[..3], [255, 255, 255]);
}

#[test]
fn decode_partial_truncated() {
    let pixels: Vec<u32> = (0..256).map(|i| (i * 499) % 32768).collect();
    let buf = PicSpec::new(X68, 15, 16, 16).build(&pixels);
    let cut = &buf[..buf.len() / 2];
    // 通常デコードはエラー
    assert!(x68pic::decode(cut).is_err());
    // partial は読めたところまで返し、残りは0
    let pic = x68pic::decode_partial(cut).unwrap();
    assert!(pic.truncated);
    assert_eq!(pic.pixel.len(), 256);
    let read = pic
        .pixel
        .iter()
        .zip(&pixels)
        .take_while(|(a, b)| a == b)
        .count();
    assert!(read > 0 && read < 256, "read={read}");
    assert!(pic.pixel[read..].iter().all(|&c| c == 0));
    // 完全なファイルでは truncated=false
    let pic = x68pic::decode_partial(&buf).unwrap();
    assert!(!pic.truncated);
    assert_eq!(pic.pixel, pixels);
}

#[test]
fn decode_partial_truncated_palette() {
    let mut spec = PicSpec::new(X68, 8, 4, 4);
    spec.palette = Some(((0..256).collect(), 16));
    let buf = spec.build(&[1; 16]);
    // ヘッダ直後で切る（パレットの途中）
    let pic = x68pic::decode_partial(&buf[..40]).unwrap();
    assert!(pic.truncated);
    assert_eq!(pic.palette.len(), 256);
    assert!(pic.pixel.iter().all(|&c| c == 0));
    // ヘッダ自体が読めなければエラー
    assert!(x68pic::decode_partial(&buf[..5]).is_err());
}

#[test]
fn decode_with_progress_partial() {
    use std::ops::ControlFlow;
    let pixels: Vec<u32> = (0..256).map(|i| (i * 499) % 32768).collect();
    let buf = PicSpec::new(X68, 15, 16, 16).build(&pixels);
    let cut = &buf[..buf.len() / 2];
    let mut last_done = 0;
    let pic = x68pic::decode_with_progress(cut, 0, true, |_, _, _, done| {
        last_done = done;
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(pic.truncated);
    assert_eq!(last_done, 256);
}
