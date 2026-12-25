//! Measures what large content costs. Each one is meant to run in a process of its own:
//! `cargo test --release bench_text -- --ignored --nocapture`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::clipboard::{self, Content};
use crate::image::{self, Pixels};
use crate::recorder::{Job, Program, Recorder, Source};
use crate::settings::{Home, Settings};
use crate::store::Store;
use crate::trail::Place;
use crate::win::{initialize_com, test_dir, with_private_clipboard};

const TEXT: u32 = 13;
const DIB: u32 = 8;

fn private_bytes() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    unsafe {
        let counters = (&raw mut counters).cast();
        GetProcessMemoryInfo(GetCurrentProcess(), counters, size).unwrap();
    }
    counters.PrivateUsage
}

pub fn processor_time() -> Duration {
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user).unwrap() };
    let ticks = |time: &FILETIME| (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64;
    Duration::from_nanos((ticks(&times[2]) + ticks(&times[3])) * 100)
}

/// Watches this process until it is asked what something has cost.
pub struct Meter {
    start: Instant,
    processor: Duration,
    before: usize,
    most: Arc<AtomicUsize>,
    ends: Arc<AtomicBool>,
    watch: JoinHandle<()>,
}

impl Meter {
    pub fn start() -> Self {
        clipboard::LONGEST.store(0, Ordering::Relaxed);
        let before = private_bytes();
        let (most, ends) = (Arc::new(AtomicUsize::new(before)), Arc::default());
        let (highest, end): (_, Arc<AtomicBool>) = (most.clone(), Arc::clone(&ends));
        let watch = std::thread::spawn(move || {
            while !end.load(Ordering::Relaxed) {
                highest.fetch_max(private_bytes(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            start: Instant::now(),
            processor: processor_time(),
            before,
            most,
            ends,
            watch,
        }
    }

    pub fn report(self, name: &str) {
        let (time, processor) = (self.start.elapsed(), processor_time() - self.processor);
        let left = private_bytes().saturating_sub(self.before);
        self.ends.store(true, Ordering::Relaxed);
        self.watch.join().unwrap();
        let most = self.most.load(Ordering::Relaxed) - self.before;
        let held = clipboard::LONGEST.load(Ordering::Relaxed) as f64 / 1000.0;
        println!(
            "BENCH {name:<22} {:>7.0} ms  cpu {:>6.0} ms  peak {:>6.1} MB  left {:>5.1} MB  open {held:>7.1} ms",
            time.as_secs_f64() * 1000.0,
            processor.as_secs_f64() * 1000.0,
            most as f64 / 1048576.0,
            left as f64 / 1048576.0,
        );
    }
}

fn window() -> HWND {
    let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
    let (class, parent) = (w!("STATIC"), Some(HWND_MESSAGE));
    unsafe {
        CreateWindowExW(
            more, class, None, style, 0, 0, 0, 0, parent, None, None, None,
        )
    }
    .unwrap()
}

unsafe fn give(format: u32, data: &[u8]) {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len()).unwrap();
        std::ptr::copy_nonoverlapping(data.as_ptr(), GlobalLock(memory).cast(), data.len());
        let _ = GlobalUnlock(memory);
        SetClipboardData(format, Some(HANDLE(memory.0))).unwrap();
    }
}

/// Copies like another program, of whose data nothing stays in this process.
pub fn put(formats: &[(u32, &[u8])]) {
    unsafe {
        let owner = window();
        while OpenClipboard(Some(owner)).is_err() {
            std::thread::sleep(Duration::from_millis(1));
        }
        EmptyClipboard().unwrap();
        for (format, data) in formats {
            give(*format, data);
        }
        CloseClipboard().unwrap();
        DestroyWindow(owner).unwrap();
    }
}

pub fn wide(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

fn html() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("HTML Format")) }
}

/// Lines that differ from each other.
pub fn long_text(length: usize) -> String {
    let mut text = String::with_capacity(length + 80);
    let mut line = 0u64;
    while text.len() < length {
        let number = line.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        text += &format!("{line:>8}  row {number:016x}  value {}\r\n", number % 1009);
        line += 1;
    }
    text
}

