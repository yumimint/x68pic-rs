use std::error::Error;
use std::fmt;
use std::io;

/////////////////////////////////////////////////////////////////////////////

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

#[repr(u8)]
#[derive(Debug)]
pub enum MType {
    X68(u8),
    PC88(u8),
    FMT(u8),
    MAC(u8),
    GP(u8) = 15,
}

impl MType {
    pub fn new(mtype: u8, bpp: u16) -> Result<Self, PICError> {
        let bpp = match bpp {
            4 => bpp as u8,
            8 => bpp as u8,
            12 => bpp as u8,
            15 => bpp as u8,
            16 => bpp as u8,
            24 => bpp as u8,
            _ => return Err(PICError::Invalid(format!("bpp{}", bpp))),
        };
        match mtype {
            0 => Ok(Self::X68(bpp)),
            1 => Ok(Self::PC88(bpp)),
            2 => Ok(Self::FMT(bpp)),
            3 => Ok(Self::MAC(bpp)),
            15 => Ok(Self::GP(bpp)),
            _ => Err(PICError::Invalid(format!("machine type:{}", mtype))),
        }
    }

    pub fn from_header(hd: &Header) -> Result<Self, PICError> {
        Self::new(hd.mtype, hd.bpp)
    }
}

/////////////////////////////////////////////////////////////////////////////

#[derive(Debug)]
enum Pix {
    P8(Vec<u8>),
    P16(Vec<u16>),
    P32(Vec<u32>),
}

/////////////////////////////////////////////////////////////////////////////

fn read_palette<T, R>(r: &mut R, n: usize, bits: u8) -> Result<Vec<T>, io::Error>
where
    T: bitstream_io::Integer,
    R: BitReadExt + ?Sized,
{
    let mut pal: Vec<T> = Vec::new();
    for _i in 0..n {
        pal.push(r.read_var::<T>(bits as u32)?);
    }
    Ok(pal)
}

#[inline]
fn unravel_index(i: i32, w: u16) -> (i32, i32) {
    (i % (w as i32), i / (w as i32))
}

pub fn decode(buf: &Vec<u8>) -> Result<RawPIC, PICError> {
    use bitstream_io::BigEndian;
    use std::io::Cursor;

    let mut r = BitReader::endian(Cursor::new(&buf), BigEndian);

    let hd = Header::from_reader(&mut r)?;
    let mtype = MType::from_header(&hd)?;
    let rawpal = match mtype {
        MType::X68(4) => read_palette(&mut r, 16, 16)?,
        MType::X68(8) => read_palette(&mut r, 256, 16)?,
        MType::GP(4) => read_palette(&mut r, 16, hd.palbits * 3)?,
        MType::GP(8) => read_palette(&mut r, 256, hd.palbits * 3)?,
        _ => Vec::new(),
    };
    let rawpix = decode_pixel(&mut r, &hd)?;
    Ok(RawPIC {
        header: hd,
        pixel: rawpix,
        palette: rawpal,
    })
}

fn decode_pixel<T, R>(r: &mut R, hd: &Header) -> Result<Vec<T>, io::Error>
where
    T: Default + Copy + PartialEq + std::fmt::Debug + bitstream_io::Integer,
    R: BitReadExt + ?Sized,
{
    let area = hd.width as i32 * hd.height as i32;
    let mut pix = vec![T::default(); area as usize];
    let mut flag = vec![false; area as usize];
    let mut cc = ColorCache::<T>::new();

    let mut i: i32 = -1;
    let mut c = T::default();

    loop {
        // read length
        let n: i32 = r.read_wyle()? as i32 - 1;
        let mut iend = i + n;
        if iend > area {
            iend = area;
        }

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
                false => cc.put(r.read_var::<T>(hd.bpp as u32)?),
            };
        } else {
            c = r.read_var::<T>(hd.bpp as u32)?
        }
        pix[i as usize] = c;

        // expand chain
        if r.read_bit()? {
            decode_chain(r, i, &mut pix, &mut flag, &hd)?;
        }
    }
}

