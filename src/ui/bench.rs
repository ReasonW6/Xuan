//! Measures how long the thread of the panel is busy with large content, see `crate::bench`.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;

use super::Event;
use super::app::tests::{glass_app, hidden_canvas, plain_app};
use super::app::{Action, App};
use super::canvas::Canvas;
use super::field::Key;
use super::frame::Frame;
use super::live::Painter;
use super::preview::Preview;
use crate::bench::{Meter, long_text, processor_time, put, screenshot, wide};
use crate::clipboard::{Content, picture_from_pixels};
use crate::crypt;
use crate::image::{self, Pixels, encode_png};
use crate::recorder::{Job, Recorder, Source};
use crate::settings::{Home, Settings};
use crate::store::{Limit, SiteIcon};
use crate::win::{initialize_com, now_ms, test_dir, with_private_clipboard};

const LIMIT: Limit = Limit {
    count: 500,
    bytes: 1 << 30,
};

/// The longest that the panel was busy, and how often for longer than a frame.
#[derive(Default)]
struct Steps {
    longest: Duration,
    total: Duration,
    count: u32,
}

impl Steps {
    fn step(&mut self, work: impl FnOnce()) -> Duration {
        let start = Instant::now();
        work();
        let time = start.elapsed();
        self.longest = self.longest.max(time);
        self.total += time;
        self.count += 1;
        time
    }

    fn average(&self) -> Duration {
        self.total / self.count.max(1)
    }
}

/// Draws a frame and waits until it is done.
fn draw(app: &mut App, canvas: &mut Canvas) {
    app.draw(canvas).unwrap();
    canvas.shown();
}

