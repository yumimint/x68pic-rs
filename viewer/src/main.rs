//! x68pic-lightning: 稲妻が走る簡易PICビューア。
//!
//! winit + softbuffer でフルスクリーン表示する。Python版 x68pic-lightning の移植。
//! デコードはワーカースレッドで行い、途中経過フレームをメインスレッドへ送る。
//!
//! キー操作:
//!     Esc / Q     終了
//!     Space / →   展開中は展開だけスキップして完成画像を表示、表示後は次の画像へ
//!     P           一時停止 / 再開
//!     A           アスペクト補正の切り替え（実機表示比率 ⇔ 正方形ピクセル）
//!     F           フルスクリーン / ウィンドウ切り替え
//!     L           補間（ニアレスト ⇔ リニア）切り替え
//!     M           マーク（パスを標準出力へ。--pause 中に有効）

use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId};
use x68pic::ut;

const WINNAME: &str = "x68pic-lightning";

/// アスペクト比を保って最大化し中央配置するビューポート (x, y, w, h)。
fn compute_viewport(fb_w: u32, fb_h: u32, aspect: f64) -> (u32, u32, u32, u32) {
    if fb_w == 0 || fb_h == 0 || aspect <= 0.0 {
        return (0, 0, fb_w, fb_h);
    }
    if fb_w as f64 / fb_h as f64 > aspect {
        let vp_w = ((fb_h as f64 * aspect).round() as u32).clamp(1, fb_w);
        ((fb_w - vp_w) / 2, 0, vp_w, fb_h)
    } else {
        let vp_h = ((fb_w as f64 / aspect).round() as u32).clamp(1, fb_h);
        (0, (fb_h - vp_h) / 2, fb_w, vp_h)
    }
}

#[derive(Default)]
struct Shared {
    paused: bool,
    marked: bool,
    decoding: bool,
    skip_decode: bool,
    skip: bool,
    quit: bool,
}

type SharedState = Arc<Mutex<Shared>>;

struct Frame {
    rgb: Vec<u8>,
    width: u32,
    height: u32,
    header: x68pic::Header,
    ack: Sender<()>,
}

enum UserEvent {
    Frame(Frame),
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pause {
    Unset,
    Forever,
    Seconds(f64),
}

struct Args {
    paths: Vec<PathBuf>,
    step: f64,
    pause: Pause,
    windowed: bool,
    monitor: usize,
    square: bool,
    shuffle: bool,
    linear: bool,
}

// -- ワーカースレッド（デコードとスライドショー進行） ----------------------

struct Worker {
    shared: SharedState,
    proxy: EventLoopProxy<UserEvent>,
    step: f64,
    pause: Pause,
}

enum Flow {
    Escape,
    Error(String),
}

impl Worker {
    fn is_quit(&self) -> bool {
        self.shared.lock().unwrap().quit
    }

