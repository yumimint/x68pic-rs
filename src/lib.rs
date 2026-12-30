use std::error::Error;
use std::fmt;
use std::io;

use bitstream_io::{BigEndian, BitRead, BitReader, BitWrite, BitWriter, Endianness};

/////////////////////////////////////////////////////////////////////////////

/// 壊れたヘッダで巨大な配列を確保しないための上限 (8192x8192)
pub const MAX_PIXELS: u32 = 64 * 1024 * 1024;
/// コメントとして読み込む最大バイト数
pub const MAX_COMMENT_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub enum PICError {
    IoError(io::Error),
    Invalid(String),
}

impl fmt::Display for PICError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IoError(e) => write!(f, "IO error: {}", e),
            Self::Invalid(s) => write!(f, "Invalid: {}", s),
        }
    }
}

impl Error for PICError {
    // source()をオーバーライドして、内部のエラーを返すことで
    // エラーチェーンを維持できます。
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            PICError::IoError(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for PICError {
    fn from(err: std::io::Error) -> Self {
        Self::IoError(err)
    }
}

////////////////////////////////////////////////////////////////////////////

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MType {
    X68(u8),
    PC88(u8),
    FMT(u8),
    MAC(u8),
    GP(u8),
}

impl MType {
    pub fn new(mtype: u8, bpp: u16) -> Result<Self, PICError> {
        // 機種ごとに存在する bpp だけを受け付ける
        let valid: &[u16] = match mtype {
            0 => &[4, 8, 15, 16],          // X68000
            1 => &[8, 12, 16],             // PC-88VA
            2 => &[15],                    // FM-TOWNS
            3 => &[15],                    // Mac
            15 => &[4, 8, 12, 15, 16, 24], // GP
            _ => return Err(PICError::Invalid(format!("machine type:{}", mtype))),
        };
        if !valid.contains(&bpp) {
            return Err(PICError::Invalid(format!(
                "bpp{} is unknown on machine type:{}",
                bpp, mtype
            )));
        }
        let bpp = bpp as u8;
        Ok(match mtype {
            0 => Self::X68(bpp),
            1 => Self::PC88(bpp),
            2 => Self::FMT(bpp),
            3 => Self::MAC(bpp),
            _ => Self::GP(bpp),
        })
    }

    pub fn from_header(hd: &Header) -> Result<Self, PICError> {
        Self::new(hd.mtype, hd.bpp)
    }
}

/////////////////////////////////////////////////////////////////////////////

fn read_palette<R: BitReadExt + ?Sized>(
    r: &mut R,
    n: usize,
    bits: u32,
) -> Result<Vec<u32>, io::Error> {
    let mut pal = Vec::with_capacity(n);
    for _ in 0..n {
        pal.push(r.read_var::<u32>(bits)?);
    }
    Ok(pal)
}

#[inline]
fn unravel_index(i: i32, w: u16) -> (i32, i32) {
    (i % (w as i32), i / (w as i32))
}

pub fn decode(buf: &[u8]) -> Result<RawPIC, PICError> {
    // 削除ファイルの痕跡などで先頭に 0xE5 が付いたPICを救済する
    let buf = match buf {
        [0xe5, b'P', b'I', b'C', ..] => &buf[1..],
        _ => buf,
    };
    let mut r = BitReader::endian(buf, BigEndian);

    let mut hd = Header::from_reader(&mut r)?;
    let mtype = MType::from_header(&hd)?;
    let palette = match mtype {
        MType::X68(4) => read_palette(&mut r, 16, 16)?,
        MType::X68(8) => read_palette(&mut r, 256, 16)?,
        // palbits=0 は X68 ネイティブの g5r5b5i1 (16bit)
        MType::GP(4) => read_palette(&mut r, 16, palette_bits(hd.palbits))?,
        MType::GP(8) => read_palette(&mut r, 256, palette_bits(hd.palbits))?,
        _ => Vec::new(),
    };
    let mut pixel = decode_pixel(&mut r, &hd)?;

    // PC-88VAの「一見64K色、実は256色」モード。
    // 16bit列をバイト列として見直し、縦2倍の256色画像にする。
    if mtype == MType::PC88(16) && hd.mode & 2 != 0 {
        if hd.height > u16::MAX / 2 {
            return Err(PICError::Invalid(format!(
                "mode2 height {} is too large",
                hd.height
            )));
        }
        pixel = pixel.iter().flat_map(|c| [c & 0xff, c >> 8]).collect();
        hd.height *= 2;
        hd.bpp = 8;
    }

    Ok(RawPIC {
        header: hd,
        pixel,
        palette,
    })
}

fn palette_bits(palbits: u8) -> u32 {
    if palbits == 0 { 16 } else { palbits as u32 * 3 }
}

fn decode_pixel<R: BitReadExt + ?Sized>(r: &mut R, hd: &Header) -> Result<Vec<u32>, io::Error> {
    let area = hd.width as i32 * hd.height as i32;
    let mut pix = vec![0u32; area as usize];
    let mut flag = vec![false; area as usize];
    let mut cc = ColorCache::<u32>::new();

    let mut i: i32 = -1;
    let mut c = 0u32;

    loop {
        // read length
        let n = r.read_wyle()? as i64 - 1;
        // 壊れたデータで長さが画像を超えても、末尾で止める
        let iend = (i as i64 + n).min(area as i64 - 1) as i32;

        // fill color
        while i < iend {
            i += 1;
            if flag[i as usize] {
                c = pix[i as usize];
                continue;
            }
            pix[i as usize] = c;
        }

        i += 1;
        if i >= area {
            break Ok(pix);
        }

        // read color
        if hd.bpp > 8 {
            c = match r.read_bit()? {
                true => cc.get(r.read_var::<u8>(7)?),
                false => cc.put(r.read_var::<u32>(hd.bpp as u32)?),
            };
        } else {
            c = r.read_var::<u32>(hd.bpp as u32)?
        }
        pix[i as usize] = c;

        // expand chain
        if r.read_bit()? {
            decode_chain(r, i, &mut pix, &mut flag, hd)?;
        }
    }
}

fn decode_chain<R: BitRead + ?Sized>(
    r: &mut R,
    i: i32,
    pix: &mut [u32],
    flag: &mut [bool],
    hd: &Header,
) -> Result<(), io::Error> {
    let c = pix[i as usize];
    let (mut x, mut y) = unravel_index(i, hd.width);
    let mut j = i;
    loop {
        let dx = match r.read_var::<u8>(2)? {
            // 00-?
            0 => match r.read_bit()? {
                false => break, // 00-0
                // 00-1-?
                true => match r.read_bit()? {
                    false => -2, // 00-1-0
                    true => 2,   // 00-1-1
                },
            },
            1 => -1, // 01
            2 => 0,  // 10
            3 => 1,  // 11
            _ => unreachable!(),
        };

        j += dx + hd.width as i32;
        x += dx;
        y += 1;

        // 破損データ対策。範囲外は書かず、反対側にも回り込ませない
        if y >= hd.height as i32 || x < 0 || x >= hd.width as i32 {
            continue;
        }
        flag[j as usize] = true;
        pix[j as usize] = c;
    }
    Ok(())
}

/////////////////////////////////////////////////////////////////////////////

#[derive(Default, Debug)]
pub struct Header {
    pub mtype: u8,
    pub mode: u8,
    pub bpp: u16,
    pub width: u16,
    pub height: u16,
    pub sx: i16,
    pub sy: i16,
    pub aw: u8,
    pub ah: u8,
    pub palbits: u8,
    pub comment: String,
}

impl FromBitStreamExt for Header {
    type Error = PICError;

    fn from_reader<R: BitReadExt + ?Sized>(r: &mut R) -> Result<Self, Self::Error> {
        // b"PIC"
        if r.read_var::<u32>(24)? != 5261635 {
            return Err(PICError::Invalid("Magic".into()));
        }

        let comment = r.read_until(0x1a)?;
        // コメントは Shift_JIS
        let comment = encoding_rs::SHIFT_JIS.decode(&comment).0.into_owned();
        r.read_until(0x00)?; // dummy
        r.read_var::<u8>(8)?; // reserve byte

        let mut hd = Self {
            mode: r.read_var::<u8>(4)?,
            mtype: r.read_var::<u8>(4)?,
            bpp: r.read_var::<u16>(16)?,
            width: r.read_var::<u16>(16)?,
            height: r.read_var::<u16>(16)?,
            comment,
            ..Self::default()
        };

        // 機種×bpp の組み合わせと寸法をここで検証する
        MType::from_header(&hd)?;
        if hd.width == 0 || hd.height == 0 {
            return Err(PICError::Invalid(format!(
                "invalid image size {}x{}",
                hd.width, hd.height
            )));
        }
        if hd.width as u32 * hd.height as u32 > MAX_PIXELS {
            return Err(PICError::Invalid(format!(
                "image size {}x{} exceeds limit of {} pixels",
                hd.width, hd.height, MAX_PIXELS
            )));
        }

        if hd.mtype == 15 {
            hd.sx = r.read_var::<i16>(16)?;
            hd.sy = r.read_var::<i16>(16)?;
            hd.aw = r.read_var::<u8>(8)?;
            hd.ah = r.read_var::<u8>(8)?;
            if hd.bpp <= 8 {
                hd.palbits = r.read_var::<u8>(8)?;
                if hd.palbits > 8 {
                    return Err(PICError::Invalid(format!(
                        "palbits{} is unknown",
                        hd.palbits
                    )));
                }
            }
        }
        Ok(hd)
    }
}

/////////////////////////////////////////////////////////////////////////////
/// 色コードから RGB8 への展開。
// 各チャネルは round(v / max * 255) で 8bit 化する（Python版と同じ）。
fn expand(v: u32, bits: u32) -> u8 {
    let max = (1u32 << bits) - 1;
    ((v * 255 + max / 2) / max) as u8
}

fn to_rgb8_with<F: Fn(u32) -> [u8; 3]>(pix: &[u32], f: F) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    for (dst, &c) in data.as_chunks_mut::<3>().0.iter_mut().zip(pix) {
        dst.copy_from_slice(&f(c));
    }
    data
}

fn index_to_rgb8(pix: &[u32], clut: &[u8]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        let j = c as usize * 3;
        match clut.get(j..j + 3) {
            Some(rgb) => [rgb[0], rgb[1], rgb[2]],
            None => [0, 0, 0],
        }
    })
}

