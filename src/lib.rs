//! Sharp X68000 の PIC 画像フォーマットのデコーダ／エンコーダ。
//!
//! X68000、PC-88VA、FM-TOWNS、Mac、汎用 GP の全機種に対応します。
//!
//! ```rust
//! // RGB8 画像を X68000 15bit PIC にエンコードして読み戻す
//! let rgb = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
//! let bytes = x68pic::encode_rgb8(2, 2, &rgb, 0, 15, "test").unwrap();
//! let pic = x68pic::decode(&bytes).unwrap();
//! assert_eq!(pic.header.width, 2);
//! assert_eq!(pic.header.comment, "test");
//! assert_eq!(pic.to_rgb8(), rgb);
//! ```

pub mod ut;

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
    /// progress コールバックが ControlFlow::Break を返して中断した
    Cancelled,
}

impl fmt::Display for PICError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IoError(e) => write!(f, "IO error: {}", e),
            Self::Invalid(s) => write!(f, "Invalid: {}", s),
            Self::Cancelled => write!(f, "Cancelled"),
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
    partial: bool,
) -> Result<(Vec<u32>, bool), PICError> {
    let mut pal = vec![0u32; n];
    for entry in pal.iter_mut() {
        match r.read_var::<u32>(bits) {
            Ok(v) => *entry = v,
            Err(e) if partial && e.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok((pal, true));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok((pal, false))
}

#[inline]
fn unravel_index(i: i32, w: u16) -> (i32, i32) {
    (i % (w as i32), i / (w as i32))
}

/// PIC ファイルのヘッダだけを読み出す。
///
/// PC-88VA mode2 でもヘッダ記載のまま（bpp16・縦は半分）返す。
/// `decode` の結果では縦2倍・bpp8 に正規化される点に注意。
pub fn header(buf: &[u8]) -> Result<Header, PICError> {
    let buf = strip_e5_prefix(buf);
    let mut r = BitReader::endian(buf, BigEndian);
    Header::from_reader(&mut r)
}

fn strip_e5_prefix(buf: &[u8]) -> &[u8] {
    // 削除ファイルの痕跡などで先頭に 0xE5 が付いたPICを救済する
    match buf {
        [0xe5, b'P', b'I', b'C', ..] => &buf[1..],
        _ => buf,
    }
}

pub fn decode(buf: &[u8]) -> Result<RawPIC, PICError> {
    decode_inner(buf, 0, false, None)
}

/// 途中で切れている PIC でも、読めたところまでデコードして返す。
///
/// 読めなかった残りは 0 で埋まり、`RawPIC::truncated` が true になる。
/// ヘッダ自体が読めない場合はエラー。
pub fn decode_partial(buf: &[u8]) -> Result<RawPIC, PICError> {
    decode_inner(buf, 0, true, None)
}

/// 進捗コールバック付きでデコードする。ビューアの逐次表示用。
///
/// コールバックには `(header, palette, pixels, done)` が渡る。
/// `pixels` は画像全体の色コード列で、`done` ピクセル目まで確定している
/// （連鎖点により、それより先が既に書かれている場合もある）。
/// 呼び出し間隔は `progress_step` ピクセルごと（0 なら横幅ごと）。
/// 最初に `done=0`、最後に `done=width*height` でも呼ばれる。
///
/// コールバックが `ControlFlow::Break(())` を返すと中断し、
/// `Err(PICError::Cancelled)` を返す。
///
/// `partial` が true なら、途中で切れていても読めたところまで返す
/// （`decode_partial` 参照）。
///
/// PC-88VA mode2 では、コールバック時点の header/pixels は
/// 詰め直し前（bpp16・縦は半分）のものになる。最終結果は `decode` と同じ。
pub fn decode_with_progress<F>(
    buf: &[u8],
    progress_step: usize,
    partial: bool,
    mut progress: F,
) -> Result<RawPIC, PICError>
where
    F: FnMut(&Header, &[u32], &[u32], usize) -> std::ops::ControlFlow<()>,
{
    decode_inner(buf, progress_step, partial, Some(&mut progress))
}

type ProgressFn<'a> = dyn FnMut(&Header, &[u32], &[u32], usize) -> std::ops::ControlFlow<()> + 'a;

fn decode_inner(
    buf: &[u8],
    progress_step: usize,
    partial: bool,
    progress: Option<&mut ProgressFn<'_>>,
) -> Result<RawPIC, PICError> {
    let buf = strip_e5_prefix(buf);
    let mut r = BitReader::endian(buf, BigEndian);

    let mut hd = Header::from_reader(&mut r)?;
    let mtype = MType::from_header(&hd)?;
    let (palette, palette_truncated) = match mtype {
        MType::X68(4) => read_palette(&mut r, 16, 16, partial)?,
        MType::X68(8) => read_palette(&mut r, 256, 16, partial)?,
        // palbits=0 は X68 ネイティブの g5r5b5i1 (16bit)
        MType::GP(4) => read_palette(&mut r, 16, palette_bits(hd.palbits), partial)?,
        MType::GP(8) => read_palette(&mut r, 256, palette_bits(hd.palbits), partial)?,
        _ => (Vec::new(), false),
    };
    let (mut pixel, pixel_truncated) = if palette_truncated {
        // パレットの途中で切れたらピクセルは読めない
        (vec![0u32; hd.width as usize * hd.height as usize], true)
    } else {
        decode_pixel(&mut r, &hd, &palette, progress_step, partial, progress)?
    };
    let truncated = palette_truncated || pixel_truncated;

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
        truncated,
    })
}