    /// フレームを送って表示完了を待つ。一時停止中はここで止まる。
    fn show(
        &self,
        rgb: Vec<u8>,
        width: u32,
        height: u32,
        header: &x68pic::Header,
    ) -> Result<(), Flow> {
        let (ack_tx, ack_rx) = channel();
        self.proxy
            .send_event(UserEvent::Frame(Frame {
                rgb,
                width,
                height,
                header: header.clone(),
                ack: ack_tx,
            }))
            .map_err(|_| Flow::Escape)?;
        ack_rx.recv().map_err(|_| Flow::Escape)?;
        loop {
            {
                let shared = self.shared.lock().unwrap();
                if shared.quit {
                    return Err(Flow::Escape);
                }
                if !shared.paused || shared.skip_decode {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn decode_with_show(&self, buf: &[u8]) -> Result<(), Flow> {
        {
            let mut shared = self.shared.lock().unwrap();
            shared.decoding = true;
            shared.skip_decode = false;
            shared.marked = false;
            shared.paused = false;
            shared.skip = false;
        }
        let mut next_show = 0usize;
        let mut flow: Option<Flow> = None;
        let result = x68pic::decode_with_progress(buf, 1, true, |header, palette, pixels, done| {
            if self.is_quit() {
                flow = Some(Flow::Escape);
                return ControlFlow::Break(());
            }
            if self.shared.lock().unwrap().skip_decode || done >= pixels.len() {
                return ControlFlow::Continue(());
            }
            let drawstep = ((header.width as f64 * self.step) as usize).max(1);
            if next_show == 0 {
                next_show = drawstep;
            }
            if done < next_show {
                return ControlFlow::Continue(());
            }
            next_show = done + drawstep;
            let rgb = x68pic::pixels_to_rgb8(header, palette, pixels);
            match self.show(rgb, header.width as u32, header.height as u32, header) {
                Ok(()) => ControlFlow::Continue(()),
                Err(e) => {
                    flow = Some(e);
                    ControlFlow::Break(())
                }
            }
        });
        self.shared.lock().unwrap().decoding = false;
        if let Some(flow) = flow {
            return Err(flow);
        }
        let pic = result.map_err(|e| Flow::Error(e.to_string()))?;
        // 最終フレームは完成画像をそのまま出す（mode2も正しく表示される）
        {
            let mut shared = self.shared.lock().unwrap();
            shared.marked = false;
            shared.paused = false;
            shared.skip = false;
        }
        self.show(
            pic.to_rgb8(),
            pic.header.width as u32,
            pic.header.height as u32,
            &pic.header,
        )
    }

    /// 表示後の待ち。マークされたら true。
    fn wait_pause(&self) -> Result<bool, Flow> {
        let expiry = match self.pause {
            Pause::Unset => return Ok(self.shared.lock().unwrap().marked),
            Pause::Forever => None,
            Pause::Seconds(sec) => Some(Instant::now() + Duration::from_secs_f64(sec)),
        };
        while expiry.is_none_or(|e| Instant::now() < e) {
            {
                let mut shared = self.shared.lock().unwrap();
                if shared.quit {
                    return Err(Flow::Escape);
                }
                if shared.skip {
                    shared.skip = false;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(self.shared.lock().unwrap().marked)
    }

    fn run(self, pics: Vec<PathBuf>) {
        for path in &pics {
            let result = std::fs::read(path)
                .map_err(|e| Flow::Error(e.to_string()))
                .and_then(|buf| self.decode_with_show(&buf))
                .and_then(|_| self.wait_pause());
            match result {
                Ok(marked) => {
                    if marked {
                        // Windows環境でもLFに統一する (CRが邪魔になる)
                        // x68pic-lightning d:/emu/x68 --pause | xargs cp -pv --target-directory=.
                        use std::io::Write;
                        let _ = writeln!(
                            std::io::stdout(),
                            "{}",
                            path.display().to_string().replace('\\', "/")
                        );
                    }
                }
                Err(Flow::Escape) => break,
                Err(Flow::Error(e)) => {
                    // 1枚壊れていても次へ進む
                    eprintln!("{e}: {}", path.display());
                }
            }
        }
        let _ = self.proxy.send_event(UserEvent::Finished);
    }
}

// -- メインスレッド（ウィンドウと表示） ------------------------------------

struct App {
    shared: SharedState,
    fullscreen: bool,
    corrected: bool,
    linear: bool,
    monitor_index: usize,
    window: Option<Arc<Window>>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    current: Option<Frame>,
}

impl App {
    fn monitor(&self, event_loop: &ActiveEventLoop) -> Option<MonitorHandle> {
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        monitors
            .get(self.monitor_index.min(monitors.len().saturating_sub(1)))
            .cloned()
    }

    fn press_next(&self) {
        let mut shared = self.shared.lock().unwrap();
        // 展開中は展開表示だけをスキップして完成画像へ進む。
        // 表示後（--pause中など）は次の画像へ進む。
        if shared.decoding {
            shared.skip_decode = true;
            shared.paused = false;
        } else {
            shared.skip = true;
        }
    }

    fn quit(&self, event_loop: &ActiveEventLoop) {
        self.shared.lock().unwrap().quit = true;
        event_loop.exit();
    }

    fn draw(&mut self) {
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
            return;
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if surface.resize(width, height).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        buffer.fill(0);
        if let Some(frame) = &self.current {
            let aspect = if self.corrected {
                ut::display_aspect(&frame.header).as_f64()
            } else {
                frame.width as f64 / frame.height.max(1) as f64
            };
            let (vx, vy, vw, vh) = compute_viewport(size.width, size.height, aspect);
            for y in 0..vh {
                for x in 0..vw {
                    let (r, g, b) = sample(frame, x, y, vw, vh, self.linear);
                    buffer[((vy + y) * size.width + vx + x) as usize] =
                        ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
                }
            }
        }
        let _ = buffer.present();
    }
}

/// ビューポート座標 (x, y) に対応する画像の色を取る。
fn sample(frame: &Frame, x: u32, y: u32, vw: u32, vh: u32, linear: bool) -> (u8, u8, u8) {
    let (w, h) = (frame.width as f64, frame.height as f64);
    let pixel = |px: i64, py: i64| -> (f64, f64, f64) {
        let px = px.clamp(0, frame.width as i64 - 1) as usize;
        let py = py.clamp(0, frame.height as i64 - 1) as usize;
        let i = (py * frame.width as usize + px) * 3;
        (
            frame.rgb[i] as f64,
            frame.rgb[i + 1] as f64,
            frame.rgb[i + 2] as f64,
        )
    };
    if !linear {
        let px = (x as f64 * w / vw as f64) as i64;
        let py = (y as f64 * h / vh as f64) as i64;
        let (r, g, b) = pixel(px, py);
        return (r as u8, g as u8, b as u8);
    }
    // バイリニア補間
    let fx = (x as f64 + 0.5) * w / vw as f64 - 0.5;
    let fy = (y as f64 + 0.5) * h / vh as f64 - 0.5;
    let (x0, y0) = (fx.floor() as i64, fy.floor() as i64);
    let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
    let mut out = [0f64; 3];
    for (dx, dy, weight) in [
        (0, 0, (1.0 - tx) * (1.0 - ty)),
        (1, 0, tx * (1.0 - ty)),
        (0, 1, (1.0 - tx) * ty),
        (1, 1, tx * ty),
    ] {
        let (r, g, b) = pixel(x0 + dx, y0 + dy);
        out[0] += r * weight;
        out[1] += g * weight;
        out[2] += b * weight;
    }
    (
        out[0].round() as u8,
        out[1].round() as u8,
        out[2].round() as u8,
    )
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attributes = WindowAttributes::default()
            .with_title(WINNAME)
            .with_inner_size(LogicalSize::new(960, 720));
        if self.fullscreen {
            attributes =
                attributes.with_fullscreen(Some(Fullscreen::Borderless(self.monitor(event_loop))));
        }
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                eprintln!("ウィンドウの作成に失敗しました: {e}");
                self.quit(event_loop);
                return;
            }
        };
        window.set_cursor_visible(!self.fullscreen);
        let context = match softbuffer::Context::new(window.clone()) {
            Ok(context) => context,
            Err(e) => {
                eprintln!("描画コンテキストの作成に失敗しました: {e}");
                self.quit(event_loop);
                return;
            }
        };
        match softbuffer::Surface::new(&context, window.clone()) {
            Ok(surface) => self.surface = Some(surface),
            Err(e) => {
                eprintln!("サーフェスの作成に失敗しました: {e}");
                self.quit(event_loop);
                return;
            }
        }
        self.window = Some(window);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => self.quit(event_loop),
            WindowEvent::Resized(_) | WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => self.press_next(),
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                match &event.logical_key {
                    Key::Named(NamedKey::Escape) => self.quit(event_loop),
                    Key::Named(NamedKey::Space | NamedKey::Enter | NamedKey::ArrowRight) => {
                        self.press_next()
                    }
                    Key::Character(c) => match c.to_lowercase().as_str() {
                        "q" => self.quit(event_loop),
                        "p" => {
                            let mut shared = self.shared.lock().unwrap();
                            shared.paused = !shared.paused;
                        }
                        "a" => {
                            self.corrected = !self.corrected;
                            eprintln!(
                                "アスペクト補正: {}",
                                if self.corrected {
                                    "実機表示比率"
                                } else {
                                    "正方形ピクセル"
                                }
                            );
                            self.draw();
                        }
                        "f" => {
                            self.fullscreen = !self.fullscreen;
                            if let Some(window) = &self.window {
                                window.set_fullscreen(if self.fullscreen {
                                    Some(Fullscreen::Borderless(self.monitor(event_loop)))
                                } else {
                                    None
                                });
                                window.set_cursor_visible(!self.fullscreen);
                            }
                        }
                        "l" => {
                            self.linear = !self.linear;
                            self.draw();
                        }
                        "m" => self.shared.lock().unwrap().marked = true,
                        _ => {}
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Frame(frame) => {
                let ack = frame.ack.clone();
                self.current = Some(frame);
                self.draw();
                let _ = ack.send(());
            }
            UserEvent::Finished => self.quit(event_loop),
        }
    }
}

// -- 引数とファイル収集 ------------------------------------------------------

fn collect_pic_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for path in paths {
        if path.is_dir() {
            collect_dir(path, &mut found);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pic"))
        {
            found.push(path.clone());
        } else {
            eprintln!("skip (not a .pic file): {}", path.display());
        }
    }
    found.sort();
    found
}

fn collect_dir(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_dir(&path, found);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pic"))
        {
            found.push(path);
        }
    }
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I: Iterator<Item = String>>(argv: I) -> Result<Args, String> {
    let mut args = Args {
        paths: Vec::new(),
        step: 1.0,
        pause: Pause::Unset,
        windowed: false,
        monitor: 0,
        square: false,
        shuffle: false,
        linear: false,
    };
    let mut iter = argv.peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--step" => {
                let value = iter.next().ok_or("--step needs a value")?;
                args.step = value
                    .parse::<f64>()
                    .map_err(|_| format!("invalid step: {value}"))?;
                if args.step < 0.1 {
                    return Err(format!("step must be >= 0.1, {value} given"));
                }
            }
            "--pause" => {
                // 値が数値なら秒数、無ければキー入力待ち
                match iter.peek().and_then(|v| v.parse::<f64>().ok()) {
                    Some(sec) => {
                        iter.next();
                        if sec <= 0.0 {
                            return Err(format!("SEC must be > 0, {sec} given"));
                        }
                        args.pause = Pause::Seconds(sec);
                    }
                    None => args.pause = Pause::Forever,
                }
            }
            "--windowed" => args.windowed = true,
            "--monitor" => {
                let value = iter.next().ok_or("--monitor needs a value")?;
                args.monitor = value
                    .parse()
                    .map_err(|_| format!("invalid monitor: {value}"))?;
            }
            "--square" => args.square = true,
            "--shuffle" | "--suffle" => args.shuffle = true,
            "--linear" => args.linear = true,
            "-h" | "--help" => {
                println!(
                    "usage: {WINNAME} [--step LINES] [--pause [SEC]] [--windowed] \
                     [--monitor N] [--square] [--shuffle] [--linear] PATH..."
                );
                std::process::exit(0);
            }
            _ if arg.starts_with("--") => return Err(format!("unknown option: {arg}")),
            _ => args.paths.push(PathBuf::from(arg)),
        }
    }
    if args.paths.is_empty() {
        return Err("path is required".into());
    }
    Ok(args)
}

fn shuffle<T>(items: &mut [T]) {
    // 簡易 xorshift。時刻を種にする
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15)
        | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for i in (1..items.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

fn main() -> std::process::ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{WINNAME}: error: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(e) => {
            eprintln!("イベントループの作成に失敗しました: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let shared: SharedState = Arc::new(Mutex::new(Shared::default()));
    let worker = Worker {
        shared: shared.clone(),
        proxy: event_loop.create_proxy(),
        step: args.step,
        pause: args.pause,
    };
    let mut pics = collect_pic_paths(&args.paths);
    if args.shuffle {
        shuffle(&mut pics);
    }
    std::thread::spawn(move || worker.run(pics));

    let mut app = App {
        shared,
        fullscreen: !args.windowed,
        corrected: !args.square,
        linear: args.linear,
        monitor_index: args.monitor,
        window: None,
        surface: None,
        current: None,
    };
    match event_loop.run_app(&mut app) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_centers_and_preserves_aspect() {
        // 1920x1080 に 4:3 → 高さいっぱい、横は中央
        assert_eq!(
            compute_viewport(1920, 1080, 4.0 / 3.0),
            (240, 0, 1440, 1080)
        );
        // 800x600 に 16:9 → 幅いっぱい
        assert_eq!(compute_viewport(800, 600, 16.0 / 9.0), (0, 75, 800, 450));
        assert_eq!(compute_viewport(0, 0, 1.0), (0, 0, 0, 0));
    }

    #[test]
    fn collect_paths_filters_pic() {
        let dir = std::env::temp_dir().join("x68pic-lightning-test");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        for name in ["a.pic", "b.PIC", "c.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        std::fs::write(sub.join("d.pic"), b"").unwrap();
        let found = collect_pic_paths(std::slice::from_ref(&dir));
        assert_eq!(found.len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pause_before_path() {
        // --pause をパスより前に置いても、パスを秒数として読まない
        let args = parse_args_from(["--pause", "somewhere"].map(String::from).into_iter()).unwrap();
        assert_eq!(args.pause, Pause::Forever);
        assert_eq!(args.paths, [PathBuf::from("somewhere")]);

        let args = parse_args_from(
            ["--pause", "2.5", "somewhere"]
                .map(String::from)
                .into_iter(),
        )
        .unwrap();
        assert_eq!(args.pause, Pause::Seconds(2.5));
        assert_eq!(args.paths, [PathBuf::from("somewhere")]);

        let args = parse_args_from(["somewhere", "--pause"].map(String::from).into_iter()).unwrap();
        assert_eq!(args.pause, Pause::Forever);
    }

    #[test]
    fn shuffle_keeps_elements() {
        let mut items: Vec<i32> = (0..100).collect();
        shuffle(&mut items);
        items.sort();
        assert_eq!(items, (0..100).collect::<Vec<_>>());
    }
}