/// X68000, FM-TOWNS, GP 32768
fn g5r5b5_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            expand((c >> 5) & 0x1f, 5),
            expand((c >> 10) & 0x1f, 5),
            expand(c & 0x1f, 5),
        ]
    })
}

/// MAC 32768
fn r5g5b5_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            expand((c >> 10) & 0x1f, 5),
            expand((c >> 5) & 0x1f, 5),
            expand(c & 0x1f, 5),
        ]
    })
}

/// X68000 65536。
/// 輝度ビット i により各チャネルは 5bit値の2倍+i（6bit相当）になる。
fn g5r5b5i1_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        let i = c & 1;
        [
            expand((((c >> 6) & 0x1f) << 1) | i, 6),
            expand((((c >> 11) & 0x1f) << 1) | i, 6),
            expand((((c >> 1) & 0x1f) << 1) | i, 6),
        ]
    })
}

/// PC-88VA 65536
fn g6r5b5_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            expand((c >> 5) & 0x1f, 5),
            expand((c >> 10) & 0x3f, 6),
            expand(c & 0x1f, 5),
        ]
    })
}

/// PC-88VA 256
fn g3r3b2_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            expand((c >> 2) & 0x7, 3),
            expand((c >> 5) & 0x7, 3),
            expand(c & 0x3, 2),
        ]
    })
}