/// Something like a screenshot: areas of one color with patterns like letters on them.
pub fn screenshot(width: u32, height: u32) -> Pixels {
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let (column, line) = (x / 9, y / 18);
            let letter = (column.wrapping_mul(73) ^ line.wrapping_mul(151)).wrapping_mul(0x9e37);
            let has_text = (line / 12 + column / 60) % 3 != 0 && x % 9 < 7 && y % 18 < 12;
            let is_ink = has_text && letter >> ((x % 9 / 2) + (y % 18 / 3) * 4) & 1 == 1;
            let back = 235 + ((line / 12 + column / 60) % 4) as u8 * 5;
            let shade = if is_ink {
                40 + (x % 3) as u8 * 30
            } else {
                back
            };
            data.extend([shade, shade, back.min(shade.saturating_add(9)), 255]);
        }
    }
    Pixels {
        width,
        height,
        data,
    }
}

/// Records what `copy` puts on the clipboard so many times.
fn record(name: &'static str, times: usize, copy: impl Fn(usize) + Send + 'static) {
    with_private_clipboard(move |window| {
        initialize_com();
        let home = Home::new(&test_dir(&format!("bench-{name}")));
        for turn in 0..times {
            copy(turn);
            let meter = Meter::start();
            let recorder = Recorder::start(home.clone(), Settings::default(), window);
            recorder.send(Job::Copied(Source::find(|| None)));
            recorder.stop();
            meter.report(&format!("{name} {}", turn + 1));
        }
        let store = Store::open(&home.data()).unwrap();
        assert_eq!(store.entries().unwrap().len(), 1);
    });
}

#[test]
#[ignore]
fn bench_text() {
    record("text 100 MB", 2, |turn| {
        if turn == 0 {
            let text = wide(&long_text(50 << 20));
            put(&[(TEXT, &text)]);
        } else {
            let text = clipboard_bytes(TEXT);
            put(&[(TEXT, &text)]);
        }
    });
}