fn palette_bits(palbits: u8) -> u32 {
    if palbits == 0 { 16 } else { palbits as u32 * 3 }
}

fn decode_pixel<R: BitReadExt + ?Sized>(
    r: &mut R,
    hd: &Header,
    palette: &[u32],
    progress_step: usize,
    partial: bool,
    mut progress: Option<&mut ProgressFn<'_>>,
) -> Result<(Vec<u32>, bool), PICError> {
    let area = hd.width as i32 * hd.height as i32;
    let mut pix = vec![0u32; area as usize];
    let mut flag = vec![false; area as usize];
    let mut cc = ColorCache::<u32>::new();

    let step = if progress_step == 0 {
        hd.width as usize
    } else {
        progress_step
    };
    let mut next_progress = step;
    let mut last_progress = 0usize;
    if let Some(callback) = progress.as_deref_mut()
        && callback(hd, palette, &pix, 0).is_break()
    {
        return Err(PICError::Cancelled);
    }

    let mut i: i32 = -1;
    let mut c = 0u32;
    let mut truncated = false;

    // partial 時は EOF で打ち切って読めたところまで返す
    macro_rules! try_read {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) if partial && e.kind() == io::ErrorKind::UnexpectedEof => {
                    truncated = true;
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        };
    }

    loop {
        // read length
        let n = try_read!(r.read_wyle()) as i64 - 1;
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
            break;
        }

        // read color
        if hd.bpp > 8 {
            c = match try_read!(r.read_bit()) {
                true => cc.get(try_read!(r.read_var::<u8>(7))),
                false => cc.put(try_read!(r.read_var::<u32>(hd.bpp as u32))),
            };
        } else {
            c = try_read!(r.read_var::<u32>(hd.bpp as u32));
        }
        pix[i as usize] = c;

        // expand chain
        if try_read!(r.read_bit()) {
            try_read!(decode_chain(r, i, &mut pix, &mut flag, hd));
        }

        if let Some(callback) = progress.as_deref_mut() {
            let done = i as usize + 1;
            if done >= next_progress {
                last_progress = done;
                if callback(hd, palette, &pix, done).is_break() {
                    return Err(PICError::Cancelled);
                }
                while next_progress <= done {
                    next_progress += step;
                }
            }
        }
    }

    if last_progress < area as usize
        && let Some(callback) = progress.as_deref_mut()
        && callback(hd, palette, &pix, area as usize).is_break()
    {
        return Err(PICError::Cancelled);
    }
    Ok((pix, truncated))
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
    /// コメントの生バイト列。Shift_JIS として読めないバイトを含む
    /// コメント（拡張ヘッダの作者名にゴミが入っている等）も、
    /// 再エンコードでそのまま書き戻せるよう保持する。
    pub comment_raw: Vec<u8>,
}

impl FromBitStreamExt for Header {
    type Error = PICError;