/// PC-88VA 4096, GP 4096
fn g4r4b4_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            expand((c >> 4) & 0xf, 4),
            expand((c >> 8) & 0xf, 4),
            expand(c & 0xf, 4),
        ]
    })
}

/// GP 24bit full color
fn g8r8b8_to_rgb8(pix: &[u32]) -> Vec<u8> {
    to_rgb8_with(pix, |c| {
        [
            ((c >> 8) & 0xff) as u8,
            ((c >> 16) & 0xff) as u8,
            (c & 0xff) as u8,
        ]
    })
}

/// GP index color palette
fn grb_to_rgb8(pix: &[u32], bits: u8) -> Vec<u8> {
    let bits = bits as u32;
    let mask = (1u32 << bits) - 1;
    to_rgb8_with(pix, |c| {
        [
            expand((c >> bits) & mask, bits),
            expand((c >> (bits * 2)) & mask, bits),
            expand(c & mask, bits),
        ]
    })
}

fn apply_pal(hd: &Header, pix: &[u32], pal: &[u32]) -> Vec<u8> {
    let palpix = match hd.palbits {
        0 => g5r5b5i1_to_rgb8(pal),
        _ => grb_to_rgb8(pal, hd.palbits),
    };
    index_to_rgb8(pix, &palpix)
}

