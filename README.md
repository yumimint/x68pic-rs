# x68pic-rs

x68pic-rs は、シャープのレトロパソコン X68000 シリーズの標準画像フォーマット（.PIC）を Rust で扱うためのライブラリです。
[Python版 x68pic](https://github.com/yumimint/x68pic) の Rust 移植で、デコード・エンコードとも Python版と互換の挙動を目指しています。

## 特徴

- **全機種対応**: PIC の仕様にある全機種（X68000、PC-88VA、FM-TOWNS、Mac、汎用 GP）をサポート
- **デコード**: ヘッダ・パレット・ピクセル（色コード列）への展開と、RGB8 への変換
  - PC-88VA の mode2（「一見64K色、実は256色」）対応
  - 先頭に `0xE5` が付いた PIC（削除ファイルの痕跡）の救済
  - コメントは Shift_JIS として読み、読めないバイト列も生のまま保持して書き戻し可能
- **ビューア向け API**: 進捗コールバック付きデコード（`decode_with_progress`、中断可）、切断ファイルの partial デコード（`decode_partial`）、ヘッダだけの読み出し（`header`）、拡張ヘッダ解析とアスペクト比判定（`x68pic::ut`）
- **エンコード**: 連鎖点とカラーキャッシュを使った PIC 圧縮
  - RGB8 画像からの変換は、ダイレクトカラーに加えてインデックスカラー（メディアンカットによる減色）にも対応
  - Bayer / Floyd-Steinberg ディザリング対応

## 対応フォーマット

| 機種 | mtype | bpp |
|---|---|---|
| X68000 | 0 | 4, 8（インデックス）, 15, 16 |
| PC-88VA | 1 | 8, 12, 16（mode2 含む） |
| FM-TOWNS | 2 | 15 |
| Mac | 3 | 15 |
| GP（汎用） | 15 | 4, 8（インデックス）, 12, 15, 16, 24 |

## 使い方

`Cargo.toml` に git 依存として追加します。

```toml
[dependencies]
x68pic = { git = "https://github.com/yumimint/x68pic-rs" }
```

### PIC ファイルを読み込む (Decode)

```rust
let buf = std::fs::read("input.pic")?;
let pic = x68pic::decode(&buf)?;
println!("{}x{} bpp={} comment={:?}",
    pic.header.width, pic.header.height, pic.header.bpp, pic.header.comment);
let rgb: Vec<u8> = pic.to_rgb8(); // RGB8、width*height*3 バイト
```

### PIC ファイルを生成する (Encode)

RGB8 画像から直接エンコードできます。インデックスカラー（4/8bit）を指定すると減色されます。

```rust
use x68pic::Dither;

// 512x512 の RGB8 画像を X68000 15bit（32768色）でエンコード
let bytes = x68pic::encode_rgb8(512, 512, &rgb, 0, 15, "comment")?;
std::fs::write("output.pic", bytes)?;

// 256色に減色して Floyd-Steinberg ディザリング
let bytes = x68pic::encode_rgb8_dither(512, 512, &rgb, 0, 8, "", Dither::FloydSteinberg)?;
```

逐次表示したい場合は `decode_with_progress` で、デコード途中のピクセル列を受け取れます。
コールバックが `ControlFlow::Break(())` を返すと中断できます。

```rust
use std::ops::ControlFlow;

let pic = x68pic::decode_with_progress(&buf, 0, true, |header, palette, pixels, done| {
    let rgb = x68pic::pixels_to_rgb8(header, palette, pixels);
    // done ピクセル目まで確定した rgb を表示する
    ControlFlow::Continue(())
})?;
```

第3引数の `partial` を true にすると、途中で切れているファイルでも
読めたところまで返します（残りは黒、`pic.truncated` が true になります）。

表示アスペクト比は `x68pic::ut::display_aspect(&pic.header)` で取得できます
（拡張ヘッダの XS/XF フラグや GP の aw/ah を考慮します）。

デコードした `RawPIC` をそのまま再エンコードすることもできます。

```rust
let pic = x68pic::decode(&buf)?;
let bytes = x68pic::encode(&pic)?;
```

## ビューア (x68pic-lightning)

同じリポジトリの `viewer/` に、Python版 x68pic-lightning の移植ビューアがあります。
デコードしながら上から描かれていく表示、アスペクト補正、partial 表示に対応しています。

```sh
cargo run -p x68pic-lightning --release -- path/to/pics --pause
```

キー操作: Esc/Q 終了、Space/→ 次へ（展開中は展開スキップ）、P 一時停止、
A アスペクト補正切替、F フルスクリーン切替、L 補間切替、M マーク（パスを標準出力へ）。

## 注意点

- GP インデックスカラーを `encode_rgb8` で作る場合、`palbits` は 5 になります（`RawPIC` を直接組み立てる場合は 0 も可）
- PC-88VA mode2 の画像は、デコード時に縦2倍・bpp8 として返ります。エンコード時は自動で詰め直されます
- コメントは Shift_JIS で読み書きします。Shift_JIS として読めないバイトを含むコメントは `header.comment_raw` に生バイト列が残り、再エンコードでそのまま書き戻されます
- ExLZ 圧縮された PIC には未対応です（Python版の `x68pic.ut` にあります）

## 開発

```sh
cargo test
```

## ライセンス

MIT License。詳細は [LICENSE](LICENSE) を参照してください。