    fn from_reader<R: BitReadExt + ?Sized>(r: &mut R) -> Result<Self, Self::Error> {
        // b"PIC"
        if r.read_var::<u32>(24)? != 5261635 {
            return Err(PICError::Invalid("Magic".into()));
        }

        let comment_raw = r.read_until(0x1a)?;
        // コメントは Shift_JIS
        let comment = encoding_rs::SHIFT_JIS.decode(&comment_raw).0.into_owned();
        r.read_until(0x00)?; // dummy
        r.read_var::<u8>(8)?; // reserve byte

        let mut hd = Self {
            mode: r.read_var::<u8>(4)?,
            mtype: r.read_var::<u8>(4)?,
            bpp: r.read_var::<u16>(16)?,
            width: r.read_var::<u16>(16)?,
            height: r.read_var::<u16>(16)?,
            comment,
            comment_raw,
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
    /// partial デコードで途中で切れていた場合に true
    pub truncated: bool,
}

impl RawPIC {
    pub fn to_rgb8(&self) -> Vec<u8> {
        raw_to_rgb8(&self.header, &self.pixel, &self.palette)
    }
}

/// 色コード列を RGB8 に変換する。progress コールバックでの途中表示用。
pub fn pixels_to_rgb8(header: &Header, palette: &[u32], pixels: &[u32]) -> Vec<u8> {
    raw_to_rgb8(header, pixels, palette)
}

/////////////////////////////////////////////////////////////////////////////
/// RawPIC を PIC ファイルのバイト列にエンコードする。
///
/// `decode` の逆変換。PC-88VA mode2（bpp8・mode の bit1）で縦が偶数の場合は
/// 16bit 列に詰め直して書く。コメントは Shift_JIS で書かれる。
pub fn encode(pic: &RawPIC) -> Result<Vec<u8>, PICError> {
    let hd = &pic.header;
    let mtype = MType::from_header(hd)?;
    if hd.mode > 15 {
        return Err(PICError::Invalid(format!("mode{} is unknown", hd.mode)));
    }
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
    if pic.pixel.len() != hd.width as usize * hd.height as usize {
        return Err(PICError::Invalid(format!(
            "pixel count {} does not match {}x{}",
            pic.pixel.len(),
            hd.width,
            hd.height
        )));
    }

    // PC-88VA mode2 は 2 行分を 16bit に詰める
    let mode2 = mtype == MType::PC88(8) && hd.mode & 2 != 0;
    let (bpp, height, pixels): (u16, u16, Vec<u32>) = if mode2 {
        if hd.height % 2 != 0 {
            return Err(PICError::Invalid(
                "PC-88VA mode2 height must be even".into(),
            ));
        }
        if pic.pixel.iter().any(|&c| c >= 256) {
            return Err(PICError::Invalid("pixel value out of range".into()));
        }
        let packed = pic
            .pixel
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| pair[0] | (pair[1] << 8))
            .collect();
        (16, hd.height / 2, packed)
    } else {
        (hd.bpp, hd.height, pic.pixel.clone())
    };

    // パレットの検証
    let palette_bits = match mtype {
        MType::X68(4) | MType::X68(8) => Some(16),
        MType::GP(4) | MType::GP(8) => {
            if hd.palbits > 8 {
                return Err(PICError::Invalid(format!(
                    "palbits{} is unknown",
                    hd.palbits
                )));
            }
            Some(palette_bits(hd.palbits))
        }
        _ => None,
    };
    match palette_bits {
        Some(bits) => {
            let expected = 1usize << bpp;
            if pic.palette.len() != expected {
                return Err(PICError::Invalid(format!(
                    "palette length {} does not match {}",
                    pic.palette.len(),
                    expected
                )));
            }
            if pic.palette.iter().any(|&c| c >= (1u32 << bits)) {
                return Err(PICError::Invalid("palette entry out of range".into()));
            }
        }
        None => {
            if !pic.palette.is_empty() {
                return Err(PICError::Invalid(
                    "palette is not needed for direct color".into(),
                ));
            }
        }
    }
    if pixels.iter().any(|&c| c >= (1u32 << bpp)) {
        return Err(PICError::Invalid("pixel value out of range".into()));
    }

    // コメントは Shift_JIS。生バイト列が comment と対応していれば
    // そのまま書き戻し（読めないバイトも保持）、そうでなければ
    // comment を変換する。変換できない文字や終端バイトはエラー。
    let comment: std::borrow::Cow<[u8]> =
        if encoding_rs::SHIFT_JIS.decode(&hd.comment_raw).0 == hd.comment {
            std::borrow::Cow::Borrowed(&hd.comment_raw)
        } else {
            let (encoded, _, had_errors) = encoding_rs::SHIFT_JIS.encode(&hd.comment);
            if had_errors {
                return Err(PICError::Invalid(
                    "comment cannot be encoded in Shift_JIS".into(),
                ));
            }
            encoded
        };
    if comment.contains(&0x1a) || comment.contains(&0x00) {
        return Err(PICError::Invalid(
            "comment must not contain 0x1a or 0x00".into(),
        ));
    }
    if comment.len() > MAX_COMMENT_BYTES {
        return Err(PICError::Invalid("comment too long".into()));
    }

    let mut out = Vec::new();
    {
        let mut w = BitWriter::endian(&mut out, BigEndian);
        w.write_bytes(b"PIC")?;
        w.write_bytes(&comment)?;
        w.write_bytes(&[0x1a, 0x00, 0x00])?; // 終端, dummy, 予約
        w.write_var::<u8>(4, hd.mode)?;
        w.write_var::<u8>(4, hd.mtype)?;
        w.write_var::<u16>(16, bpp)?;
        w.write_var::<u16>(16, hd.width)?;
        w.write_var::<u16>(16, height)?;
        if hd.mtype == 15 {
            w.write_var::<i16>(16, hd.sx)?;
            w.write_var::<i16>(16, hd.sy)?;
            w.write_var::<u8>(8, hd.aw)?;
            w.write_var::<u8>(8, hd.ah)?;
            if bpp <= 8 {
                w.write_var::<u8>(8, hd.palbits)?;
            }
        }
        if let Some(bits) = palette_bits {
            for &entry in &pic.palette {
                w.write_var::<u32>(bits, entry)?;
            }
        }
        encode_pixel(&mut w, &pixels, hd.width as usize, height as usize, bpp)?;
        w.byte_align()?;
    }
    Ok(out)
}

/// RGB8 画像を PIC にエンコードする（ディザリングなし）。
///
/// インデックスカラー（X68/GP 4/8bit）はメディアンカットで減色する。
/// GP の sx/sy は -1、aw/ah は 1、palbits は 5 になる。
pub fn encode_rgb8(
    width: u16,
    height: u16,
    rgb: &[u8],
    mtype: u8,
    bpp: u16,
    comment: &str,
) -> Result<Vec<u8>, PICError> {
    encode_rgb8_dither(width, height, rgb, mtype, bpp, comment, Dither::None)
}

/// ディザリングの方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dither {
    #[default]
    None,
    Bayer,
    FloydSteinberg,
}