fn raw_to_rgb8(hd: &Header, pix: &[u32], pal: &[u32]) -> Vec<u8> {
    // decode() 経由なら組み合わせは検証済み。
    // 手組みの Header で対応外の組み合わせが来たら panic する。
    let mtype = MType::from_header(hd).expect("unsupported machine type / bpp");
    match mtype {
        MType::X68(4) | MType::X68(8) => apply_pal(hd, pix, pal),
        MType::X68(15) => g5r5b5_to_rgb8(pix),
        MType::X68(16) => g5r5b5i1_to_rgb8(pix),

        MType::PC88(8) => g3r3b2_to_rgb8(pix),
        MType::PC88(12) => g4r4b4_to_rgb8(pix),
        MType::PC88(16) => g6r5b5_to_rgb8(pix),

        MType::FMT(15) => g5r5b5_to_rgb8(pix),

        MType::MAC(15) => r5g5b5_to_rgb8(pix),

        MType::GP(4) | MType::GP(8) => apply_pal(hd, pix, pal),
        MType::GP(12) => g4r4b4_to_rgb8(pix),
        MType::GP(15) => g5r5b5_to_rgb8(pix),
        MType::GP(16) => g5r5b5i1_to_rgb8(pix),
        MType::GP(24) => g8r8b8_to_rgb8(pix),

        _ => unreachable!("validated by MType::new"),
    }
}

/////////////////////////////////////////////////////////////////////////////

#[derive(Debug)]
pub struct RawPIC {
    pub header: Header,
    pub pixel: Vec<u32>,
    pub palette: Vec<u32>,
}

impl RawPIC {
    pub fn to_rgb8(&self) -> Vec<u8> {
        raw_to_rgb8(&self.header, &self.pixel, &self.palette)
    }
}

/////////////////////////////////////////////////////////////////////////////

pub trait BitReadExt: BitRead {
    fn read_until(&mut self, sentinel: u8) -> Result<Vec<u8>, io::Error> {
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let value = self.read_var::<u8>(8)?;
            if value == sentinel {
                break Ok(buf);
            }
            buf.push(value);
            if buf.len() > MAX_COMMENT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "comment too long",
                ));
            }
        }
    }

    fn read_wyle(&mut self) -> Result<u32, io::Error> {
        let bits: u32 = self.read_unary::<0>()? + 1;
        let mut value = self.read_var::<u32>(bits)?;
        value += (1 << bits) - 1;
        Ok(value)
    }
}

impl<R: io::Read, E: Endianness> BitReadExt for BitReader<R, E> {}

pub trait FromBitStreamExt {
    /// Error generated during parsing, such as `io::Error`
    type Error;