fn clipboard_bytes(format: u32) -> Vec<u8> {
    unsafe {
        OpenClipboard(None).unwrap();
        let memory = windows::Win32::Foundation::HGLOBAL(GetClipboardData(format).unwrap().0);
        let start = GlobalLock(memory).cast::<u8>();
        let data = std::slice::from_raw_parts(start, GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        CloseClipboard().unwrap();
        // Lets go of the copy that Windows keeps.
        OpenClipboard(None).unwrap();
        CloseClipboard().unwrap();
        data
    }
}

#[test]
#[ignore]
fn bench_screenshot() {
    let dib = image::dib_from_pixels(&screenshot(3840, 2160));
    record("screenshot 4K", 2, move |_| put(&[(DIB, &dib)]));
}

#[test]
#[ignore]
fn bench_bitmap() {
    record("bitmap 195 MB", 1, |_| {
        let dib = image::dib_from_pixels(&screenshot(8192, 6240));
        put(&[(DIB, &dib)]);
    });
}

#[test]
#[ignore]
fn bench_small() {
    record("small", 1, |_| put(&[(TEXT, &wide("first"))]));
    with_private_clipboard(|window| {
        initialize_com();
        let home = Home::new(&test_dir("bench-many"));
        let recorder = Recorder::start(home, Settings::default(), window);
        let meter = Meter::start();
        for index in 0..100 {
            put(&[(TEXT, &wide(&format!("copy {index}")))]);
            let program = Program {
                path: "C:\\Windows\\explorer.exe".into(),
                app: None,
                place: Place::Front,
            };
            recorder.send(Job::Copied(Source::find(|| Some(program))));
            std::thread::sleep(Duration::from_millis(3));
        }
        recorder.stop();
        meter.report("100 small");
    });
}

#[test]
#[ignore]
fn bench_file() {
    record("picture file 30 MB", 1, |_| {
        initialize_com();
        // Noise hardly gets smaller as a file.
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        let (width, height) = (3500, 2300);
        let data = (0..width * height).flat_map(|_| [noise(), noise(), noise(), 255]);
        let pixels = Pixels {
            width,
            height,
            data: data.collect(),
        };
        let png = image::encode_png(&pixels).unwrap();
        assert!(png.len() < 32 << 20, "{}", png.len());
        let file = test_dir("bench-file-source").join("a.png");
        std::fs::write(&file, png).unwrap();
        let touched = std::fs::File::options().write(true).open(&file).unwrap();
        touched
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let list: Vec<u8> = [20, 0, 0, 0, 1u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .chain(wide(&file.to_string_lossy()))
            .chain([0, 0])
            .collect();
        put(&[(15, &list)]);
    });
}

/// How long a program needs to make its text with formatting.
const SLOW: Duration = Duration::from_millis(1500);

/// Makes formats only when somebody asks for them.
extern "system" fn source_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_RENDERFORMAT {
        let format = wparam.0 as u32;
        let is_slow = format != TEXT;
        if is_slow {
            std::thread::sleep(SLOW);
        }
        let data = if is_slow {
            b"Version:0.9\r\n<b>slow</b>".to_vec()
        } else {
            wide(&"slow row\r\n".repeat(60_000))
        };
        unsafe { give(format, &data) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// A program that copies text with formatting and goes on to handle what the user does.
#[test]
#[ignore]
fn bench_slow_source() {
    with_private_clipboard(|window| unsafe {
        initialize_com();
        SetWindowLongPtrW(window, GWLP_WNDPROC, source_proc as *const () as isize);
        let home = Home::new(&test_dir("bench-slow-source"));
        let recorder = Recorder::start(home, Settings::default(), window);
        let rtf = RegisterClipboardFormatW(w!("Rich Text Format"));
        OpenClipboard(Some(window)).unwrap();
        EmptyClipboard().unwrap();
        for format in [TEXT, html(), rtf] {
            let _ = SetClipboardData(format, None);
        }
        CloseClipboard().unwrap();
        recorder.send(Job::Copied(Source::find(|| None)));
        // The longest time in which the program did not get to its messages.
        let (start, mut last, mut longest) = (Instant::now(), Instant::now(), Duration::ZERO);
        while start.elapsed() < Duration::from_millis(1800) {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            longest = longest.max(last.elapsed());
            last = Instant::now();
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("BENCH source is stuck for at most {longest:?}");
        // Whoever still waits for a format gets an answer.
        let worker = std::thread::spawn(move || recorder.stop());
        while !worker.is_finished() {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
}

/// Programs made with WPF announce what they copy and put it there right after that, without
/// handling messages in between. If they cannot open the clipboard, they sleep and try again.
#[test]
#[ignore]
fn bench_eager_source() {
    with_private_clipboard(|window| unsafe {
        initialize_com();
        SetWindowLongPtrW(window, GWLP_WNDPROC, source_proc as *const () as isize);
        let home = Home::new(&test_dir("bench-eager-source"));
        let recorder = Recorder::start(home, Settings::default(), window);
        let (mut longest, mut failed) = (Duration::ZERO, 0);
        for _ in 0..5 {
            let start = Instant::now();
            while OpenClipboard(Some(window)).is_err() {
                std::thread::sleep(Duration::from_millis(1));
            }
            EmptyClipboard().unwrap();
            let _ = SetClipboardData(TEXT, None);
            CloseClipboard().unwrap();
            recorder.send(Job::Copied(Source::find(|| None)));
            // What happens in the program until it goes on.
            std::thread::sleep(Duration::from_millis(5));
            let opens = (0..10).any(|_| {
                let is_open = OpenClipboard(Some(window)).is_ok();
                if !is_open {
                    std::thread::sleep(Duration::from_millis(100));
                }
                is_open
            });
            if opens {
                EmptyClipboard().unwrap();
                give(
                    TEXT,
                    &wide(&format!("eager {}", start.elapsed().as_nanos())),
                );
                CloseClipboard().unwrap();
            } else {
                failed += 1;
            }
            longest = longest.max(start.elapsed());
            let rest = Instant::now();
            while rest.elapsed() < Duration::from_millis(60) {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        println!("BENCH eager source needs at most {longest:?}, {failed} of 5 copies failed");
        let worker = std::thread::spawn(move || recorder.stop());
        while !worker.is_finished() {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
}

/// Puts something on the clipboard as a paste does.
#[test]
#[ignore]
fn bench_write() {
    for (name, is_text) in [
        ("write 100 MB of text", true),
        ("write 195 MB bitmap", false),
    ] {
        with_private_clipboard(move |_| {
            initialize_com();
            let png = || image::encode_png(&screenshot(8192, 6240)).unwrap();
            let content = Content {
                text: is_text.then(|| long_text(50 << 20)),
                png: (!is_text).then(png),
                ..Default::default()
            };
            let meter = Meter::start();
            clipboard::write(&content).unwrap();
            meter.report(name);
        });
    }
}
