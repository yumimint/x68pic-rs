//! 拡張ヘッダ解析とアスペクト比判定のテスト（Python版 x68pic.ut 互換）。

use x68pic::Header;
use x68pic::ut::{Fraction, display_aspect, is_square_pixel, parse_extension_header, pixel_aspect};

fn header(mtype: u8, bpp: u16, width: u16, height: u16, comment: &str) -> Header {
    Header {
        mtype,
        bpp,
        width,
        height,
        comment: comment.to_string(),
        ..Header::default()
    }
}

#[test]
fn parse_extension_header_basic() {
    let ext = parse_extension_header("/MM/XSS/:正方形モード").unwrap();
    assert_eq!(ext.x68_screen, 'S');
    assert!(ext.is_square_mode());
    assert_eq!(ext.comment, "正方形モード");

    // PIC/MM/ の形でも受け付ける
    let ext = parse_extension_header("PIC/MM/XSN/XFL/").unwrap();
    assert_eq!(ext.x68_screen, 'N');
    assert_eq!(ext.x68_freq, 'L');

    // 拡張ヘッダでなければ None
    assert!(parse_extension_header("ただのコメント").is_none());
    assert!(parse_extension_header("").is_none());
}

#[test]
fn parse_extension_header_flags() {
    let ext = parse_extension_header("/MM/XY01230045/MK/MS7/ZZ/AUたかゆき/").unwrap();
    assert_eq!((ext.x, ext.y), (123, 45));
    assert!(ext.mk);
    assert_eq!(ext.msx_screen_mode, '7');
    assert_eq!(ext.author.as_deref(), Some("たかゆき"));
    assert_eq!(ext.unknown_flags, vec!["ZZ".to_string()]);
}

#[test]
fn parse_extension_header_author_with_slash() {
    // 著者名に日付の "/" が入っている実在パターン
    let ext = parse_extension_header("/MM/AU2026/12/30/XSS/").unwrap();
    assert_eq!(ext.author.as_deref(), Some("2026/12/30"));
    assert_eq!(ext.x68_screen, 'S');
}

#[test]
fn pixel_aspect_x68() {
    // 拡張ヘッダなし 512x512 15bit は 512モード31kHz推定で 1.44
    let hd = header(0, 15, 512, 512, "");
    assert_eq!(pixel_aspect(&hd), Fraction::new(144, 100));
    assert!(!is_square_pixel(&hd));

    // XSS は正方形モード 0.96
    let hd = header(0, 15, 512, 512, "/MM/XSS/");
    assert_eq!(pixel_aspect(&hd), Fraction::new(96, 100));
    assert!(is_square_pixel(&hd));

    // XFL は 15kHz で 1.28
    let hd = header(0, 15, 512, 512, "/MM/XSN/XFL/");
    assert_eq!(pixel_aspect(&hd), Fraction::new(128, 100));

    // 拡張ヘッダなしでも 16色や横512超は 768モード推定
    assert_eq!(
        pixel_aspect(&header(0, 4, 512, 512, "")),
        Fraction::new(96, 100)
    );
    assert_eq!(
        pixel_aspect(&header(0, 15, 768, 512, "")),
        Fraction::new(96, 100)
    );
}

#[test]
fn pixel_aspect_gp_and_others() {
    // GP（統一拡張PIC）mode 0 = 1:1。aw/ah は見ない
    let mut hd = header(15, 15, 512, 512, "");
    hd.aw = 4;
    hd.ah = 3;
    assert_eq!(pixel_aspect(&hd), Fraction::new(1, 1));
    // mode 1 = X68K ドット比
    hd.mode = 1;
    assert_eq!(pixel_aspect(&hd), Fraction::new(144, 100));
    // mode 15 = 汎用。aw/ah がドット比
    hd.mode = 15;
    assert_eq!(pixel_aspect(&hd), Fraction::new(4, 3));

    // PC-88VA 640x400 は 5/6、それ以外は正方形
    assert_eq!(
        pixel_aspect(&header(1, 16, 640, 400, "")),
        Fraction::new(5, 6)
    );
    assert_eq!(
        pixel_aspect(&header(1, 16, 512, 512, "")),
        Fraction::new(1, 1)
    );

    // FM-TOWNS / Mac は正方形
    assert_eq!(
        pixel_aspect(&header(2, 15, 320, 240, "")),
        Fraction::new(1, 1)
    );
    assert_eq!(
        pixel_aspect(&header(3, 15, 512, 342, "")),
        Fraction::new(1, 1)
    );
}

#[test]
fn pixel_aspect_msx() {
    // MS8 + MY: 4/3 を縦2倍で割って 2/3
    let hd = header(15, 8, 256, 256, "/MM/MS8/MY/");
    assert_eq!(pixel_aspect(&hd), Fraction::new(2, 3));
}

#[test]
fn display_aspect_combines_size_and_pixel() {
    // 512x512 でドット比1.44 なら表示は 1.44:1
    let hd = header(0, 15, 512, 512, "");
    assert_eq!(display_aspect(&hd), Fraction::new(144, 100));
    // 768x512 正方形モードは 768/512*0.96 = 1.44
    let hd = header(0, 15, 768, 512, "/MM/XSS/");
    assert_eq!(display_aspect(&hd), Fraction::new(144, 100));
}