fn decode_chain<T, R>(
    r: &mut R,
    i: i32,
    pix: &mut Vec<T>,
    flag: &mut Vec<bool>,
    hd: &Header,
) -> Result<(), io::Error>
where
    T: Default + PartialEq + Copy + std::fmt::Debug,
    R: BitRead + ?Sized,
{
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

        if y >= hd.height as i32 || x < 0 || x >= hd.width as i32 {
            dbg!((x, y, c, hd.width, hd.height));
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
    // pub comment: Vec<u8>,
}

impl FromBitStreamExt for Header {
    type Error = PICError;

    fn from_reader<R: BitReadExt + ?Sized>(r: &mut R) -> Result<Self, Self::Error> {
        // b"PIC"
        if r.read_var::<u32>(24)? != 5261635 {
            return Err(PICError::Invalid("Magic".into()));
        }

        let comment = r.read_until(0x1a)?;
        let comment: String = String::from_utf8_lossy(&comment).into_owned();
        r.read_until(0x00)?; // dummy
        r.read_var::<u8>(8)?; // reserve byte

        let mut hd = Self {
            mode: r.read_var::<u8>(4)?,
            mtype: r.read_var::<u8>(4)?,
            bpp: r.read_var::<u16>(16)?,
            width: r.read_var::<u16>(16)?,
            height: r.read_var::<u16>(16)?,
            comment: comment,
            ..Self::default()
        };

        if hd.mtype == 15 {
            hd.sx = r.read_var::<i16>(16)?;
            hd.sy = r.read_var::<i16>(16)?;
            hd.aw = r.read_var::<u8>(8)?;
            hd.ah = r.read_var::<u8>(8)?;
            if hd.bpp <= 8 {
                hd.palbits = r.read_var::<u8>(8)?;
            }
        }
        Ok(hd)
    }
}

/////////////////////////////////////////////////////////////////////////////

///
///
///
fn index_to_rgb8<T>(pix: &Vec<T>, clut: &Vec<u8>) -> Vec<u8>
where
    T: Copy + Into<u32>,
{
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let j = Into::<u32>::into(*c) as usize * 3;
        data[i + 0] = clut[j + 0];
        data[i + 1] = clut[j + 1];
        data[i + 2] = clut[j + 2];
        i += 3;
    }
    data
}

/// X68000, FM-TOWNS, GP 32768
///
///
fn g5r5b5_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0b11111_00000_00000) >> 10) as u8;
        let r = ((*c & 0b00000_11111_00000) >> 5) as u8;
        let b = ((*c & 0b00000_00000_11111) >> 0) as u8;
        data[i + 0] = (r << 3) | (r >> 2);
        data[i + 1] = (g << 3) | (g >> 2);
        data[i + 2] = (b << 3) | (b >> 2);
        i += 3;
    }
    data
}

/// MAC 32768
///
///
fn r5g5b5_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let r = ((*c & 0b11111_00000_00000) >> 10) as u8;
        let g = ((*c & 0b00000_11111_00000) >> 5) as u8;
        let b = ((*c & 0b00000_00000_11111) >> 0) as u8;
        data[i + 0] = (r << 3) | (r >> 2);
        data[i + 1] = (g << 3) | (g >> 2);
        data[i + 2] = (b << 3) | (b >> 2);
        i += 3;
    }
    data
}

/// X68000 65536
///
///
fn g5r5b5i1_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0b11111_00000_00000_0) >> 11) as u8;
        let r = ((*c & 0b00000_11111_00000_0) >> 6) as u8;
        let b = ((*c & 0b00000_00000_11111_0) >> 1) as u8;
        let mut m = (*c & 1) as u8;
        m |= (m << 2) | (m << 1);
        data[i + 0] = (r << 3) | ((r >> 2) & m);
        data[i + 1] = (g << 3) | ((g >> 2) & m);
        data[i + 2] = (b << 3) | ((b >> 2) & m);
        i += 3;
    }
    data
}

/// PC-88VA 65536
///
///
fn g6r5b5_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0b111111_00000_00000) >> 10) as u8;
        let r = ((*c & 0b000000_11111_00000) >> 5) as u8;
        let b = ((*c & 0b000000_00000_11111) >> 0) as u8;
        data[i + 1] = (g << 2) | (g >> 4);
        data[i + 0] = (r << 3) | (r >> 2);
        data[i + 2] = (b << 3) | (b >> 2);
        i += 3;
    }
    data
}

/// PC-88VA 256
///
///
fn g3r3b2_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0b111_000_00) >> 5) as u8;
        let r = ((*c & 0b000_111_00) >> 2) as u8;
        let b = ((*c & 0b000_000_11) >> 0) as u8;
        data[i + 0] = (r << 5) | (r << 3) | (r >> 1);
        data[i + 1] = (g << 5) | (g << 3) | (g >> 1);
        data[i + 2] = (b << 6) | (b << 4) | (b << 2) | b;
        i += 3;
    }
    data
}

/// PC-88VA 4096
///
///
fn g4r4b4_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0b1111_0000_0000) >> 8) as u8;
        let r = ((*c & 0b0000_1111_0000) >> 4) as u8;
        let b = ((*c & 0b0000_0000_1111) >> 0) as u8;
        data[i + 0] = (r << 4) | r;
        data[i + 1] = (g << 4) | g;
        data[i + 2] = (b << 4) | b;
        i += 3;
    }
    data
}