    /// Parse Self from reader
    fn from_reader<R: BitReadExt + ?Sized>(r: &mut R) -> Result<Self, Self::Error>
    where
        Self: Sized;
}

/////////////////////////////////////////////////////////////////////////////

fn bit_length(n: u32) -> u32 {
    if n == 0 { 0 } else { 32 - n.leading_zeros() }
}

pub trait BitWriteExt: BitWrite {
    fn write_wyle(&mut self, n: u32) -> io::Result<()> {
        let bits = bit_length(n + 1) - 1;
        let lead = (1u32 << bits) - 1;
        self.write_var::<u32>(bits, lead ^ 1)?;
        self.write_var::<u32>(bits, n - lead)?;
        Ok(())
    }
}

impl<W: io::Write, E: Endianness> BitWriteExt for BitWriter<W, E> {}

/////////////////////////////////////////////////////////////////////////////

#[derive(Debug)]
struct ColorCache<T: Default + PartialEq + Copy> {
    color: [T; 128],
    next: [u8; 128],
    prev: [u8; 128],
    head: u8,
}

impl<T: Default + PartialEq + Copy> ColorCache<T> {
    pub fn new() -> Self {
        let mut cc = Self {
            color: [T::default(); 128],
            next: [0u8; 128],
            prev: [0u8; 128],
            head: 0,
        };
        for i in 0..128 {
            let i = i as u8;
            cc.next[i as usize] = i.wrapping_sub(1) & 127;
            cc.prev[i as usize] = i.wrapping_add(1) & 127;
        }
        cc
    }

    pub fn put(&mut self, color: T) -> T {
        let prev = self.prev[self.head as usize];
        self.head = prev;
        self.color[prev as usize] = color;
        color
    }

    pub fn get(&mut self, i: u8) -> T {
        let i = i as usize;
        self.move_to_head(i);
        self.color[i]
    }

    #[allow(dead_code)] // エンコード実装で使う
    pub fn check(&mut self, color: T) -> Option<u8> {
        for (i, c) in self.color.iter().enumerate() {
            if *c == color {
                self.move_to_head(i);
                return Some(i as u8);
            }
        }
        self.put(color);
        None
    }

    fn move_to_head(&mut self, i: usize) {
        if self.head != i as u8 {
            let j = self.head as usize;
            let x = self.prev[i] as usize;
            self.next[x] = self.next[i];
            let x = self.next[i] as usize;
            self.prev[x] = self.prev[i];
            self.next[i] = j as u8;
            self.prev[i] = self.prev[j];
            let x = self.prev[j] as usize;
            self.next[x] = i as u8;
            self.prev[j] = i as u8;
            self.head = i as u8;
        }
    }
}

/////////////////////////////////////////////////////////////////////////////

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_cache_works() {
        let mut cc = ColorCache::new();
        let mut hit = 0;
        let mut x: u16 = 0;
        for _i in 0..1000 {
            x = x.wrapping_mul(13).wrapping_add(5);
            if let Some(_x) = cc.check(x >> 8) {
                hit += 1;
            }
        }
        assert_eq!(cc.get(42), 124);
        assert_eq!(cc.get(127), 104);
        assert_eq!(hit, 455);
    }

    #[test]
    fn wyle_code_works() {
        let bytes: &[u8] = &[0b1110_1111];
        let mut r = BitReader::endian(bytes, BigEndian);
        assert_eq!(r.read_wyle().unwrap(), 30);
        assert!(r.read_bit().is_err()); // no more bits to read
    }

    #[test]
    fn wyle_write_read_roundtrip() {
        for n in [1u32, 2, 3, 4, 7, 8, 15, 16, 30, 31, 32, 100, 1000, 65535] {
            let mut out = Vec::new();
            {
                let mut w = BitWriter::endian(&mut out, BigEndian);
                w.write_wyle(n).unwrap();
                w.byte_align().unwrap();
            }
            let mut r = BitReader::endian(&out[..], BigEndian);
            assert_eq!(r.read_wyle().unwrap(), n, "n={n}");
        }
    }
}