/// Lets the panel go on until nothing moves and nothing is awaited for a while.
fn settle(app: &mut App, canvas: &mut Canvas, steps: &mut Steps, time: Duration) {
    let start = Instant::now();
    while start.elapsed() < time {
        steps.step(|| {
            app.handle(Event::Loaded);
            app.take_pictures();
            draw(app, canvas);
        });
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn preview(name: &'static str, content: impl FnOnce() -> Content + Send + 'static) {
    with_private_clipboard(move |window: HWND| {
        let mut app = plain_app(&format!("bench-{name}"), window);
        let entry = content().into_entry(app.store.key()).unwrap().unwrap();
        // Temporary files that are newer than the copy are not shown.
        let id = app.store.add(&entry, None, now_ms(), LIMIT);
        let id = id.unwrap().unwrap();
        drop(entry);
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        let mut steps = Steps::default();
        settle(
            &mut app,
            &mut canvas,
            &mut steps,
            Duration::from_millis(500),
        );
        let meter = Meter::start();
        let mut steps = Steps::default();
        let open = steps.step(|| {
            app.perform(Action::OpenPreview(id));
            draw(&mut app, &mut canvas);
        });
        settle(
            &mut app,
            &mut canvas,
            &mut steps,
            Duration::from_millis(900),
        );
        let plates = app.preview.as_ref().map(Preview::shown_plates);
        let plates = plates.unwrap_or_default();
        let shown = plates.iter().filter(|(_, is_seen)| *is_seen).count();
        assert!(plates.is_empty() || shown > 0);
        let mut scroll = Steps::default();
        for _ in 0..100 {
            scroll.step(|| {
                app.handle(Event::Loaded);
                app.handle(Event::Wheel(-3.0));
                draw(&mut app, &mut canvas);
            });
        }
        // Lines are wrapped anew for every width, also those above the visible ones.
        app.handle(Event::Wheel(-100_000.0));
        let settling = Duration::from_millis(100);
        settle(&mut app, &mut canvas, &mut Steps::default(), settling);
        let mut resize = Steps::default();
        for step in 0..30 {
            app.size = (380 + 4 * step, 560);
            app.frame = Frame::new(app.size, 1.0);
            resize.step(|| draw(&mut app, &mut canvas));
        }
        println!(
            "BENCH preview {name:<14} opens in {open:>9.1?}, longest step {:>9.1?}, scrolls in {:>7.1?} (at most {:.1?}), resizes in {:.1?} (at most {:.1?})",
            steps.longest,
            scroll.average(),
            scroll.longest,
            resize.average(),
            resize.longest,
        );
        meter.report(&format!("preview {name}"));
    });
}

fn text(text: String) -> Content {
    Content {
        text: Some(text),
        ..Default::default()
    }
}

#[test]
#[ignore]
fn bench_preview_text() {
    preview("40K", || text(long_text(40_000)));
}

#[test]
#[ignore]
fn bench_preview_large_text() {
    preview("50 MB", || text(long_text(50 << 20)));
}

#[test]
#[ignore]
fn bench_preview_table() {
    preview("table 2 MB", || text(table(30_000, 1)));
}

/// The largest one that is not left to the loader, almost without text.
#[test]
#[ignore]
fn bench_preview_empty_cells() {
    preview("empty cells", || {
        let row = format!("<tr><td>a</td><td>b</td>{}</tr>", "<td></td>".repeat(38));
        let html = format!(
            "<body><table>{}</table></body>",
            row.repeat(130_000 / row.len())
        );
        Content {
            html: Some(html.into_bytes()),
            ..text("a\tb".to_owned())
        }
    });
}

#[test]
#[ignore]
fn bench_preview_wide_table() {
    preview("wide table", || {
        let row = |row| (0..800).map(move |column| format!("{}", row * column));
        let rows = (1..13).map(|index| row(index).collect::<Vec<_>>().join("\t") + "\r\n");
        text(rows.collect())
    });
}

#[test]
#[ignore]
fn bench_preview_json() {
    preview("JSON line", || {
        let items = (0..40_000).map(|index| format!("{{\"id\":{index},\"name\":\"条目{index}\"}}"));
        text(format!("[{}]", items.collect::<Vec<_>>().join(",")))
    });
}

#[test]
#[ignore]
fn bench_preview_html() {
    preview("HTML 5 MB", || {
        let row = "<style>a{}</style><p style=\"color:red\">一段<b>加粗</b>的文字 and more</p>";
        let html = format!("Version:0.9\r\n<body>{}</body>", row.repeat(60_000));
        Content {
            html: Some(html.into_bytes()),
            ..text("一段加粗的文字 and more\r\n\r\n".repeat(60_000))
        }
    });
}

#[test]
#[ignore]
fn bench_preview_illustrated() {
    initialize_com();
    let folder = test_dir("bench-illustrated-files");
    let picture = encode_png(&screenshot(1920, 1080)).unwrap();
    let page = (0..30).map(|index| {
        let file = folder.join(format!("{index}.png"));
        std::fs::write(&file, &picture).unwrap();
        let words = long_text(300);
        format!("<p>{words}</p><img src=\"{}\">", file.display())
    });
    let page: String = page.collect();
    preview("illustrated", || Content {
        html: Some(page.into_bytes()),
        ..text(long_text(9000))
    });
}

#[test]
#[ignore]
fn bench_preview_picture() {
    preview("picture 8K", || {
        initialize_com();
        let entry = picture_from_pixels(screenshot(7680, 4320), &crypt::Key::for_tests()).unwrap();
        let (_, png) = entry.payloads.into_iter().next().unwrap();
        Content {
            png: Some(png),
            ..Default::default()
        }
    });
}

#[test]
#[ignore]
fn bench_search() {
    with_private_clipboard(|window| {
        let mut app = plain_app("bench-search", window);
        for index in 0..10 {
            let entry = text(format!("{index} {}", long_text(5 << 20)));
            let entry = entry.into_entry(app.store.key()).unwrap().unwrap();
            app.store.add(&entry, None, 2 + index, LIMIT).unwrap();
        }
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        let mut before = Steps::default();
        let settling = Duration::from_millis(500);
        settle(&mut app, &mut canvas, &mut before, settling);
        let meter = Meter::start();
        let mut steps = Steps::default();
        for unit in "81920".encode_utf16() {
            let time = steps.step(|| {
                app.handle(Event::Character(unit));
                draw(&mut app, &mut canvas);
            });
            print!("{time:.1?} ");
        }
        println!();
        let start = Instant::now();
        while app.shown.len() < 10 && start.elapsed() < Duration::from_secs(10) {
            let short = Duration::from_millis(10);
            settle(&mut app, &mut canvas, &mut steps, short);
        }
        println!(
            "BENCH search in 50 MB: longest step {:.1?}, all {} found after another {:.1?}",
            steps.longest,
            app.shown.len(),
            start.elapsed(),
        );
        meter.report("search 50 MB");
    });
}

/// The keys of a search by Pinyin in many long texts.
#[test]
#[ignore]
fn bench_pinyin() {
    with_private_clipboard(|window: HWND| {
        let mut app = plain_app("bench-pinyin", window);
        // Letters that begin many syllables, so that there is much to try.
        let words = [
            "中国", "这是", "高工", "作者", "只能", "计划", "故宫", "，", "左右", "共",
        ];
        for index in 0..2000usize {
            let text = (0..400).map(|place| words[(place * place + index) % words.len()]);
            let content = Content {
                text: Some(format!("{index}{}", text.collect::<String>())),
                ..Default::default()
            };
            let entry = content.into_entry(app.store.key()).unwrap().unwrap();
            let limit = Limit {
                count: 5000,
                ..LIMIT
            };
            app.store.add(&entry, None, index as i64, limit).unwrap();
        }
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        draw(&mut app, &mut canvas);
        for words in ["g.o.n.g", "gongzuojihuax", "zgzszz", "ggggggggggggx"] {
            app.search = Default::default();
            app.update_shown();
            draw(&mut app, &mut canvas);
            let (mut keys, mut frames) = (Steps::default(), Steps::default());
            for letter in words.encode_utf16() {
                keys.step(|| app.handle(Event::Character(letter)));
                frames.step(|| draw(&mut app, &mut canvas));
            }
            println!(
                "{words}: key {:.1?} at most, {:.1?} on average; frame {:.1?} at most",
                keys.longest,
                keys.average(),
                frames.longest
            );
        }
    });
}

/// The first frame of a list with pictures.
#[test]
#[ignore]
fn bench_list() {
    list("pictures", |app| {
        for index in 0..12 {
            // Some are so long that their small version is not enough.
            let (width, height) = if index % 3 == 0 {
                (1200, 9000 + index)
            } else {
                (1920, 1080 + index)
            };
            let entry = picture_from_pixels(screenshot(width, height), app.store.key()).unwrap();
            app.store
                .add(&entry, None, 2 + i64::from(index), LIMIT)
                .unwrap();
        }
    });
}

#[test]
#[ignore]
fn bench_list_of_tables() {
    list("tables", |app| {
        for index in 0..60 {
            let entry = text(table(12, index)).into_entry(app.store.key());
            let entry = entry.unwrap().unwrap();
            app.store
                .add(&entry, None, 2 + index as i64, LIMIT)
                .unwrap();
        }
    });
}

/// All of the icons are in the history.
#[test]
#[ignore]
fn bench_list_of_links() {
    list("links", |app| {
        let file = image::icon(&encode_png(&screenshot(180, 180)).unwrap(), 64);
        let icon = SiteIcon {
            file: Some(file.unwrap().1),
            due: i64::MAX,
        };
        for index in 0..100 {
            let site = format!("site{index}.example");
            app.store.set_site_icon(&site, &icon, 100 << 20).unwrap();
            let entry = text(format!("https://{site}/a/page"));
            let entry = entry.into_entry(app.store.key()).unwrap().unwrap();
            app.store.add(&entry, None, 2 + index, LIMIT).unwrap();
        }
    });
}

/// Rows as they are copied from a spreadsheet.
fn table(rows: usize, first: usize) -> String {
    let row = |row: usize| {
        let id = first + row;
        format!(
            "{id}\t用户{id}\tuser{id}@example.com\t2026-12-24\t{id}.50\t备注，稍长一点的文字\r\n"
        )
    };
    (0..rows).map(row).collect()
}

fn list(name: &'static str, fill: impl FnOnce(&mut App) + Send + 'static) {
    with_private_clipboard(move |window| {
        let mut app = plain_app(&format!("bench-list-{name}"), window);
        fill(&mut app);
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        let mut steps = Steps::default();
        let first = steps.step(|| draw(&mut app, &mut canvas));
        let settling = Duration::from_millis(800);
        settle(&mut app, &mut canvas, &mut steps, settling);
        let mut scroll = Steps::default();
        for _ in 0..60 {
            scroll.step(|| {
                app.handle(Event::Wheel(-0.5));
                app.handle(Event::Loaded);
                draw(&mut app, &mut canvas);
            });
        }
        println!(
            "BENCH list of {name}: first frame {first:.1?}, longest {:.1?}, scrolls in {:.1?} (at most {:.1?})",
            steps.longest,
            scroll.average(),
            scroll.longest,
        );
    });
}

/// How much memory a list needs after all of its pictures were seen.
#[test]
#[ignore]
fn bench_many_pictures() {
    with_private_clipboard(|window| {
        let mut app = plain_app("bench-many", window);
        for index in 0..150 {
            let pixels = screenshot(640, 361 + index);
            let entry = picture_from_pixels(pixels, app.store.key()).unwrap();
            let time = 2 + i64::from(index);
            app.store.add(&entry, None, time, LIMIT).unwrap();
        }
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        draw(&mut app, &mut canvas);
        let meter = Meter::start();
        let mut scroll = Steps::default();
        for notches in [-1.0, 1.0] {
            for _ in 0..500 {
                scroll.step(|| {
                    app.handle(Event::Wheel(notches));
                    app.handle(Event::Loaded);
                    draw(&mut app, &mut canvas);
                });
            }
        }
        println!(
            "BENCH list of 150 pictures: scrolls in {:.1?} (at most {:.1?})",
            scroll.average(),
            scroll.longest,
        );
        meter.report("150 pictures");
    });
}

/// Changes in the longest text that can be edited.
#[test]
#[ignore]
fn bench_edit_text() {
    with_private_clipboard(|window| {
        let mut app = plain_app("bench-edit", window);
        let content = text(long_text(39_000).chars().take(39_000).collect());
        let entry = content.into_entry(app.store.key()).unwrap().unwrap();
        let id = app.store.add(&entry, None, 2, LIMIT).unwrap().unwrap();
        app.load().unwrap();
        let mut canvas = hidden_canvas();
        let mut steps = Steps::default();
        let open = steps.step(|| {
            app.perform(Action::Change(id));
            draw(&mut app, &mut canvas);
        });
        let settling = Duration::from_millis(600);
        settle(&mut app, &mut canvas, &mut steps, settling);
        let mut typing = Steps::default();
        for unit in "some words".repeat(4).encode_utf16() {
            typing.step(|| {
                app.handle(Event::Character(unit));
                app.draw(&mut canvas).unwrap();
            });
        }
        println!(
            "BENCH editor opens in {open:.1?}, a key takes {:.1?} (at most {:.1?})",
            typing.average(),
            typing.longest,
        );
    });
}

/// How long the history takes to open while a large copy is recorded.
#[test]
#[ignore]
fn bench_open_while_recording() {
    with_private_clipboard(|window| {
        initialize_com();
        let home = Home::new(&test_dir("bench-open"));
        let recorder = Recorder::start(home.clone(), Settings::default(), window);
        let mut opened = Steps::default();
        let alone = opened.step(|| drop(super::open_store(&home.data()).unwrap()));
        put(&[(13, &wide(&long_text(100 << 20)))]);
        recorder.send(Job::Copied(Source::find(|| None)));
        let start = Instant::now();
        let mut steps = Steps::default();
        while start.elapsed() < Duration::from_millis(2500) {
            steps.step(|| {
                let store = super::open_store(&home.data()).unwrap();
                store.entries().unwrap();
            });
            std::thread::sleep(Duration::from_millis(5));
        }
        recorder.stop();
        println!(
            "BENCH history opens in {alone:.1?}, while recording in at most {:.1?}",
            steps.longest
        );
    });
}

/// Glass above something that changes with every frame.
#[test]
#[ignore]
fn bench_live_glass() {
    live_glass((380, 560), 1.0);
}

#[test]
#[ignore]
fn bench_live_large_glass() {
    live_glass((760, 1120), 2.0);
}

fn live_glass((width, height): (u32, u32), scale: f32) {
    const PICTURES: usize = 4;
    with_private_clipboard(move |window| {
        let mut app = glass_app("bench-live", window);
        for index in 0..12 {
            let entry = text(format!("{index} {}", long_text(300)));
            let entry = entry.into_entry(app.store.key()).unwrap().unwrap();
            app.store.add(&entry, None, 2 + index, LIMIT).unwrap();
        }
        app.load().unwrap();
        (app.size, app.scale) = ((width, height), scale);
        app.frame = Frame::new(app.size, scale);
        let mut canvas = hidden_canvas();
        let plain = screenshot(width, height);
        let pictures: Vec<Pixels> = (0..PICTURES)
            .map(|index| {
                let mut pixels = plain.clone();
                for pixel in pixels.data.chunks_exact_mut(4) {
                    pixel[0] = pixel[0].wrapping_add(index as u8 * 50);
                }
                pixels
            })
            .collect();
        let settling = Duration::from_millis(400);
        settle(&mut app, &mut canvas, &mut Steps::default(), settling);

        let whole = app.frame.full();
        let lens = app.theme.panel(whole, app.settings.glass_tint);
        // While the size of the panel changes, this happens for every frame.
        let mut making = Steps::default();
        let make = || Painter::of_all(&lens, scale, (width, height));
        for _ in 0..10 {
            making.step(|| drop(make()));
        }
        println!(
            "BENCH glass of another size at {scale} is prepared in {:.2?}",
            making.average()
        );
        let mut painter = make();
        let mut painting = Steps::default();
        let mut rims = Vec::new();
        for index in 0..20 {
            painting.step(|| {
                assert!(painter.look(&pictures[index % PICTURES]));
                let rim = painter.paint();
                if rims.len() < PICTURES {
                    rims.push(rim);
                }
            });
        }
        println!(
            "BENCH glass at {scale} is painted in {:.2?}",
            painting.average()
        );

        // Without a change, with another desktop, and as if nothing was drawn before.
        for name in ["still", "followed", "anew"] {
            let mut steps = Steps::default();
            let mut processor = Duration::ZERO;
            for index in 0..60 {
                if name == "anew" {
                    canvas.forget_page();
                }
                app.redraw();
                let before = processor_time();
                steps.step(|| {
                    if name == "followed" {
                        canvas.show_rim(rims[index % PICTURES].clone()).unwrap();
                    } else {
                        draw(&mut app, &mut canvas);
                    }
                });
                processor += processor_time() - before;
                // As often as it is painted.
                std::thread::sleep(Duration::from_millis(20));
            }
            println!(
                "BENCH glass {name} at {scale}: {:.2?} (at most {:.2?}), processor {:.2?}",
                steps.average(),
                steps.longest,
                processor / steps.count,
            );
        }
    });
}

/// A long history in which every entry has some of many tags.
#[test]
#[ignore]
fn bench_tags() {
    with_private_clipboard(|window: HWND| {
        let mut app = plain_app("bench-tags", window);
        let tags: Vec<i64> = (0..30)
            .map(|index| app.store.add_tag(&format!("标签 {index}")).unwrap())
            .collect();
        let mut last = 0;
        for index in 0..1000 {
            let entry = text(format!("第 {index} 个条目 and more"));
            let entry = entry.into_entry(app.store.key()).unwrap().unwrap();
            let limit = Limit {
                count: 2000,
                ..LIMIT
            };
            last = app.store.add(&entry, None, 2, limit).unwrap().unwrap();
        }
        let mut canvas = hidden_canvas();
        let mut measure = |app: &mut App, name: &str, change: &mut dyn FnMut(&mut App, u32)| {
            let settling = Duration::from_millis(200);
            settle(app, &mut canvas, &mut Steps::default(), settling);
            let mut steps = Steps::default();
            for step in 0..40 {
                steps.step(|| {
                    change(app, step);
                    draw(app, &mut canvas);
                });
            }
            println!(
                "BENCH tags {name:<16} {:>8.1?} (at most {:.1?})",
                steps.average(),
                steps.longest
            );
        };
        let letter = |app: &mut App, step: u32| {
            let digit = char::from(b'0' + (step % 10) as u8);
            if step.is_multiple_of(2) {
                app.handle(Event::Committed(format!("#标签 {digit}")));
            } else {
                app.edit(|field| {
                    field.key(Key::SelectAll, false, false);
                    field.key(Key::Backspace, false, false)
                });
            }
        };
        let wheel = |app: &mut App, _: u32| app.handle(Event::Wheel(-3.0));
        let top = |app: &mut App| app.handle(Event::Wheel(100_000.0));

        app.load().unwrap();
        measure(&mut app, "scroll without", &mut { wheel });
        top(&mut app);
        for (index, entry) in app.entries.iter().enumerate() {
            for step in 0..3 {
                let tag = tags[(index + 7 * step) % tags.len()];
                app.store.set_tagged(tag, entry.id, true).unwrap();
            }
        }
        app.load().unwrap();
        measure(&mut app, "scroll", &mut { wheel });
        top(&mut app);
        measure(&mut app, "search", &mut { letter });
        app.perform(Action::TagsMenu(last));
        measure(&mut app, "type in the menu", &mut { letter });
        let mut give = |app: &mut App, _: u32| app.perform(Action::ToggleTag(tags[0], last));
        measure(&mut app, "give and take", &mut give);
    });
}