/// GP 24bit full color
///
///
fn g8r8b8_to_rgb8(pix: &Vec<u32>) -> Vec<u8> {
    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;
    for c in pix.iter() {
        let g = ((*c & 0xff_00_00) >> 16) as u8;
        let r = ((*c & 0x00_ff_00) >> 8) as u8;
        let b = ((*c & 0x00_00_ff) >> 0) as u8;
        data[i + 0] = r;
        data[i + 1] = g;
        data[i + 2] = b;
        i += 3;
    }
    data
}

/// GP index color palette
///
///
fn grb_to_rgb8(pix: &Vec<u32>, bits: u8) -> Vec<u8> {
    let full = (1 << bits) as u32 - 1;
    let u = 255.0f32 / full as f32;

    let shift_g = bits * 2;
    let shift_r = bits * 1;
    let shift_b = bits * 0;
    let mask_g = full << shift_g;
    let mask_r = full << shift_r;
    let mask_b = full << shift_b;

    let mut data = vec![0u8; pix.len() * 3];
    let mut i = 0;

    for c in pix.iter() {
        let g = ((*c & mask_g) >> shift_g) as u8;
        let r = ((*c & mask_r) >> shift_r) as u8;
        let b = ((*c & mask_b) >> shift_b) as u8;
        data[i + 0] = (r as f32 * u) as u8;
        data[i + 1] = (g as f32 * u) as u8;
        data[i + 2] = (b as f32 * u) as u8;
        i += 3;
    }
    data
}

///
///
///
fn apply_pal(hd: &Header, rawpix: &Vec<u32>, rawpal: &Vec<u32>) -> Vec<u8> {
    let palpix = match hd.palbits {
        0 => g5r5b5i1_to_rgb8(&rawpal),
        _ => grb_to_rgb8(&rawpal, hd.palbits),
    };
    index_to_rgb8(&rawpix, &palpix)
}

///
///
///
fn raw_to_rgb8(hd: &Header, pix: &Vec<u32>, pal: &Vec<u32>) -> Vec<u8> {
    let mtype = MType::from_header(&hd).unwrap();
    match mtype {
        MType::X68(4) => apply_pal(&hd, pix, &pal),
        MType::X68(8) => apply_pal(&hd, &pix, &pal),
        MType::X68(15) => g5r5b5_to_rgb8(&pix),
        MType::X68(16) => g5r5b5i1_to_rgb8(&pix),

        MType::PC88(8) => g3r3b2_to_rgb8(&pix),
        MType::PC88(12) => g4r4b4_to_rgb8(&pix),
        MType::PC88(16) => g6r5b5_to_rgb8(&pix),

        MType::FMT(15) => g5r5b5_to_rgb8(&pix),

        MType::MAC(15) => r5g5b5_to_rgb8(&pix),

        MType::GP(4) => apply_pal(&hd, &pix, &pal),
        MType::GP(8) => apply_pal(&hd, &pix, &pal),
        MType::GP(12) => g4r4b4_to_rgb8(&pix),
        MType::GP(15) => g5r5b5_to_rgb8(&pix),
        MType::GP(16) => g5r5b5i1_to_rgb8(&pix),
        MType::GP(24) => g8r8b8_to_rgb8(&pix),

        _ => panic!(),
    }
}

/////////////////////////////////////////////////////////////////////////////

///
///
///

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

use bitstream_io::BitRead;
pub trait BitReadExt: BitRead {
    fn read_until(&mut self, sentinel: u8) -> Result<Vec<u8>, io::Error> {
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let value = self.read_var::<u8>(8)?;
            match value {
                value if value == sentinel => break Ok(buf),
                _ => buf.push(value),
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

use std::io::Read;
use bitstream_io::Endianness;
use bitstream_io::BitReader;
impl<R: Read, E: Endianness> BitReadExt for BitReader<R, E> {}

pub trait FromBitStreamExt {
    /// Error generated during parsing, such as `io::Error`
    type Error;

    /// Parse Self from reader
    fn from_reader<R: BitReadExt + ?Sized>(r: &mut R) -> Result<Self, Self::Error>
    where
        Self: Sized;
}

/////////////////////////////////////////////////////////////////////////////
use bitstream_io::BitWrite;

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
            cc.next[i as usize] = (i.wrapping_sub(1) & 127) as u8;
            cc.prev[i as usize] = (i.wrapping_add(1) & 127) as u8;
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
        dbg!(cc.get(42));
        dbg!(cc.get(127));
        dbg!(hit);
        assert_eq!(cc.get(42), 124);
        assert_eq!(cc.get(127), 104);
        assert_eq!(hit, 455);
    }

    use bitstream_io::BigEndian;
    use bitstream_io::BitReader;

    #[test]
    fn wyle_code_works() {
        let bytes: &[u8] = &[0b1110_1111];
        let mut r = BitReader::endian(bytes, BigEndian);
        assert_eq!(r.read_wyle().unwrap(), 30);
        assert!(r.read_bit().is_err());  // no more bits to read
    }

}
