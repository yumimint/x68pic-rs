//! PIC関連ユーティリティ。
//!
//! コメント領域に埋め込まれるPIC拡張ヘッダの解析と、それを踏まえた
//! アスペクト比（ドット比・表示比率）の判定を提供する。
//!
//! 拡張ヘッダの仕様は以下を参照した。
//! <http://retropc.net/x68000/software/graphics/pic/picheader.htm>
//!
//! ファイル先頭が `PIC/MM/` で始まる場合（ヘッダの comment としては
//! `/MM/...`）に拡張ヘッダとみなす。フラグは `/` 区切りで順不同、
//! `:` の後ろは自由コメントになる。

use crate::Header;

/// 約分済みの分数。アスペクト比の表現に使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fraction {
    pub numerator: u32,
    pub denominator: u32,
}

impl Fraction {
    pub fn new(numerator: u32, denominator: u32) -> Self {
        assert!(denominator > 0);
        let g = gcd(numerator, denominator);
        Self {
            numerator: numerator / g,
            denominator: denominator / g,
        }
    }

    pub fn as_f64(&self) -> f64 {
        self.numerator as f64 / self.denominator as f64
    }

    fn mul(self, other: Fraction) -> Fraction {
        // 値が小さいので u64 で十分
        let n = self.numerator as u64 * other.numerator as u64;
        let d = self.denominator as u64 * other.denominator as u64;
        let g = gcd(n as u32, d as u32) as u64;
        // gcd が u32 に収まらないケースはアスペクト比では起きない
        Fraction {
            numerator: (n / g) as u32,
            denominator: (d / g) as u32,
        }
    }

    fn div(self, other: Fraction) -> Fraction {
        self.mul(Fraction {
            numerator: other.denominator,
            denominator: other.numerator,
        })
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// PIC拡張ヘッダの解析結果。無いフラグはデフォルト値になる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionHeader {
    /// XY: セーブされた矩形の左上座標。無い時は (0, 0)
    pub x: u32,
    pub y: u32,
    /// MK: 縦横2倍拡大
    pub mk: bool,
    /// MY: 縦2倍拡大
    pub my: bool,
    /// MHY: 縦方向補正拡大 (512/424倍)
    pub mhy: bool,
    /// MS: MSXの表示スクリーンモード。無い時は '8'
    pub msx_screen_mode: char,
    /// XS: X68000の画面モード。'N'=512x512, 'S'=768x512（正方形モード）
    pub x68_screen: char,
    /// XF: 解像度。'H'=31kHz, 'L'=15kHz
    pub x68_freq: char,
    /// AU: 著者名
    pub author: Option<String>,
    /// ':' の後ろの自由コメント
    pub comment: String,
    /// 未知のフラグ（将来の拡張用）。そのまま保持する
    pub unknown_flags: Vec<String>,
}

impl Default for ExtensionHeader {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            mk: false,
            my: false,
            mhy: false,
            msx_screen_mode: '8',
            x68_screen: 'N',
            x68_freq: 'H',
            author: None,
            comment: String::new(),
            unknown_flags: Vec::new(),
        }
    }
}

impl ExtensionHeader {
    /// 768x512モード（ドットがほぼ正方形）かどうか。
    pub fn is_square_mode(&self) -> bool {
        self.x68_screen == 'S'
    }
}

/// 既知フラグの形をしているか（AU著者名の続きとの判別用）。
fn looks_like_flag(flag: &str) -> bool {
    matches!(flag, "MK" | "MY" | "MHY")
        || (flag.starts_with("XY")
            && flag.len() == 10
            && flag[2..].chars().all(|c| c.is_ascii_digit()))
        || (flag.len() == 3
            && (flag.starts_with("MS")
                || flag.starts_with("XS")
                || flag.starts_with("XF")
                || flag.starts_with("AU")))
}