/// RGB8 画像を指定方式のディザリングで PIC にエンコードする。
///
/// ダイレクトカラーはチャネルごとに、インデックスカラーは
/// メディアンカットで作ったパレットに対してディザリングする。
/// GP インデックスカラーの palbits は 5 になる。
pub fn encode_rgb8_dither(
    width: u16,
    height: u16,
    rgb: &[u8],
    mtype: u8,
    bpp: u16,
    comment: &str,
    dither: Dither,
) -> Result<Vec<u8>, PICError> {
    let kind = MType::new(mtype, bpp)?;
    if rgb.len() != width as usize * height as usize * 3 {
        return Err(PICError::Invalid(format!(
            "rgb length {} does not match {}x{}x3",
            rgb.len(),
            width,
            height
        )));
    }
    let (w, h) = (width as usize, height as usize);

    let (pixel, palette, palbits) = match kind {
        MType::X68(4) | MType::X68(8) | MType::GP(4) | MType::GP(8) => {
            let colors = 1usize << bpp;
            let palette_rgb = median_cut_palette(rgb, colors);
            // パレットを色コード化し、実際に表示される色で割り当てる
            let (palette, shown): (Vec<u32>, Vec<[u8; 3]>) = palette_rgb
                .iter()
                .map(|&[r, g, b]| {
                    let code = match kind {
                        MType::GP(_) => rgb8_to_code(MType::GP(15), r, g, b).unwrap(),
                        _ => rgb8_to_code(MType::X68(16), r, g, b).unwrap(),
                    };
                    let shown = match kind {
                        MType::GP(_) => g5r5b5_to_rgb8(&[code]),
                        _ => g5r5b5i1_to_rgb8(&[code]),
                    };
                    (code, [shown[0], shown[1], shown[2]])
                })
                .unzip();
            let pixel = assign_palette(rgb, w, h, &shown, dither);
            let palbits = if matches!(kind, MType::GP(_)) { 5 } else { 0 };
            (pixel, palette, palbits)
        }
        _ => {
            let bits = channel_bits(kind);
            let dithered;
            let src: &[u8] = if dither == Dither::None || bits == [8, 8, 8] {
                rgb
            } else {
                dithered = dither_direct(rgb, w, h, bits, dither);
                &dithered
            };
            let pixel: Vec<u32> = src
                .as_chunks::<3>()
                .0
                .iter()
                .map(|px| rgb8_to_code(kind, px[0], px[1], px[2]))
                .collect::<Result<_, _>>()?;
            (pixel, Vec::new(), 0)
        }
    };

    let pic = RawPIC {
        header: Header {
            mtype,
            mode: 0,
            bpp,
            width,
            height,
            sx: -1,
            sy: -1,
            aw: 1,
            ah: 1,
            palbits,
            comment: comment.to_string(),
            ..Header::default()
        },
        pixel,
        palette,
        truncated: false,
    };
    encode(&pic)
}

