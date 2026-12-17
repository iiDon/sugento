//! Speed numbers for `SUGENTO_PERF=1` (the speed audit). Off by default and
//! then free: nothing is wrapped or counted.
//!
//! It prints `PERF` lines to stderr: the first frame since the process was
//! created, how long an action took to its next drawn frame (update, view,
//! layout and draw on the UI thread), and for a stretch of time the CPU used
//! and the work done. `--demo --big --bench` runs a fixed script that uses it.

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, mouse};
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use crate::Message;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SUGENTO_PERF").is_some_and(|v| v == "1"))
}

/// What one kind of call cost since the last report: count and microseconds.
struct Kind {
    count: AtomicU64,
    micros: AtomicU64,
}

impl Kind {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            micros: AtomicU64::new(0),
        }
    }

    fn add(&self, took: std::time::Duration) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.micros
            .fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    }

    fn take(&self) -> (u64, f64) {
        (
            self.count.swap(0, Ordering::Relaxed),
            self.micros.swap(0, Ordering::Relaxed) as f64 / 1000.0,
        )
    }
}

static UPDATE: Kind = Kind::new();
static VIEW: Kind = Kind::new();
static LAYOUT: Kind = Kind::new();
static DRAW: Kind = Kind::new();

/// Counts one `update` or `view` call (from `slow::timed`).
pub fn count(what: &str, took: std::time::Duration) {
    if !on() {
        return;
    }
    // The first message handled after the first frame: the board answers.
    static ANSWERED: AtomicBool = AtomicBool::new(false);
    if what == "update" && FIRST.load(Ordering::Relaxed) && !ANSWERED.swap(true, Ordering::Relaxed)
    {
        eprintln!(
            "PERF interactive (first message after the first frame) at {:.0} ms",
            since_start()
        );
    }
    match what {
        "update" => UPDATE.add(took),
        "view" => {
            static VIEWED: AtomicBool = AtomicBool::new(false);
            if !VIEWED.swap(true, Ordering::Relaxed) {
                mark("first view built");
            }
            VIEW.add(took);
        }
        _ => {}
    }
}

/// Milliseconds since the process was created (Windows), or since `main`.
pub fn since_start() -> f64 {
    #[cfg(windows)]
    if let Some(created) = times().map(|t| t.0) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        // FILETIME counts 100 ns steps from 1601.
        let created = created / 10_000.0 - 11_644_473_600_000.0;
        return now - created;
    }
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

static START: OnceLock<Instant> = OnceLock::new();

/// Call first thing in `main`.
pub fn start() {
    START.get_or_init(Instant::now);
    mark("main starts");
}

/// Prints one moment of the start, in ms since the process was created.
pub fn mark(what: &str) {
    if on() {
        eprintln!("PERF {what} at {:.0} ms", since_start());
    }
}

/// CPU time of this process (user and kernel), in ms; 0 where unknown.
pub fn cpu() -> f64 {
    #[cfg(windows)]
    if let Some((_, kernel, user)) = times() {
        return (kernel + user) / 10_000.0;
    }
    0.0
}

/// Creation time, kernel and user time, in 100 ns steps.
#[cfg(windows)]
fn times() -> Option<(f64, f64, f64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the pseudo handle needs no closing; all four pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let value = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64;
    (ok != 0).then(|| (value(created), value(kernel), value(user)))
}

/// One stretch of time being measured.
struct Phase {
    at: Instant,
    cpu: f64,
}

static PHASE: Mutex<Option<Phase>> = Mutex::new(None);

/// Prints what the stretch since the last call cost, and starts a new one.
pub fn report(name: &str) {
    if !on() {
        return;
    }
    let mut phase = PHASE.lock().unwrap();
    let cpu = cpu();
    if let Some(last) = phase.as_ref() {
        let wall = last.at.elapsed().as_secs_f64() * 1000.0;
        let used = cpu - last.cpu;
        let line = |(n, ms): (u64, f64)| format!("{n}x {ms:.1}ms");
        eprintln!(
            "PERF phase \"{name}\": wall {wall:.0} ms, cpu {used:.0} ms ({:.1}% of one core); update {}, view {}, layout {}, draw {}",
            used / wall * 100.0,
            line(UPDATE.take()),
            line(VIEW.take()),
            line(LAYOUT.take()),
            line(DRAW.take()),
        );
    } else {
        for kind in [&UPDATE, &VIEW, &LAYOUT, &DRAW] {
            kind.take();
        }
    }
    *phase = Some(Phase {
        at: Instant::now(),
        cpu,
    });
}

/// An action whose time to the next drawn frame is printed.
static ACTION: Mutex<Option<(String, Instant)>> = Mutex::new(None);
/// Times of the actions named `type`, printed together by `typing`.
static TYPED: Mutex<Vec<f64>> = Mutex::new(Vec::new());

/// Starts timing an action; the next drawn frame ends it.
pub fn action(name: &str) {
    if on() {
        *ACTION.lock().unwrap() = Some((name.to_owned(), Instant::now()));
    }
}

/// Prints the average and the worst time of the typed keys so far.
pub fn typing() {
    let mut typed = TYPED.lock().unwrap();
    if typed.is_empty() {
        return;
    }
    typed.sort_by(f64::total_cmp);
    let average = typed.iter().sum::<f64>() / typed.len() as f64;
    eprintln!(
        "PERF action \"type a key\" x{}: average {average:.1} ms, median {:.1} ms, worst {:.1} ms",
        typed.len(),
        typed[typed.len() / 2],
        typed[typed.len() - 1]
    );
    typed.clear();
}

/// Set once the first frame is drawn.
static FIRST: AtomicBool = AtomicBool::new(false);

fn drawn() {
    if !FIRST.swap(true, Ordering::Relaxed) {
        eprintln!("PERF first frame drawn at {:.0} ms", since_start());
    }
    if let Some((name, at)) = ACTION.lock().unwrap().take() {
        let took = at.elapsed().as_secs_f64() * 1000.0;
        if name == "type" {
            TYPED.lock().unwrap().push(took);
        } else {
            eprintln!("PERF action \"{name}\": {took:.1} ms to the next frame");
        }
    }
}

/// Wraps the whole window when timing is on, to time its layout and draw.
pub fn root(content: Element<'_, Message>) -> Element<'_, Message> {
    if on() {
        Element::new(Timed { content })
    } else {
        content
    }
}

struct Timed<'a> {
    content: Element<'a, Message>,
}

impl Widget<Message, Theme, Renderer> for Timed<'_> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let start = Instant::now();
        let node = self.content.as_widget_mut().layout(tree, renderer, limits);
        LAYOUT.add(start.elapsed());
        node
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let start = Instant::now();
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
        DRAW.add(start.elapsed());
        drawn();
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}