/// PICヘッダの comment から拡張ヘッダを解析する。
///
/// 拡張ヘッダでなければ `None` を返す。`PIC/MM/...` の形でも
/// comment そのままの `/MM/...` の形でも受け付ける。
pub fn parse_extension_header(comment: &str) -> Option<ExtensionHeader> {
    let text = comment.strip_prefix("PIC").unwrap_or(comment);
    let rest = text.strip_prefix("/MM/")?;

    // ':' の後ろは自由コメント。ただし AU の著者名に ':' は入らない前提
    let (flags_part, free_comment) = match rest.split_once(':') {
        Some((flags, comment)) => (flags, comment),
        None => (rest, ""),
    };

    let mut ext = ExtensionHeader {
        comment: free_comment.to_string(),
        ..ExtensionHeader::default()
    };
    for flag in flags_part.split('/') {
        if flag.is_empty() {
            continue;
        }
        if flag.starts_with("XY")
            && flag.len() == 10
            && flag[2..].chars().all(|c| c.is_ascii_digit())
        {
            ext.x = flag[2..6].parse().unwrap();
            ext.y = flag[6..10].parse().unwrap();
        } else if flag == "MK" {
            ext.mk = true;
        } else if flag == "MY" {
            ext.my = true;
        } else if flag == "MHY" {
            ext.mhy = true;
        } else if flag.starts_with("MS") && flag.len() == 3 {
            ext.msx_screen_mode = flag.chars().nth(2).unwrap();
        } else if flag.starts_with("XS") && flag.len() == 3 && matches!(&flag[2..], "N" | "S") {
            ext.x68_screen = flag.chars().nth(2).unwrap();
        } else if flag.starts_with("XF") && flag.len() == 3 && matches!(&flag[2..], "H" | "L") {
            ext.x68_freq = flag.chars().nth(2).unwrap();
        } else if let Some(author) = flag.strip_prefix("AU") {
            ext.author = Some(author.to_string());
        } else if let Some(author) = ext.author.as_mut().filter(|_| !looks_like_flag(flag)) {
            // 著者名に日付の "/" などが入っている場合の続き
            author.push('/');
            author.push_str(flag);
        } else {
            ext.unknown_flags.push(flag.to_string());
        }
    }
    Some(ext)
}

/// X68000のドット比（横/縦）。拡張ヘッダ仕様書の実測推定値。
/// 512x512モード: 31kHzで1.44、15kHzで1.28
/// 768x512モード: 31kHzで0.96。15kHzは512モードと同じ比率で縮むと仮定した推定
fn x68_dot_aspect(screen: char, freq: char) -> Fraction {
    match (screen, freq) {
        ('N', 'H') => Fraction::new(144, 100),
        ('N', 'L') => Fraction::new(128, 100),
        ('S', 'H') => Fraction::new(96, 100),
        // ('S', 'L')
        _ => Fraction::new(96, 100).mul(Fraction::new(128, 144)),
    }
}

/// 1ドットの縦横比（横/縦）を返す。1なら正方形ドット。
///
/// 判定材料は優先順に、GP（統一拡張PIC）の mode と aw/ah、
/// PIC拡張ヘッダ（XS/XF/MS/MK/MY/MHY）、機種タイプと解像度からの推定。
pub fn pixel_aspect(header: &Header) -> Fraction {
    let ext = parse_extension_header(&header.comment);

    // MSX由来のフラグがある場合
    if let Some(ext) = &ext
        && (ext.mk || ext.my || ext.mhy)
    {
        // スクリーンモード7は512x256、8は256x256。4:3画面に表示される
        let mut aspect = match ext.msx_screen_mode {
            '7' => Fraction::new(2, 3),
            '8' => Fraction::new(4, 3),
            _ => Fraction::new(1, 1),
        };
        if ext.my {
            aspect = aspect.div(Fraction::new(2, 1));
        }
        if ext.mhy {
            aspect = aspect.mul(Fraction::new(424, 512));
        }
        return aspect;
    }

    // GP（統一拡張PIC）は mode でドット比が決まる (APICG.r のソースより):
    // mode 0 = 1:1 (正方ドット)、mode 1 = X68K、mode 15 = 汎用で
    // aw/ah の比率ワードが意味を持つ (APICG 自身は比率ワード未使用)
    if header.mtype == 15 {
        return match header.mode {
            0 => Fraction::new(1, 1),
            1 => x68_dot_aspect('N', 'H'),
            _ if header.aw > 0 && header.ah > 0 => {
                Fraction::new(header.aw as u32, header.ah as u32)
            }
            _ => Fraction::new(1, 1),
        };
    }

    match header.mtype {
        0 => {
            // X68000
            let (screen, freq) = match &ext {
                Some(ext) => (ext.x68_screen, ext.x68_freq),
                None => {
                    // 拡張ヘッダが無い場合の推定:
                    // 16色は768x512モード強制、横512超も768x512モードのはず
                    let screen = if header.bpp == 4 || header.width > 512 {
                        'S'
                    } else {
                        'N'
                    };
                    (screen, 'H')
                }
            };
            x68_dot_aspect(screen, freq)
        }
        1 => {
            // PC-88VA: 640x400を4:3画面に表示する想定
            if (header.width, header.height) == (640, 400) {
                Fraction::new(5, 6)
            } else {
                Fraction::new(1, 1)
            }
        }
        // FM TOWNS / Mac / GP(aw,ah無し) は正方形ドットとみなす
        _ => Fraction::new(1, 1),
    }
}

/// 画像全体の表示アスペクト比（横/縦）を返す。
pub fn display_aspect(header: &Header) -> Fraction {
    Fraction::new(header.width as u32, header.height as u32).mul(pixel_aspect(header))
}

/// ドットが（ほぼ）正方形かどうか。
///
/// 768x512モードのドット比0.96は「ほぼ正方形」として true になる。
pub fn is_square_pixel(header: &Header) -> bool {
    (pixel_aspect(header).as_f64() - 1.0).abs() <= 0.05
}