/// ダイレクトカラー形式の RGB 各チャネルのビット数
fn channel_bits(kind: MType) -> [u32; 3] {
    match kind {
        MType::X68(15) | MType::FMT(15) | MType::MAC(15) | MType::GP(15) => [5, 5, 5],
        // 輝度ビット込みで実効 6bit
        MType::X68(16) | MType::GP(16) => [6, 6, 6],
        MType::PC88(8) => [3, 3, 2],
        MType::PC88(12) | MType::GP(12) => [4, 4, 4],
        MType::PC88(16) => [5, 6, 5],
        MType::GP(24) => [8, 8, 8],
        _ => [8, 8, 8],
    }
}

const BAYER4: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

fn bayer_threshold(x: usize, y: usize) -> f32 {
    (BAYER4[y % 4][x % 4] as f32 + 0.5) / 16.0
}

/// ダイレクトカラー用にチャネルごとに量子化＋ディザリングし、
/// 量子化後のレベルを 8bit に展開して返す
fn dither_direct(
    rgb: &[u8],
    width: usize,
    height: usize,
    bits: [u32; 3],
    dither: Dither,
) -> Vec<u8> {
    let mut out = vec![0u8; rgb.len()];
    for ch in 0..3 {
        let max = ((1u32 << bits[ch]) - 1) as f32;
        let step = 255.0 / max;
        match dither {
            Dither::Bayer => {
                for y in 0..height {
                    for x in 0..width {
                        let i = (y * width + x) * 3 + ch;
                        let level = (rgb[i] as f32 / 255.0 * max + bayer_threshold(x, y)).floor();
                        let level = level.clamp(0.0, max) as u32;
                        out[i] = expand(level, bits[ch]);
                    }
                }
            }
            Dither::FloydSteinberg => {
                let mut buf: Vec<f32> = (0..width * height)
                    .map(|p| rgb[p * 3 + ch] as f32)
                    .collect();
                for y in 0..height {
                    for x in 0..width {
                        let p = y * width + x;
                        let old = buf[p];
                        let new = (old / step).round_ties_even().clamp(0.0, max) * step;
                        out[p * 3 + ch] = new.round_ties_even().clamp(0.0, 255.0) as u8;
                        let error = old - new;
                        if error == 0.0 {
                            continue;
                        }
                        if x + 1 < width {
                            buf[p + 1] += error * 7.0 / 16.0;
                        }
                        if y + 1 < height {
                            if x > 0 {
                                buf[p + width - 1] += error * 3.0 / 16.0;
                            }
                            buf[p + width] += error * 5.0 / 16.0;
                            if x + 1 < width {
                                buf[p + width + 1] += error / 16.0;
                            }
                        }
                    }
                }
            }
            Dither::None => unreachable!(),
        }
    }
    out
}

/////////////////////////////////////////////////////////////////////////////
// メディアンカットによるパレット生成と割り当て
fn median_cut_palette(rgb: &[u8], colors: usize) -> Vec<[u8; 3]> {
    // ユニーク色と出現数
    let mut counts: std::collections::HashMap<[u8; 3], u32> = std::collections::HashMap::new();
    for px in rgb.as_chunks::<3>().0 {
        *counts.entry(*px).or_default() += 1;
    }
    let mut unique: Vec<([u8; 3], u32)> = counts.into_iter().collect();
    // 決定的な順序にする（出現数の多い順、同数は色順）
    unique.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    if unique.len() <= colors {
        let mut palette: Vec<[u8; 3]> = unique.into_iter().map(|(c, _)| c).collect();
        palette.resize(colors, [0, 0, 0]);
        return palette;
    }

    struct ColorBox {
        items: Vec<([u8; 3], u32)>,
    }
    impl ColorBox {
        fn population(&self) -> u64 {
            self.items.iter().map(|(_, n)| *n as u64).sum()
        }
        fn range(&self) -> (usize, u8) {
            let mut best = (0, 0u8);
            for ch in 0..3 {
                let min = self.items.iter().map(|(c, _)| c[ch]).min().unwrap();
                let max = self.items.iter().map(|(c, _)| c[ch]).max().unwrap();
                if max - min > best.1 {
                    best = (ch, max - min);
                }
            }
            best
        }
        fn average(&self) -> [u8; 3] {
            let total = self.population();
            let mut sum = [0u64; 3];
            for (c, n) in &self.items {
                for ch in 0..3 {
                    sum[ch] += c[ch] as u64 * *n as u64;
                }
            }
            [
                ((sum[0] + total / 2) / total) as u8,
                ((sum[1] + total / 2) / total) as u8,
                ((sum[2] + total / 2) / total) as u8,
            ]
        }
    }

    let mut boxes = vec![ColorBox { items: unique }];
    while boxes.len() < colors {
        // レンジ×人口が最大の箱を割る
        let Some((index, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.items.len() > 1 && b.range().1 > 0)
            .max_by_key(|(_, b)| b.range().1 as u64 * b.population())
        else {
            break;
        };
        let mut color_box = boxes.remove(index);
        let (ch, _) = color_box.range();
        color_box
            .items
            .sort_by(|a, b| a.0[ch].cmp(&b.0[ch]).then(a.0.cmp(&b.0)));
        // 人口の中央で割る
        let half = color_box.population() / 2;
        let mut acc = 0u64;
        let mut split = 1;
        for (i, (_, n)) in color_box.items.iter().enumerate() {
            acc += *n as u64;
            if acc >= half {
                split = (i + 1).clamp(1, color_box.items.len() - 1);
                break;
            }
        }
        let rest = color_box.items.split_off(split);
        boxes.push(color_box);
        boxes.push(ColorBox { items: rest });
    }

    // 人口の多い順に並べる
    boxes.sort_by_key(|b| std::cmp::Reverse(b.population()));
    let mut palette: Vec<[u8; 3]> = boxes.iter().map(|b| b.average()).collect();
    palette.resize(colors, [0, 0, 0]);
    palette
}

fn nearest_palette(palette: &[[u8; 3]], r: f32, g: f32, b: f32) -> u32 {
    let mut best = 0u32;
    let mut best_distance = f32::MAX;
    for (i, c) in palette.iter().enumerate() {
        let dr = r - c[0] as f32;
        let dg = g - c[1] as f32;
        let db = b - c[2] as f32;
        let distance = dr * dr + dg * dg + db * db;
        if distance < best_distance {
            best_distance = distance;
            best = i as u32;
        }
    }
    best
}

fn assign_palette(
    rgb: &[u8],
    width: usize,
    height: usize,
    palette: &[[u8; 3]],
    dither: Dither,
) -> Vec<u32> {
    match dither {
        Dither::None => {
            let mut cache: std::collections::HashMap<[u8; 3], u32> =
                std::collections::HashMap::new();
            rgb.as_chunks::<3>()
                .0
                .iter()
                .map(|px| {
                    *cache.entry(*px).or_insert_with(|| {
                        nearest_palette(palette, px[0] as f32, px[1] as f32, px[2] as f32)
                    })
                })
                .collect()
        }
        Dither::Bayer => {
            // Python版と同じく、量子化ステップ分だけしきい値で揺らす
            let colors = palette.len() as f32;
            let step = 255.0 / (colors.cbrt().round() - 1.0).max(1.0);
            let mut pixel = Vec::with_capacity(width * height);
            for y in 0..height {
                for x in 0..width {
                    let px = &rgb[(y * width + x) * 3..][..3];
                    let offset = (bayer_threshold(x, y) - 0.5) * step;
                    pixel.push(nearest_palette(
                        palette,
                        px[0] as f32 + offset,
                        px[1] as f32 + offset,
                        px[2] as f32 + offset,
                    ));
                }
            }
            pixel
        }
        Dither::FloydSteinberg => {
            let mut buf: Vec<[f32; 3]> = rgb
                .as_chunks::<3>()
                .0
                .iter()
                .map(|px| [px[0] as f32, px[1] as f32, px[2] as f32])
                .collect();
            let mut pixel = Vec::with_capacity(width * height);
            for y in 0..height {
                for x in 0..width {
                    let p = y * width + x;
                    let old = buf[p];
                    let index = nearest_palette(
                        palette,
                        old[0].clamp(0.0, 255.0),
                        old[1].clamp(0.0, 255.0),
                        old[2].clamp(0.0, 255.0),
                    );
                    pixel.push(index);
                    let chosen = palette[index as usize];
                    let error = [
                        old[0] - chosen[0] as f32,
                        old[1] - chosen[1] as f32,
                        old[2] - chosen[2] as f32,
                    ];
                    let diffuse = |buf: &mut Vec<[f32; 3]>, q: usize, factor: f32| {
                        for ch in 0..3 {
                            buf[q][ch] += error[ch] * factor;
                        }
                    };
                    if x + 1 < width {
                        diffuse(&mut buf, p + 1, 7.0 / 16.0);
                    }
                    if y + 1 < height {
                        if x > 0 {
                            diffuse(&mut buf, p + width - 1, 3.0 / 16.0);
                        }
                        diffuse(&mut buf, p + width, 5.0 / 16.0);
                        if x + 1 < width {
                            diffuse(&mut buf, p + width + 1, 1.0 / 16.0);
                        }
                    }
                }
            }
            pixel
        }
    }
}

/// 8bit チャネルを bits ビットに丸める
fn shrink(v: u8, bits: u32) -> u32 {
    let max = (1u32 << bits) - 1;
    (v as u32 * max + 127) / 255
}

fn rgb8_to_code(kind: MType, r: u8, g: u8, b: u8) -> Result<u32, PICError> {
    Ok(match kind {
        MType::X68(15) | MType::FMT(15) | MType::GP(15) => {
            (shrink(g, 5) << 10) | (shrink(r, 5) << 5) | shrink(b, 5)
        }
        MType::MAC(15) => (shrink(r, 5) << 10) | (shrink(g, 5) << 5) | shrink(b, 5),
        MType::X68(16) | MType::GP(16) => {
            // 各チャネル 6bit値 (v<<1)|i に最も近くなるよう v と共通の i を選ぶ
            let target = [shrink(r, 6), shrink(g, 6), shrink(b, 6)];
            let weights = [0.299f32, 0.587, 0.114];
            let mut best: Option<(f32, u32, [u32; 3])> = None;
            for i in 0..=1u32 {
                let mut fields = [0u32; 3];
                let mut error = 0f32;
                for ch in 0..3 {
                    // round((target - i) / 2)（偶数丸め）を 0..=31 に収める
                    let d = target[ch] as i32 - i as i32;
                    let v = if d % 2 != 0 && (d / 2) % 2 != 0 {
                        d / 2 + 1
                    } else {
                        d / 2
                    };
                    let v = v.clamp(0, 31) as u32;
                    fields[ch] = v;
                    let d = (2 * v + i) as f32 - target[ch] as f32;
                    error += weights[ch] * d * d;
                }
                if best.is_none_or(|(e, _, _)| error < e) {
                    best = Some((error, i, fields));
                }
            }
            let (_, i, [rv, gv, bv]) = best.unwrap();
            (gv << 11) | (rv << 6) | (bv << 1) | i
        }
        MType::PC88(8) => (shrink(g, 3) << 5) | (shrink(r, 3) << 2) | shrink(b, 2),
        MType::PC88(12) | MType::GP(12) => (shrink(g, 4) << 8) | (shrink(r, 4) << 4) | shrink(b, 4),
        MType::PC88(16) => (shrink(g, 6) << 10) | (shrink(r, 5) << 5) | shrink(b, 5),
        MType::GP(24) => ((g as u32) << 16) | ((r as u32) << 8) | b as u32,
        _ => {
            return Err(PICError::Invalid(
                "indexed color is not supported by encode_rgb8".into(),
            ));
        }
    })
}

fn encode_pixel<W: BitWriteExt + ?Sized>(
    w: &mut W,
    pixels: &[u32],
    width: usize,
    height: usize,
    bpp: u16,
) -> io::Result<()> {
    // 変化点にフラグを立てる
    let mut flag = vec![false; pixels.len()];
    let mut changes = Vec::new();
    let mut c = 0u32;
    for (i, &pc) in pixels.iter().enumerate() {
        if pc != c {
            c = pc;
            flag[i] = true;
            changes.push(i);
        }
    }

    let mut cc = ColorCache::<u32>::new();
    let mut last: i32 = -1;
    for i in changes {
        if !flag[i] {
            continue; // 連鎖で処理済み
        }
        w.write_wyle((i as i32 - last) as u32)?;
        last = i as i32;
        write_color(w, &mut cc, bpp, pixels[i])?;
        encode_chain(w, pixels, width, height, &mut flag, i)?;
    }
    w.write_wyle((pixels.len() as i32 - last) as u32)?;
    Ok(())
}

fn write_color<W: BitWrite + ?Sized>(
    w: &mut W,
    cc: &mut ColorCache<u32>,
    bpp: u16,
    color: u32,
) -> io::Result<()> {
    if bpp > 8 {
        match cc.check(color) {
            Some(index) => {
                w.write_bit(true)?;
                w.write_var::<u8>(7, index)?;
            }
            None => {
                w.write_bit(false)?;
                w.write_var::<u32>(bpp as u32, color)?;
            }
        }
    } else {
        w.write_var::<u32>(bpp as u32, color)?;
    }
    Ok(())
}

fn encode_chain<W: BitWrite + ?Sized>(
    w: &mut W,
    pixels: &[u32],
    width: usize,
    height: usize,
    flag: &mut [bool],
    i: usize,
) -> io::Result<()> {
    let c = pixels[i];
    let (start_y, start_x) = (i / width, i % width);
    let mut chain: Vec<i32> = Vec::new();

    let (mut x, mut y) = (start_x as i32, start_y + 1);
    while y < height {
        let base = y * width;
        let mut found = None;
        for dx in [0, -1, 1, -2, 2] {
            let ix = x + dx;
            if ix >= 0
                && (ix as usize) < width
                && flag[base + ix as usize]
                && pixels[base + ix as usize] == c
            {
                found = Some(dx);
                x = ix;
                y += 1;
                break;
            }
        }
        match found {
            Some(dx) => chain.push(dx),
            None => break,
        }
        // 連鎖が512(の倍数)ラインを超えないための制限
        if y % 512 == 0 {
            break;
        }
    }

    if chain.is_empty() {
        w.write_bit(false)?; // 連鎖ナシ
        return Ok(());
    }
    w.write_bit(true)?; // 連鎖あります

    // dx からコードを参照するリスト (ビット数, コード)
    let chain_code = |dx: i32| match dx {
        0 => (2, 0b10),
        1 => (2, 0b11),
        2 => (4, 0b0011),
        -2 => (4, 0b0010),
        -1 => (2, 0b01),
        _ => unreachable!(),
    };
    let (mut x, mut y) = (start_x as i32, start_y);
    for dx in chain {
        x += dx;
        y += 1;
        flag[y * width + x as usize] = false;
        let (bits, code) = chain_code(dx);
        w.write_var::<u32>(bits, code)?;
    }
    w.write_var::<u32>(3, 0)?; // 00-0 連鎖情報終わり
    Ok(())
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
